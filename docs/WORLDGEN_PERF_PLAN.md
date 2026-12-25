# 世界与区块生成性能优化计划

状态为规划中。本文基于 2026-12-26 在 macOS arm64（rustc 1.99.1、release 构建）对真实 MC 26.3 数据包（`assets/vanilla/26.3/data`）的实测基线编写，覆盖主世界、下界与末地的区块生成、装饰、结构查询及流式加载调度。

所有路径均相对仓库根目录。勾选任务前须记录对应提交、实测对比数据以及 Paper 26.3 逐方块一致性测试结果。

## 优化红线与回归门禁

1. **逐方块一致性优先**：主世界、下界、末地地形、含水层、地表规则、洞穴、矿石、树木植被与 128 座要塞位置必须保持与 Paper 26.3 一致。任何会改变方块或随机序列的改动默认禁止；若 W3 引入分阶段原型区块调度影响跨区块装饰边界顺序，必须单独论证并在测试中验证边界完整性。
2. **禁止阻塞 20 TPS 主循环**：区块生成、光照与编码继续在 Rayon / 后台阻塞池完成，不引入新的全局热路径锁。
3. **每阶段合并前运行门禁**：

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --lib world::
cargo test --test end_progression
cargo test --test paper_worldgen_parity
cargo test --test paper_full_worldgen_parity
cargo test --test paper_module_behavior end_progression_matches_reference
```

> 注：后三项需调用本机 JDK 与 pinned Paper 26.3 参照，用于锁定 100.00% 逐方块零差异与 128 座要塞坐标一致。

## 当前实测基线（Release，Seed = 42）

| 维度 / 阶段 | 实测耗时 | 换算单块 | 备注 |
|---|---:|---:|---|
| 主世界管线初始化（`VanillaOverworldPipeline::load`） | 438.1 ms | — | 启动一次性 |
| 主世界 `spawn_origin_chunk()` | 1.2 ms | — | 正常 |
| 主世界 `stronghold_positions()`（128 座，首次） | **1,112.7 ms** | — | 单线程 `OnceLock`，阻塞并发线程 |
| 主世界 `generate_terrain`（串行 49 块） | 1,255.1 ms | **25.61 ms** | 3D 密度+含水层+地表+洞穴+Jigsaw |
| 主世界 `generate_chunk_with_terrain`（热态串行 9 块） | 1,156.1 ms | **128.46 ms** | 装饰为地形的 5 倍；其中 25× `Chunk::clone` 仅 0.08 ms |
| 主世界 `ChunkManager` 并行 15×15（225 块，`vd=6+1`） | **8,929.4 ms** | **39.7 ms（墙钟）** | 玩家入服/大范围加载主要卡顿来源 |
| 主世界 `ChunkManager` 增量 15 块（跨 1 区块边界） | **719.9 ms** | **48.0 ms（墙钟）** | 跑图持续卡顿来源 |
| 主世界光照 + 发包编码并行 13×13（169 块） | 160.2 ms | 0.95 ms（墙钟） | 非瓶颈 |
| 下界并行 11×11（121 块） | 215.8 ms | 1.78 ms（墙钟） | 地形 3.68 ms、装饰 3.21 ms |
| 末地并行 11×11（121 块） | 58.0 ms | 0.48 ms（墙钟） | 非瓶颈 |

主世界并行吞吐比下界慢 **22 倍**、比末地慢 **83 倍**，核心问题集中在：装饰 9× 冗余重算、装饰热路径未缓存查找与全局 `Mutex` 锁竞争、首次 1.11 秒单线程要塞搜索、地形逐方块递归求值以及整批等待导致的流式交付阻塞。

## 总体推进顺序

```mermaid
flowchart LR
    W0["W0: 基准与分阶段计时"] --> W1["W1: 装饰去锁与缓存 (最高ROI)"]
    W1 --> W2["W2: 要塞并行与Jigsaw去重"]
    W2 --> W3["W3: 消除9x冗余装饰 (分阶段原型管线)"]
    W3 --> W4["W4: 3D密度Cell步进与地表/洞穴提速"]
    W4 --> W5["W5: 流式微批交付与启动预热"]
