# Phase 8 可执行实施计划：原版生存玩法深度完善（Vanilla Gameplay Parity）

本文档是 [`docs/ROADMAP.md`](ROADMAP.md) 中 **新 Phase 8（原版生存玩法深度完善）** 的工程级可执行蓝图，严格基于当前 ZCraft 代码基线与工作区 **Paper `26.3`（Protocol `777`、World DataVersion `5023`）** 真值编写。

> [!IMPORTANT]
> 本计划假定前置 **Phase 7.5**（[`docs/PROTOCOL_PARITY_PLAN.md`](PROTOCOL_PARITY_PLAN.md)）已完成，并坚持 **「6 个通用机制引擎 + 现有 `assets/vanilla/26.3` 数据查表」** 原则，避免为单个方块/物品堆砌零散硬编码特判。

---

## 1. 架构约束与执行准则

1. **机制与数据解耦**：所有伤害类型（`damage_type/*.json`）、配方（`stonecutting`、`smithing_transform`、`smithing_trim`、`crafting_remainder`）、钓鱼战利品表（`loot_table/gameplay/fishing.json`）、方块/物品标签均直接读取既有数据表，Rust 仅实现通用状态机与物理引擎。
2. **零 `unsafe` 与严格并发边界**：保持 `unsafe_code = "forbid"`；所有新增热路径（环境接触检测、Random Tick、流体/红石更新、经验球吸附）均使用 Phase 7 的同步 `TickChunkCache`，严禁引入新的逐方块 `.await`。
3. **原子步骤与 CI 门禁**：全阶段拆分为 **12 个原子执行步骤（Step 1 – Step 12）**，每步完成后必须全部通过：
   - `cargo fmt --all -- --check`
   - `cargo clippy --all-targets -- -D warnings`
   - `cargo test --all-targets`

---

## 2. MC 26.3（Protocol 777）Phase 8 关键协议契约

| 方向 | Packet ID | 协议标识符 | MC 26.3 精确字段布局与注意事项 | 所属步骤 |
| :---: | :---: | :--- | :--- | :---: |
| Play CB | `1` | `minecraft:add_entity` | **注意**：MC 26.3 **已移除 `AddExperienceOrbPacket`**，经验球统一走 `AddEntity (1)`（`entity_type = experience_orb`，`entity_data` / `SynchedEntityData` 同步经验值） | Step 10 |
| Play CB | `34` | `minecraft:entity_event` | `entity_id: i32`, `status: u8`（`35 = TOTEM_OF_UNDYING` 激活特效） | Step 11 |
| Play CB | `39` | `minecraft:game_event` | `1=开始下雨`, `2=停雨`, `7=雨强(0..1)`, `8=雷暴强度(0..1)`, `0=床失效` | Step 2 / 5 |
| Play CB | `53` | `minecraft:merchant_offers` | `container_id: VarInt`, `offers: List<MerchantOffer>`, `level: VarInt`, `xp: VarInt`, `show_progress: bool`, `can_restock: bool` | Step 11 |
| Play CB | `58` | `minecraft:move_vehicle` | `pos: Vec3`, `yaw: f32`, `pitch: f32` | Step 11 |
| Play CB | `109` | `minecraft:set_passengers` | `vehicle_id: VarInt`, `passenger_ids: VarIntArray` | Step 11 |
| Play SB | `34` | `minecraft:move_vehicle` | `pos: Vec3`, `yaw: f32`, `pitch: f32`, `on_ground: bool` | Step 11 |
| Play SB | `35` | `minecraft:paddle_boat` | `left: bool`, `right: bool` | Step 11 |
| Play SB | `49` | `minecraft:rename_item` | `name: String`（铁砧实时改名输入） | Step 9 |
| Play SB | `52` | `minecraft:select_trade` | `slot: VarInt`（村民交易条目选择） | Step 11 |
| Play SB | `53` | `minecraft:set_beacon` | `primary: Option<VarInt(MobEffect)>`, `secondary: Option<VarInt(MobEffect)>` | Step 9 |

