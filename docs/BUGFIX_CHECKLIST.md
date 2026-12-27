# ZCraft 实机问题修复清单（MC 26.3）

> 对照本地 `Paper/` 源码逐项定位并修复；每完成一项在状态列打勾。

| 编号 | 模块 | 问题摘要 | 状态 |
| :---: | :--- | :--- | :---: |
| **BUG-01** | 物品使用 | 工具/武器使用冷却问题 | [x] |
| **BUG-02** | 方块/实体 | 石锥（滴水石锥）不更新，且玩家贴近会上下卡住一直抽搐 | [x] |
| **BUG-03** | 方块实体 | 熔炉燃烧时改变熔炉方块方向 | [x] |
| **BUG-04** | 方块实体 | 燃料燃烧时间存在问题 | [x] |
| **BUG-05** | 方块实体 | Shift 放燃料会被放到正在燃烧的燃料格上 | [x] |
| **BUG-06** | 音效 | 地底（洞穴）环境音效存在问题 | [x] |
| **BUG-07** | 战斗 | 打击其他动物的击退貌似存在问题（存疑，需实测/对照） | [x] |
| **BUG-08** | 玩家皮肤 | 玩家皮肤 3D Layer（帽子/外套等第二层）消失 | [x] |
| **BUG-09** | 玩家状态 | 重生时卡住无法重生（重大问题） | [x] |
| **BUG-10** | 世界生成 | 地狱门生成位置：应找最近地面，仅海面上才生成在天上 | [x] |
| **BUG-11** | 方块行为 | 龙蛋不瞬移 | [x] |
| **BUG-12** | 音效 | 经验球相关音效存在问题 | [x] |

---

## 详情

### BUG-01：工具/武器使用冷却问题（已修复）
- 根因：缺少通用 `ItemCooldowns` 模型（无冷却组状态、无 `UseCooldown` 应用、无 `PLAY_CB_COOLDOWN` 同步与使用拦截），末影珍珠/紫颂果/风弹可无限连用，紫颂果传送也未实现；同时缺少 26.3 的 `MINIMUM_ATTACK_CHARGE` 攻击门槛（长矛等蓄力未满仍可命中），快捷栏切换无条件清零攻击蓄力，使用物品成功未重置蓄力，龙战命中忽略力量/虚弱/锋利。
- Paper 依据：`ServerItemCooldowns.java`、`UseCooldown.java`、`ItemStack.applyAfterUseComponentSideEffects`、`Items.java`（末影珍珠/紫颂果 1.0s、风弹 0.5s）、`Player.cannotAttackWithItem`/`getAttackStrengthScale`、`ServerGamePacketListenerImpl.handleAttack`、`Item.MINIMUM_ATTACK_CHARGE`。
- 修复：新增按冷却组记录的道具冷却（默认组 `minecraft:<item>`，包 `PLAY_CB_COOLDOWN` 开始发时长、到期发 0）并提供 `is_item_on_cooldown`/`add_item_cooldown`；在物品使用/消耗路径拦截冷却并在成功后应用 `UseCooldown`；实现紫颂果随机传送与音效；`handle_attack` 按 `(ticker+5)/delay < minimum_attack_charge` 拒绝攻击；快捷栏仅在同物品种类切换时清零蓄力；使用物品成功重置蓄力；龙战伤害统一走属性/附魔计算；`tools/GameplayPropertiesDump.java` 导出 `use_cooldown`/`minimum_attack_charge` 并重生成 `assets/generated/gameplay_properties.json`。
- 验证：`tests/item_cooldown.rs`、`gameplay_tables` 单测与 `cargo test` 全量通过。

