# Phase 6 可执行实施计划：Starlight 天空光、原版世界生成与自然生态闭环

本文档是 [`docs/ROADMAP.md`](ROADMAP.md) 中 **Phase 6** 的工程级可执行蓝图，严格对齐工作区内 **Paper `26.3`（Protocol `777`、World DataVersion `5023`）** 源码与 [`assets/vanilla/26.3/data/minecraft/worldgen/`](../assets/vanilla/26.3/data/minecraft/worldgen) 真实数据包结构。

---

## 1. 架构约束与执行准则

1. **原版数据包驱动，零手写魔法常数**：所有密度函数、噪声设置、地表规则、拼图池与群系自然刷怪权重均直接从 `assets/vanilla/26.3/data/minecraft/` 或编译期生成表读取；仅 Java 代码内建的 6D 群系气候预设表通过一次性导出工具写入 `assets/generated/` 并由 [`build.rs`](../build.rs) 编译为静态只读表。
2. **数据布局无指针追逐（Flat Arena AST）**：世界生成热路径严禁对每个方块做 `Box<dyn DensityFunction>` 虚函数递归或字符串哈希查找；必须在加载期扁平化为连续 `Vec<Node>` 数组，并实现 4×8×4 网格三线性插值（`Interpolated`）与 16×16 列级缓存（`Cache`/`Slice`）。
3. **安全与并发边界**：保持 `unsafe_code = "forbid"`；世界生成与双通道光照传播保持无状态/纯数据输入输出，可在 `rayon` 或后台任务中并行执行而不阻塞 20 TPS `ServerLevel` 主循环。
4. **原子提交推进**：全阶段拆分为 **10 个原子执行步骤（Step 1 – Step 10）**。每个 Step 完成后必须同时通过：
   - `cargo fmt --all -- --check`
   - `cargo clippy --all-targets -- -D warnings`
   - `cargo test --all-targets`

---

## 2. MC 26.3（DataVersion 5023 / Protocol 777）五大特殊契约与陷阱

> [!WARNING]
> 经核对 `assets/vanilla/26.3/data/minecraft/worldgen/` 与 `Paper` 26.3 源码，MC 26.3 的世界生成 JSON 与生态协议相比 1.20 / 1.21 发生了 **5 处破坏性变更**，实现时严禁照搬旧版字段名：
> 1. **`DensityFunction` JSON 键名全面重构**：
>    - 二元算子（`add`/`sub`/`mul`/`div`/`min`/`max`）操作数键名由旧版 `argument1`/`argument2` 改为 **`left` / `right`**；
>    - 一元算子（`abs`/`square`/`cube`/`squeeze`/`negate`/`half_negative`/`quarter_negative`/`interpolated`/`blend_density`/`cache`）输入键名由 `argument` 改为 **`input`**；
>    - 旧版 `y_clamped_gradient` 已被通用 **`minecraft:gradient`**（`axis: "y"`, `from_coordinate`, `from_value`, `to_coordinate`, `to_value`）与 **`minecraft:lerp`**（`alpha`, `first`, `second`）取代；
>    - `minecraft:interpolated` 直接在节点上携带 **`cell_size_xz: 4, cell_size_y: 8`**（见 [`final_density.json`](../assets/vanilla/26.3/data/minecraft/worldgen/density_function/overworld/final_density.json)）。
> 2. **地表规则拆分为独立 `material_rule` 与 `material_condition` 注册表**：
>    - [`noise_settings/overworld.json`](../assets/vanilla/26.3/data/minecraft/worldgen/noise_settings/overworld.json) 不再内联 `surface_rule`，而是通过 `"material_rule": "minecraft:overworld"` 引用 `worldgen/material_rule/*.json` 与 `worldgen/material_condition/*.json`（且 `sequence`/`then_run`/`if_true` 子项既可以是内联对象，也可以是字符串注册表 ID）；
>    - 含水层密度函数从 `noise_router` 剥离至顶层 `"aquifers": { "barrier", "exclusion", "fluid_level_floodedness", "fluid_level_spread", "lava", "surface_level" }`。
> 3. **6D 多噪声群系表采用 `preset` 引用**：
>    - [`multi_noise_biome_source_parameter_list/overworld.json`](../assets/vanilla/26.3/data/minecraft/worldgen/multi_noise_biome_source_parameter_list/overworld.json) 仅包含 `{"preset": "minecraft:overworld"}`（37 字节），实际 ~7,500 个 6 维气候区间点由 Java `MultiNoiseBiomeSourceParameterList.Preset` 在内存中构造——应通过 Java 导出工具一次性生成 `assets/generated/biome_parameters.json`。
> 4. **群系自然刷怪表迁入 Environment Attributes**：
>    - [`worldgen/biome/plains.json`](../assets/vanilla/26.3/data/minecraft/worldgen/biome/plains.json) 等群系文件不再有顶层 `"spawners"`，而是位于 **`attributes["minecraft:gameplay/natural_mob_spawns"].argument.spawns_by_category`**；且单组生成数量 `"count"` 既可能是整数（`4`），也可能是 `IntProvider` 对象（`{"type": "minecraft:uniform", "min_inclusive": 2, "max_inclusive": 6}`）。
> 5. **爆炸包重构与生物元数据偏移**：
>    - `ClientboundExplodePacket` (`id = 36`) 在 26.3 **不再包含被破坏方块列表**（批量方块变更需独立下发 `ClientboundSectionBlocksUpdatePacket` `id = 86`），包体布局为 `(center: Vec3, radius: f32, block_count: i32, player_knockback: Option<Vec3>, explosion_particle: ParticleOptions, explosion_sound: Holder<SoundEvent>, block_particles: WeightedList<ExplosionParticleInfo>, play_sound: bool)`；
>    - 新增生物 `SynchedEntityData` 严格遵循 `Entity (0..=7) -> LivingEntity (8..=14) -> Mob (15: DATA_MOB_FLAGS)` 偏移（例如：`Creeper` 的 `DATA_SWELL_DIR = 16`、`DATA_IS_POWERED = 17`、`DATA_IS_IGNITED = 18`；`AgeableMob` 的 `DATA_BABY_ID = 16`；`Spider`/`Blaze` 的 `DATA_FLAGS_ID = 16`；`Enderman` 的 `DATA_CARRY_STATE = 16`、`DATA_CREEPY = 17`、`DATA_STARED_AT = 18`）。