> [!WARNING]
> **实体元数据与姿态陷阱**：
> - `Entity` 氧气值 `DATA_AIR_SUPPLY_ID = 1`（`VarInt`，满值 `300`）、冻伤 `DATA_TICKS_FROZEN = 7`（`VarInt`，上限 `140`）；
> - `LivingEntity` 睡眠坐标 `SLEEPING_POS_ID = 14`（`OptionalBlockPos`, serializer `11`）、姿态 `POSE_SLEEPING = 2`、`POSE_FALL_FLYING = 1`；
> - `DATA_SHARED_FLAGS (0)` 位定义：`0x01 = ON_FIRE`、`0x02 = CROUCHING`、`0x08 = SPRINTING`、`0x10 = SWIMMING`、`0x80 = FALL_FLYING`。

---

## 3. 十二步原子执行计划（Step 1 – Step 12）

### Step 1（8.1a）：统一环境接触检测引擎（溺水、岩浆/火焰、虚空、窒息与方块伤害）

- **目标**：补齐原版全部核心环境伤害，彻底解决跳岩浆/潜深水/掉虚空不扣血的问题。
- **变更文件**：
  - 新增 `src/server/level/environment.rs`，挂载于 [`src/server/level/mod.rs`](../src/server/level/mod.rs)
  - 修改 [`src/entity/mod.rs`](../src/entity/mod.rs)（在 `LivingState` 增加 `air_supply: i32`、`fire_ticks: i32`、`ticks_frozen: i32`、`drown_timer: u8`）
  - 修改 [`src/server/level/player_state.rs`](../src/server/level/player_state.rs)、[`src/server/level/combat.rs`](../src/server/level/combat.rs)
- **核心设计**：
  - 每 Tick 对生存/冒险模式玩家（及活跃生物）通过 `TickChunkCache` 同步采样包围盒接触方块：
    1. **水下溺水**：眼部坐标为 `water`（且无水肺效果）时每 Tick `air_supply -= 1`（附魔水下呼吸按 `1 / (lvl + 1)` 概率减缓），归零后每 `20 ticks` 触发 `minecraft:drown`（`2.0` 伤害）；出水每 Tick `+4` 恢复，同步 `DATA_AIR_SUPPLY_ID (1)`；
    2. **火焰与岩浆**：接触 `lava` 设 `fire_ticks = 300` 并触发 `minecraft:lava`（`4.0` 伤害）；接触 `fire`/`soul_fire`/`campfire` 触发 `minecraft:in_fire`；`fire_ticks > 0` 且无抗火时每 `20 ticks` 触发 `minecraft:on_fire`（`1.0`）并同步 `FLAG_ON_FIRE`；入水或下雨立即熄灭 `fire_ticks = 0`；
    3. **虚空与窒息**：`y < min_y - 64` 每 `10 ticks` 触发 `minecraft:out_of_world`（`4.0`，无视无敌/护甲，创造模式亦有效）；眼部位于不透明全实心方块内每 `10 ticks` 触发 `minecraft:in_wall`（`1.0`）；
    4. **仙人掌 / 甜浆果丛 / 岩浆块 / 细雪**：分别触发 `cactus`、`sweet_berry_bush`、`hot_floor`（潜行或冰霜行者免伤）与 `freeze`（`ticks_frozen >= 140` 每 `40 ticks` 扣 `1.0`）。
- **验证标准**：单测与集成测试验证潜入水下氧气归零扣血、跳岩浆着火且入水灭火、掉入虚空死亡重生、潜行踩岩浆块不受伤。

---

### Step 2（8.1b）：床睡觉跳夜、个人重生点、下界重生锚与鞘翅滑翔物理

- **目标**：打通玩家自定义重生点与夜间跳过机制，修正鞘翅滑翔误开创造飞行的 Bug。
- **变更文件**：
  - 修改 [`src/entity/mod.rs`](../src/entity/mod.rs)、[`src/server/level/player_data.rs`](../src/server/level/player_data.rs)（持久化 `SpawnX/Y/Z/Dimension/Angle`）
  - 修改 [`src/server/level/world_sim/placement.rs`](../src/server/level/world_sim/placement.rs)、[`src/server/level/combat.rs`](../src/server/level/combat.rs)
  - 修改 [`src/server/level/player_state.rs`](../src/server/level/player_state.rs)