```

---

## W0 · 建立可复现的区块生成基准与分阶段计时

- [ ] 新增独立基准示例 `examples/worldgen_bench.rs`（或扩展 `examples/stress_bench.rs --worldgen`），固定种子 `42`，读取 `assets/vanilla/26.3/data`，输出统一格式以便各阶段交替对比：
  - `pipeline_init_ms`、`spawn_origin_ms`、`stronghold_first_ms`；
  - 主世界 `generate_terrain` 串行均值/p95 与内部子项拆解（3D 生物群系、`doFill`、地表规则、洞穴、Jigsaw 收集）；
  - 主世界热态 `generate_chunk_with_terrain` 串行均值/p95 与内部子项拆解（矿井、steps 1–4、废弃传送门、Jigsaw 粘贴、矿石 steps 6–8、step 9 树木植被、`place_structures`）；
  - `ChunkManager` 并行全量（主世界 15×15 = 225 块、下界 11×11 = 121 块、末地 11×11 = 121 块）与跨 1 区块边界增量 15 块的墙钟耗时、光照编码耗时及 `/usr/bin/time -l` 进程峰值 RSS。
- [ ] 在 `docs/WORLDGEN_BENCHMARK.md` 记录 W0 基线（三轮中位数与子阶段占比），后续 W1–W5 每阶段同机交替对比三轮。

---

## W1 · 消除装饰热路径重复解析、全表扫描与全局 `Mutex`（零语义变化）

本阶段不改变任何算法与装饰顺序，专门清理实测占比最高的装饰热路径浪费与多核锁竞争。

- [ ] **全局单例缓存方块状态表**：
  - 将 `src/world/overworld_features.rs` 的 `LushBlocks::load()`、`TreeBlocks::load()`、`GlowLichenBlocks::load()` 改为 `OnceLock` 单例（当前每生成 1 个区块调用 9 次，每次执行数百次带 `String` 分配的 `BlockStateTable::state_id` 查找）。
  - 将 `src/world/mineshaft.rs` 的 `MineshaftBlocks::load()` 改为 `OnceLock` 单例；审查 `src/world/nether_vegetation.rs`、`src/world/nether_fortress.rs` 是否存在同类未缓存加载。
- [ ] **彻底移除热路径全局 `Mutex` 与进程环境变量锁**：
  - 将 `src/world/overworld_decor.rs`（`ZCRAFT_TREE_TRACE`、`ZCRAFT_DRIP_TRACE`）与 `src/world/overworld_tree.rs`（`ZCRAFT_TREE_TRACE`）的 `std::env::var` / `var_os` 移入 `OnceLock`，消除 Rayon 多核争抢全局环境变量锁。
  - 消除 `src/world/overworld_decor.rs` 的 `heightmap_tag` 与 `src/world/overworld_tree.rs` 的 `tag_flags` / `is_tag` 每次调用加锁全局 `Mutex`（改为启动期预构建不可变表或按固定标签常量拆为独立无锁 `OnceLock<&'static [bool]>`，避免每次方块判断加锁与 `Arc` 原子引用计数写乒乓）。
- [ ] **5×5 网格生物群系扫描改为单次位图构建**：
  - 定义固定大小生物群系位图（例如 `[u64; 2]`，覆盖全部原版生物群系，如注册表扩展则回退小位向量），在 `generate_chunk_vanilla_3d_with_terrain` 组装完 5×5 `ore_grid` 后**只扫描一次**。
  - `OverworldDecorPack`、`OreFeaturePack` 编译阶段把每个特征的 `biomes: HashSet<u32>` 预编码成相同位图掩码，并将特征列表按 `step`（以及 step 9 索引区间）预分组为只读切片；消除 `apply_step_chunk`、`apply_step9_range`、`apply_overworld_step_chunk`、`apply_overworld_step9_chunk` 中上百次 `38,400` 格 `HashSet::insert` 重建与 `Vec<CompiledOreFeature>` 克隆。
- [ ] **复用 `DecoGrid` / `OwGrid` 与预计算 `zoom_seed`**：
  - 避免在每个步骤重复构造 `OwGrid::from_snapshots` 时克隆 `world_surface_wg.to_vec()` 和 `ocean_floor_wg.to_vec()`（改为借用 `&[i32]`）。
  - `obfuscate_seed_sha256(seed)` 仅在管线构建时计算一次并缓存，不再在每块每步重复做 SHA-256。

**阶段验收**：`paper_full_worldgen_parity` 主世界/下界/末地 0 差异；热态装饰串行耗时与并行 225 块墙钟时间预期先下降 **50% 以上**（以实测为准）。

---

## W2 · 要塞搜索并行化与 Jigsaw 结构查询去重

- [ ] **`stronghold_positions()` 并行化与块内聚采样**（`src/world/stronghold.rs`、`src/world/overworld_gen.rs`）：
  - 在 `StrongholdPlacement::positions` 中先顺序生成全部 128 个 `(chunk, biome_random)` 候选对（< 0.01 ms），再用 Rayon `par_iter` 并行执行 128 路生物群系搜索并按原索引收集结果（每座要塞已拥有独立的 `biome_random`，并行结果与串行完全一致）。
  - 搜索 57×57 候选点时，按 16×16 区块分组填充 57×57 命中布尔数组，使 `ctx.rebase` 次数从每行 ~15 次降至每个覆盖区块 1 次；再按原 `(dz, dx)` 顺序执行蓄水池抽样，保证 `random.next_u32_bounded(found)` 消耗序列完全一致。`preferred_biomes` 改用位图替代 `HashSet::contains`。
  - 在 `ZCraftServer::bind` 完成管线构建后启动后台任务预热 `stronghold_positions()`，避免首个区块生成触发首次计算阻塞。
