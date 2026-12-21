# Phase 5 可执行实施计划：协议表现层补全与完整生存玩法闭环

本文档是 [`docs/ROADMAP.md`](ROADMAP.md) 中 **Phase 5** 的工程级可执行蓝图，严格对齐工作区内 **Paper `26.3`（Protocol `777`、World DataVersion `5023`）** 真实源码与编译期数据生成架构。

---

## 1. 架构约束与执行准则

1. **零猜测协议契约**：所有新增 Packet ID 均以 [`assets/generated/packets.json`](../assets/generated/packets.json) 为准，字节布局严格对齐 `Paper/paper-server/src/minecraft/java/net/minecraft/network/protocol/game/` 下的 MC 26.3 `StreamCodec`。
2. **数据表全部编译期生成**：延续 [`tools/BlockLightDump.java`](../tools/BlockLightDump.java) + [`build.rs`](../build.rs) 范式，严禁手写上千个物品堆叠上限、耐久、燃料时间、挖掘速度或方块硬度常量。
3. **安全与无锁主循环**：保持 `unsafe_code = "forbid"`；所有容器会话、挖掘状态、战斗冷却、熔炉烧炼均在 `ServerLevel` 20 TPS 单写者循环内无锁推进。
4. **原子提交推进**：全阶段拆分为 **10 个原子执行步骤（Step 1 – Step 10）**。每个 Step 完成后必须同时满足：
   - `cargo fmt --all -- --check`
   - `cargo clippy --all-targets -- -D warnings`
   - `cargo test --all-targets`

---

## 2. MC 26.3（Protocol 777）关键协议陷阱与新增包清单

> [!WARNING]
> 经核对 `Paper` 26.3 源码，以下 **4 处协议变更** 与旧版（1.20 / 1.21 早期）不兼容，实现时必须严格遵守：
> 1. **`ItemStack` 双模编解码**：服务端下发使用 `OPTIONAL_STREAM_CODEC`（组件值直接连续编码）；而客户端上发的 [`ServerboundSetCreativeModeSlotPacket` (`id = 57`)](../src/protocol/packets.rs) 使用 `OPTIONAL_UNTRUSTED_STREAM_CODEC`（`DataComponentPatch.DELIMITED_STREAM_CODEC`），**每个组件值前均带有 `VarInt` 字节长度前缀**——遇到尚未建模的冷门组件可直接按长度跳过，严禁按无长度格式硬解导致粘包断连。
> 2. **实体元数据继承树插入 `Avatar` 层**：MC 26.3 中 `Player` 继承链变为 `Entity (0..=7) -> LivingEntity (8..=14) -> Avatar (15..=16) -> Player (17..=20)`，`MAIN_HAND`（索引 `15`，`HUMANOID_ARM`）与 `PLAYER_MODE_CUSTOMISATION`（索引 `16`，`BYTE`）位于 `Avatar` 层；`ItemEntity` 的物品栈 `DATA_ITEM` 位于索引 `8`（`ITEM_STACK` 序列化器 ID `7`）。
> 3. **挥手包彻底拆分**：`ClientboundAnimatePacket` (`id = 2`) 在 26.3 仅保留 `0 = WAKE_UP`、`1 = CRITICAL_HIT`、`2 = MAGIC_CRITICAL_HIT`；玩家挥手输入改为无包体的 `ServerboundPunchPacket` (`id = 46`)，广播挥手改为 `ClientboundSwingAnimationPacket` (`id = 123`，携带 `entity_id + hand + SwingAnimation`)。
> 4. **潜行（Shift）输入迁移**：`ServerboundPlayerCommandPacket` (`id = 42`) 不再包含潜行动作；潜行状态由 `ServerboundPlayerInputPacket` (`id = 43`) 的单字节位掩码（`0x20 = shift`、`0x40 = sprint`）实时上报，同时驱动 `Pose::Crouching` 与「潜行右键容器方块直接放块而非开 GUI」判定。

### 2.1 Serverbound 新增/扩展数据包（Play 状态）

| Packet ID | 协议标识符 | 用途与精确字段布局 | 所属步骤 |
| :---: | :--- | :--- | :---: |
| `17` | `minecraft:container_button_click` | `container_id: VarInt`, `button_id: VarInt`（附魔台词条点击） | Step 10 |
| `18` | `minecraft:container_click` | 扩展 [`ServerboundContainerClick`](../src/protocol/packets.rs) 支持非 `0` `container_id` | Step 5 |
| `19` | `minecraft:container_close` | `container_id: VarInt`（关闭当前打开容器并归还悬浮物品） | Step 5 |
| `26` | `minecraft:interact` | `entity_id: VarInt`, `action: Enum`（右键实体交互） | Step 6 |
| `39` | `minecraft:place_recipe` | `container_id: VarInt`, `recipe_display_id: VarInt`, `use_max_items: bool` | Step 5 |
| `40` | `minecraft:player_abilities` | `flags: u8`（`0x02 = is_flying` 切换创造/旁观飞行状态） | Step 4 |
| `41` | `minecraft:player_action` | 扩展支持 MC 26.3 新枚举：`0/1/2/3`（开始/转向/中止/完成挖掘）、`4/5`（整组/单个丢弃）、`6`（松开使用物品）、`7`（主副手交换 `F` 键）、`8`（刺击） | Step 7 / 9 |
| `42` | `minecraft:player_command` | `id: VarInt`, `action: VarInt (0..=6)`, `data: VarInt`（疾跑启停 `1/2`、滑翔 `6`） | Step 3 |
| `43` | `minecraft:player_input` | `flags: u8`（`0x01=前, 0x02=后, 0x04=左, 0x08=右, 0x10=跳, 0x20=潜行, 0x40=疾跑`） | Step 3 / 5 |
| `46` | `minecraft:punch` | 空包体（0 字节，客户端左键挥手触发） | Step 4 |
| `62` | `minecraft:sign_update` | `pos: BlockPos`, `is_front_text: bool`, `lines: [String(384); 4]` | Step 6 |
| `66` | `minecraft:use_item_on` | 将已有 `hand`, `click_x/y/z`, `inside` 完整透传至 `LevelAction` | Step 5 / 8 |
| `67` | `minecraft:use_item` | `hand: VarInt`, `sequence: VarInt`, `y_rot: f32`, `x_rot: f32`（吃食物/举盾/拉弓/投掷） | Step 9 / 10 |

