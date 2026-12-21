# Phase 6 实现审计报告与修复清单

本文档记录对 **Phase 6（Starlight 天空光、原版世界生成与自然生态闭环）** 当前代码实现的全量审计结论，严格对照 [`docs/PHASE6_PLAN.md`](PHASE6_PLAN.md)、工作区 **Paper `26.3`（Protocol `777`、World DataVersion `5023`）** 源码以及 [`assets/vanilla/26.3/data/minecraft/`](../assets/vanilla/26.3/data/minecraft) 官方数据包。

---

## 1. 构建与现有测试基线

- `cargo fmt --all -- --check`：**通过**
- `cargo clippy --all-targets -- -D warnings`：**通过（零警告）**
- `cargo test --all-targets`：**151 / 151 全部通过**
  - `116` 库单元测试
  - `5` [`tests/mca_interop.rs`](../tests/mca_interop.rs)
  - `7` [`tests/phase5_smoke.rs`](../tests/phase5_smoke.rs)
  - `5` [`tests/phase6_smoke.rs`](../tests/phase6_smoke.rs)
  - `13` [`tests/server_integration.rs`](../tests/server_integration.rs)
  - `5` [`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs)

### 1.1 已达标的核心模块

1. **Starlight 风格双通道光照传播**：[`src/world/light.rs`](../src/world/light.rs) 已实现列式直达扫描 + 悬崖/半透方块边界种子筛选 + 3D BFS 衰减传播，[`src/world/manager.rs`](../src/world/manager.rs) `relight_around` 支持 `5 × 5` 邻域双通道增量对比并推送 `ClientboundLightUpdatePacket (49)`。
2. **6D 多噪声群系查找树（`ClimateRTree`）**：[`tools/BiomeParametersDump.java`](../tools/BiomeParametersDump.java) + [`build.rs`](../build.rs) + [`src/world/climate.rs`](../src/world/climate.rs) 已完整编译主世界（`~7,594` 叶子）与下界（`5` 叶子）6D 气候表，20 组参考采样与 Java `Climate.ParameterList.findValue` 100% 一致。
3. **扁平 Arena `DensityFunction` / `Aquifer` / `MaterialRule` 编译求值器**：[`src/world/density.rs`](../src/world/density.rs)、[`src/world/aquifer.rs`](../src/world/aquifer.rs)、[`src/world/material_rule.rs`](../src/world/material_rule.rs) 已覆盖 MC 26.3 新 JSON 键名（`left`/`right`/`input`/`gradient`/`lerp`、独立 `material_rule`/`material_condition`、顶层 `aquifers`）与 `4 × 8 × 4` 三线性插值。
4. **部分新增协议包对齐 26.3**：[`src/protocol/packets.rs`](../src/protocol/packets.rs) 中的 `ClientboundExplodePacket (36)`、`ClientboundSectionBlocksUpdatePacket (86)` 与 `ClientboundBossEventPacket (9)` 字段顺序均与 Paper 26.3 `StreamCodec` 一致。

---

## 2. 审计发现的问题清单（按严重度分级）

### 2.1 P0 级问题（MC 26.3 客户端协议崩溃 / 核心引擎未接线 / Boss 战交互断链）

#### [P0-1] `ClientboundLevelParticlesPacket (48)` 仍按 1.21 旧格式编码，真实 MC 26.3 客户端收到即 `DecoderException` 断线

- **问题位置**：
  - [`src/protocol/packets.rs`](../src/protocol/packets.rs) `encode_level_particles`（第 1716–1740 行）
  - [`src/server/level/mob_ai.rs`](../src/server/level/mob_ai.rs) 末影人瞬移粒子广播（第 571–577 行）与爆炸粒子参数（第 213 行）
- **Paper 26.3 真值契约**（见 [`ClientboundLevelParticlesPacket.java`](../Paper/paper-server/src/minecraft/java/net/minecraft/network/protocol/game/ClientboundLevelParticlesPacket.java) `STREAM_CODEC`）：
  1. `particle: ParticleTypes.STREAM_CODEC`（**位于包体最前**，简单粒子为 `VarInt` 粒子注册表 ID；注意 MC 26.3 `BuiltInRegistries.PARTICLE_TYPE` 共 128 项：`explosion_emitter = 29`、`explosion = 30`、`flame = 39`、`poof = 69`、`portal = 70`，而当前传入的 `0` 是 `angry_villager`）；
  2. `override_limiter: bool`；
  3. `always_show: bool`；
  4. `x: f64`, `y: f64`, `z: f64`；
  5. `x_dist: f32`, `y_dist: f32`, `z_dist: f32`；
  6. `x_max_speed: f32`, `y_max_speed: f32`, `z_max_speed: f32`（**3 个 `f32`**，而非旧版 1 个 `f32`）；
  7. `count: VarInt`（**`VarInt`**，而非旧版 `i32`）；
  8. `randomization_type: VarInt`（`0 = DEFAULT`, `1 = ALTERNATIVE`, `2 = ALTERNATIVE_WITH_SPEED`）。
- **当前缺陷**：`encode_level_particles` 把 `particle_type_id` 写在了末尾、`max_speed` 只写了 1 个 `f32`、`count` 写了 `i32`，且漏写了末尾的 `randomization_type: VarInt`。一旦末影人遇水瞬移下发该包，26.3 客户端立即解码异常断开连接。
- **修复要求**：按上述 8 步精确重写 `encode_level_particles`（并在 [`tools/GameplayPropertiesDump.java`](../tools/GameplayPropertiesDump.java) / [`build.rs`](../build.rs) 导出或提供 `PARTICLE_TYPES` 名称查表，爆炸改用 `minecraft:explosion_emitter` / `minecraft:explosion`，末影人改用 `minecraft:portal`）。

---

#### [P0-2] 村民 `DATA_VILLAGER_DATA` 的 `SynchedEntityData` 索引错位（`18` 应为 `19`），生成村民立即踢掉 26.3 客户端

- **问题位置**：
  - [`src/protocol/entity_data.rs`](../src/protocol/entity_data.rs) `DATA_VILLAGER_DATA`（第 26 行）
  - [`src/server/level/mob_ai.rs`](../src/server/level/mob_ai.rs) `spawn_mob_in`（第 78–93 行）
- **Paper 26.3 真值契约**：
  - MC 26.3 在 [`AgeableMob.java`](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/AgeableMob.java) 新增了金蒲公英锁龄字段 `AGE_LOCKED`，导致 `AgeableMob` 子类索引整体后移 1 位：
    - `Entity`: `0..=7`
    - `LivingEntity`: `8..=14`
    - `Mob`: `15` (`DATA_MOB_FLAGS_ID`)
    - `AgeableMob`: `16` (`DATA_BABY_ID`, `BOOLEAN`), **`17` (`AGE_LOCKED`, `BOOLEAN`)**
    - [`AbstractVillager.java`](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/npc/villager/AbstractVillager.java): **`18` (`DATA_UNHAPPY_COUNTER`, `INT`)**
    - [`Villager.java`](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/npc/villager/Villager.java): **`19` (`DATA_VILLAGER_DATA`, `VILLAGER_DATA`)**, `20` (`DATA_VILLAGER_DATA_FINALIZED`, `BOOLEAN`)
- **当前缺陷**：`DATA_VILLAGER_DATA` 被定义为 `18`（撞上 `AbstractVillager.DATA_UNHAPPY_COUNTER`，客户端期望 serializer `1 = INT`），`spawn_mob_in(MobKind::Villager)` 下发 `EntityDataValue::VillagerData`（serializer `18`）时客户端直接抛出 `Invalid entity data item type for field 18` 断线。
- **修复要求**：在 [`src/protocol/entity_data.rs`](../src/protocol/entity_data.rs) 中补齐 `DATA_AGEABLE_AGE_LOCKED: u8 = 17`、`DATA_VILLAGER_UNHAPPY_COUNTER: u8 = 18`，并将 `DATA_VILLAGER_DATA` 修正为 `19`（同时核查羊 `Sheep` 剪毛/毛色等 `AgeableMob` 子类字段若需同步均从 `18` 起算）。

---

#### [P0-3] 末影龙与末影水晶未接入玩家近战攻击、弓箭碰撞与跨维度晚到同步，真实游戏内无法破坏水晶或击杀末影龙

- **问题位置**：
  - [`src/server/level/dragon.rs`](../src/server/level/dragon.rs) `ensure_dragon_fight_started`（第 23–78 行）
  - [`src/server/level/combat.rs`](../src/server/level/combat.rs) `handle_player_attack`（第 106–120 行）
  - [`src/server/level/projectiles.rs`](../src/server/level/projectiles.rs) `tick_projectiles`（第 139–162 行）
  - [`src/server/level/dimension.rs`](../src/server/level/dimension.rs) `transfer_player_dimension`（第 353–386 行）
- **当前缺陷**：
  1. `ensure_dragon_fight_started` 仅分配了 `dragon_id` 与 10 个 `crystal_id` 并广播了一次 `AddEntity`，**并未将它们存入 `self.entities`**，也未在攻击/弹道入口特判 `self.dragon_fight`；
  2. 当真实客户端对末影水晶或末影龙发送 `ServerboundInteract (Attack)` 时，`handle_player_attack` 查询 `self.entities.get(&target_id)` 返回 `None` 直接退出，**`destroy_end_crystal` 和 `damage_ender_dragon` 从未被网络动作触发**（[`tests/phase6_smoke.rs`](../tests/phase6_smoke.rs) 第 316–326 行直接调用内部 Rust 方法绕过了玩家输入链路）；
  3. 玩家射出的 `Arrow` 在 `tick_projectiles` 中只遍历 `self.entities.values()`，箭矢穿模飞过末影水晶与飞行态末影龙，完全无法射爆柱顶水晶或射伤末影龙；
  4. 若第 2 名玩家传送进入末地（或玩家离开重进末地），此时 `dragon_fight.active == true`，`ensure_dragon_fight_started` 直接返回，而 `transfer_player_dimension` 仅遍历 `self.entities` 补发 `AddEntity`，晚到玩家完全看不到末影龙和存活水晶；
  5. `EnderDragon` 的阶段切换未通过 `SetEntityData`（`DATA_DRAGON_PHASE = 16`, `VarInt`）同步给客户端，客户端末影龙动画固定不动。
- **修复要求**：
  - 在 `handle_player_attack`（校验同在 `minecraft:the_end` 且距离合法后）与 `tick_projectiles`（对存活 `EndCrystal` 包围盒 `2.0 × 2.0 × 2.0` 及 `EnderDragon` 包围盒 `16.0 × 8.0 × 16.0` 做线段相交检测）中接入 `destroy_end_crystal` 与 `damage_ender_dragon`（或将它们作为正式实体纳入 `self.entities` 统一管理）；
  - 在玩家进入 `minecraft:the_end`（`transfer_player_dimension` / `handle_player_join`）且 `dragon_fight.active` 时向该玩家补发末影龙与所有存活水晶的 `AddEntity`，并在 `DragonPhase` 变更时广播 `DATA_DRAGON_PHASE = 16`。

---

#### [P0-4] Phase 6 三大核心新引擎（`VanillaOverworldPipeline`、`JigsawPack`、`BiomeSpawnTable`）未在正式服务端 `ZCraftServer::bind` 中接线

- **问题位置**：
  - [`src/server/mod.rs`](../src/server/mod.rs) `ZCraftServer::bind`（第 96–118 行、第 214–235 行）
  - [`src/world/overworld_gen.rs`](../src/world/overworld_gen.rs) `NoiseChunkGenerator`（第 134–330 行、第 477–556 行）
  - [`src/world/jigsaw.rs`](../src/world/jigsaw.rs) `JigsawPack`
- **当前缺陷**：
  1. **原版 3D 密度地形流水线未启用**：[`src/server/mod.rs`](../src/server/mod.rs) 第 112 行构建 `GeneratorKind::Noise` 时仅调用了 `NoiseChunkGenerator::from_datapack(...)`（此时 `vanilla_pipeline` 为 `None`），**漏调了 `.with_vanilla_density_pipeline(dir)`**（且回退分支也未从内置 `assets/vanilla/26.3/data` 加载）。导致真实启动 ZCraft 服务器时，`DensityFunction`、`ClimateRTree`、`Aquifer`、`MaterialRule` 全部处于闲置状态，主世界仍在跑 Phase 4 的 2D 简化高度图；
  2. **67 群系与结构自然刷怪表未注入**：[`src/server/mod.rs`](../src/server/mod.rs) 未调用 `BiomeSpawnTable::load_from_datapack(dir)` + `level.set_spawn_table(...)`，导致 `ServerLevel` 始终使用仅含 `minecraft:plains` 单群系的 `default_fallback()`，其余 66 个群系（含下界、海洋、雪山、洞穴）及下界堡垒 `spawn_overrides` 在正式服完全不刷怪；
  3. **Jigsaw 递归拼装与 `Beardifier` 地形融合未接入区块生成**：[`src/world/jigsaw.rs`](../src/world/jigsaw.rs) 的 `JigsawPack`、`StructureStart::beardifier_boxes()` 与 `StructureStart::stamp_into_chunk()` 目前仅在 `jigsaw::tests` 单测中被调用，尚未接入 `NoiseChunkGenerator::generate_chunk_vanilla_3d`（`ChunkDensityContext::set_beardifiers` 全仓零生产调用，`place_structures` 仍只放置单个 `.nbt` 零件且不记录 `structure_starts` / `structure_references`）。
- **修复要求**：
  - 在 `ZCraftServer::bind` 中当数据包目录存在（或回退检测到本地 `assets/vanilla/26.3/data`）时，为 `NoiseChunkGenerator` 挂载 `.with_vanilla_density_pipeline(dir)` 与 `JigsawPack`，并加载 `BiomeSpawnTable::load_from_datapack(dir)` 注入 `level.set_spawn_table(...)`；
  - 在 `generate_chunk_vanilla_3d` 中先查询覆盖当前区块（周围网格单元）的 `JigsawPack::get_or_assemble_start`，将其 `beardifier_boxes()` 注入 `ctx.set_beardifiers(...)` 参与 `final_density` 地形融合，再调用 `stamp_into_chunk` 跨区块无接缝印章结构并写入 `structure_starts` / `structure_references`。

---

### 2.2 P1 级问题（跨维度持久化损坏、跨端互操作测试缺失与刷怪/AI 行为偏差）

#### [P1-1] 下界与末地区块从 `.mca` 重载时丢失 `section_count = 16` 与 `has_skylight = false`

- **问题位置**：
  - [`src/world/anvil.rs`](../src/world/anvil.rs) `chunk_from_nbt`（第 236–305 行）与 `RegionStorage::open`（第 408–448 行）
  - [`src/world/manager.rs`](../src/world/manager.rs) `IoWorker::spawn` / `ChunkManager::with_region_dir`（第 35–58 行、第 118–133 行）
- **当前缺陷**：
  - `RegionStorage::open` 硬编码了 `section_count: OVERWORLD_SECTIONS (24)`，且 `chunk_from_nbt` 构造 `Chunk` 时始终默认 `has_skylight: true`。
  - 下界（`DIM-1`, `min_y = 0`, `16` 个 Section, `has_skylight = false`）与末地（`DIM1`, `min_y = 0`, `16` 个 Section, `has_skylight = false`）区块一旦被卸载或停服写入 `.mca` 后再次从磁盘加载，会被错误膨胀为 **24 个 Section 且开启天空光**。当服务端将该区块发给处于下界/末地的客户端时，客户端按当前 `DimensionType` 只解码 16 个 Section，剩余字节错位立即导致客户端 `DecoderException` 崩溃。
- **修复要求**：为 `RegionStorage` 与 `ChunkManager` 传入维度几何参数 `(min_y, section_count, has_skylight)`（或 builder 方法 `.with_dimension_layout(min_y, section_count, has_skylight)`），在 `chunk_from_nbt` 重载时准确恢复维度的 `section_count` 与 `has_skylight`。

---

#### [P1-2] 缺少 [`docs/PHASE6_PLAN.md`](PHASE6_PLAN.md) 第 4 节要求的 MC 26.3 Java 跨端字节码互操作测试，且 Anvil `structures.starts` 缺少原版兼容字段

- **问题位置**：
  - [`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs) & [`tools/vanilla-client-test/VanillaHeadlessClient.java`](../tools/vanilla-client-test/VanillaHeadlessClient.java)
  - [`tests/mca_interop.rs`](../tests/mca_interop.rs) & [`tools/mca-interop/RegionInterop.java`](../tools/mca-interop/RegionInterop.java)
  - [`src/world/anvil.rs`](../src/world/anvil.rs) `chunk_to_nbt`（第 197–209 行）