- [ ] **缓存 Jigsaw 单元判定与复用 `ChunkDensityContext`**（`src/world/overworld_gen.rs`、`src/world/jigsaw.rs`）：
  - 按 `(rule_id, cell_x, cell_z)` 在生成器内增加有界缓存（包含负缓存 `None`，跳过海平面以下或生物群系不匹配的单元），消除 `generate_terrain` 1 次 + 3×3 装饰 9 次共 10× 重复调用 `sample_vanilla_surface_y` / `sample_vanilla_biome_name`。
  - 在 `collect_active_jigsaws` 内复用单个 `ChunkDensityContext`（`rebase` 而非每次采样重新分配 `cache2d` 与 `interp_grids`）。
  - 同样对 `place_portals` 中 3×3 邻块重复检查同一网格单元做去重。

**阶段验收**：`stronghold_positions()` 首次耗时由 **1,113 ms 降至 ≤ 100 ms**；`end_progression_matches_reference` 128 座要塞坐标逐一零差异；无村庄区域不再出现额外 3D 采样开销。

---

## W3 · 消除 9× 冗余装饰（分阶段原型区块管线）

解决“生成 1 个区块却把 3×3 = 9 个区块完整装饰一遍再丢弃 24 块”的架构瓶颈。

- [ ] **保留独立无状态入口，扩展分阶段原型协议**（`src/world/generator.rs`、`src/world/overworld_gen.rs`、`src/world/nether_end_gen.rs`）：
  - 保留 `generate_chunk(pos)` 供单块测试及 `paper_full_worldgen_parity` 直接验证。
  - 新增面向 3×3 可写区域的单区块装饰接口 `decorate_single_chunk(pos, grid_3x3: &mut [Chunk; 9], snapshots)`，只对中心区块 `pos` 执行一次装饰并将其溢出写入周边 8 个邻居原型块。
- [ ] **`ChunkManager` 引入两级原型态与 3×3 棋盘染色并行调度**（`src/world/manager.rs`）：
  - 用 `ProtoChunk` 状态机管理未晋升区块：`Terrain`（已完成噪声/地表/洞穴，等待被自身及 8 个邻居装饰）→ `Features`（自身已装饰，等待其余邻居完成装饰）→ `Full`（3×3 邻域均已 `Features`，晋升至 `self.chunks` 成为可光照/可发包的正式区块）。
  - 对一批待装饰区块按 `(cx.rem_euclid(3), cz.rem_euclid(3))` 分为 9 个固定相位；同一相位内任意两区块的 3×3 读写区域互不重叠，可在 Rayon 上无锁并行，且全生命周期**每个区块仅装饰 1 次**（理论减少 9× 装饰计算，且依赖半径从 5×5 缩至 3×3 地形 + 邻域原型缓存）。
  - 合理管理边缘 `ProtoChunk` 的高度图快照（`world_surface_wg` / `ocean_floor_wg` 须在进入 `Features` 前基于 `Terrain` 阶段一次性采样并随 `ProtoChunk` 保存，匹配原版 `WORLD_SURFACE_WG` / `OCEAN_FLOOR_WG` 语义）。
  - 为 `ProtoChunk` 池配置容量上限与 LRU/距离淘汰策略，避免长距离跑图导致内存无界增长。
- [ ] **回归与一致性验证**：
  - 新增集成测试对比同一 5×5 区域经分阶段 `ChunkManager` 生成的区块边界（树木树冠、矿脉、村庄拼接、废弃传送门、矿井）是否完整无截断；
  - 对比 `paper_full_worldgen_parity` 并在固定相位顺序下验证可复现性。

**阶段验收**：主世界单区块装饰摊销耗时下降 **5×–8×**；15×15（225 块）并行生成墙钟耗时大幅压低，内存峰值保持可控。

---

## W4 · 3D 密度 Cell 步进展开与地表/洞穴求值提速

在装饰开销压缩后，`generate_terrain`（当前 **25.6 ms/块**）将成为主要热点。