### 2.2 Clientbound 新增数据包（Play 状态）

| Packet ID | 协议标识符 | 用途与精确字段布局 | 所属步骤 |
| :---: | :--- | :--- | :---: |
| `2` | `minecraft:animate` | `entity_id: VarInt`, `action: u8`（`1 = 暴击星花`, `2 = 附魔暴击`） | Step 4 / 9 |
| `5` | `minecraft:block_destruction` | `breaker_id: VarInt`, `pos: BlockPos`, `progress: u8 (0..=9, 255=清除)` | Step 7 |
| `6` | `minecraft:block_entity_data` | `pos: BlockPos`, `block_entity_type: VarInt`, `nbt: NetworkNbt`（告示牌等同步） | Step 6 |
| `7` | `minecraft:block_event` | `pos: BlockPos`, `b0: u8`, `b1: u8`, `block_id: VarInt`（箱子盖开合人数、活塞动画） | Step 6 / 8 |
| `17` | `minecraft:container_close` | `container_id: VarInt`（方块被破坏时强制关闭客户端 GUI） | Step 5 |
| `19` | `minecraft:container_set_data` | `container_id: VarInt`, `property_id: i16`, `value: i16`（熔炉进度条、附魔台线索） | Step 6 / 10 |
| `25` | `minecraft:damage_event` | `entity_id: VarInt`, `source_type_id: VarInt`, `cause_id: VarInt+1`, `direct_id: VarInt+1`, `pos: Option<Vec3>` | Step 4 |
| `34` | `minecraft:entity_event` | `entity_id: i32`, `status: u8`（`9 = 进食完成`, `29 = 盾牌格挡`, `30 = 盾牌破防`） | Step 9 |
| `43` | `minecraft:hurt_animation` | `entity_id: VarInt`, `yaw: f32`（受击泛红倾斜动画） | Step 4 |
| `47` | `minecraft:level_event` | `type: i32`, `pos: BlockPos`, `data: i32`, `global: bool`（`2001 = 碎块粒子与音效`） | Step 4 / 7 |
| `60` | `minecraft:open_screen` | `container_id: VarInt`, `menu_type: VarInt`, `title: NetworkNbtComponent` | Step 5 |
| `61` | `minecraft:open_sign_editor` | `pos: BlockPos`, `is_front_text: bool` | Step 6 |
| `65` | `minecraft:player_abilities` | `flags: u8 (0x01=无敌,0x02=飞行中,0x04=可飞,0x08=创造)`, `fly_speed: f32`, `walk_speed: f32` | Step 4 |
| `79` | `minecraft:remove_mob_effect` | `entity_id: VarInt`, `effect_id: VarInt` | Step 10 |
| `101` | `minecraft:set_entity_data` | `entity_id: VarInt`, `[index: u8, serializer_id: VarInt, payload]*`, `0xFF` 结尾 | Step 3 |
| `104` | `minecraft:set_equipment` | `entity_id: VarInt`, `[(slot | 0x80_if_more): u8, stack: ItemStack]+` | Step 3 |
| `105` | `minecraft:set_experience` | `progress: f32 (0..1)`, `total_xp: VarInt`, `level: VarInt` | Step 10 |
| `119` | `minecraft:sound` | `sound_id: VarInt+1`, `source: VarInt`, `x*8: i32`, `y*8: i32`, `z*8: i32`, `vol: f32`, `pitch: f32`, `seed: i64` | Step 4 |
| `123` | `minecraft:swing_animation` | `entity_id: VarInt`, `hand: VarInt`, `anim_type: VarInt (1=WHACK)`, `duration: VarInt (6)` | Step 4 |
| `135` | `minecraft:update_mob_effect` | `entity_id: VarInt`, `effect_id: VarInt`, `amplifier: VarInt`, `duration: VarInt`, `flags: u8` | Step 10 |

---

## 3. 十步原子执行计划（Step 1 – Step 10）

### Step 1（5.1a）：游戏属性表自动导出与 `build.rs` 静态表生成

- **目标**：一次性从 `Paper` 26.3 导出物品组件默认值、方块挖掘属性及协议子注册表 ID，编译为 `$OUT_DIR/gameplay_properties.rs` 零运行时开销静态表。
- **变更文件**：
  - 新增 `tools/GameplayPropertiesDump.java`（参考 [`tools/BlockLightDump.java`](../tools/BlockLightDump.java) 调用 `Bootstrap.bootStrap()`）
  - 新增 `assets/generated/gameplay_properties.json`
  - 修改 [`build.rs`](../build.rs)：新增 `gen_gameplay_properties()`
  - 新增 `src/core/gameplay_tables.rs`，并在 [`src/core/mod.rs`](../src/core/mod.rs) 暴露 `GameplayTables::global()`
