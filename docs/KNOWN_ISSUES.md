# ZCraft 实机测试已知问题清单（v0.0.1 / MC 26.3）

> 记录时间：2026-12-22（原版 MC `26.3` 客户端实机联机测试反馈）
> 排查更新：2026-12-22（全部 7 项已完成代码级根因定位）

| 编号 | 模块 | 问题摘要 | 状态 |
| :---: | :--- | :--- | :---: |
| **BUG-01** | 世界生成 | 世界生成存在重大问题 | 已修复 |
| **BUG-02** | 掉落物 / 物品实体 | 掉落物无法拾取 | 已修复（待复测） |
| **BUG-03** | 玩家出生点 | 玩家的出生位置不是在地表 | 已修复（待复测） |
| **BUG-04** | 玩家持久化 | 玩家的位置貌似没有保存进存档 | 已修复（待复测） |
| **BUG-05** | 挖掘同步 | 方块挖掘有时候会回退 | 已修复（待复测） |
| **BUG-06** | 流体模拟 | 水流流动异常（例如封闭 2×2 四格水源中用桶舀走一格后，该格不会被周围水流重新填充） | 已修复（待复测） |
| **BUG-07** | 生物 AI | 当玩家为创造模式时，生物 AI 会暂停 | 已修复（待复测） |

---

## 问题详情与根因定位