### BUG-02：石锥不更新且玩家贴近上下抽搐（已修复）
- 根因一（抽搐）：`tools/BlockCollisionDump.java` 在 `BlockPos.ZERO` 调用 `getCollisionShape`，把 `OffsetType.XZ` 的水平偏移烘焙进 `block_collision.json`；服务端碰撞形状不随方块坐标偏移，与客户端按 `state.getOffset(pos)` 计算的碰撞箱错位，玩家靠近石锥时 `clear_path` 失败被回拉，表现为卡住上下抽搐。
- 根因二（不更新）：`pointed_dripstone` 未加入随机刻，无放置状态解析（`vertical_direction`/`thickness`）、无邻接形状/厚度更新、无生长、无支撑失效下落逻辑。
- Paper 依据：`SpeleothemBlock.java`（`updateShape`/`getStateForPlacement`/`calculateThickness`/`randomTick`/`getShape`）、`PointedDripstoneBlock.java`、`Blocks.java`（randomTicks/dynamicShape/OffsetType.XZ）、`BlockBehaviour.java:1467-1490`（偏移公式）、`Mth.getSeed`。
- 修复：`BlockCollisionDump` 改为导出无偏移基础形状并按状态导出偏移模式与最大偏移量；`BlockCollisionTable` 按 Paper 公式基于 `Mth.getSeed(x,0,z)` 应用随坐标偏移，所有带位置的碰撞/射线/移动查询改用坐标感知接口；补齐滴水石锥放置方向与厚度解析、支撑判定、邻接厚度更新、支撑失效下落调度与 11.377778% 随机刻生长（最大 7 格、`tip_merge`），并接入 `is_random_tickable`；重生成 `assets/generated/block_collision.json`。
- 验证：`tests/pointed_dripstone.rs`、物理/移动相关回归与 `cargo test` 全量通过。

### BUG-03：熔炉燃烧时改变方向（已修复）
- 根因：`furnace.rs` 切换 `lit` 时调用 `BlockStateTable::state_id(name, [("lit", ..)])`，从默认属性重建方块状态，`facing` 被重置为 north。
- 修复：新增 `furnace_lit_state` 使用 `BlockStateTable::with_property` 仅改 `lit`，保留 `facing`；furnace/blast_furnace/smoker 共用路径一并修复。
- 验证：单测 `lit_toggle_preserves_furnace_facing` 覆盖三种熔炉往返切换。

### BUG-04：燃料燃烧时间问题（已修复）
- 根因：`BlockEntity::Furnace` 缺少 `lit_total_time` / `cooking_total_time`，同步槽位 1/3 硬编码 200，NBT 用 Short 且缺键；仅识别 `minecraft:furnace`。
- 修复：新增两个 `i32` 字段，消耗燃料时设置 `lit_total_time`（煤 1600、熔岩桶 20000），烧炼开始时设置 `cooking_total_time`（熔炉 200 / 烟熏炉与高炉 100），数据槽 1/3 发送真实总值；NBT 改为 Paper 一致的 Int 键 `lit_time_remaining/lit_total_time/cooking_time_spent/cooking_total_time`，兼容读取旧 Short，支持并保留 furnace/blast_furnace/smoker id。
- 验证：`tests/furnace_burn.rs` 3 项通过（含槽位 1=1600/20000、槽位 3=100 的包断言、NBT 往返与旧格式兼容）。

### BUG-05：Shift 放燃料放到被燃烧格（已修复）
- 根因：`containers.rs` / `menu.rs` 通用 shift 转移从槽 0 顺序扫描，燃料被放进输入槽。
- 修复：新增 `click_furnace_menu_slots`，按 Paper `AbstractFurnaceMenu.quickMoveStack` 路由：玩家背包 -> 可烧炼进槽 0、燃料进槽 1、其余回背包；容器槽 0/1/2 -> 玩家背包；手动放置规则保持不变。
- 验证：单测 `furnace_quick_move_routes_smeltable_and_fuel_like_paper` 通过。