- **导出数据字段**：
  1. **协议子注册表顺序表**（`&[&str]`）：`data_component_types`、`menus`（如 `generic_9x3 = 2`, `crafting = 12`, `enchantment = 13`, `furnace = 14`）、`block_entity_types`（如 `sign`, `chest`, `furnace`）、`mob_effects`、`sound_events`、`enchantments`（同步自 `SYNCHRONIZED_REGISTRIES`）。
  2. **每物品默认属性（按 `item_id: 0..1658` 索引的紧凑 `ItemProps` 数组）**：
     - `max_stack_size: u8`、`max_damage: u16`、`fuel_ticks: u16`（读取 `DataComponents.COOKING_FUEL`）
     - `attack_damage: f32`、`attack_speed: f32`、`armor: f32`、`armor_toughness: f32`（读取 `DataComponents.ATTRIBUTE_MODIFIERS` 默认基值修正）
     - `equip_slot: u8`（读取 `DataComponents.EQUIPPABLE`，`0xFF` 表示不可穿戴）
     - `nutrition: u8`、`saturation: f32`、`eat_ticks: u16`（读取 `DataComponents.FOOD` 与 `DataComponents.CONSUMABLE`）
     - `tool_rules: &'static [ToolRule]`（读取 `DataComponents.TOOL`：默认挖掘速度、每次破坏耐久消耗、匹配的方块/标签及 `correct_for_drops`）
  3. **每方块状态挖掘属性（按 `state_id: 0..TOTAL_BLOCK_STATES` 索引）**：
     - `destroy_speed: f32`（`state.destroySpeed`，基岩为 `-1.0`）
     - `requires_correct_tool: bool`（`state.requiresCorrectToolForDrops()`）
- **验证标准**：单元测试断言 `diamond_pickaxe`（`max_stack=1, max_damage=1561, attack_damage>1.0`）、`coal`（`fuel_ticks=1600`）、`cooked_beef`（`nutrition=8, eat_ticks=32`）、`obsidian`（`destroy_speed=50.0, requires_correct_tool=true`）、`bedrock`（`destroy_speed=-1.0`）精确匹配原版。

---

### Step 2（5.1b）：`ItemComponents` 扩充与 MC 26.3 双模 `DataComponentPatch` 编解码

- **目标**：让物品栈支持真实堆叠上限、耐久损耗、自定义名称、附魔与药水组件在网络和 Anvil NBT 间无损流转。
- **变更文件**：
  - 修改 [`src/entity/item.rs`](../src/entity/item.rs)
  - 修改 [`src/entity/inventory.rs`](../src/entity/inventory.rs)
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)
- **核心设计**：
  - 扩充 `ItemComponents`：
    ```rust
    pub struct ItemComponents {
        pub damage: Option<i32>,
        pub max_damage: Option<i32>,
        pub unbreakable: bool,
        pub custom_name: Option<String>,
        /// `(enchantment_registry_id, level)` sorted by id
        pub enchantments: Vec<(u16, u8)>,
        /// Optional primary potion / custom effect ID
        pub potion_id: Option<String>,
    }
    ```
  - `ItemStack::max_stack_size(&self) -> u8`：若 `max_damage > 0` 则返回 `1`，否则查 `GameplayTables::global().item_max_stack(self.item_id)`（替代全局硬编码 `64`，确保剑/镐/水桶/末影珍珠堆叠上限为 `1` 或 `16`）。
  - 实现双模网络编解码：
    - `encode_network` / `decode_network_trusted`：按 `BuiltInRegistries.DATA_COMPONENT_TYPE` 的精确 ID 编码 `minecraft:damage` (`VarInt`)、`minecraft:max_damage` (`VarInt`)、`minecraft:unbreakable` (空结构/`bool` 以 26.3 `TooltipDisplay` 拆分为准)、`minecraft:custom_name` (Network NBT Component)、`minecraft:enchantments` (`VarInt count + [(ench_id, level)]`)。
    - `decode_network_untrusted`（专供 `ServerboundSetCreativeModeSlot`）：先读 `component_type_id: VarInt`，再读 `byte_len: VarInt`，在 `byte_len` 子切片上解码已知组件；未知组件直接跳过 `byte_len` 字节，保证创造模式拿取任意复杂物品永不断连。
  - 同步扩展 `ItemComponents::to_nbt` / `from_nbt`，兼容玩家 `.dat` 与箱子 `.mca` 存取。
- **验证标准**：单测覆盖带磨损度 + 锋利 V + 自定义名称的钻石剑在 Trusted 网络流、Untrusted 长度前缀流、Anvil NBT 三种格式间的往返一致，以及未知组件在 Untrusted 流下的安全跳过测试。

---

### Step 3（5.2a）：`SynchedEntityData` 实体元数据框架、玩家姿态与装备同步