### 2.1 Phase 6 新增/扩展 Clientbound 数据包清单（Play 状态）

| Packet ID | 协议标识符 | 用途与精确字段布局 | 所属步骤 |
| :---: | :--- | :--- | :---: |
| `9` | `minecraft:boss_event` | `id: Uuid`, `op: VarInt`（`0=Add(name, progress: f32, color: VarInt, overlay: VarInt, flags: u8)`, `1=Remove`, `2=UpdateProgress(f32)`）——末影龙血条 | Step 10 |
| `36` | `minecraft:explode` | 苦力怕/末影水晶/TNT 爆炸冲击波、粒子与音效同步 | Step 9 / 10 |
| `48` | `minecraft:level_particles` | `override_limiter: bool`, `always_show: bool`, `pos: Vec3`, `offset: Vec3f`, `max_speed: f32`, `count: i32`, `particle: ParticleOptions`——末影人瞬移/刷怪/龙息粒子 | Step 9 / 10 |
| `49` | `minecraft:light_update` | 扩展 [`ChunkLightData`](../src/world/light.rs) 支持真实增量 `sky_y_mask` / `sky_updates` 下发 | Step 1 / 2 |
| `86` | `minecraft:section_blocks_update` | `section_pos: i64`, `count: VarInt`, `[(state_id << 12) \| local_12bit: VarLong]*`——爆炸批量碎块同步 | Step 9 |
| `101` | `minecraft:set_entity_data` | 扩展 [`entity_data.rs`](../src/protocol/entity_data.rs) 支持 `OptionalBlockState` (id `15`)、`VillagerData` (id `18`)、苦力怕膨胀与幼年生物标记 | Step 9 |

---

## 3. 十步原子执行计划（Step 1 – Step 10）

### Step 1（6.1a）：Starlight 风格天空光列式直达、悬崖横向 BFS 传播与 Anvil 光照持久化

- **目标**：消除当前 [`light.rs`](../src/world/light.rs) 中「仅按非空气高度图硬切 15/0，导致玻璃屋顶下全黑、悬崖/树冠下方无散射光、下界/末地多发无用天空光」的问题，并在 `.mca` 中持久化双通道光照。
- **变更文件**：
  - 修改 [`src/world/light.rs`](../src/world/light.rs)
  - 修改 [`src/world/chunk.rs`](../src/world/chunk.rs)、[`src/world/anvil.rs`](../src/world/anvil.rs)
  - 修改 [`src/world/nether_end_gen.rs`](../src/world/nether_end_gen.rs)