- **核心设计**：
  - **床与个人重生点**：
    - 主世界右键床：记录 `player.respawn_point = Some((dim, pos))` 并提示 `Respawn point set`；若处于夜晚（`day_time % 24000 >= 12541`）或雷暴，进入睡眠状态（同步 `SLEEPING_POS_ID (14)` + `POSE_SLEEPING (2)`），当同维度全员入睡满 `100 ticks` 后将 `day_time` 推进至次日清晨 `0` 并清晴天气；
    - 非主世界右键床：立即触发威力 `5.0` 的床爆炸；
    - **下界重生锚**：手持萤石右键充能（`charges = 0..=4`），在下界空手右键绑定重生点，死亡重生时扣除 1 格充能；若床/锚被破坏则发送 `GameEvent(0)` 并回退至世界出生点。
  - **鞘翅滑翔修正**：
    - `ServerboundPlayerCommand::START_FALL_FLYING (6)` 严格校验：胸甲槽为 `minecraft:elytra` 且剩余耐久 `> 1`、玩家未落地且非游泳；开启 `player.fall_flying = true`（**不再**置 `player.flying = true`），同步 `FLAG_FALL_FLYING (0x80)` + `POSE_FALL_FLYING (1)`，每滑翔 `20 ticks` 扣 1 点耐久，落地自动退出；手持烟花火箭右键提供前向速度脉冲并消耗 1 支。
- **验证标准**：集成测试验证主世界睡床跳夜并持久化重生点、死亡准确重生于床边、下界右键床爆炸、无鞘翅发送 `START_FALL_FLYING` 不再获得创造飞行。

---

### Step 3（8.2）：常规方块右键交互与工具动作注册表

- **目标**：补齐日常生存建筑与探索中最基础的方块开关与工具右键交互。
- **变更文件**：
  - 新增 `src/server/level/world_sim/interactions.rs`，挂载于 [`src/server/level/world_sim/mod.rs`](../src/server/level/world_sim/mod.rs)
  - 修改 [`src/server/level/world_sim/placement.rs`](../src/server/level/world_sim/placement.rs)
- **核心设计**：
  - **红石/建筑开关类**：
    - 所有 `#minecraft:doors`（木门双格同步切换 `open`，铁门仅响应红石）、`#minecraft:trapdoors`、`#minecraft:fence_gates` 右键切换 `open` 状态并播发开关音效；
    - 所有 `#minecraft:buttons` 右键置 `powered=true` 并调度 `20/30 ticks` 复位刻；`#minecraft:pressure_plates` 在玩家/生物/掉落物踩踏时切换 `powered` 并触发红石邻块更新。
  - **桶与含水交互**：
    - 空桶（`minecraft:bucket`）右键水源（`water[level=0]`）或岩浆源（`lava[level=0]`）或含水方块（`waterlogged=true`），回收流体并将空桶替换为 `water_bucket` / `lava_bucket`；水/岩浆桶倒出后在生存模式下替换为 `minecraft:bucket`；
  - **打火石与下界传送门手动激活**：
    - `flint_and_steel` 右键在点击面生成 `minecraft:fire`（扣 1 耐久）；若周围存在有效黑曜石矩形框（内径 `2×3` 至 `21×21`），泛洪填充 `minecraft:nether_portal[axis=x|z]`；
  - **工具方块转换与骨粉**：
    - 锄头右键草方块/泥土 → `minecraft:farmland`；斧头右键原木/木头 → `stripped_*`；铲子右键草方块/泥土 → `minecraft:dirt_path`（均扣工具耐久）；
    - 骨粉（`minecraft:bone_meal`）右键农作物/树苗随机提升 `age`（或触发树苗立即长成对应树种）并播发 `LevelEvent(1505)` 绿色粒子。