- **目标**：修复掉落物在客户端无物品模型问题，支持潜行/疾跑姿态以及他人可见的手持武器与护甲渲染。
- **变更文件**：
  - 新增 `src/protocol/entity_data.rs`
  - 修改 [`src/protocol/mod.rs`](../src/protocol/mod.rs)、[`src/protocol/packets.rs`](../src/protocol/packets.rs)
  - 修改 [`src/entity/mod.rs`](../src/entity/mod.rs)
  - 修改 [`src/server/connection.rs`](../src/server/connection.rs)、[`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/inventory.rs`](../src/server/level/inventory.rs)
- **核心设计**：
  - 定义 `EntityDataValue` 枚举覆盖核心 `EntityDataSerializers`：
    - `Byte(u8)` (id `0`)、`VarInt(i32)` (id `1`)、`Float(f32)` (id `3`)、`OptionalComponent(Option<String>)` (id `6`)、`ItemStack(ItemStack)` (id `7`)、`Boolean(bool)` (id `8`)、`Pose(u8)` (id `20`: `0=Standing, 1=FallFlying, 3=Swimming, 5=Crouching`)、`HumanoidArm(u8)` (id `42`)。
  - 严格绑定 MC 26.3 索引常量：
    - `Entity::DATA_SHARED_FLAGS = 0`、`Entity::DATA_POSE = 6`
    - `ItemEntity::DATA_ITEM = 8`
    - `LivingEntity::DATA_LIVING_FLAGS = 8`、`LivingEntity::DATA_HEALTH = 9`
    - `Avatar::DATA_MAIN_HAND = 15`、`Avatar::DATA_SKIN_PARTS = 16`（连接配置期从 `ClientInformation` 读取皮肤图层位并回写，使玩家披风与双层皮肤生效！）
  - 在 `spawn_item_entity` 及玩家进视野补发 `AddEntity` 后，立即紧跟发送 `ClientboundSetEntityDataPacket` (`id = 101`)。
  - 在 `connection.rs` 解码 `ServerboundPlayerInputPacket` (`id = 43`) 与 `ServerboundPlayerCommandPacket` (`id = 42`)，在 `PlayerData` 记录 `sneaking: bool`、`sprinting: bool`，状态翻转时向视野内玩家广播 `SetEntityData(FLAGS + POSE)`。
  - 实现 `ClientboundSetEquipmentPacket` (`id = 104`)：当玩家切换快捷栏、点击容器修改主手/副手（槽位 `45`）/护甲栏（槽位 `5..=8`）或新玩家进入视野时，广播 6 槽位（`0=MainHand, 1=OffHand, 2=Feet, 3=Legs, 4=Chest, 5=Head`）装备列表。
- **验证标准**：集成测试验证丢出物品时客户端收到 `AddEntity` + `SetEntityData(index=8, serializer=7, stack)`；玩家按下潜行和穿戴钻石胸甲时旁观玩家收到对应的 `SetEntityData(Pose=5)` 与 `SetEquipment`。

---

### Step 4（5.2b）：玩家飞行能力（`PlayerAbilities`）、挥手与受击视听反馈

- **目标**：让创造/旁观模式可正常双击空格起飞，补齐挥手、受击泛红与碎块粒子音效反馈。
- **变更文件**：
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)
  - 修改 [`src/server/connection.rs`](../src/server/connection.rs)、[`src/server/command.rs`](../src/server/command.rs)
  - 修改 [`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/combat.rs`](../src/server/level/combat.rs)、[`src/server/level/world_sim.rs`](../src/server/level/world_sim.rs)
- **核心设计**：
  - **飞行能力同步**：根据 `GameMode` 计算能力掩码（`Creative`: `0x01 | 0x04 | 0x08`；`Spectator`: `0x01 | 0x02 | 0x04`；`Survival/Adventure`: `0x00`），在登录进入 `Play`、跨维度 `Respawn` 及 `/gamemode` 切换时下发 `ClientboundPlayerAbilitiesPacket` (`id = 65`, `fly_speed = 0.05, walk_speed = 0.1`)；接收 `ServerboundPlayerAbilitiesPacket` (`id = 40`) 更新 `PlayerData.flying`（飞行中免除摔落伤害累计）。
  - **挥手同步**：接收 `ServerboundPunchPacket` (`id = 46`)，向同区块视野内其他玩家广播 `ClientboundSwingAnimationPacket` (`id = 123`, `MainHand`, `WHACK`, `duration = 6`)。
  - **战斗与破坏反馈**：`ServerLevel::hurt` 扣血成功时向视野内广播 `ClientboundHurtAnimationPacket` (`id = 43`) 与 `ClientboundDamageEventPacket` (`id = 25`)；方块破坏成功时向周围玩家广播 `ClientboundLevelEventPacket` (`id = 47`, `event = 2001`, `data = previous_block_state_id`)。
- **验证标准**：创造模式登录即收到 `can_fly = true` 且飞行落地不扣血；攻击实体触发 `HurtAnimation` 包；破坏方块触发 `LevelEvent(2001)`。

---

### Step 5（5.3a）：玩家 2×2 合成、通用 `Menu` 容器窗口框架与工作台（3×3）

- **目标**：解除 [`inventory.rs`](../src/server/level/inventory.rs) 仅支持 `container_id == 0` 的限制，打通背包 2×2 合成、工作台 3×3 合成与配方书一键填充。
- **变更文件**：
  - 新增 `src/entity/menu.rs`
  - 修改 [`src/entity/inventory.rs`](../src/entity/inventory.rs)、[`src/entity/mod.rs`](../src/entity/mod.rs)
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)、[`src/server/connection.rs`](../src/server/connection.rs)
  - 修改 [`src/server/level/inventory.rs`](../src/server/level/inventory.rs)、[`src/server/level/world_sim.rs`](../src/server/level/world_sim.rs)
  - 修改 [`src/api/events.rs`](../src/api/events.rs)：新增 `InventoryOpenEvent`、`InventoryCloseEvent`、`CraftItemEvent`