- **核心设计**：
  - 在 `Chunk` 上记录 `has_skylight: bool`（主世界 `true`，下界/末地 `false`）及 `sky_light: Option<Vec<DataLayer>>`：当 `!has_skylight` 时，`ChunkLightData` 直接将所有 `empty_sky_y_mask` 置位且不分配/不发送任何 `sky_updates` 字节数组（单区块发包体积立减 ~48 KiB）。
  - 在 `BlockRegion` 新增 `sky_light: Vec<u8>` 与 `propagate_sky_light(&mut self)`：
    1. **列式直达扫描**：对区域内每列 `(x, z)` 从顶向下扫描，只要 `BlockLightTable::global().dampening(state) == 0`（空气、玻璃、火把、栅栏、草等全透光块），直接赋 `sky_light = 15` 并记录该列首个 `dampening > 0` 的遮挡高度 `first_occluding_y[z][x]`；
    2. **边界种子入队**：对直达 `15` 的格点，仅当其下方格 `dampening in 1..15`（水、树叶半透衰减）或其四邻列的 `first_occluding_y > y`（即邻列该高度处于悬崖/洞口/树冠阴影下）时才压入 BFS 队列，避免全图晴空空气无效入队；
    3. **3D 衰减 BFS**：与 `BlockLight` 共用 `level - max(1, neighbour_dampening)` 规则在 `radius = 1` 邻域内向洞口、屋檐和水下传播。
  - **Anvil `.mca` 光照读写**：在 [`anvil.rs`](../src/world/anvil.rs) `chunk_to_nbt` / `chunk_from_nbt` 中读写顶层 `isLightOn: 1b` 及每个 Section 的 `BlockLight` / `SkyLight`（`ByteArray(2048)`），确保与 Paper 26.3 交替读写时无需重算全图光照。
- **验证标准**：单测验证「玻璃封顶房间下方天空光仍为 15」、「实心石头平台正下方中心逐渐从边缘 14 衰减至 0」、「水下每深 1 格天空光衰减 1」、「下界区块 `sky_updates` 为空」，且 `.mca` 读写保留 `SkyLight`/`BlockLight`。

---

### Step 2（6.1b）：挖放方块增量天空光重算（亮化/暗化）与双通道 `LightUpdate` 推送

- **目标**：玩家在白天挖开洞顶或封死天窗时，周围区块天空光与方块光同步更新并实时推送客户端。
- **变更文件**：
  - 修改 [`src/world/manager.rs`](../src/world/manager.rs)
  - 修改 [`src/server/level/world_sim.rs`](../src/server/level/world_sim.rs)
- **核心设计**：
  - 升级 `ChunkManager::relight_around(center: ChunkPos)`：
    - 构建 `radius = 2` 的 `BlockRegion` 快照，同时执行 `propagate_block_light()` 与（当维度 `has_skylight` 时）`propagate_sky_light()`；
    - 对中心及四邻/八邻已加载区块对比新旧 `block_light` 与 `sky_light` `DataLayer`，只要任一 Section 发生变化，更新该 `Chunk` 缓存并生成 `ClientboundLightUpdatePacket` (`id = 49`) 返回给 `ServerLevel` 广播。
- **验证标准**：集成测试验证在全封闭石屋顶挖开 1 格天窗后，客户端立即收到 `PLAY_CB_LIGHT_UPDATE` 且屋内地面天空光由 `0` 升至 `> 10`；重新封上石块后回落至 `0`。

---

### Step 3（6.2a）：6D 气候群系参数表导出与编译期静态 R-Tree（`ClimateRTree`）

- **目标**：以微秒级延迟实现与原版 26.3 100% 一致的全部 67 个生物群系 6 维多噪声查找。
- **变更文件**：
  - 新增 `tools/BiomeParametersDump.java`
  - 新增 `assets/generated/biome_parameters.json`
  - 修改 [`build.rs`](../build.rs)：生成 `$OUT_DIR/biome_parameters.rs`
  - 新增 `src/world/climate.rs`，挂载于 [`src/world/mod.rs`](../src/world/mod.rs)
- **核心设计**：
  - `BiomeParametersDump.java` 调用 `MultiNoiseBiomeSourceParameterList.Preset.OVERWORLD` 与 `NETHER` 导出每条记录的 6 个量化区间 `[min, max]`（`temperature`, `humidity`, `continentalness`, `erosion`, `depth`, `weirdness`，按原版 `Climate.quantizeCoord` `× 10000` 转为 `i64`）+ `offset` + 目标 `biome` 注册表名。
  - 在 `src/world/climate.rs` 实现与原版 `Climate$RTree` 同构的 6 叉有界层次包围盒树（`ClimateRTree`）：启动时一次构建（约 7,500 叶子，< 2 ms）或编译期静态展开，提供 `sample(&self, target: ClimatePoint) -> u32 /* biome_id */`，采用子节点包围盒曼哈顿/欧氏平方下界剪枝。
- **验证标准**：单测验证全部 67 个原版群系均可被采样命中，且给定 20 组代表性 6D 气候坐标（海洋、温带平原、沙漠、雪山尖峰、繁茂洞穴、深暗之域、下界绯红森林等）与 Java `Climate.ParameterList.findValue` 输出 100% 一致。

