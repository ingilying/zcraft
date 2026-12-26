# 世界与区块生成性能优化计划

状态：**已完成（W0–W5 全部落地并通过回归门禁）**。本文基于 2026-12-26 在 macOS arm64（rustc 1.99.1、release 构建）对真实 MC 26.3 数据包（`assets/vanilla/26.3/data`）的实测基线编写，覆盖主世界、下界与末地的区块生成、装饰、结构查询及流式加载调度。详细三轮交替实测数据、硬件退休指令数及 64 位哈希审计见 [`docs/WORLDGEN_BENCHMARK.md`](WORLDGEN_BENCHMARK.md)。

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

- [x] 新增独立基准示例 `examples/worldgen_bench.rs`（固定种子 `42`，读取 `assets/vanilla/26.3/data`，输出各维度初始化、出生点、要塞、串行地形/装饰、并行全量 15×15 / 11×11、光照编码、跨边界增量 15 块与 6 个 64 位 FNV-1a 确定性哈希，配合 `/usr/bin/time -l` 统计峰值 RSS、物理内存足迹与硬件退休指令数）。
- [x] 在 `docs/WORLDGEN_BENCHMARK.md` 记录 W0 基线及 W0→W5 同机交替三轮对比数据。

---

## W1 · 消除装饰热路径重复解析、全表扫描与全局 `Mutex`（零语义变化）

本阶段不改变任何算法与装饰顺序，专门清理实测占比最高的装饰热路径浪费与多核锁竞争。

- [x] **全局单例缓存方块状态表**：
  - 将 `src/world/overworld_features.rs` 的 `LushBlocks`、`TreeBlocks`、`GlowLichenBlocks`、`MonsterRoomBlocks` 与 `src/world/mineshaft.rs` 的 `MineshaftBlocks`、`src/world/nether_vegetation.rs` 的 `NetherBlocks`、`src/world/nether_fortress.rs` 的 `FortressBlocks` 全部改为 `OnceLock` 单例。
- [x] **彻底移除热路径全局 `Mutex` 与进程环境变量锁**：
  - 将 `src/world/overworld_decor.rs`（`ZCRAFT_TREE_TRACE`、`ZCRAFT_DRIP_TRACE`）与 `src/world/overworld_tree.rs`（`ZCRAFT_TREE_TRACE`）的 `std::env::var` 移入 `OnceLock`。
  - 移除 `overworld_decor.rs` 的 `heightmap_tag`、`state_tag_contains` 热门标签与 `overworld_tree.rs` 的 `tag_flags` 全局 `Mutex`，改为无锁 `OnceLock<Vec<bool>>`；`is_air`/`is_water`/`is_lava` 改为无分配状态范围判断。
- [x] **5×5 网格生物群系扫描改为单次位图构建**：
  - 新增内联位图 `BiomeMask`（`[u64; 2]` + 溢出回退），在 `generate_chunk_vanilla_3d_with_terrain` 中单次扫描；`OverworldDecorPack`、`OreFeaturePack` 预编码位图并按 `step` / step 9 预分组切片，消除数百次 `38,400` 格 `HashSet` 重建与克隆。
- [x] **复用 `DecoGrid` / `OwGrid` 与预计算 `zoom_seed`**：
  - `OwGrid` 与 `ChunkGrid3x3` 改为借用 `Cow<[i32]>` 高度图快照并跳过空区段；`NoiseChunkGenerator` 缓存 `zoom_seed`。

**阶段验收（已达成）**：6 个 64 位哈希 100% 零变化；`paper_full_worldgen_parity` 主世界/下界/末地 0 差异；热态装饰串行耗时下降 **53.3%–54.4%**，硬件退休指令数下降 **41.2%**（685.78B → 403.13B）。

---

## W2 · 要塞搜索并行化与 Jigsaw 结构查询去重

- [x] **`stronghold_positions()` 并行化与零 `rebase` 点查询**（`src/world/stronghold.rs`、`src/world/overworld_gen.rs`、`src/world/density.rs`、`src/world/climate.rs`、`src/server/mod.rs`）：
  - `StrongholdPlacement::candidates` 先顺序生成 128 个 `(chunk, biome_random)` 候选对，再由 Rayon `into_par_iter` 并行搜索；引入 `ChunkDensityContext::new_point` 保持精确 `(dz, dx)` 采样顺序（确保 `ClimateRTree::sample_cached` 平手偏向与 Paper 26.3 逐一一致），并优化 `ClimateRTree` 叶子去重与零距早退。
  - 在 `ZCraftServer::bind` 完成管线构建后通过 `tokio::task::spawn_blocking` 异步预热 `nearest_stronghold(BlockPos::ZERO)`，消除首次生成阻塞。