- **核心设计**：
  - 在 `PlayerData` 增加 `next_container_id: u8`（`1..=100` 循环递增）与 `open_menu: Option<OpenMenu>`：
    ```rust
    pub enum OpenMenuKind {
        CraftingTable { pos: BlockPos, grid: [ItemStack; 9], result: ItemStack },
        Chest { pos: BlockPos, double_partner: Option<BlockPos> },
        Furnace { pos: BlockPos, menu_type_id: u32, recipe_kind: &'static str },
        Enchanting { pos: BlockPos, lapis_and_item: [ItemStack; 2], seed: i32, costs: [i16; 3] },
    }
    ```
  - **合成槽实时求值**：
    - 玩家自身背包（`container_id = 0`）：每次点击修改槽位 `1..=4` 后，调用 `RecipeRegistry::match_crafting(2, 2, ...)` 更新输出槽 `0`；点击槽位 `0` 取走产物时（含 `Shift + 左键` `QUICK_MOVE` 批量合成），自动扣减输入槽各 `1` 个材料并派发 `CraftItemEvent`。
    - 工作台（`MenuType::CRAFTING = 12`）：槽位 `0` 为输出、`1..=9` 为 3×3 网格、`10..=45` 映射至玩家背包 `9..=44`；关闭窗口（`ServerboundContainerClose` `id = 19` 或玩家断线/工作台被挖掉）时将 `grid` 内残留物品自动塞回背包或作为 `ItemEntity` 吐出。
  - **右键方块路由分流**（`handle_use_item_on`）：当 `!player.sneaking` 且目标方块为 `crafting_table` / `chest` / `furnace` / `blast_furnace` / `smoker` / `enchanting_table` / `sign` 时，优先进入方块交互打开 GUI，不再误触手中方块放置。
  - **配方书填充**：处理 `ServerboundPlaceRecipePacket` (`id = 39`)，从玩家背包归集匹配配方所需原料至 2×2 或 3×3 网格。
- **验证标准**：集成测试覆盖「原木 -> 2×2 合成 4 个木板 -> 合成工作台 -> 放置并右键打开工作台 (`OpenScreen`) -> 3×3 合成木镐 -> 关闭窗口」完整数据包交互流。

---

### Step 6（5.3b）：箱子多玩家共享视图、熔炉 20 TPS 烧炼循环与告示牌编辑

- **目标**：激活 [`src/world/block_entity.rs`](../src/world/block_entity.rs) 中已持久化的 `Chest`、`Furnace`、`Sign` 运行时交互与 Tick 逻辑。
- **变更文件**：
  - 修改 [`src/world/block_entity.rs`](../src/world/block_entity.rs)、[`src/world/chunk.rs`](../src/world/chunk.rs)
  - 新增 `src/server/level/block_entities.rs`（挂载于 `src/server/level/mod.rs`）
  - 修改 [`src/server/level/inventory.rs`](../src/server/level/inventory.rs)、[`src/protocol/packets.rs`](../src/protocol/packets.rs)
- **核心设计**：
  - **箱子（`MenuType::GENERIC_9x3 = 2` / 大箱子 `GENERIC_9x6 = 5`）**：
    - 点击槽位 `0..27`（或 `0..54`）直接读写对应区块 `Chunk::block_entity_mut(pos)` 中的 `BlockEntity::Chest` 并标记 `chunk.dirty = true`。
    - 查找所有 `open_menu` 指向同一 `pos` 的在线玩家实时广播 `ContainerSetSlot`；打开/关闭时统计观测人数并广播 `ClientboundBlockEventPacket` (`id = 7`, `b0 = 1, b1 = viewer_count`) 驱动客户端箱盖开合动画；破坏箱子方块时强制向观测者发 `ClientboundContainerClose` 并全量掉落内部物品。
  - **熔炉 / 高炉 / 烟熏炉（`MenuType = 14 / 10 / 22`）**：
    - 在 `ServerLevel` 维护活跃熔炉索引 `active_furnaces: HashSet<(String, BlockPos)>`（区块加载含燃烧/待烧物品的熔炉或玩家放入物品时注册，燃料耗尽且无配方时自动移出，**零全图空扫开销**）。
    - 每 Tick 推进：查询 `GameplayTables::global().item_fuel_ticks(fuel.item_id)` 与 `RecipeRegistry::match_smelting(recipe_kind, input)`；状态 `lit` 在 `false <-> true` 切换时通过 `BlockStateTable` 更新方块 `lit` 属性并自动触发 `relight_around` 动态点亮/熄灭周围方块光；向正在打开该熔炉的玩家下发 `ClientboundContainerSetDataPacket` (`id = 19`, 属性 `0..=3` 驱动火焰与箭头进度条)。
  - **告示牌（Sign）**：
    - 放置告示牌（或空手非潜行右键未上蜡告示牌）时下发 `ClientboundOpenSignEditorPacket` (`id = 61`)；接收 `ServerboundSignUpdatePacket` (`id = 62`) 写入 `BlockEntity::Sign` 前/背面四行文本，并通过 `ClientboundBlockEntityDataPacket` (`id = 6`) 广播给区块视野内玩家；同时补齐 `Chunk::encode_chunk_with_light_packet` 中的 `block_entities` 网络列表编码，使新加载区块直接显示告示牌文字。