- **验证标准**：集成测试覆盖门双格开关、空桶取放水、黑曜石框打火石点亮下界传送门、锄头耕地/斧头去皮/铲子铺路与骨粉催熟小麦。

---

### Step 4（8.3a）：区块 Random Tick（随机刻）引擎与重力方块下落实体

- **目标**：让世界活起来——农作物生长、树叶腐烂、草方块蔓延、火焰演化与沙砾下落。
- **变更文件**：
  - 新增 `src/server/level/world_sim/random_tick.rs`、`src/server/level/world_sim/falling.rs`
  - 修改 [`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/world_sim/mod.rs`](../src/server/level/world_sim/mod.rs)
- **核心设计**：
  - **Random Tick 调度器**：
    - 每 Tick 遍历所有 `EntityTicking` 区块的每个非空 `ChunkSection`，使用快速 PRNG 随机抽取 `random_tick_speed`（默认 `3`）个格点：
      1. **农作物与植物**：`wheat`/`carrots`/`potatoes`/`beetroots`（校验光照 $\ge 9$ 与下方湿润耕地提升 `age`）、`sugar_cane`/`cactus`（向上生长至 3 格）、`sapling`（达到 `stage=1` 时调用树种生成器长成树木）、`nether_wart`；
      2. **耕地与草方块**：耕地附近 `4` 格内有水则 `moisture=7`，否则衰减直至退化为泥土；草方块在光照 $\ge 9$ 时向周围 `3×5×3` 泥土蔓延，被不透明块覆盖且光照 `< 4` 时退化为泥土；
      3. **树叶腐烂**：`persistent=false && distance==7` 的树叶消失并按原版战利品表概率掉落树苗/苹果/木棍；
      4. **火焰与冰雪**：火块按 `age` 熄灭或引燃邻近可燃块；冰块在 `block_light > 11` 时融化为水。
  - **重力方块（`FallingBlock`）**：
    - 邻块更新时检查 `sand`/`red_sand`/`gravel`/`*_concrete_powder`/`anvil`/`dragon_egg` 下方是否为空气/流体/可替换块：移除原方块并生成 `FallingBlock` 实体受重力加速下落，着陆后恢复方块（落入非实心块如火把上则变为掉落物）。
- **验证标准**：单测验证耕地吸水与小麦生长、砍断树干后 `distance=7` 树叶自然腐烂掉落树苗、悬空沙子下落落地或砸火把变掉落物。

---

### Step 5（8.3b）：自然天气周期、雷击转化与钓鱼系统

- **目标**：补齐主世界自然晴雨/雷暴循环与钓鱼玩法。
- **变更文件**：
  - 新增 `src/server/level/weather.rs`
  - 修改 [`src/world/level_data.rs`](../src/world/level_data.rs)（持久化 `rainTime` / `raining` / `thunderTime` / `thundering`）
  - 修改 [`src/server/level/player_state.rs`](../src/server/level/player_state.rs)、[`src/server/level/projectiles.rs`](../src/server/level/projectiles.rs)
- **核心设计**：
  - **天气状态机**：维护 `raining`、`thundering`、`rain_level (0.0..=1.0)`、`thunder_level (0.0..=1.0)` 与倒计时；变化时向主世界玩家广播 `PLAY_CB_GAME_EVENT`（`1`/`2`/`7`/`8`），新进服玩家同步当前天气；雷暴时在活跃区块低概率生成闪电（扑灭/引燃、劈中苦力怕置 `DATA_CREEPER_IS_POWERED = 17`）；
  - **钓鱼竿（`minecraft:fishing_rod`）**：右键抛掷 `fishing_bobber` 浮标实体入水后倒计时咬钩（受 `lure` 附魔加速），再次右键收竿按 `assets/vanilla/26.3/data/minecraft/loot_table/gameplay/fishing.json`（受 `luck_of_the_sea` 附魔加成）产出鱼类/宝藏并掉落经验球。