- **当前缺陷**：
  1. `VanillaHeadlessClient.java` 与 `RegionInterop.java` 仍停留在 Phase 5 的 5 个用例，**未新增任何 Phase 6 跨端验证用例**——这直接导致上述 `[P0-1]`（`LevelParticles` 格式错误）与 `[P0-2]`（村民 `SynchedEntityData` 索引错误）未被测试套件拦截；
  2. 对照 [`StructureStart.java`](../Paper/paper-server/src/minecraft/java/net/minecraft/world/level/levelgen/structure/StructureStart.java) `createTag` / `loadStaticStart`：原版 Anvil `structures.starts.<id>` 写入 `{ id, ChunkX, ChunkZ, references, Children: [...] }`（不识别单字段 `BB`），在保留 ZCraft 快速读取 `BB`（或从 `Children` 各部件 `BB` 聚合）的同时，应写入合法 `references` 与 `Children` 列表以保证与 Paper `.mca` 双向互通。
- **修复要求**：
  - 在 `VanillaHeadlessClient.java` 与 [`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs) 新增 `"phase6"` 场景，使用真实 MC 26.3 客户端 `StreamCodec` 端到端解码：`VanillaOverworldPipeline` 生成的 3D 群系+双通道光照区块、`ClientboundExplodePacket (36)`、`ClientboundSectionBlocksUpdatePacket (86)`、`ClientboundBossEventPacket (9)`、`ClientboundLevelParticlesPacket (48)`，以及苦力怕/村民/末影人/幼年动物的 `SynchedEntityData`，断言 `packetErrors == 0`；
  - 在 `RegionInterop.java` 与 [`tests/mca_interop.rs`](../tests/mca_interop.rs) 新增 Phase 6 `.mca` 校验模式，使用真实 Paper 26.3 `SerializableChunkData` 读取 ZCraft 落盘的 `SkyLight`、`BlockLight` 与 `structures` NBT。

---

#### [P1-3] 自然刷怪（`NaturalSpawner`）洞穴采样遮蔽、水面误判与跨区块结构 `spawn_overrides` 漏判

- **问题位置**：
  - [`src/server/level/spawner.rs`](../src/server/level/spawner.rs) `run_natural_spawn_pass`（第 168–269 行）
  - [`src/world/chunk.rs`](../src/world/chunk.rs) `active_structures_at`（第 368–375 行）
- **当前缺陷**：
  1. **地下洞穴在白天永远刷不出怪**：第 173–182 行 `for y in (min_y + 1..max_y - 2).rev()` 从世界顶部向下扫描，遇到该 `(lx, lz)` 列的**第一个**非空表面（即露天草地/树冠/水面）就立即 `break`；白天露天表面 `sky_light == 15` 被光照门槛拒绝，而其正下方 `sky_light == 0` 的幽暗洞穴永远没有机会被采样到；
  2. **水面/流体与非实心方块误判为可站立地面，且未检查区块实体上限与 AABB 碰撞**：`below != 0` 会把 `minecraft:water` / `minecraft:lava` / 海带/草也视为地面，且生成时未调用 `per_chunk_entity_cap` 与目标实体 `bounding_box()` 方块碰撞检查；
  3. **跨区块结构 `spawn_overrides` 失效**：`chunk.active_structures_at(wpos)` 仅遍历当前区块自身的 `structure_starts`，没有根据 `chunk.structure_references()` 查找锚定在相邻起点区块的 `BoundingBox`，导致延伸出起点区块外的下界堡垒走廊/前哨站无法触发烈焰人/掠夺者 `spawn_overrides`。
- **修复要求**：
  - `Monster` 刷怪采用原版风格的随机高度采样 `y in min_y + 1 ..= top_motion_blocking_y`（或收集列内所有合法地面候选随机抽取），使白天地下洞穴与夜晚地表均可正常刷怪；
  - 校验 `below_state` 为 `BlockLightTable::global().is_solid(below_state)`（排除水/岩浆流体），并校验目标生物 `Aabb` 无实心方块阻挡及区块实体上限；
  - 在 `run_natural_spawn_pass` 中同时解析当前区块 `structure_references` 指向的已加载起点区块 `structure_starts` 包围盒。

---

#### [P1-4] 爆炸碎块后未重算光照，且部分模块化 AI 行为尚未闭环

- **问题位置**：
  - [`src/server/level/mob_ai.rs`](../src/server/level/mob_ai.rs) `trigger_explosion`（第 131–222 行）与 `tick_mobs`（第 226–599 行）
  - [`src/server/level/combat.rs`](../src/server/level/combat.rs) `hurt`（第 218–560 行）
- **当前缺陷**：
  1. **爆炸后未更新双通道光照**：`trigger_explosion` 破坏方块后未对受影响区块去重调用 `dim.chunks.relight_around(cpos)` 并广播 `PLAY_CB_LIGHT_UPDATE`，炸开洞顶或炸掉火把后客户端与服务端刷怪光照缓存不会刷新；
  2. **`goals_for_mob` 未实际驱动被动/中立行为**：[`src/server/level/mob_ai.rs`](../src/server/level/mob_ai.rs) 第 341 行 `let _goals = goals_for_mob(mob_kind);` 仅绑定了未使用变量：
     - 被动生物（猪/牛/羊/鸡/蝙蝠/发光鱿鱼/村民）在 `should_aggro == false`（第 472 行）处直接 `continue`，缺少 `RandomStroll` 随机漫步、受击 `Panic` 加速逃跑与手持小麦/胡萝卜/种子的 `Tempt` 吸引跟随；
     - 玩家攻击末影人或僵尸猪灵时，`hurt()` 未联动调用 `anger_enderman(victim_id)` 或唤醒同维度周围僵尸猪灵的 `angry_ticks`；
     - `MobKind::Blaze` 当前与 `Skeleton` 共用分支发射 `ProjectileKind::Arrow`（第 429 行），且生物移动未接入重力下落（悬空生成或走下悬崖时停在半空）。

---

### 2.3 P2 级问题（世界生成细节精度提升）

#### [P2-1] `SurfaceContext` 中 `surface_depth` / `surface_secondary` 与洞顶 `stone_depth_below` 简化

- **问题位置**：[`src/world/overworld_gen.rs`](../src/world/overworld_gen.rs) `generate_chunk_vanilla_3d`（第 279–290 行）
- **当前缺陷**：
  - `surface_depth` 固定为 `3`、`surface_secondary` 固定为 `0.0`，未采样原版 `minecraft:surface` 与 `minecraft:surface_secondary` 噪声，导致 `MaterialCondition::Hole`（`surface_depth <= 0` 裸岩露头）和 `secondary_depth_range` 缺少自然起伏；
  - `stone_depth_below` 直接取了 `(y - self.min_y + 1).min(16)`（距世界底部的高度），而非距离下方最近空气/流体空腔的连续石层厚度，影响 `surface_type: "ceiling"`（如沙漠砂岩洞顶等）条件判定。
- **修复建议**：在每列 `(lx, lz)` 预采样一次 `minecraft:surface` / `minecraft:surface_secondary` 计算真实 `surface_depth`，并先做一次自底向上扫描（或维护列固体掩码）得出精确 `stone_depth_below`。

---

## 3. 建议原子修复执行顺序（Fix Plan）

建议按以下 **6 个原子步骤**依次修复，每步保持 `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 与 `cargo test --all-targets` 全绿：

1. **Fix 1（协议修复 — P0-1 & P0-2）**：修正 `encode_level_particles` 的 MC 26.3 字节布局与真实粒子注册表 ID；修正 `DATA_VILLAGER_DATA = 19`（补齐 `AgeableMob::AGE_LOCKED = 17` 与 `AbstractVillager::UNHAPPY_COUNTER = 18`）。
2. **Fix 2（跨维度 Anvil 修复 — P1-1 & P1-2 部分）**：为 `RegionStorage` / `ChunkManager` 传入维度 `(min_y, section_count, has_skylight)` 配置，确保下界/末地 `.mca` 读写往返保持 `16` 个 Section 与 `has_skylight = false`，并补齐 Anvil `structures.starts` 的原版兼容字段（`references` / `Children`）。
3. **Fix 3（正式服务端全链路接线 — P0-4 & P2-1）**：在 `ZCraftServer::bind` 接线 `VanillaOverworldPipeline`、`JigsawPack`（含 `Beardifier` 密度融合与 `stamp_into_chunk`）及 `BiomeSpawnTable::load_from_datapack`，并补齐 `SurfaceContext` 噪声深度与 `stone_depth_below`。
4. **Fix 4（末地 Boss 战交互闭环 — P0-3）**：打通玩家近战攻击（`handle_player_attack`）与投射物碰撞（`tick_projectiles`）对 `EndCrystal` 和 `EnderDragon` 的命中结算、晚到玩家 `AddEntity` 补发以及 `DATA_DRAGON_PHASE = 16` 状态同步。
5. **Fix 5（自然刷怪、爆炸重算光照与 AI 补完 — P1-3 & P1-4）**：升级 `NaturalSpawner` 支持地下洞穴随机高度采样、实心地面/碰撞箱校验与跨区块 `structure_references` 查找；在 `trigger_explosion` 后触发 `relight_around`；补齐被动动物 `RandomStroll`/`Panic`/`Tempt` 与末影人/僵尸猪灵受击仇恨联动。
6. **Fix 6（原版 26.3 Java 字节码互操作回归 — P1-2）**：在 `VanillaHeadlessClient.java` / [`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs) 与 `RegionInterop.java` / [`tests/mca_interop.rs`](../tests/mca_interop.rs) 中补齐 Phase 6 全套协议包、实体元数据与 `.mca` 光照/结构 NBT 的真实 MC 26.3 类库互操作测试。