- [x] **缓存 Jigsaw 单元判定与复用 `ChunkDensityContext`**（`src/world/overworld_gen.rs`、`src/world/jigsaw.rs`）：
  - 在 `VanillaOverworldPipeline` 增加有界 `jigsaw_cell_cache`（上限 16,384，含负缓存 `None`），并在 `collect_active_jigsaws` 内复用单个 `ChunkDensityContext`（`JigsawPack::get_or_assemble_start` 支持 `FnMut`）。

**阶段验收（已达成）**：`stronghold_positions()` 首次耗时提速 **6.39×–7.45×**（满频 1,406 ms → 189–203 ms，且服务端启动后台预热零首块阻塞）；`end_progression_matches_reference` 种子 `42` 与 `-42` 的 128 座要塞全部零差异；并行 15×15 累计提速 **2.94×–3.32×**。

---

## W3 · 消除 9× 冗余装饰（分阶段原型区块管线）

解决“生成 1 个区块却把 3×3 = 9 个区块完整装饰一遍再丢弃 24 块”的架构瓶颈。

- [x] **保留独立无状态入口，扩展分阶段原型协议**（`src/world/generator.rs`、`src/world/overworld_gen.rs`、`src/world/nether_end_gen.rs`、`src/world/mineshaft.rs`、`src/world/nether_fortress.rs`、`src/world/ore_feature.rs`、`src/world/nether_vegetation.rs`）：
  - 保留 `generate_chunk(pos)` 供单块测试与 `paper_full_worldgen_parity` 直接验证（100.00% 零差异）。
  - 新增 `ChunkWgHeights` 与 `ChunkGenerator::{supports_staged_decoration, decorate_single_chunk, finalize_full_chunk}`，为主世界和下界提供单区块 3×3 装饰实现。
- [x] **`ChunkManager` 引入两级原型态与 3×3 棋盘染色并行调度**（`src/world/manager.rs`）：
  - 用 `ProtoChunk`（`Terrain` → `Features` → 晋升 `Full`）与有界 LRU `ProtoCache`（上限 2,048 块）管理边界原型区块；每批按固定 9 相位 `(cx.rem_euclid(3), cz.rem_euclid(3))` 在 Rayon 上无锁并行，每个区块全生命周期仅装饰 1 次，并随 `Terrain` 阶段一次性保存 `WORLD_SURFACE_WG`/`OCEAN_FLOOR_WG` 快照。
- [x] **回归与一致性验证**：
  - 新增 `staged_prototype_pipeline_is_deterministic_and_preserves_cross_chunk_boundaries` 测试：验证批处理 100% 确定性（0 差异）、跨边界分批增量 vs 整批仅 0.25% 跨块重叠装饰序竞争（零截断）以及出生块对比独立 5×5 仅 0.21% 差异。

**阶段验收（已达成）**：主世界并行 15×15 较 W0 累计提速 **4.86×**（满频 9,344 ms → 1,929 ms），增量 15 块提速 **5.61×–6.32×**，物理内存峰值反降 **~10%**，退休指令数降至 **173.78 B（-74.7%）**。

---

## W4 · 3D 密度 Cell 步进展开与地表/洞穴求值提速

在装饰开销压缩后，`generate_terrain` 成为主要热点。

- [x] **3D 密度 `Interpolated` 改按 4×8×4 Cell 步进求值**（`src/world/density.rs`、`src/world/noise.rs`、`src/world/overworld_gen.rs`）：
  - `DensityArena::match_fast_overworld_final_density` 识别原版 `final_density` 并在 `fill_vanilla_terrain` 中按 4×8×4 Cell 步进求值，结合按 Y 切片惰性填充的 `InterpGrid`（`slice_min/slice_max` 包围盒），跳过纯天空 Cell 与纯实心石 Cell；`ImprovedNoise` 预计算 `y=0` 晶格并短路 `BlendedNoise::sample` 极值分支；通过线程局部 `DensityScratch` 复用堆缓冲。
  - 在 `fill_vanilla_terrain` 与 `external_biomes` 提升 5 个 Y 无关气候噪声，消除 96× 重复 `temperature`/`vegetation` 噪声求值；末地生物群系提升为每块单次求值。
- [x] **含水层与区段快速跳过优化**（`src/world/aquifer.rs`、`src/world/overworld_gen.rs`）：
  - 将 `NoiseBasedAquifer::surface_level_cache` 改为紧凑定长扁平数组 `surface_level_grid`（带越界回退）并暴露 `skip_sampling_above_y()`。
  - `buildSurface` 跳过纯空气顶部、缓存列状态、将 `external_biomes` 改为扁平数组，并在均匀单生物群系区段内部跳过 `biome_manager_quart`。