- [ ] **3D 密度 `Interpolated` 改按 4×8×4 Cell 步进求值**（`src/world/density.rs`、`src/world/overworld_gen.rs`）：
  - 在 `fill_vanilla_terrain` 的 `doFill` 阶段（`16×384×16 = 98,304` 格），对齐原版 `NoiseChunk` 的 cell 级遍历：外层按 4×8×4 cell 步进，cell 内直接线性累加三线性插值，避免每方块递归分发 AST、`eval_interpolated` 重复除法与内层累加循环。
  - 在 `DensityArena` 编译阶段增加轻量静态折叠（合并常量算术、扁平化透传节点）并检查热路径内联。
  - 在 Rayon `par_iter().map_init(...)` 中按线程复用 `ChunkDensityContext`（仅 `rebase` / 清空脏位），消除每块重复分配 `cache2d` 与 `interp_grids` 堆内存。
- [ ] **含水层与区段快速跳过优化**（`src/world/aquifer.rs`、`src/world/overworld_gen.rs`）：
  - 将 `NoiseBasedAquifer::surface_level_cache` 从 `HashMap<(i32, i32), i32>` 替换为紧凑定长数组（仅覆盖单区块局部范围，零哈希分配）。
  - 利用 `skip_sampling_above_y` 与全空气区段短路，跳过远高于地形的纯空气层 `Aquifer` 查询与 `MaterialRule` 扫描。
  - `fill_vanilla_terrain` 中的 `external_biomes` 替换为小型固定栅格或轻量索引，消除每块新建 `HashMap`。
- [ ] **地表规则与洞穴 `top_material` 回调去重**（`src/world/material_rule.rs`、`src/world/overworld_gen.rs`、`src/world/carver.rs`）：
  - `MaterialCondition::Biome` 改用位图匹配；将列内不变条件（`AbovePreliminarySurface`、`Steep`、地表噪声）提到 Y 循环外计算。
  - 修复 `overworld_gen.rs` 洞穴 `top_material` 回调每次调用都从 `max_y` 向下扫 4 邻列 384 格高度的问题：直接复用/增量维护本区块 16×16 顶层非空气高度表及每列已算出的 `surface_depth`、`surface_secondary`。

**阶段验收**：主世界 `generate_terrain` 串行耗时由 **25.6 ms/块降至 ≤ 10 ms/块**；`paper_worldgen_parity` 与 `paper_full_worldgen_parity` 保持 100.00% 零差异。

---

## W5 · 流式微批交付、I/O 解耦与启动初始化提速

优化玩家真实进服与跑图体感延迟，消除“等待整批完成才突然弹出大片区块”的卡顿。

- [ ] **磁盘命中区块即时入缓存，不等待同批次新生成区块**（`src/world/manager.rs`）：
  - 在 `ensure_tickets_loaded` 中，`io.load_batch` 返回的已落盘区块立即写入 `self.chunks` 并通知等待者，只有未落盘的区块进入后续生成队列。
- [ ] **后台加载按距离拆分为小微批渐进提交**（`src/server/level/chunk_loader.rs`、`src/world/manager.rs`）：
  - 玩家进服与移动时不再把 32–64 个区块塞进同一个大任务等到全部完成才提交；改为按距玩家由近及远的小批（如 8–16 块）流式推进并即时写入 `self.chunks`，让 `PlayerChunkLoaderManager` 边生成边编码发包，优先保证近身视野秒开。
  - 评估玩家快速移动/鞘翅飞行时的过期请求取消（离开 `load_radius` 的待生成队列项不再提交新生成任务）。
- [ ] **加速启动管线加载**（`src/world/overworld_gen.rs`、`src/world/overworld_decor.rs`、`src/server/mod.rs`）：
  - `VanillaOverworldPipeline::load`（当前 438 ms）并行解析独立的 JSON 数据包（密度函数、地表规则、Jigsaw、矿石、装饰），减少重复读文件与 `serde_json::Value` 克隆。
  - 并行初始化主世界、下界与末地管线（当前在 `ZCraftServer::bind` 串行执行，合计 ~530 ms）。

---

## 阶段汇总目标（macOS arm64，Release，主世界 Seed = 42）

| 指标 | W0 基线 | 目标（W1–W2 后） | 目标（W3–W5 完成后） |
|---|---:|---:|---:|
| `stronghold_positions()` 首次 | 1,113 ms | ≤ 100 ms（且后台预热） | ≤ 80 ms（零首块阻塞） |
| 单线程热态装饰（均摊/块） | 128.5 ms | ≤ 45 ms | ≤ 5–8 ms |
| 单线程 `generate_terrain` | 25.6 ms | ≤ 23 ms | ≤ 10 ms |
| 并行 15×15（225 块，`vd=6+1`） | 8,929 ms | ≤ 2,500 ms | ≤ 800 ms（墙钟 ≤ 3.5 ms/块） |
| 跨 1 区块增量 15 块 | 720 ms | ≤ 250 ms | ≤ 80 ms |
| 管线初始化（三维度合计） | ~530 ms | ~530 ms | ≤ 200 ms |
| Paper 26.3 逐方块差异 | 0 | 0 | 0 |