---

### Step 4（6.2b）：MC 26.3 `DensityFunction` 扁平 AST 编译器与 4×8×4 网格插值采样器

- **目标**：完整解析并高速求值 `assets/vanilla/26.3/data/minecraft/worldgen/density_function/` 下的全部 33 类原版密度函数算子。
- **变更文件**：
  - 新增 `src/world/density.rs`
  - 修改 [`src/world/noise.rs`](../src/world/noise.rs)（补齐原版双层 `NormalNoise` `Xoroshiro128++` 派生种子哈希与 `BlendedNoise` / `SimplexNoise` 末地外岛采样）
  - 修改 [`examples/asset_codegen.rs`](../examples/asset_codegen.rs) 与 `src/generated/worldgen.rs`（支持将 `density_function` 与 `noise` JSON 静态内嵌）
- **核心设计**：
  - 定义紧凑 `DensityOp` Arena 节点（索引引用子节点 `NodeId(u16)`）：
    - 算术与非线性：`Constant(f64)`、`Add(NodeId, NodeId)`、`Sub(NodeId, NodeId)`、`Mul(NodeId, NodeId)`、`Div(NodeId, NodeId)`、`Min(NodeId, NodeId)`、`Max(NodeId, NodeId)`、`Abs(NodeId)`、`Square(NodeId)`、`Cube(NodeId)`、`HalfNegative(NodeId)`、`QuarterNegative(NodeId)`、`Squeeze(NodeId)`、`Negate(NodeId)`、`Clamp { input, min, max }`、`Lerp { alpha, first, second }`；
    - 坐标与分支：`Gradient { from_y, to_y, from_val, to_val }`、`RangeChoice { input, min_inc, max_exc, in_range, out_range }`、`IntervalSelect`、`Spline(SplineId)`（三次埃尔米特样条，驱动大陆/侵蚀/山脊地形高度曲线！）、`DistanceToPoint`、`EndOuterIslands`；
    - 噪声采样：`Noise { noise_id, xz_scale, y_scale }`、`OldBlendedNoise`、`ShiftA(NoiseId)`、`ShiftB(NoiseId)`；
    - 缓存与网格插值：`Interpolated { input, cell_xz, cell_y }`、`Cache2d(NodeId)`、`Slice(NodeId)`、`FindTopSurface`、`Beardifier`（预留结构地形融合偏移槽）、`BlendAlpha`（默认 `1.0`）、`BlendOffset`（默认 `0.0`）、`BlendDensity(NodeId)`（透传）。
  - 实现每区块上下文 `ChunkDensityContext`：
    - 预先在 `5 × 49 × 5` 角点网格上一次性求值所有 `Interpolated` 节点，区块内 `16 × 384 × 16` 体素通过 O(1) 三线性插值读取（将昂贵的三维洞穴/地形噪声求值次数压缩 **128 倍**）；
    - 对 `Cache2d` / `Slice` 节点维护 `16 × 16` 列缓存表，确保同一 `(x, z)` 列的大陆性、侵蚀度与样条树仅计算 1 次。
- **验证标准**：成功零错误加载并编译 `assets/vanilla/26.3/data/minecraft/worldgen/density_function/` 下全部主世界/下界/末地 JSON；单测校验 `overworld/final_density` 在海平面上空为负（空气）、深层地下为正（实心岩石）且包含洞穴空腔；Release 模式下单区块密度网格求值耗时 `< 3 ms`。

---

### Step 5（6.2c）：含水层（`Aquifer`）、`MaterialRule` 地表引擎与 3D 群系地形生成器集成

- **目标**：将 `DensityFunction` + `ClimateRTree` + `Aquifer` + `MaterialRule` 组装为完整的原版 `NoiseChunkGenerator`，覆盖主世界、下界与末地。
- **变更文件**：
  - 新增 `src/world/aquifer.rs`、`src/world/material_rule.rs`
  - 修改 [`src/world/overworld_gen.rs`](../src/world/overworld_gen.rs)、[`src/world/nether_end_gen.rs`](../src/world/nether_end_gen.rs)、[`src/world/worldgen_data.rs`](../src/world/worldgen_data.rs)