### BUG-06：地底（洞穴）环境音效问题（已修复）
- 根因：26.3 洞穴环境音由客户端根据同步的环境属性 `minecraft:audio/ambient_sounds`（`dimension_type` 与 `worldgen/biome` 条目）本地播放，不需要服务端发包；但 `connection.rs` 忽略客户端 `SELECT_KNOWN_PACKS` 响应，对所有同步注册表条目无条件发送空 NBT，且 `RuntimeSynchronizedData::load_from_datapack` 丢弃了元素 JSON 内容。客户端未接受 `minecraft:core:26.3` 时 `audio/ambient_sounds` 丢失，洞穴 mood 音（`minecraft:ambient.cave`）及下界群系环境音不播放。
- Paper 依据：`RegistrySynchronization.java:51-63`（仅当条目所属 known pack 被客户端接受时发空）、`EnvironmentAttributes.java`、`AmbientSounds.java`、`AmbientMoodSettings.java`、`SynchronizeRegistriesTask.java`。
- 修复：配置阶段解析 `CONFIG_SB_SELECT_KNOWN_PACKS` 并与服务端 `minecraft:core:26.3` 比对；`load_from_datapack` 为所有同步注册表条目保留编码后的网络 NBT；客户端接受 known pack 时条目仍发空，否则发送完整 NBT（含 `attributes` → `minecraft:audio/ambient_sounds`）；不添加服务端重复环境音逻辑。
- 验证：单测覆盖接受/不接受 known pack 两种情况的 `dimension_type` 条目负载，断言未接受时包含 `minecraft:ambient.cave` mood；全部同步注册表 NBT 编码测试与 `cargo test` 全量通过。

### BUG-07：打击其他动物击退异常（已修复）
- 根因：基础 0.4 击退几何与 Paper 一致，但缺失击退抗性（铁傀儡/劫掠兽/疣猪兽/监守者等仍吃满额击退）、击退附魔 `Knockback`（`getKnockback`），冲刺命中后未清除疾跑状态，箭矢击退用射击者位置而非箭矢运动方向，横扫攻击无朝向额外击退。
- Paper 依据：`LivingEntity.knockback`/`hurtServer`/`dealDefaultKnockback`、`Player.attack`/`causeExtraKnockback`/`getKnockback`/`sweepAttack`。
- 修复：按生物种类加入原版 `KNOCKBACK_RESISTANCE`（铁傀儡/监守者 1.0、劫掠兽 0.75、疣猪兽/僵尸疣猪兽 0.6、鹦鹉螺 0.3）并在击退时乘 `1-resistance`；新增主手 `Knockback` 附魔每级 0.5 额外击退，与疾跑满蓄力额外 0.5 叠加；触发额外击退时清除并广播疾跑状态；箭矢/三叉戟默认 0.4 击退改为按弹射物运动方向；横扫按攻击者朝向施加额外 0.4 击退。未实现的 `ATTACK_KNOCKBACK` 属性与弓 Punch 已记录为范围外。
- 验证：`tests/physics_p4.rs` 新增/保持 12 项测试（抗性、附魔、箭矢方向、横扫、原 0.4/0.5 期望）及 `cargo test` 全量通过。

### BUG-08：玩家皮肤 3D Layer 消失（已修复）
- 根因：`SpatialEntityTracker` 不把自己算作自己的观察者（`pid != target_id`），而 `broadcast_player_metadata` / `broadcast_player_equipment` 的 `include_self` 为 `false`，`handle_client_info` 又只发给他人，导致本地玩家客户端收不到 `DATA_SKIN_PARTS`（索引 16，对应 `Avatar.DATA_PLAYER_MODE_CUSTOMISATION`），本地玩家模型第二层消失。
- 修复：`player_state.rs` 元数据与装备广播改为 `include_self = true`；新增 `sync_player_metadata_to_self`，在 `PlayerJoin` 与重生后向本人同步完整元数据（含 `skin_parts`/`main_hand`）与装备。
- 验证：`tests/server_integration.rs::player_client_info_broadcasts_skin_layers_to_self` 断言本人收到 `DATA_SKIN_PARTS = 0x7F`。

### BUG-09：重生卡住无法重生（已修复）
- 根因：玩家死亡时只发了 `SetHealth(0)` 与聊天，从未发送原版 `ClientboundPlayerCombatKillPacket`（`id = 69`）；另外服务端以 `living.dead` 作为重生请求门槛，而 Paper 以 `getHealth() > 0` 拒绝。
- 修复：死亡时发送 `PLAY_CB_PLAYER_COMBAT_KILL` 带死亡消息；重生判定改为 `dead || health <= 0.0`；重生后重置状态并发送 Respawn / 默认出生点 / 血量 / 能力 / 自身元数据与装备 / 位置；跨维度重生补齐取消动作、旧维度移除追踪与视野、新维度加载视野与追踪、时间同步等转移流程（Paper `PlayerList.respawn` / `ServerGamePacketListenerImpl.handleClientCommand`）。
- 验证：`tests/server_integration.rs::server_level_fall_damage_melee_combat_death_and_respawn` 覆盖战斗击杀包、重生包序与自身元数据/装备同步。