- **验证标准**：集成测试验证天气切换下发合法 `GameEvent`、雨天扑灭燃烧玩家、抛竿入水收竿产出原版钓鱼战利品。

---

### Step 6（8.4a）：流体物理修正（回退干涸、瀑布 `level=8`、冲毁植物与水流推力）

- **目标**：修复当前流体只扩散不回退、瀑布全变水源的严重原版偏差。
- **变更文件**：
  - 修改 [`src/server/level/world_sim/fluid_redstone.rs`](../src/server/level/world_sim/fluid_redstone.rs)
- **核心设计**：
  - **正确区分下落流与源头**：上方存在同种流体时，当前格设为下落流 `level = 8`（**绝不再**复制 `level = 0` 源头！）；
  - **水源移除回退算法**：对非源头（`level > 0`）流体执行计划刻时，重新扫描正上方与四邻格计算理论最小可达深度 `expected_level`：
    - 若无有效上游支撑或 `expected_level > max_dist`：递增 `level` 直至变为 `air` 并通知四邻与下方流体级联回退；
    - 若上游存在且 `expected_level != level`：更新为 `expected_level` 并调度邻格重算。
  - **冲毁非实心块与实体推力**：流体流入火把、红石粉、花草、蘑菇等可冲毁块时破坏该方块并生成掉落物；每 Tick 对浸入流动水中的掉落物、生物施加沿低水位方向的速度推力。
- **验证标准**：单测验证「放水源 → 形成瀑布与 7 格水流 → 用方块堵死水源 → 若干 Tick 后下游水流完全干涸为空气」，以及水流冲掉红石粉并推动掉落物。

---

### Step 7（8.4b）：红石完整图引擎（3D 爬坡、强弱充能、比较器、侦测器、活塞与 TNT）

- **目标**：将红石系统从平面玩具升级为可搭建经典原版红石门、农场与 TNT 炮的完整引擎。
- **变更文件**：
  - 修改 [`src/world/redstone.rs`](../src/world/redstone.rs)、[`src/server/level/world_sim/fluid_redstone.rs`](../src/server/level/world_sim/fluid_redstone.rs)
  - 新增 `src/server/level/world_sim/piston_tnt.rs`
- **核心设计**：
  - **3D 红石传导与充能模型**：
    - 解除 `redstone_power_at_sync` 仅扫 `dy == 0` 的限制，支持沿台阶/整块向上下 `dy ∈ {-1, 0, +1}` 爬坡（受顶盖不透明块截断）；
    - 区分**强充能**（拉杆/按钮/压力板/中继器/比较器输出端注入实心块）与**弱充能**（红石粉指向实心块，可驱动邻近机械但不能再驱动红石粉）；补全中继器侧面锁存（`locked=true`）。
  - **比较器、侦测器与发射器**：
    - `comparator`：支持比较/减法模式切换，读取背侧容器/堆肥桶/熔炉的满度信号（`0..=15`）；
    - `observer`：监测面对格方块状态变化输出 2-tick 脉冲；
    - `dispenser` / `dropper`：充能上升沿随机抽取内部物品投掷（发射器支持射箭/水桶/打火石/骨粉/TNT）。
  - **活塞/粘性活塞与 TNT**：
    - `piston` / `sticky_piston`：沿朝向收集最多 **12 格**可推动方块链（排除黑曜石/基岩/容器，支持 `slime_block`/`honey_block` 粘连结构），整体平移并放置 `piston_head`；粘性活塞断电回拉前格方块；
    - `tnt`：受红石充能、火焰、爆炸或打火石右键激活，转为 `PrimedTnt` 实体（默认 `80 ticks` 引信，重力弹跳），到期调用 Phase 6 的 `trigger_explosion` 炸坑并链式点燃附近 TNT。
- **验证标准**：集成测试验证红石阶梯爬坡、比较器读取半满箱子输出正确信号、粘性活塞推拉石块与 12 格上限拒绝、打火石/红石引爆 TNT 产生真实弹坑与 `Explode (36)` + `SectionBlocksUpdate (86)`。