- **核心设计**：
  - **局部含水层（`aquifer.rs`）**：解析 `noise_settings.aquifers`，对 `final_density <= 0.0` 的地下空腔计算局部液面高度与流体类型（干燥空气洞穴 vs 地下湖泊 `water` vs `Y < -54` 熔岩池 `lava`），并利用 `barrier` 密度在相邻高差含水层间自动生成隔水石壁。
  - **`MaterialRule` 与 `MaterialCondition` 引擎（`material_rule.rs`）**：
    - 支持全部 13 类规则与条件：`sequence`、`condition`、`block`、`bandlands`（恶地陶瓦彩带）、`above_preliminary_surface`、`stone_depth`（地表/洞顶覆层厚度）、`water`（水下河床泥沙 vs 水上草方块）、`y_above`、`vertical_gradient`（基岩锯齿与 `Y = 0..8` 深板岩渐变）、`biome`、`noise_threshold`、`steep`、`hole`、`not`、`ore_vein`（铜矿/铁矿巨型矿脉）。
  - **3D 生物群系填充**：每个 `ChunkSection` 的 `4 × 4 × 4` `biomes` 容器使用 `noise_router` 的 6 路气候函数（经 `shift_x`/`shift_z` 抖动）查询 `ClimateRTree` 写入真实 3D 群系 ID（使地表平原下方可自然出现 `lush_caves` 或 `deep_dark`！），并保留矿脉与群系树木特征装饰阶段。
- **验收标准**：`generator = "noise"` 下主世界生成出完整大陆海岸线、高山积雪、恶地陶瓦、深板岩层、意面/奶酪洞穴与局部地下湖，且原版 26.3 无头客户端可无损解码所有生成的区块与 3D 群系调色板。

---

### Step 6（6.3a）：Jigsaw 拼图连接器提取、`template_pool` 递归拼装与 `Beardifier` 地形融合

- **目标**：升级 [`structure.rs`](../src/world/structure.rs)，支持由多个 `.nbt` 部件动态拼接的原版 Jigsaw 大型结构（村庄、掠夺者前哨站、试炼密室、远古城市、猪灵堡垒）。
- **变更文件**：
  - 新增 `src/world/jigsaw.rs`
  - 修改 [`src/world/structure.rs`](../src/world/structure.rs)、`src/world/density.rs`
  - 修改 [`examples/asset_codegen.rs`](../examples/asset_codegen.rs) 与 `src/generated/structures.rs`
- **核心设计**：
  - **提取 Jigsaw 接头**：在 `StructureTemplate::from_nbt_bytes` 解析 `minecraft:jigsaw` 方块时不再直接丢弃，而是提取其 `orientation`（12 种正交朝向 `front_top`）及 NBT 字段 `name`、`target`、`pool`、`final_state`、`joint`，生成 `JigsawConnector` 列表，并在放置方块时将接头位置替换为解析后的 `final_state`。
  - **模板池与处理器列表**：解析 `worldgen/template_pool/**/*.json`（权重随机抽取 `single_pool_element` / `legacy_single_pool_element` / `empty_pool_element` 及 `fallback` 退路池）与 `worldgen/processor_list/*.json`（支持 `block_age` / `rule` 随机苔石风化与道路地形贴合）。
  - **BFS 拼装器（`assemble_jigsaw_structure`）**：
    1. 从 `start_pool` 随机选定中心部件（如村庄中心水井 `town_centers`），按 `project_start_to_heightmap` 贴合地表高度；
    2. 按最大递归深度 `size`（如村庄 `size = 6`）与半径 `max_distance_from_center`（`80` 格）广度优先遍历未配对接头：在目标 `pool` 中打乱候选子部件，寻找反向匹配 `target == child.name` 的旋转角度，校验子部件 AABB 与已放置部件无重叠后加入 `PlacedPiece` 列表（若全冲突则回退尝试 `fallback` 终结件）；
    3. **`Beardifier` 地形自适应**：根据 `terrain_adaptation`（`beard_thin` / `beard_box` / `bury`）将各 `PlacedPiece` 包围盒转化为密度场加权补偿：房屋地基下方自动填实土石台基、房屋上方自动削平悬空山体。
- **验证标准**：单测给定种子拼装 `minecraft:village_plains` 可稳定产出由中心水井、道路（`terrain_matching`）与多栋房屋（`rigid` + 战利品箱）组成的无重叠连通多部件布局，且接头处均被替换为正确的 `final_state` 方块。

---

### Step 7（6.3b）：跨区块 `StructureStart` 缓存与 Anvil `structures` NBT 持久化

- **目标**：保证跨多个区块的大型拼图结构与下界堡垒/要塞在任意区块加载顺序下严丝合缝，并将结构包围盒写入 `.mca` 供特定生物刷怪判定。
- **变更文件**：
  - 修改 [`src/world/structure.rs`](../src/world/structure.rs)、[`src/world/chunk.rs`](../src/world/chunk.rs)、[`src/world/anvil.rs`](../src/world/anvil.rs)