- **验证标准**：双玩家同时打开同一箱子一方放入钻石另一方立即收到 `ContainerSetSlot`；熔炉放入生铁与煤炭经过 200 Ticks 产出铁锭且期间 `lit=true` 发出亮度 13 方块光；告示牌写字重进服仍正常显示。

---

### Step 7（5.4a）：生存挖掘进度校验、工具等级掉落与工具耐久消耗

- **目标**：将生存挖掘从「点击即瞬破」升级为原版硬度/工具速度计时、裂纹同步、采集等级门槛与附魔（效率/精准采集/时运/耐久）联动。
- **变更文件**：
  - 新增 `src/entity/mining.rs`
  - 修改 [`src/world/loot_table.rs`](../src/world/loot_table.rs)
  - 修改 [`src/server/level/world_sim.rs`](../src/server/level/world_sim.rs)、[`src/protocol/packets.rs`](../src/protocol/packets.rs)
- **核心设计**：
  - **原版单 Tick 破坏增量公式**（`calc_destroy_progress`）：
    - 若 `destroy_speed < 0.0`（基岩）返回 `0.0`。
    - 读取手持物品 `ToolRule` 匹配速度 `speed`（默认空手 `1.0`）+ 效率附魔修正 `level^2 + 1` + 急迫/挖掘疲劳效果修正 + 离地 (`!on_ground => * 0.2`) / 水下惩罚。
    - `divisor = if can_harvest { 30.0 } else { 100.0 }`，单 Tick 增量 `delta = speed / destroy_speed / divisor`。
  - **三阶段 `PlayerAction` 状态机**：
    - `START_DESTROY_BLOCK (0)`：创造模式直接破坏；生存模式若 `delta >= 1.0`（瞬间挖掘，如剪刀剪树叶/效率五金镐）直接破坏，否则记录 `PlayerData.mining = Some(MiningSession { pos, start_tick })`。
    - Tick 推进期：按经过 Tick 数计算 `0..=9` 裂纹等级，等级变化时向周围玩家广播 `ClientboundBlockDestructionPacket` (`id = 5`)。
    - `ABORT_DESTROY_BLOCK (1)`：清除 `mining` 会话并广播裂纹 `255`。
    - `STOP_DESTROY_BLOCK (2)`：校验累计进度 `>= 0.7`（留 `30%` 网络抖动容差，不达标则拒绝破坏并回滚 `BlockUpdate`）；达标则清除方块，仅当 `can_harvest` 为真时调用 `LootTableRegistry::roll_block_drop_with_tool(block, tool, seed)`（支持精准采集返回原方块、时运增加矿石掉落次数），并扣减工具耐久（支持 `Unbreaking` 耐久附魔概率免损，耗尽时清除物品栈并播放破损音效）。
- **验证标准**：空手挖石头耗时达标且不掉落圆石；木镐挖石头掉落圆石且损耗 1 点耐久，木镐挖钻石矿不掉落钻石；铁镐（含时运 III / 精准采集）掉落符合战利品表分支；生存模式无法破坏基岩。

---

### Step 8（5.4b）：上下文方块放置（`BlockPlacementContext`）与全维度流体/红石进阶

- **目标**：依托 [`BlockStateTable`](../src/core/block_states.rs) 实现精准朝向/形态放置，打通全维度计划刻与进阶红石/流体规则。
- **变更文件**：
  - 新增 `src/world/placement.rs`
  - 修改 [`src/world/redstone.rs`](../src/world/redstone.rs)、[`src/world/ticks.rs`](../src/world/ticks.rs)
  - 修改 [`src/server/connection.rs`](../src/server/connection.rs)、[`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/world_sim.rs`](../src/server/level/world_sim.rs)
- **核心设计**：
  - **`resolve_placement_state` 状态求解器**（基于 `BlockStateTable::global()`）：
    - **轴向方块（原木/石英柱等含 `axis` 属性）**：按点击面 `Direction` 映射 `axis = x | y | z`。
    - **水平朝向方块（熔炉/箱子/楼梯/中继器/比较器/梯子）**：根据玩家 `yaw` 计算水平朝向（熔炉/箱子取反朝向玩家，楼梯取正向）；箱子旁存在同向单箱时自动配对为 `type = left / right` 大箱子。
    - **半砖（含 `type = bottom | top | double`）**：点击方块上半部（`click_y > 0.5`）或顶面向下放为 `top`，下半部为 `bottom`；对已有半砖补放同种半砖合并为 `type = double`。
    - **楼梯（`half` + `shape`）**：结合 `click_y` 决定正放/倒放，并扫描前后邻接楼梯自动折角（`inner_left/right`、`outer_left/right`）。
    - **双格方块（门 `half=lower|upper`、床 `part=foot|head`）与含水（`waterlogged`）**：放置时校验第二格为空气/可替换流体并原子写入两格，破坏任一格时联动清除配对格；在水中放置含 `waterlogged` 属性方块时自动设为 `waterlogged=true`。
    - 生存模式放置成功后自动扣减对应手持槽位 `1` 个物品（支持副手 `OffHand` 放置与 `F` 键 `SWAP_ITEM_WITH_OFFHAND`）。
  - **全维度 `LevelTicks` 与流体/红石扩展**：
    - 将 `ServerLevel.ticks` 改为 `HashMap<String, LevelTicks>` 按维度独立调度，彻底移除 `dim_id == DIM_OVERWORLD` 限制（下界岩浆流动倍速 `10 ticks`、下界放水桶直接汽化粒子）。
    - 流体引入 `level=0..15` 状态属性衰减（水水平传播 7 格、主世界岩浆 3 格/下界 7 格）、两水源相邻再生无限水、水与岩浆交汇生成石头/圆石/黑曜石。
    - 红石扩展：拉杆/按钮点击翻转 `powered` 属性并重算邻域、红石火把依附块充能熄灭反相、红石中继器 `delay=1..4` 计划刻单向放大、漏斗每 `8 ticks` 从上方容器/`ItemEntity` 抽入并向指向容器推送 `1` 个物品。