---

### Step 8（8.5a）：完整容器点击状态机（拖拽/双击/合成返残余物）与饥饿消耗联动

- **目标**：消除玩家在背包和箱子里操作物品时的手感割裂。
- **变更文件**：
  - 修改 [`src/entity/inventory.rs`](../src/entity/inventory.rs)、[`src/entity/menu.rs`](../src/entity/menu.rs)
  - 修改 [`src/server/level/inventory.rs`](../src/server/level/inventory.rs)、[`src/server/level/block_entities/containers.rs`](../src/server/level/block_entities/containers.rs)
  - 修改 [`src/server/level/player_state.rs`](../src/server/level/player_state.rs)
- **核心设计**：
  - **完整 `click_type` 模式**：
    - `QUICK_CRAFT (mode = 5)`：维护每玩家拖拽会话状态（`drag_mode: Equal / Single / Clone`、`drag_slots: Vec<i16>`），按原版 `button % 4`（`0=开始, 1=添加槽位, 2=结束结算`）将鼠标手持物品均分或每格放 1 个，多余返还光标；
    - `PICKUP_ALL (mode = 6)`：双击槽位时遍历同类可堆叠物品补满光标堆叠上限；
    - `CLONE (mode = 3)`：创造模式中键克隆满组物品至光标；
    - `SWAP (mode = 2)`：支持数字键 `0..=8` 与副手键 `40`（`F` 键）在任意菜单内直接交换槽位。
  - **合成残余物返还（`crafting_remainder`）**：
    - 消耗 2×2 / 3×3 合成格原料时，若原料存在 `crafting_remainder`（如 `milk_bucket -> bucket`、`honey_bottle -> glass_bottle`），将残余容器留回原合成格或塞入玩家背包；
  - **完整饥饿消耗（`exhaustion`）**：
    - 将移动疾跑（`0.1/m`）、跳跃（`0.05`，疾跑跳 `0.2`）、游泳（`0.01/m`）、挖掘方块（`0.005`）、近战攻击（`0.1`）与受击（`0.1`）全部接入 `hunger::add_exhaustion`。
- **验证标准**：单测覆盖左键均分拖拽、右键单放拖拽、双击收集同类、蛋糕合成返还 3 个空桶及疾跑耗饱食度。

---

### Step 9（8.5b）：补齐核心工作站 GUI（铁砧、酿造台、切石机、锻造台、砂轮、末影箱/潜影盒/木桶/信标）

- **目标**：补全中后期生存必备的全部工作站与存储方块。
- **变更文件**：
  - 修改 [`src/entity/menu.rs`](../src/entity/menu.rs)、[`src/world/block_entity.rs`](../src/world/block_entity.rs)
  - 新增 `src/server/level/block_entities/workstations.rs`、`src/server/level/block_entities/brewing.rs`
  - 修改 [`src/server/level/block_entities/mod.rs`](../src/server/level/block_entities/mod.rs)、[`src/server/connection.rs`](../src/server/connection.rs)（接入 `PLAY_SB_RENAME_ITEM (49)` 与 `PLAY_SB_SET_BEACON (53)`）
- **核心设计**：
  - **铁砧（`minecraft:anvil`）**：接入 `RenameItem (49)` 实时更新改名结果；支持同种工具/材料耐久修复、附魔书/装备附魔合并（遵循冲突规则与最大等级）、`repair_cost` 惩罚计算与 39 级上限（创造免限），同步 `ContainerSetData(0, level_cost)`，使用后按 12% 概率损坏降级；
  - **酿造台（`minecraft:brewing_stand`）**：20 TPS 燃料（烈焰粉 `fuel=20`）与 `400 ticks` 酿造进度同步，支持原版基础药水酿造配方（地狱疣→粗制、糖/烈焰粉/闪烁西瓜/岩浆膏/河豚等→对应药水、红石延长、萤石强化、火药转喷溅、龙息转滞留）；
  - **切石机（`minecraft:stonecutter`） & 锻造台（`minecraft:smithing`）**：直接驱动 `assets/vanilla/26.3` 中的 `stonecutting`、`smithing_transform`（下界合金升级）与 `smithing_trim` 配方；
  - **砂轮（`minecraft:grindstone`）**：合并耐久并清除非诅咒附魔，按原版公式吐出返还经验球；
  - **木桶（`barrel`）、潜影盒（`shulker_box`，破坏时将物品写入掉落物 `minecraft:container` 组件）、末影箱（`ender_chest`，持久化在 `playerdata/<uuid>.dat` `EnderItems`）、堆肥桶（`composter` 堆肥产出骨粉）与信标（`beacon`，校验金字塔层数 1..=4 并周期赋予范围内玩家增益效果）**。