- **核心设计**：
  - 在 `StructureRegistry` 增加并发安全的 `LRU / RwLock<HashMap<(i64, String, i32, i32), Arc<StructureStart>>>` 区域网格缓存：同一网格单元内的 `StructureStart`（包含结构 ID、总包围盒 `BoundingBox` 及全部 `PlacedPiece`）仅按区域种子拼装一次，覆盖到的任意相邻区块直接裁剪出落在本区块 `16 × 16` 范围内的方块与战利品箱写入。
  - 在 `Chunk` 上新增 `structure_starts` 与 `structure_references: HashMap<String, Vec<ChunkPos>>`，在 [`anvil.rs`](../src/world/anvil.rs) 序列化至 Anvil 标准 `structures: { starts: {...}, References: {...} }` 复合标签，并提供 `chunk.active_structures_at(pos: BlockPos, lookup)` 查询某坐标是否位于 `minecraft:fortress` / `minecraft:monument` / `minecraft:pillager_outpost` 包围盒内。
- **验证标准**：以乱序生成覆盖同一座平原村庄的 `3 × 3` 个区块，跨区块道路与房屋墙壁完全对齐无断层；保存到 `.mca` 再重载后结构引用与包围盒完整保留。

---

### Step 8（6.4a）：群系自然刷怪表提取、分类上限自然刷怪循环与距离消失球（`NaturalSpawner`）

- **目标**：告别只能靠 `/summon` 生成生物的现状，实现严格遵循原版光照、群系、结构覆盖、类别上限与玩家距离球的动态生态循环。
- **变更文件**：
  - 新增 `src/world/spawner.rs`、`src/server/level/spawner.rs`
  - 修改 [`examples/asset_codegen.rs`](../examples/asset_codegen.rs) 与 `src/generated/worldgen.rs`
  - 修改 [`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/config.rs`](../src/server/config.rs)
- **核心设计**：
  - **编译期刷怪表提取**：从 `worldgen/biome/*.json` 提取每个群系的 `attributes["minecraft:gameplay/natural_mob_spawns"].argument.spawns_by_category`，以及 `worldgen/structure/*.json` 的 `spawn_overrides`（如下界堡垒刷 `blaze` 与 `wither_skeleton`），生成静态权重表 `BiomeSpawnTable`。
  - **分类容量上限（Mob Caps）**：按维度统计当前活跃刷怪区块数 $C$，计算各类别全局上限 $\text{cap} = \lfloor \text{base} \times C / 289 \rfloor$（`Monster = 70`、`Creature = 10`、`Ambient = 15`、`WaterCreature = 5`、`UndergroundWaterCreature = 5`）。
  - **距离消失球（Despawn Sphere）**：每 Tick 检查非持久化生物与同维度最近生存/冒险玩家的距离 $d$：
    - $d > 128$ 格：敌对/环境生物立即移除并广播 `RemoveEntities`；
    - $32 < d \le 128$ 格：`no_action_time` 满 `600 ticks`（30 秒）后每 Tick 以 `1 / 800` 概率自然消失；
    - 被喂食繁殖的动物或带自定义名称（`custom_name`）的生物标记 `persistence_required = true` 永不自然消失。
  - **刷怪判定流水线**（Monster 每 20 Ticks / Creature 每 400 Ticks）：
    1. 在玩家周围 `simulation_distance` 内的区块随机选取地表或地下实心顶面之上的一簇坐标，校验 $24 \le d \le 128$ 且满足区块实体上限 `max_entities_per_chunk`；
    2. 查询该位置有效结构 `spawn_overrides` 或 3D 群系 `BiomeSpawnTable` 按权重抽取生物种类与 `min..=max` 群落数量；
    3. **精确光照门槛**：主世界 `Monster` 要求 `block_light == 0` 且有效天空光 `effective_sky_light(sky_light, day_time) <= 7`（白天露天 `15` 不刷怪，夜晚天黑或白天幽暗洞穴 `sky_light == 0` 自动刷怪；插火把 `block_light > 0` 彻底封锁刷怪！）；`Creature` 要求草方块顶面且 `sky_light >= 9`；
    4. 校验目标实体 AABB 与方块及流体无碰撞后批量生成。
- **验证标准**：集成测试验证白天洞穴内（`sky_light == 0`）和夜晚地表自动刷出敌对生物，插上火把的区域零刷怪；玩家飞离 `> 128` 格后敌对生物立即清空回收。

---

### Step 9（6.4b）：模块化 `GoalSelector` AI、3D 地形寻路与 16 种多维度核心生物