- **验证标准**：放置橡木原木/楼梯/双层石台阶/木门均生成精确非默认 `BlockState` ID；下界岩浆可正常流动；拉杆 -> 中继器 -> 红石灯链路按档位延迟点亮；漏斗自动将上方箱子物品传入下方熔炉输入槽。

---

### Step 9（5.5a）：原版战斗公式、护甲/盾牌格挡与饥饿进食循环

- **目标**：替换固定 `1.0` 伤害为完整 MC 26.3 属性战斗系统，接通饥饿消耗、进食与自然回血。
- **变更文件**：
  - 新增 `src/entity/combat.rs`、`src/entity/hunger.rs`
  - 修改 [`src/entity/mod.rs`](../src/entity/mod.rs)、[`src/server/level/combat.rs`](../src/server/level/combat.rs)、[`src/server/level/mod.rs`](../src/server/level/mod.rs)
- **核心设计**：
  - **近战伤害与冷却**：
    - 记录 `PlayerData.ticks_since_last_attack: u32`（每次挥手/切枪重置）；根据手持武器 `attack_speed` 计算蓄力系数 $s = \text{clamp}\left(\frac{t + 0.5}{20 / \text{attack\_speed}}, 0.0, 1.0\right)$。
    - 基础伤害乘数 $0.2 + 0.8 s^2$，附魔加成乘以 $s$；当 $s > 0.9$ 且玩家处于下落中（`!on_ground && fall_distance > 0.0 && !sprinting`）触发 **1.5× 暴击** 并广播 `Animate(CRITICAL_HIT)`；剑类武器蓄满横扫周围实体。
  - **护甲、韧性与盾牌减伤**：
    - 汇总穿戴槽位 `5..=8` 的总护甲 $A$ 与总韧性 $T$，套用原版公式：
      $$D' = D \cdot \left(1 - \frac{\min\left(20, \max\left(\frac{A}{5}, A - \frac{4D}{T + 8}\right)\right)}{25}\right)$$
    - 再叠加全身保护类附魔系数（EPF 上限 `20` -> 最高额外减免 `80%`）与抗性提升药水。
    - **举盾格挡**：手持盾牌收到 `ServerboundUseItemPacket` (`id = 67`) 进入 `using_item` 状态（同步 `LivingEntity::DATA_LIVING_FLAGS`），来自正前方 $180^\circ$ 扇区的近战/弹道伤害全额免除、损耗盾牌耐久并广播 `EntityEvent(29)`（斧类攻击触发破盾冷却 `CooldownPacket` `id = 22` + `EntityEvent(30)`）。
  - **饥饿与长按进食循环**：
    - 维护 `LivingStats.exhaustion: f32`（疾跑、跳跃、攻击、受伤、挖掘累加；每满 `4.0` 优先扣 `1.0` `saturation`，归零后扣 `1` 点 `food` 并同步 `SetHealth`）。
    - 自然回血：`food >= 18` 时每 `80 ticks`（饱和度充足且 `food == 20` 时每 `10 ticks`）回复 `1.0` 生命并增加疲劳度；`food == 0` 时每 `80 ticks` 饥饿扣血（普通难度停在 `1.0`）；`food <= 6` 时强制取消疾跑。
    - 长按进食：`UseItem` 启动 `using_ticks` 倒计时，达到 `GameplayTables::eat_ticks`（通常 `32 ticks`）且中途未松手（`RELEASE_USE_ITEM`）或切槽时，消耗 `1` 个食物，恢复 `nutrition` 与 `saturation`，下发 `EntityEvent(9)` 与打嗝音效。
- **验证标准**：铁剑蓄满暴击与未蓄力连点伤害严格符合公式；全套钻石甲较裸身减伤显著；长按 32 Ticks 吃牛排恢复 8 点饥饿度并触发自动回血。

---

### Step 10（5.5b）：经验/附魔台、弓箭/投射物物理与状态效果（`MobEffect`）