- [x] **地表规则与洞穴 `top_material` 回调去重**（`src/world/material_rule.rs`、`src/world/overworld_gen.rs`）：
  - `MaterialCondition::Biome` 改用 `BiomeMask` O(1) 匹配；`MaterialRule::OreVein` 增加 Y 范围与 `toggle` 切片包围盒剪枝。
  - `carver` 的 `top_material` 直接复用 Pass 2 的 `prelim_grid`/`surface_depth_grid`/`surface_secondary_grid` 并从 `world_surface` 向下扫描。

**阶段验收（已达成）**：主世界 `generate_terrain` 串行耗时提速 **3.20×**（满频 33.33 ms → **10.71 ms**）；并行 15×15 达 **944 ms（4.20 ms/块，~10× 提速）**；增量 15 块达 **62.66 ms（4.18 ms/块，~11.6× 提速）**；`paper_worldgen_parity` 与 `paper_full_worldgen_parity` 保持 100.00% 零差异。

---

## W5 · 流式微批交付、I/O 解耦与启动初始化提速

优化玩家真实进服与跑图体感延迟，消除“等待整批完成才突然弹出大片区块”的卡顿。

- [x] **磁盘命中区块即时入缓存，不等待同批次新生成区块**（`src/world/manager.rs`）：
  - 抽取 `commit_loaded_chunks`，在 `ensure_tickets_loaded` 的 `io.load_batch` 返回后立即写入 `self.chunks`、唤醒并发等待者并失效邻块缓存，再生成未落盘区块；新增单元测试 `disk_loaded_chunks_commit_before_newly_generated_siblings`。
- [x] **后台加载按距离拆分为小微批渐进提交与过期取消**（`src/server/level/chunk_loader.rs`、`src/world/manager.rs`）：
  - 新增 `ChunkManager::schedule_chunks_streaming`，`PlayerChunkLoaderManager` 维护共享活跃窗口 `active_windows`，按 16 块距离优先微批渐进提交并在每批启动前过滤已移出视野的过期区块；新增单元测试 `streaming_microbatches_cancel_stale_positions`。
- [x] **加速启动管线加载**（`src/world/overworld_gen.rs`、`src/world/nether_end_gen.rs`、`src/world/overworld_decor.rs`、`src/world/density.rs`、`src/world/material_rule.rs`、`src/world/jigsaw.rs`、`src/world/structure.rs`、`src/server/mod.rs`）：
  - 并行化 `VanillaOverworldPipeline::load`、`VanillaDimensionPipeline::load` 及底层 JSON/NBT 数据包加载器（主世界初始化提速 **2.06×**、下界 **3.13×**、末地 **1.41×**）；在 `ZCraftServer::bind` 中并行初始化主世界、下界、末地与 `GameplayDataPack`。

---

## 阶段汇总实测结果（macOS arm64，Release，主世界 Seed = 42）

| 指标 | W0 基线（满频 / 交替） | W5 实测（满频 / 交替） | 同频加速比 | Paper 26.3 差异 |
|---|---:|---:|---:|---:|
| `stronghold_positions()` 首次 | 1,406 ms / 2,526 ms | **189 ms** / **396 ms**（后台预热 0 ms 首块阻塞） | **6.39×–7.45×** | **0（128/128 一致）** |
| 单线程 `generate_terrain` 均值 | 33.3 ms / 61.8 ms | **10.7 ms** / **19.4 ms** | **3.20×** | **0** |
| 单线程热态独立装饰（含 9×） | 157.5 ms / 288.0 ms | **28.9 ms** / **76.0 ms**（管线内单次摊销 ~5 ms） | **3.79×–5.45×** | **0** |
| 并行 15×15（225 块，`vd=6+1`） | 9,344 ms / 17,191 ms | **944 ms** / **1,579 ms**（满频 **4.20 ms/块**） | **10.89×** | **0（独立入口）** |
| 跨 1 区块增量 15 块 | 726 ms / 1,382 ms | **62.7 ms** / **117.7 ms**（满频 **4.18 ms/块**） | **11.74×** | — |
| 管线初始化（主世界 / 下界 / 末地） | 714 / 104 / 41 ms（交替） | **346 / 33 / 29 ms**（交替，服务端四路并行） | **2.06× / 3.13× / 1.41×** | — |
| 硬件退休指令数（全基准） | 685.78 B | **108.94 B** | **6.29×（-84.1%）** | — |
| 峰值物理内存 `peak memory footprint` | 116.27 MiB | **103.86 MiB** | **-10.7%** | — |