- **目标**：将 [`ai.rs`](../src/entity/ai.rs) 与 [`mob_ai.rs`](../src/server/level/mob_ai.rs) 从「主世界平面追击 4 种生物」升级为「全维度 3D 寻路 + 模块化行为组合 + 16 种代表性原版生物」。
- **变更文件**：
  - 修改 [`src/entity/ai.rs`](../src/entity/ai.rs)、[`src/entity/mod.rs`](../src/entity/mod.rs)
  - 新增 `src/entity/mobs.rs`
  - 修改 [`src/server/level/mob_ai.rs`](../src/server/level/mob_ai.rs)、[`src/protocol/packets.rs`](../src/protocol/packets.rs)、[`src/protocol/entity_data.rs`](../src/protocol/entity_data.rs)
- **核心设计**：
  - **全维度物理与 3D 寻路**：`mob_ai.rs` 绑定 `entity.dimension`（彻底解除 `DIM_OVERWORLD` 硬编码），`walkable_cache` 扩展至 `dy in -3..=3` 立柱扫描（避开岩浆/仙人掌/深渊摔落），为生物接入重力下落与台阶跳跃物理；亡灵生物（僵尸、骷髅）在白天露天（`sky_light == 15 && is_daytime`）自动着火燃烧并同步 `FLAG_ON_FIRE`。
  - **模块化行为组件（`MobGoal`）**：
    - `RandomStrollGoal` & `PanicGoal`（被动动物闲逛、受击加速逃跑）；
    - `TemptAndBreedGoal`（手持小麦/胡萝卜/种子吸引牛羊猪鸡，`ServerboundInteract` 喂食进入爱心繁殖状态产出幼年个体 `AgeableMob::DATA_BABY_ID = 16`，剪刀右键羊剪羊毛）；
    - `MeleeChaseGoal`（僵尸、蜘蛛近战追击；蜘蛛在光照 `>= 12` 时保持中立）；
    - `RangedBowGoal`（**骷髅**保持 `8..=15` 格走位并调用 Phase 5 弹道系统发射真实 `Arrow` 投射物！）；
    - `CreeperSwellGoal`（**苦力怕**靠近玩家 `< 3` 格停止移动并递增 `fuse: 0..=30`，同步 `DATA_SWELL_DIR = 16` 膨胀闪烁与嘶嘶声；玩家拉开 `> 7` 格则缩回；满 30 Ticks 触发距离衰减爆炸伤害、射线破坏非黑曜石/基岩方块，下发 `ClientboundSectionBlocksUpdatePacket` `id = 86` + `ClientboundExplodePacket` `id = 36`）；
    - `EndermanGoal`（**末影人**平时中立，被攻击或被玩家准星直视头部时激怒并同步 `DATA_CREEPY = 17`，遇水或投射物时随机瞬移并播发传送粒子 `LevelParticles` `id = 48`）；
    - `NetherMobsGoal`（**僵尸猪灵**群体仇恨联动；**猪灵**对未穿金甲玩家主动敌对、手持金锭右键触发以物易物投出末影珍珠/抗火药水；**烈焰人**在下界堡垒浮空蓄力连射火球）。
  - **扩充 16 种核心生物表（`MobKind`）**：`Pig`、`Cow`、`Sheep`、`Chicken`、`Bat`、`GlowSquid`、`Villager`（含职业外观 `VillagerData`）、`Zombie`、`Skeleton`、`Creeper`、`Spider`、`Enderman`、`ZombifiedPiglin`、`Piglin`、`Blaze`、`Endermite`。
- **验证标准**：苦力怕贴近生存玩家 1.5 秒后炸出弹坑并下发合法的 26.3 `Explode` + `SectionBlocksUpdate` 包；骷髅远程射箭命中玩家；穿金靴玩家靠近猪灵不被攻击且可用金锭交易；僵尸白天露天自然着火。

---

### Step 10（6.4c）：末地 Boss 战闭环（黑曜石柱水晶、末影龙阶段机、`BossEvent` 血条与归巢传送门）

- **目标**：补齐原版生存通关的最后一环——进入 `minecraft:the_end` 摧毁末影水晶、击败末影龙、激活返回主世界的终末传送门。
- **变更文件**：
  - 新增 `src/entity/dragon.rs`、`src/server/level/dragon.rs`
  - 修改 [`src/world/nether_end_gen.rs`](../src/world/nether_end_gen.rs)、[`src/server/level/dimension.rs`](../src/server/level/dimension.rs)、[`src/protocol/packets.rs`](../src/protocol/packets.rs)