- **验证标准**：集成测试覆盖铁砧改名+附魔书合并、酿造台完整炼出迅捷药水、切石机切台阶、锻造台钻石甲升级下界合金甲、潜影盒破坏保留内部物品、末影箱跨箱共享与持久化。

---

### Step 10（8.5c）：真实 `ExperienceOrb` 经验球实体与经验修补（`Mending`）

- **目标**：替换直接修改数值的经验发放，还原原版经验球掉落、合并、吸附与 `Mending` 修补体验。
- **变更文件**：
  - 修改 [`src/entity/mod.rs`](../src/entity/mod.rs)（新增 `EntityKind::ExperienceOrb`）
  - 新增 `src/server/level/xp_orb.rs`，挂载于 [`src/server/level/mod.rs`](../src/server/level/mod.rs)
  - 修改 [`src/server/level/effects.rs`](../src/server/level/effects.rs)、[`src/server/level/combat.rs`](../src/server/level/combat.rs)、[`src/server/level/world_sim/mining.rs`](../src/server/level/world_sim/mining.rs)
- **核心设计**：
  - 按原版拆分算法将大额经验拆分为若干 `ExperienceOrb` 实体，通过 `AddEntity (1)`（`minecraft:experience_orb`）生成，带重力弹跳与 6000 ticks 消失计时；
  - 玩家位于 `8.0` 格内时经验球产生向玩家加速的吸附速度；接触后（冷却 `2 ticks`）优先检索穿戴或手持带 `minecraft:mending` 且已受损的装备，按 `1 XP = 2 耐久` 修补，剩余经验计入玩家经验条并下发 `SetExperience (105)` + 叮当音效；
  - 挖煤矿/钻石/红石/青金石/石英矿（无精准采集）、击杀生物、熔炉取物、繁殖动物与钓鱼全部改为生成真实 `ExperienceOrb`。
- **验证标准**：集成测试验证挖矿/杀怪生成 `experience_orb` 实体、靠近吸附自动修补带 `Mending` 的受损镐子并将余量计入玩家等级。

---

### Step 11（8.6）：村民交易、载具驯服与生物/战斗物品扩充

- **目标**：补齐长期生存中最具沉浸感的村民经济、交通出行与中后期战斗生态。
- **变更文件**：
  - 新增 `src/server/level/villager.rs`、`src/server/level/vehicle.rs`
  - 修改 [`src/entity/mod.rs`](../src/entity/mod.rs)、[`src/entity/ai.rs`](../src/entity/ai.rs)、[`src/server/level/mob_ai.rs`](../src/server/level/mob_ai.rs)、[`src/server/level/combat.rs`](../src/server/level/combat.rs)、[`src/server/connection.rs`](../src/server/connection.rs)