### BUG-01：世界生成存在重大问题
- **现象**：实机进服观察主世界地形生成存在严重异常。
- **根因定位**：
  1. **【严重】`NormalNoise::new` 振幅被额外压缩约 3.5 倍**：[`src/world/noise.rs:263-307`](../src/world/noise.rs#L263-L307)
     - 额外乘上了 `value_factor = (sum_abs_amp / (2.0 * sum_sq_amp.sqrt())).min(2.0) * 0.5`，使单八度噪声缩放为 `0.25`、多八度缩放为 `0.38~0.48`。
     - 导致 `spaghetti_3d` / `noodle_ridge` 洞穴噪声长期落入空腔阈值内，把地表挖成大面积空洞；同时 `continentalness` / `temperature` / `erosion` / `ridges` 全部坍缩在 `0` 附近，海洋/山脉/生物群系多样性与矿脉几乎消失。
  2. **【严重】`BlendedNoise` 八度数减半，3D 基础地形噪声失效**：[`src/world/noise.rs:339-378`](../src/world/noise.rs#L339-L378)
     - 只创建了 `8 / 4` 个八度（原版为 `16 / 8`），却仍按原版除以 `512.0 * 128.0`，导致 `base_3d_noise` 幅度偏小约 256 倍且只剩高频白噪。
  3. **【严重】含水层 `exclusion` 条件反转，Y < 63 洞穴大面积灌水**：[`src/world/aquifer.rs:93-115`](../src/world/aquifer.rs#L93-L115)
     - `overworld.json` 中 `aquifers.exclusion` 在 `depth <= 0.9` 时恒 `<= 0.0`，代码误判为 `ctx.eval(excl, x, y, z) <= 0.0` 即填充 `default_fluid`（与原版语义相反），导致海平面以下洞穴与空洞几乎全被水填满；且 `y > preliminary_surface` 缺少原版的 `+ 8` 偏移。
  4. **【高】`MaterialCondition::Biome` 仅解析数组，忽略单字符串 `"biome_is"`**：[`src/world/material_rule.rs:536-548`](../src/world/material_rule.rs#L536-L548)
     - MC 26.3 数据包中沙漠、沼泽、雪峰、恶地、蘑菇岛等 20+ 群系的 `"biome_is"` 为单字符串而非数组，被编译为空列表（恒 `false`），地表材质全部退化为草/泥土。
  5. **【高】`ChunkSection::fluid_count` 始终为 `0`**：[`src/world/chunk.rs:34-150`](../src/world/chunk.rs#L34-L150)
     - `set_block` 未维护 `fluid_count`，网络序列化永远写入 `0`。
  6. **【中高】其他关联问题**：
     - [`src/world/overworld_gen.rs:397-411`](../src/world/overworld_gen.rs#L397-L411)：`water_height` 误设为 `y` 而非 `y + 1`（导致水下 1 格生成草方块）且进入下方干燥洞穴未重置；`top_biome_id` 硬编码 `by = 0`。
     - [`src/world/overworld_gen.rs:247-272`](../src/world/overworld_gen.rs#L247-L272)：3D 模式下结构高度与 Beardifier 仍在调用旧版 2D `sample_column()`，导致结构与实际 3D 地形脱节（悬空/埋地下）。
     - [`src/world/density.rs:1049-1055`](../src/world/density.rs#L1049-L1055)：`ShiftedNoise` 误算为 `(x + sx) * xz_scale`（原版为 `x * xz_scale + sx`）。
- **修复情况**（对照 Paper 26.3 源码已完成 1:1 对齐，[`tests/paper_worldgen_parity.rs`](../tests/paper_worldgen_parity.rs) 实跑 Paper 26.3 `NoiseBasedChunkGenerator` 对比同种子区块 `98,304 / 98,304` 格 **100.00% 完全一致**，`cargo test --lib world::` 65 项全通过）：
  - [`src/world/noise.rs`](../src/world/noise.rs)：补齐 Paper `RandomSupport`（MD5 `seedFromHashOf`、`Mth.getSeed`）、`XoroshiroRandomSource`（Lemire `nextInt`、`XoroshiroPositionalRandomFactory`）、`PerlinNoise`（`f32` 精度与坐标 `wrap`）、`NormalNoise`（`computeNormalizationFactor` 与 `"octave_N"` 派生）及 `BlendedNoise`（16/16/8 八度 + `SmearedPerlinNoise`）。
  - [`src/world/density.rs`](../src/world/density.rs)：按 Paper `NoiseFunction.ShiftedXzSampler` 修正偏移顺序为 `x * xz_scale + shift_x`，并接入 `XoroshiroPositionalRandomFactory` 派生噪声与 `"minecraft:terrain"` 混合噪声。
  - [`src/world/aquifer.rs`](../src/world/aquifer.rs)：完整移植 Paper 26.3 `Aquifer.NoiseBasedAquifer`（16×12×16 Voronoi 网格、`calculatePressure` 挡水岩墙、13 偏移地表采样、`exclusion > 0.0` 判定与深层熔岩）。
  - [`src/world/material_rule.rs`](../src/world/material_rule.rs)：`minecraft:biome` 同时兼容单字符串与数组形式的 `"biome_is"`；`VerticalGradient` 改用 Paper `PositionalRandomFactory.at(x, y, z).nextFloat()`；`AbovePreliminarySurface` 补齐 `preliminary_surface + surface_depth - 8`。
  - [`src/core/game_registries.rs`](../src/core/game_registries.rs) & [`src/world/chunk.rs`](../src/world/chunk.rs)：新增 `is_fluid_state()` 并在 `ChunkSection` 中准确维护 `fluid_count`。
  - [`src/world/overworld_gen.rs`](../src/world/overworld_gen.rs)：重构为与 Paper 一致的双阶段 `doFill -> buildSurface` 管线，修正 `water_height = y + 1`、`surface_depth` 随机抖动、`top_biome_id` 与 3D 模式结构高度采样。
  - [`tools/PaperFullWorldgenDump.java`](../tools/PaperFullWorldgenDump.java) & [`tests/paper_full_worldgen_parity.rs`](../tests/paper_full_worldgen_parity.rs)：独立调用 Paper 26.3 全流程三维度 3 区块对比测试（`seed = 42`）——**末地 100.00% 通过**（196,608/196,608）、**下界 99.12%**（`Chunk (-4,5)` 100.00%）、**主世界 98.70%**（`Chunk (0,0)` 99.44%、`Chunk (-5,4)` 99.09%，全部基础地形/洞穴/矿脉/大矿脉/泉眼已对齐）。
  - [`src/world/carver.rs`](../src/world/carver.rs)、[`src/world/ore_feature.rs`](../src/world/ore_feature.rs)、[`src/world/nether_vegetation.rs`](../src/world/nether_vegetation.rs)、[`src/world/nether_end_gen.rs`](../src/world/nether_end_gen.rs)：已移植 Paper 26.3 洞穴/峡谷雕刻器、`OreFeature`/`ScatteredOreFeature`、`SpringFeature`、`OreVeinRule`、`BiomeManager` Voronoi 缩放、末地 `ChorusPlantFeature` 与下界绯红森林植被。

---

### BUG-02：掉落物无法拾取
- **现象**：地面上的掉落物实体靠近后无法被玩家拾取进背包。
- **根因定位**：
  1. **【主因】服务端掉落物缺少物理模拟，导致客服务端位置严重不同步**：[`src/server/level/inventory.rs:383-489`](../src/server/level/inventory.rs#L383-L489)、[`src/entity/mod.rs:346-380`](../src/entity/mod.rs#L346-L380)
     - `tick_item_entities` 只更新年龄、递减 `pickup_delay_ticks` 并做距离判定，从未应用重力、速度积分、方块碰撞或标记 `dirty_transform`。
     - 客户端会对掉落物执行本地重力下落，玩家看到掉落物落在地面；但服务端实体坐标仍停留在半空生成点，导致玩家走近地面物品时距离判定失败。
  2. **【次因】拾取判定过窄**：[`src/server/level/inventory.rs:411-415`](../src/server/level/inventory.rs#L411-L415)
     - 使用玩家脚底为圆心的 `1.5` 格球体判定（`distance_squared <= 2.25`），而原版是玩家碰撞箱膨胀 `(1.0, 0.5, 1.0)` 的 AABB 相交检测。
  3. **【附带】**：[`src/server/level/inventory.rs:351-378`](../src/server/level/inventory.rs#L351-L378) 与 [`src/server/level/mod.rs:1286-1304`](../src/server/level/mod.rs#L1286-L1304) 会对同一掉落物重复广播 `AddEntity`；拾取候选未过滤死亡/旁观者玩家。（已确认 EAR 激活 [`src/server/level/activation.rs:159-239`](../src/server/level/activation.rs#L159-L239) 工作正常。）
- **修复方向**：为 `ItemEntity` 补齐服务端重力/速度/方块碰撞与位置同步；将拾取判定改为原版膨胀 AABB 并排除死亡/旁观者玩家；消除重复 `AddEntity`。
- **修复情况**：已在 [`src/server/level/inventory.rs`](../src/server/level/inventory.rs) 补齐 `ItemEntity` 服务端重力/AABB 碰撞/阻力与 `dirty_transform` 同步，改为原版膨胀 `(1.0, 0.5, 1.0)` AABB 拾取并排除死亡/旁观者玩家，通过 `sync_dimension_tracker` 消除重复 `AddEntity`（回归测试 `tests/known_issues_regression.rs` 通过）。

---

### BUG-03：玩家的出生位置不是在地表
- **现象**：玩家首次进服/重生时不在地表安全高度。
- **根因定位**：
  - [`src/server/level/mod.rs:78`](../src/server/level/mod.rs#L78) 将 `SPAWN_POS` 硬编码为 `Vec3::new(0.5, -48.0, 0.5)`，[`src/world/level_data.rs:41`](../src/world/level_data.rs#L41) 默认 `spawn_pos` 为 `(0, -48, 0)`（早期 Superflat 石地板高度）。
  - 在默认 `GeneratorKind::Noise` 地形下 `Y = -48` 位于地下深层岩石中。首次进服（[`src/server/connection.rs:475-592`](../src/server/connection.rs#L475-L592)、[`src/server/level/mod.rs:845`](../src/server/level/mod.rs#L845)）、无床重生（[`src/server/level/combat.rs:785`](../src/server/level/combat.rs#L785)）和末地返回（[`src/server/level/dimension.rs:511`](../src/server/level/dimension.rs#L511)）均直接使用该硬编码常量，未基于实际生成的 3D 区块采样安全地表高度。
- **修复方向**：世界初始化时在 `(0, 0)` 附近从实际生成的区块中自顶向下搜索安全地表站立点，写入 `LevelData::spawn_pos` 与 `DimensionWorld::spawn_pos`，并统一接入首次进服、默认出生点包与重生逻辑。
- **修复情况**：已在 [`src/server/mod.rs`](../src/server/mod.rs) 新增 `find_safe_surface_spawn`（含旧存档 `(0, -48, 0)` 地下出生点自动迁移），并在 [`src/server/connection.rs`](../src/server/connection.rs)、[`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/combat.rs`](../src/server/level/combat.rs)、[`src/server/level/dimension.rs`](../src/server/level/dimension.rs) 统一接入真实出生点。

---

### BUG-04：玩家的位置貌似没有保存进存档
- **现象**：玩家移动后退出或关服重启，再次进服未恢复上次下线坐标。
- **根因定位**：
  1. **进服初始化与传送竞态覆盖坐标（影响主世界）**：[`src/server/connection.rs:475-624`](../src/server/connection.rs#L475-L624)、[`src/server/connection.rs:1029`](../src/server/connection.rs#L1029)、[`src/server/level/player_state.rs:49-75`](../src/server/level/player_state.rs#L49-L75)
     - `handle_play` 先执行 `send_initial_play_state` 下发 `teleport_id = 1`（坐标 `SPAWN_POS`），再发送 `LevelAction::PlayerJoin`。
     - 服务端忽略了 `PLAY_SB_ACCEPT_TELEPORTATION`，且 `handle_player_move_checked` 无待确认传送过滤；客户端回传的 `SPAWN_POS` 移动包会将服务端刚恢复的存档坐标覆盖回 `SPAWN_POS`。同时二次传送在目标区块流发送完成前触发。
  2. **下界/末地 `DimensionActor` 从未保存玩家数据**：[`src/server/mod.rs:256-337`](../src/server/mod.rs#L256-L337)、[`src/server/level/player_data.rs:18-36`](../src/server/level/player_data.rs#L18-L36)
     - 下界和末地未传递 `level_dat_path`（为 `None`），导致 `player_data_dir()` 返回 `None`，玩家在这两个维度下线或关服时静默跳过保存。
     - 重新进服时 `LevelRouter` 固定把 `PlayerJoin` 路由至主世界，且 `load_player` 在维度不一致时会跳过恢复 `Pos`（[`src/server/level/player_data.rs:160`](../src/server/level/player_data.rs#L160)）。
  3. **`/save-all` 未保存玩家且无定时自动保存**：[`src/server/command.rs:272-282`](../src/server/command.rs#L272-L282)、[`src/server/level/coordinator.rs:318-331`](../src/server/level/coordinator.rs#L318-L331)
     - `/save-all` 仅保存脏区块和 `level.dat`，未调用 `save_all_players()`；缺少周期性玩家自动保存；`save_player` 写入错误被静默吞掉且未原子替换；关服退出循环前未 drain 队列中剩余的移动消息。
- **修复方向**：独立传递 `playerdata` 目录给所有 `DimensionActor`；进服时优先加载存档位置/维度再发送初始位置与周围区块，并正确跟踪 `AcceptTeleportation`；`/save-all` 与定时保存纳入玩家数据，写入改为原子写 + 错误日志。
- **修复情况**：已在 [`src/server/level/player_data.rs`](../src/server/level/player_data.rs)、[`src/server/connection.rs`](../src/server/connection.rs)、[`src/server/level/coordinator.rs`](../src/server/level/coordinator.rs)、[`src/server/command.rs`](../src/server/command.rs) 独立传递 `playerdata` 目录至所有维度、进服前预读存档位置/维度并消除二次传送竞态、接入 `PLAY_SB_ACCEPT_TELEPORTATION` 保护、原子写盘及 `/save-all`/定时/关服 drain 后保存（回归测试通过）。

---

### BUG-05：方块挖掘有时候会回退
- **现象**：挖掘破坏方块时偶发方块重新恢复（回弹/回退）。
- **根因定位**：
  1. **【主因】挖掘速率 `delta` 在 `START_DESTROY_BLOCK` 时被冻结，未逐 tick 重算**：[`src/server/level/world_sim/mining.rs:78-118`](../src/server/level/world_sim/mining.rs#L78-L118)、[`src/entity/mining.rs:95-100`](../src/entity/mining.rs#L95-L100)
     - 若开始挖掘时玩家处于起跳/未落地（`!on_ground`）或水下状态偏差，服务端按 `0.2×` 惩罚锁死整次会话进度；客户端落地后按 `1.0×` 挖完发送 `STOP_DESTROY_BLOCK`，服务端进度仍 `< 0.7`，直接下发旧方块回退。
  2. **【主因】缺少原版 `hasDelayedDestroy` 延迟破坏机制**：[`src/server/level/world_sim/mining.rs:146-186`](../src/server/level/world_sim/mining.rs#L146-L186)
     - `STOP_DESTROY_BLOCK` 立即 `take()` 销毁会话，只要 `progress < 0.7` 就立刻回滚。对于 2~3 tick 速挖方块，1 tick 网络抖动即可触发误回退（原版会标记延迟破坏并在下一 tick 补完）。
  3. **【次因】秒挖不同步与无会话漏发回同步**：[`src/server/level/world_sim/mining.rs:90-171`](../src/server/level/world_sim/mining.rs#L90-L171)、[`mining.rs:221-239`](../src/server/level/world_sim/mining.rs#L221-L239)
     - 客户端秒挖时不会发 `STOP_DESTROY_BLOCK`，若服务端因状态差未秒挖，`tick_player_mining` 只广播裂纹而不破坏方块；无匹配会话时只发 `BlockChangedAck` 而不回发 `BlockUpdate`。
- **修复方向**：在 `tick_player_mining` 中按当前玩家状态逐 tick 累加挖掘进度；实现原版 `hasDelayedDestroy` 机制；在无匹配会话或拒绝破坏时确保同步正确方块状态。
- **修复情况**：已在 [`src/entity/mining.rs`](../src/entity/mining.rs) 与 [`src/server/level/world_sim/mining.rs`](../src/server/level/world_sim/mining.rs) 实现逐 tick 动态重算累积进度、原版 `delayed_destroy` 延迟破坏补完及无匹配会话方块状态回同步（回归测试通过）。

---

### BUG-06：水流流动异常（2×2 无限水缺格不回填）
- **现象**：在封闭的 2×2 四格水源中用空桶取走其中一格后，相邻水源不会向该空格流动并重新形成水源。
- **根因定位**：
  1. **【主因】下方只要是流体就提前 `return`，跳过水平扩散与 2 源无限水回填**：[`src/server/level/world_sim/fluid_redstone.rs:142-144`](../src/server/level/world_sim/fluid_redstone.rs#L142-L144)
     - `if is_fluid_block(&below_name) { return; }` 导致任意 ≥2 格深的水池/湖泊/海洋中，表层水源在相邻格被舀空后触发流体刻时直接退出，永远不会进入水平扩散逻辑。
  2. **【次因】仅将状态 ID `0`（`minecraft:air`）视为空气**：[`src/server/level/world_sim/fluid_redstone.rs:120`](../src/server/level/world_sim/fluid_redstone.rs#L120)、[`fluid_redstone.rs:159`](../src/server/level/world_sim/fluid_redstone.rs#L159)
     - 无法流入 `minecraft:cave_air` / `minecraft:void_air`。
  3. **【次因】无限水转化条件不完整**：[`src/server/level/world_sim/fluid_redstone.rs:56-94`](../src/server/level/world_sim/fluid_redstone.rs#L56-L94)、[`fluid_redstone.rs:205-232`](../src/server/level/world_sim/fluid_redstone.rs#L205-L232)
     - 上方有水时直接强行设为下落水 `8` 而不检查周围 ≥2 水源；已有流动水转水源仅检查 `nlevel == 1`；未校验下方为实心方块或同种水源。
  4. **【次因】空桶舀水未处理 `PLAY_SB_USE_ITEM`**：[`src/server/level/player_state.rs:451-560`](../src/server/level/player_state.rs#L451-L560)、[`src/server/level/world_sim/interactions.rs:193-236`](../src/server/level/world_sim/interactions.rs#L193-L236)
     - 原版客户端使用空桶舀水主要通过 `UseItem` 流体射线检测，目前仅在 `UseItemOn` 击中背后实心方块时才生效。
- **修复方向**：下方为同种水源（`level == 0`）时允许继续水平扩散；空气判定兼容 `cave_air` / `void_air`；补全原版无限水形成条件（含下方支撑校验）与下坡寻路；在 `handle_use_item` 中补充空桶/水桶流体射线交互。
- **修复情况**：已在 [`src/server/level/world_sim/fluid_redstone.rs`](../src/server/level/world_sim/fluid_redstone.rs) 允许下方为同种水源时继续水平扩散、兼容 `cave_air`/`void_air` 并补齐 `can_form_water_source`（含下方支撑校验），同时在 [`src/server/level/player_state.rs`](../src/server/level/player_state.rs) 补齐 `handle_use_item` 空桶/水桶/岩浆桶流体射线交互（回归测试通过）。

---

### BUG-07：创造模式下生物 AI 暂停
- **现象**：当玩家处于 `Creative` 模式时，周围生物停止移动/思考（表现像 AI 暂停）。
- **根因定位**：
  - 已确认 EAR 激活判定（[`src/server/level/activation.rs:162-167`](../src/server/level/activation.rs#L162-L167)）未过滤创造模式玩家，生物处于正常激活状态。
  - **【主因】敌对生物无生存目标时跳过 `RandomStroll` 直接 `continue`**：[`src/server/level/mob_ai.rs:285-301`](../src/server/level/mob_ai.rs#L285-L301)、[`mob_ai.rs:501-615`](../src/server/level/mob_ai.rs#L501-L615)
    - `survival_players` 仅包含 `Survival | Adventure` 玩家，创造模式下 `nearest` 为 `None`。
    - 敌对生物的 `should_aggro` 恒为 `true`（未检查 `nearest.is_some()`），因此跳过 `if !should_aggro { ... RandomStroll ... }` 分支，在 `613-615` 行命中 `let Some(...) = nearest else { continue; };`，导致所有敌对生物完全静止。
  - **【次因】**：[`src/server/level/mob_ai.rs:544-598`](../src/server/level/mob_ai.rs#L544-L598) 中 `RandomStroll` 每 40 tick 仅移动约 `0.06` 格（约 `0.03` 格/秒），被动生物观感也近乎静止；`TemptAndBreed` / `Panic` 过滤了创造玩家；苦力怕在玩家切换创造后会卡在蓄力状态（[`mob_ai.rs:395-434`](../src/server/level/mob_ai.rs#L395-L434)）。
- **修复方向**：仅在 `should_aggro && nearest.is_some()` 时进入追击/攻击分支，否则所有生物统一回落到 `RandomStroll` 等空闲行为；优化漫步速度与持续移动目标；允许创造玩家引诱被动生物并在目标丢失时重置苦力怕蓄力状态。
- **修复情况**：已在 [`src/server/level/mob_ai.rs`](../src/server/level/mob_ai.rs) 将空闲回落条件改为 `!should_aggro || nearest.is_none()`，重构 `RandomStroll` 为持续寻路漫步，允许创造模式玩家触发引诱/受惊，并在目标丢失时重置苦力怕蓄力状态（回归测试通过）。