- **目标**：补齐生存中后期成长线（经验等级 + 附魔台）与远程战斗/药水 Buff 闭环。
- **变更文件**：
  - 新增 `src/entity/effect.rs`、`src/entity/projectile.rs`、`src/entity/enchant.rs`
  - 修改 [`src/entity/mod.rs`](../src/entity/mod.rs)、[`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/player_data.rs`](../src/server/level/player_data.rs)
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)
- **核心设计**：
  - **经验与附魔台（`MenuType::ENCHANTMENT = 13`）**：
    - 在 `PlayerData` 增加 `xp_level: i32`、`xp_progress: f32`、`total_xp: i32`、`xp_seed: i32`（持久化至玩家 `.dat` 的 `XpLevel`/`XpP`/`XpTotal`/`XpSeed`，挖矿/烧矿/击杀生物掉落经验并下发 `SetExperience` `id = 105`）。
    - 打开附魔台时扫描周围水平距离 2 格内无遮挡的 `minecraft:bookshelf` 数量（上限 `15`），由 `xp_seed` 确定性生成三档等级消耗与预览附魔线索（`ContainerSetData` 属性 `0..=9`）；接收 `ServerboundContainerButtonClickPacket` (`id = 17`, `button = 0..=2`) 扣除对应青金石与等级，写入 `ItemComponents.enchantments` 并刷新 `xp_seed`。
  - **远程投射物（`EntityKind::Projectile`）**：
    - 支持弓拉弦计时松手射箭（`Arrow`，初速正比于蓄力 `0..=20 ticks`，读取 `Power`/`Punch`/`Flame`/`Infinity` 附魔）、雪球、鸡蛋、末影珍珠（落地对射手施加瞬移 + 5 点摔落伤害）及喷溅药水。
    - 每 Tick 执行重力抛物线积分 + 线段对区块实心方块与实体 AABB 的射线求交（Ray-AABB intersection）。
  - **状态效果（`MobEffect`）系统**：
    - 在 `LivingStats` 维护 `effects: Vec<ActiveEffect>`（持久化至 `active_effects` NBT），每 Tick 递减 `duration`：
      - 周期触发型：`regeneration`（回血）、`poison`（扣血至 1.0）、`wither`（致死扣血）、`hunger`（加疲劳度）。
      - 属性修正型：`speed` / `slowness`、`haste` / `mining_fatigue`（联动 Step 7 挖掘速度）、`strength` / `weakness`（联动 Step 9 近战伤害）、`resistance` / `fire_resistance`。
    - 效果新增/刷新时下发 `ClientboundUpdateMobEffectPacket` (`id = 135`)，到期或喝牛奶时下发 `ClientboundRemoveMobEffectPacket` (`id = 79`)。
- **验证标准**：15 书架附魔台可消耗 3 级经验与 3 颗青金石为钻石镐附上最高 30 级附魔；拉满弓射出箭矢命中僵尸造成抛物线弹道伤害；饮用/赋予力量与生命恢复效果客户端右上角正常显示图标并按周期生效。

---

## 4. 全链路回归与验收测试矩阵

| 测试层级 | 目标文件 | 核心验收用例 |
| :--- | :--- | :--- |
| **编译期表校验** | `src/core/gameplay_tables.rs` | 校验全部 1,658 个物品与全部方块状态属性无越界，抽样校验工具、食物、燃料、护甲与硬度数值。 |
| **协议往返单测** | `src/protocol/packets.rs`, `src/protocol/entity_data.rs` | 新增 30+ 个数据包的 `encode -> decode` 逐字节往返测试，重点覆盖 `DataComponentPatch`（Trusted vs Untrusted 未知组件跳过）、`SynchedEntityData` `0xFF` 终结符与 `SetEquipment` `0x80` 续位掩码。 |
| **服务端集成测试** | [`tests/server_integration.rs`](../tests/server_integration.rs) | 1. 生存挖掘进度容差与工具等级掉落校验；<br>2. 2×2 / 工作台 3×3 合成、双人开同箱实时同步、熔炉 200 Ticks 烧铁全流程；<br>3. 上下文方块放置（楼梯/双层半砖/大箱子/双格门）与漏斗自动传物；<br>4. 武器蓄力暴击、钻石甲+盾牌格挡、长按进食回血、附魔台点击附魔与弓箭命中。 |
| **原版字节码互操作** | [`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs), [`tests/mca_interop.rs`](../tests/mca_interop.rs) | 1. 调用真实 MC 26.3 客户端 `StreamCodec` 解码 ZCraft 发出的含附魔/磨损 `ItemStack`、`ClientboundSetEntityDataPacket`、`ClientboundOpenScreenPacket`、`ClientboundBlockEntityDataPacket`，断言零 `DecoderException`；<br>2. 含附魔装备、药水效果、经验等级的玩家 `.dat` 与含箱子/熔炉/双面告示牌的 `.mca` 由原版 `26.3` 类加载回读零数据丢失。 |

---

## 5. 推荐执行顺序依赖图

```mermaid
flowchart TD
    S1["Step 1: Gameplay 静态表导出与 build.rs 生成"] --> S2["Step 2: ItemComponents 与双模 DataComponentPatch"]
    S2 --> S3["Step 3: SynchedEntityData 与装备/姿态同步"]
    S3 --> S4["Step 4: PlayerAbilities 飞行与挥手/受击视听包"]
    S2 --> S5["Step 5: 背包 2x2 合成、Menu 框架与工作台 GUI"]
    S5 --> S6["Step 6: 箱子共享、熔炉 20 TPS 烧炼与告示牌"]
    S2 --> S7["Step 7: 生存挖掘计时、工具等级掉落与耐久损耗"]
    S4 --> S7
    S5 --> S8["Step 8: 上下文方块放置与全维度流体/红石/漏斗"]
    S3 --> S9["Step 9: 原版战斗冷却、护甲盾牌与饥饿进食循环"]
    S4 --> S9
    S6 --> S10["Step 10: 经验附魔台、弓箭弹道与 MobEffect 状态效果"]
    S9 --> S10
```