### BUG-10：地狱门生成位置（已修复）
- 根因：`nether_portal_arrival` 未按 Paper 的 `MOTION_BLOCKING` 高度图逐列搜索最近可建门地面，直接把目标 y 夹到世界高度后建门，导致陆地/洞窟中传送门悬空；`check_player_portal_trigger` 还提前把 y 夹到 `33..=118` / `-50..=200`，覆盖真实地面高度；建门固定 `axis=x` 且破坏性覆盖 6×5×5 区域，缺少碰撞空闲位置修正。
- Paper 依据：`PortalForcer.createPortal`/`canPortalReplaceBlock`/`canHostFrame`、`PortalShape.findCollisionFreePosition`、`NetherPortalBlock.getExitPortal`。
- 修复：取消传送触发时的 y 预夹取（仅保留世界边界限制）；到达时按螺旋半径 16 扫描列，以 MOTION_BLOCKING 高度为起点向下寻找可替换且可构建合法门框的位置，优先复用已有传送门内部，取离目标原点最近候选；海洋/流体列无法建门时回退到 Paper 式夹取高度与平台构建；传送门轴向通过 `PortalArrival::NetherPortal(pos, axis)` 显式传递（已移除临时全局表），按来源轴向构建 2×3 内部 4×5 门框而非破坏性大范围覆盖；玩家落点为门内底部中心并做碰撞空闲修正；目标区块按需逐块加载且不在 await 间持锁。
- 验证：`tests/end_progression.rs`（超平坦落点 y=-48，地面高度）、`tests/server_integration.rs` 传送缩放场景落点为地表 `Vec3(3.0, 64.0, 3.5)`，全量测试通过。

### BUG-11：龙蛋不瞬移（已修复）
- 根因：缺少 `DragonEggBlock` 的 `useWithoutItem`/`attack` 瞬移钩子，右键交互与左键挖掘路径均未调用。
- Paper 依据：`DragonEggBlock.java:33-75`（最多 1000 次尝试、x/z `nextInt(16)-nextInt(16)`、y `nextInt(8)-nextInt(8)`、目标为空气/洞穴空气且下方非空气、世界边界与高度校验、LevelEvent 2015、先放置目标再清除原位）。
- 修复：新增 `ServerLevel::teleport_dragon_egg` 实现 Paper 算法并广播 LevelEvent 2015；`world_sim/placement.rs` 非潜行右键龙蛋触发瞬移并返回 ACK；`world_sim/mining.rs` 左键龙蛋（生存与创造）触发瞬移并终止破坏流程、发送 ACK；复用现有世界边界与方块表判断。
- 验证：`tests/bug11_dragon_egg.rs` 覆盖空手右键、生存/创造左击瞬移且不破坏、ACK 与 2015 事件；全量测试通过。

### BUG-12：经验球音效（已修复）
- 根因：`xp_orb.rs` 拾取时手动发送 `minecraft:entity.experience_orb.pickup` 音效包（MASTER/0.2/1.0），且未发 `TakeItemEntity`；Paper `ExperienceOrb.playerTouch` 仅调用 `player.take(this, 1)`，由 `LivingEntity.take` 广播 `ClientboundTakeItemEntityPacket`，客户端自行播放拾取音效与动画。
- 修复：拾取改为向观察者与拾取者广播 `PLAY_CB_TAKE_ITEM_ENTITY(orb_id, player_id, amount=1)`，移除手动音效包。
- 验证：`tests/phase8_gameplay_smoke.rs::step10_xp_orb_mending_and_step11_villager_vehicle_totem` 断言 5 个拾取包字段；`physics_p4` 通过。