- **核心设计**：
  - **村民交易（`MerchantMenu`）**：右键非失业村民发送 `OpenScreen (minecraft:merchant)` + `ClientboundMerchantOffersPacket (53)`；响应 `ServerboundSelectTrade (52)` 自动匹配输入槽并允许交易结算，递增交易次数（上限锁单、每日工作站补货）与村民等级解锁新交易项；
  - **基础载具与驯服**：
    - 船（`boat`）与矿车（`minecart`，沿铁轨自动导向与充能铁轨加速）、马匹骑乘：右键上车广播 `ClientboundSetPassengersPacket (109)`，接入 `ServerboundMoveVehicle (34)` / `ServerboundPaddleBoat (35)`，按 `SHIFT` 下车；
    - 狼（骨头驯服、攻击主人目标）与猫（生鱼驯服、驱赶苦力怕）右键切换坐下/跟随；
  - **生物与战斗物品补完**：
    - 烈焰人改发真实 `small_fireball`（点燃目标与方块）、新增恶魂（`large_fireball` 可被玩家近战击回）、凋灵骷髅（凋零效果）、岩浆怪、铁傀儡（保护村民）、溺尸、守卫者、幻翼；
    - 补齐**牛奶桶**（饮用清空全部状态效果）、**不死图腾**（主/副手致死时抵消死亡、回复 1 血+再生/抗火/伤害吸收并播发 `EntityEvent(35)`）、**盾牌正前方 180° 扇形格挡判定**、**弩**（蓄力装填/发射）与**三叉戟**（投掷物理与忠诚返回）。
- **验证标准**：集成测试验证村民交易扣除绿宝石产出物品、乘船收到 `SetPassengers (109)` 且划船移动同步、手持图腾免死触发 `EntityEvent(35)`、饮用牛奶桶清空药水效果。

---

### Step 12（全链路验收）：Phase 8 综合回归与 MC 26.3 字节码互操作测试

- **目标**：端到端验证全部新增玩法协议包、实体元数据与生存机制在真实 MC 26.3 客户端零解码异常。
- **变更文件**：
  - 新增 `tests/phase8_gameplay_smoke.rs`
  - 修改 [`tools/vanilla-client-test/VanillaHeadlessClient.java`](../tools/vanilla-client-test/VanillaHeadlessClient.java)、[`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs)
- **核心设计**：
  - `tests/phase8_gameplay_smoke.rs` 全量回归 Step 1 – Step 11 的生存闭环；
  - `VanillaHeadlessClient.java` 新增 `"phase8_gameplay"` 场景，验证真实 MC 26.3 `StreamCodec` 无损解码：`MerchantOffers (53)`、`SetPassengers (109)`、`MoveVehicle (58)`、`AddEntity(experience_orb)`、`EntityEvent(35)`、铁砧/酿造台/切石机/锻造台 `OpenScreen` + `ContainerSetData`、`DATA_AIR_SUPPLY_ID` / `SLEEPING_POS_ID` / `FLAG_FALL_FLYING` 及天气 `GameEvent`，断言 `packetErrors == 0`。
- **验证标准**：`cargo test --all-targets` 与全部 Java 互操作测试 100% 通过。

---

## 4. 依赖关系与执行顺序

```mermaid
flowchart TD
    S1["Step 1: 环境接触伤害引擎 (溺水/岩浆/虚空/窒息)"] --> S2["Step 2: 床睡觉/重生点/重生锚 + 鞘翅修正"]
    S3["Step 3: 方块交互与工具注册表 (门/桶/打火石/耕地)"] --> S4["Step 4: Random Tick 随机刻 + 重力方块"]
    S1 --> S5["Step 5: 自然天气周期、雷击与钓鱼"]
    S4 --> S5
    S3 --> S6["Step 6: 流体回退干涸、level=8 瀑布与水流推力"]
    S6 --> S7["Step 7: 红石 3D 爬坡、强弱充能、活塞/比较器/TNT"]
    S8["Step 8: 拖拽/双击容器点击 + 合成返空桶 + 饥饿联动"] --> S9["Step 9: 铁砧/酿造台/切石机/锻造台/砂轮/末影箱/信标"]
    S9 --> S10["Step 10: 真实 ExperienceOrb 经验球与 Mending 修补"]
    S10 --> S11["Step 11: 村民交易、载具驯服与生物/战斗物品扩充"]
    S2 --> S12["Step 12: phase8_gameplay_smoke 与 MC 26.3 互操作验收"]
    S5 --> S12
    S7 --> S12
    S11 --> S12
```