- **核心设计**：
  - **末地主岛战场布置**：在 `EndGenerator` 中按种子排列围绕 `(0, 0)` 半径 `42` 格的 10 根不同高度黑曜石柱、柱顶 `EndCrystal` 实体以及中央 `(0, y, 0)` 未激活的基岩喷泉祭坛框架。
  - **`ClientboundBossEventPacket` (`id = 9`) 同步**：当玩家进入 `minecraft:the_end` 且 `level_data.dragon_killed == false` 时，下发粉色分段 Boss 血条（`Add`），受伤时实时推送 `UpdateProgress`，离开维度或击杀时推送 `Remove`。
  - **末影龙状态机（`DragonPhase`）**：
    - `HoldingPattern`：沿黑曜石柱环线巡航，每 Tick 搜索最近存活的 `EndCrystal` 建立治疗光束回复生命（摧毁正在连接的末影水晶对末影龙造成 `10.0` 反噬伤害并触发水晶爆炸）；
    - `StrafePlayer` / `ChargingPlayer`：俯冲撞击并喷吐龙息火球；
    - `LandingApproach` -> `SittingFlaming` / `SittingScanning`（停驻在中央基岩柱上方 100 Ticks，此时免疫箭矢、承受高额近战伤害）-> `Takeoff`；
    - **击杀结算**：生命归零时标记 `level_data.dragon_killed = true`，在中央基岩祭坛内填充 `minecraft:end_portal` 方块、顶端放置 `minecraft:dragon_egg`，分批发放丰厚通关经验并移除 Boss 血条；玩家跳入末地传送门即传送回主世界出生点完成生存通关！
- **验证标准**：集成测试覆盖进入末地收到 `BossEvent(Add)` -> 射爆柱顶末影水晶切断回血 -> 击杀栖息态末影龙 -> 祭坛自动生成 `end_portal` 与 `dragon_egg` -> 踩入传送门回到主世界。

---

## 4. 全链路回归与验收测试矩阵

| 测试层级 | 目标文件 | 核心验收用例 |
| :--- | :--- | :--- |
| **算法与性能单测** | `src/world/light.rs`, `src/world/climate.rs`, `src/world/density.rs`, `src/world/jigsaw.rs` | 1. 悬崖/玻璃/水下天空光衰减精度；<br>2. 67 个原版群系 R-Tree 查找与 `Paper` 样本 100% 对齐；<br>3. 全部 33 类 `DensityFunction` 算子编译求值且单区块采样 `< 3ms`（Release）；<br>4. Jigsaw 村庄无重叠拼装与接头 `final_state` 替换。 |
| **Phase 6 综合集成测试** | `tests/phase6_smoke.rs`（新增） | 1. 开天窗/封洞顶动态 `SkyLight` `LightUpdate` 推送；<br>2. 多噪声主世界地形、洞穴局部含水层与跨区块 Jigsaw 村庄一致性；<br>3. 黑暗洞穴自然刷怪、火把封怪与 `> 128` 格自动消失球；<br>4. 苦力怕膨胀炸坑、骷髅射箭、猪灵金甲中立与末影龙击杀激活归巢门。 |
| **原版 26.3 字节码互操作** | [`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs), [`tests/mca_interop.rs`](../tests/mca_interop.rs) | 1. 真实 MC 26.3 客户端 `StreamCodec` 解码原版 `DensityFunction` 生成的区块（含双通道光照与 3D 群系）、`ClientboundExplodePacket(36)`、`ClientboundSectionBlocksUpdatePacket(86)`、`ClientboundBossEventPacket(9)` 及苦力怕/村民/末影人 `SynchedEntityData`，断言零 `DecoderException`；<br>2. `RegionInterop.java` 校验 ZCraft 写入 `.mca` 的 `SkyLight`/`BlockLight` 字节数组与 Jigsaw `structures` NBT。 |

---

## 5. 推荐执行顺序依赖图

```mermaid
flowchart TD
    S1["Step 1: Starlight 天空光传播与 Anvil 光照持久化"] --> S2["Step 2: 挖放方块增量天空光重算与 LightUpdate"]
    S3["Step 3: 6D 气候群系导出与静态 ClimateRTree"] --> S5["Step 5: Aquifer 含水层、MaterialRule 与 3D 地形集成"]
    S4["Step 4: MC 26.3 DensityFunction 扁平 AST 与 4x8x4 插值"] --> S5
    S5 --> S6["Step 6: Jigsaw 拼图池递归拼装与 Beardifier 地形融合"]
    S6 --> S7["Step 7: 跨区块 StructureStart 缓存与 Anvil structures 持久化"]
    S2 --> S8["Step 8: 群系刷怪表提取、NaturalSpawner 与消失球"]
    S5 --> S8
    S7 --> S8
    S8 --> S9["Step 9: 模块化 GoalSelector、3D 寻路与 16 种多维度生物"]
    S9 --> S10["Step 10: 末影水晶、末影龙阶段机、BossEvent 与通关传送门"]
```
