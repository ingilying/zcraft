# ZCraft 实体层迁移至 `hecs` ECS 工程执行方案

> **目标库版本**：`hecs = { version = "0.11", features = ["macros"] }`（参照 [docs.rs/hecs/latest/hecs/](https://docs.rs/hecs/latest/hecs/)）\
> **安全约束**：保持项目根级 `[lints.rust] unsafe_code = "forbid"`，业务代码零 `unsafe`\
> **架构边界**：保留现有 `DimensionActor` / `ServerCoordinator` / `TickChunkCache` / `SpatialEntityTracker` 多核底座，仅将各维度内部的实体存储与模拟数据模型由单体 `HashMap<EntityId, Entity>` 迁移至 `hecs::World`

---

## 1. 背景与现状量化审计

原版 MC `26.3` 在 [`assets/generated/registries.json`](../assets/generated/registries.json) 中共定义了 **161 种 `entity_types`**，包含大量跨继承分支的正交能力（如容器能力横跨玩家、村民、猪灵、箱船、箱子/漏斗矿车、驴/羊驼、悦灵；骑乘能力横跨船、矿车、马、猪、炽足兽、骆驼；还有 Display、ArmorStand、Brain/Memory、繁殖、驯服、拴绳等）。

对当前源码的实际清点暴露了两个结构性瓶颈：

1. **严重的内存膨胀与缓存失效**：
   - [`ItemStack`](../src/entity/item.rs) 将 `ItemComponents`（~250 B）直接内联；
   - [`Inventory`](../src/entity/inventory.rs) 内联 47 个 `ItemStack`（~11–12 KB）；
   - [`PlayerData`](../src/entity/mod.rs) 内联 `Inventory` + 27 格 `ender_items`（~20 KB）；
   - [`Entity`](../src/entity/mod.rs) 直接内联 `Option<PlayerData>` 及另外 7 个互斥 `Option<...Data>`，导致**每颗经验球、每支箭、每个掉落物与生物在哈希表中都占用 20+ KB**。
2. **物种专属字段持续污染公共结构**：
   - 仅支持 27 种 [`MobKind`](../src/entity/ai.rs) 时，[`MobData`](../src/entity/ai.rs) 已堆入 `creeper_*`、`sheared`、`bow_strafe_*`、`guardian_beam_ticks`、`villager_*`、`owner_uuid`、`sitting`、`leashed_to` 等高度稀疏的物种专属字段；继续向 161 种实体扩展将不可维护。

### 影响面精确统计

| 范围 | 涉及文件数 | `.entities` 引用数 | 核心热点文件 |
| :--- | :---: | :---: | :--- |
| `src/server/` | 33 | 483 | `mob_ai.rs` (65)、`player_state.rs` (46)、`combat.rs` (42)、`activation.rs` (33)、`inventory.rs` (28)、`level/mod.rs` (26)、`block_entities/containers.rs` (23)、`projectiles.rs` (17)、`world_sim/placement.rs` (16)、`workstations.rs` (16)、`mining.rs` (15)、`vehicle.rs` (15)、`dimension.rs` (14)、`villager.rs` (13) |
| 显式 `HashMap<EntityId, Entity>` 签名 | 4 | 9 | `src/server/level/mod.rs`、`net.rs`、`tracker.rs`、`region.rs` |
| `tests/` | 8 | 279 | `phase6_smoke.rs` (126)、`phase8_gameplay_smoke.rs` (45)、`phase5_smoke.rs` (40)、`end_progression.rs` (29)、`server_integration.rs` (15)、`known_issues_regression.rs` (15)、`tick_scheduling.rs` (5)、`placement_validation.rs` (4) |

---

## 2. `hecs 0.11` 关键 API 约束与工程红线

基于 [`hecs 0.11`](https://docs.rs/hecs/latest/hecs/) 文档，迁移中必须严格遵守以下 API 语义与性能红线：

### 2.1 `hecs 0.11` API 选型要点（注意与 `0.10` 的差异）

| 能力 | `hecs 0.11` 推荐 API | 说明与注意事项 |
| :--- | :--- | :--- |
| **热路径全量遍历** | `world.query_mut::<(hecs::Entity, &mut Transform, &Velocity)>()` | **0.11 破坏性变更**：迭代器直接产出 `Q::Item<'_>`，**不再**自动包装 `(Entity, Q::Item)`；需要实体句柄时须在 `Q` 元组中显式加入 `hecs::Entity`。`query_mut` 持有 `&mut World`，跳过运行时动态借用检查。 |
| **高频固定查询缓存** | `PreparedQuery<Q>`（`prepared.query_mut(&mut world)`） | 缓存匹配的 Archetype 集合，用于每 tick 必跑的 `tracker`、`activation`、`item`/`xp_orb`/`projectile`/`mob` 遍历。 |
| **单实体多组件查询** | `world.query_one_mut::<(&mut Transform, &mut LivingStats)>(e)` | 零动态借用检查，直接返回 `Result<Q::Item<'_>, QueryOneError>`。若仅有 `&World`，则用 `world.query_one::<Q>(e).get()`（**0.11 变更**：`query_one` 本身不再返回 `Result`，错误延后到 `.get()`）。 |
| **单实体单组件读写** | `world.get::<&T>(e)` / `world.get::<&mut T>(e)` | 返回 `Result<Ref<'_, T>, ComponentError>` / `RefMut<'_, T>`；可同时对**不同组件类型**并发获取 `RefMut`（例如同时借用玩家的 `&mut PlayerState` 与载具的 `&mut VehicleData`）。 |
| **双实体同组件可变访问** | `let mut view = world.view_mut::<&mut LivingStats>();` <br> `view.get_disjoint_mut([e1, e2])` | **0.11 重命名**：`get_many_mut` 已更名为 `get_disjoint_mut`。用于 `combat.rs` 攻击者与受击者同时改血量/状态、掉落物合并等场景，杜绝同一实体重复可变借用。 |
| **条件过滤组合子** | `With<Q, R>`、`Without<Q, R>`、`Or<L, R>`、`Satisfies<Q>` | `With`/`Without` 仅做 Archetype 过滤不借用 `R`；`Satisfies<Q>` 在查询中返回 `bool` 而不借用目标组件。 |
| **结构性延迟变更** | `hecs::CommandBuffer`（`spawn` / `despawn` / `insert` / `remove` + `run_on(&mut world)`） | 在 `query` / `query_mut` 迭代期间无法直接增删实体或变更组件结构，统一写入可复用 `CommandBuffer` 并在循环外批量提交。 |
| **原子组件替换** | `world.exchange_one::<Old, New>(e, new_comp)` / `world.exchange` | 例如僵尸感染村民变僵尸村民、换装切换状态，一步完成 Archetype 转换，跳过中间态拷贝。 |
| **跨维度零序列化转移** | `let taken = world.take(e)?;` <br> `let mut builder = EntityBuilder::new();` <br> `builder.add_bundle(taken);` | `World::take` 销毁实体并返回实现 `DynamicBundle` 的 `TakenEntity<'_>`；`EntityBuilder::add_bundle(impl DynamicBundle)` 接管全部组件并生成 `'static + Send` 的 `EntityBuilder`，可直接通过 `tokio::sync::mpsc` / `oneshot` 跨 `DimensionActor` 发送，目标维度 `target_world.spawn(builder.build())` 原样还原。 |
| **宏派生** | `#[derive(hecs::Bundle)]`、`#[derive(hecs::Query)]` | 通过 `features = ["macros"]` 启用，用于定义标准实体出生包（`PlayerBundle` 等）和可读性高的命名查询结构。 |

### 2.2 Archetype 稳定性红线（防止性能倒退）

- **禁止将每 tick 高频翻转的标志建模为独立 Marker Component**：
  - `dirty_transform`、`active` / `activation_dirty`、`on_ground`、`sneaking`、`sprinting` 会在移动和 EAR 边界高频切换；若通过 `insert`/`remove` 增删组件，将触发持续的 Archetype 内存搬迁。
  - **规则**：高频翻转标志保留在固定组件内部字段（`Transform`、`ActivationState`、`PlayerData`）。
- **禁止绕过 `EntityStore` 直接调用 `world.spawn` / `world.despawn` / `world.take`**：
  - MC 协议层强依赖 `i32` `EntityId`（与 `Uuid`），所有生命周期操作必须经由 `EntityStore` 统一维护 `by_net_id` 与 `by_uuid` 双向索引。
- **跨通道传输结构需手写 `Debug`**：
  - `hecs::EntityBuilder` 未实现 `std::fmt::Debug`，因此 `CrossDimensionTransfer` 与 `DimensionMessage` 不能直接 `#[derive(Debug)]`，需手写 `impl fmt::Debug`。

---

## 3. 目标存储层与组件拆分蓝图

### 3.1 `EntityStore` 封装设计（`src/entity/store.rs`）

每个 `DimensionActor`（及单机测试中的 `ServerLevel`）各自独占一个 `EntityStore`，无锁运行在 20 TPS 主循环内：

```rust
pub struct EntityStore {
    world: hecs::World,
    by_net_id: HashMap<EntityId, hecs::Entity>,
    by_uuid: HashMap<Uuid, EntityId>,
    /// 跨维度或命令生成复用缓冲，避免每 tick 反复堆分配
    cmd: hecs::CommandBuffer,
    /// 待同步清理的网络 ID 队列（配合 CommandBuffer despawn）
    pending_despawns: Vec<EntityId>,
    /// 复用 EntityBuilder，遵循 hecs 官方文档建议降低分配开销
    spawn_builder: hecs::EntityBuilder,
}
```

**核心不变量与对外能力**：
1. `by_net_id.len() == world.len() as usize`，每个活体实体必含 `EntityIdentity` 组件。
2. `by_uuid` 提供 **O(1)** `id_by_uuid(uuid)` 查询（替代当前 `mob_ai.rs` / `player_data.rs` 中线性扫描 `entities.values()`）。
3. 提供三类清晰 API：
   - **生命周期**：`spawn_bundle(id, uuid, bundle)`、`spawn_builder(id, uuid, &mut EntityBuilder)`、`despawn(id) -> bool`、`take_for_transfer(id) -> Option<TransferredEntity>`、`spawn_transferred(TransferredEntity)`、`queue_despawn(id)` / `flush_commands()`。
   - **随机访问**：`handle(id)`、`contains(id)`、`len()`、`get::<&T>(id)`、`get_mut::<&mut T>(id)`、`query_one_mut::<Q>(id)`、`view_mut::<Q>()`、`entity_ref(id)`。
   - **批量遍历**：`query::<Q>()`、`query_mut::<Q>()`、`world()` / `world_mut()`（供 `PreparedQuery` 使用，限制在 `pub(crate)` 仅允许读/改组件，禁止裸 despawn）。

### 3.2 四层正交组件模型（对齐当前功能并面向 161 种原版实体）

#### Layer 1：必选基础组件（所有实体均有，总计 ~120 B，极高缓存局部性）

| 组件类型 | 字段 | 职责 |
| :--- | :--- | :--- |
| `EntityIdentity` | `id: EntityId`, `uuid: Uuid`, `entity_type_id: u32`, `kind: EntityKind`, `dimension: String` | 协议 ID、持久化 UUID、注册表类型 ID、所属维度 |
| `Transform` | `position: Vec3`, `yaw: f32`, `pitch: f32`, `on_ground: bool`, `dirty: bool` | 空间位姿与增量同步脏标记（`set_transform` 自动置 `dirty = true`） |
| `Velocity` | `pub Vec3` | 线速度 |
| `Collider` | `half_width: f64`, `height: f64` | 碰撞盒半宽与高度（提供 `bounding_box(pos)`） |
| `ActivationState` | `active: bool`, `active_until_tick: u64`, `dirty: bool` | Paper EAR 激活状态与唤醒免疫期 |

#### Layer 2：横向通用能力组件（跨 161 种实体正交复用）

| 组件类型 | 当前归属实体 | 未来 161 实体扩展复用 |
| :--- | :--- | :--- |
| `LivingStats` | Player、Mob | ArmorStand、全部生物 |
| `PlayerState(pub Box<PlayerData>)` | Player | 保持单指针 8 B，彻底隔离玩家重数据 |
| `HandEquipment { main_hand, off_hand }` | Skeleton、WitherSkeleton | Zombie、Piglin、Drowned、Vindicator、Allay、ArmorStand |
| `MobCore` | 全部 Mob | `mob_kind`, `goal_selector`, `attack_cooldown`, `no_action_ticks`, `persistence_required`, `stroll_cooldown`, `aggressive`, `fire_ticks` |
| `MobNavigation` | 地面/水中/飞行寻路生物 | `path`, `path_index`, `repath_cooldown`, `stuck_check_*`, `timeout_*`, `opened_doors` |
| `MobCombatTarget` | 敌对/中立生物 | `target_entity`, `hurt_by_target`, `hurt_by_ticks`, `target_uuid`, `angry_ticks` |
| `Ageable { is_baby, love_ticks, panic_ticks }` | 农场动物、村民、幼年僵尸 | 全部可繁殖/幼年生物 |
| `Tameable { owner_uuid, sitting }` | Wolf、Cat | Parrot、Horse 家族 |
| `Leashable { leashed_to: Option<EntityId> }` | 可拴绳生物 | Boat、全部可拴绳实体 |
| *（预留扩展）* `EntityContainer` | — | ChestBoat、ChestMinecart、HopperMinecart、Donkey/Llama、Allay |
| *（预留扩展）* `Rideable` | 后续由 `VehicleData` 演化 | Boat、Minecart、Horse、Pig、Strider、Camel |
| *（预留扩展）* `DisplayState` / `ArmorStandPose` / `BrainMemory` | — | Block/Item/TextDisplay、ArmorStand、Villager/Warden/Piglin Brain |

#### Layer 3：非生物独立实体组件

- `ItemEntityData`（掉落物）
- `ExperienceOrbData`（经验球）
- `ProjectileData`（箭、雪球、鸡蛋、末影珍珠、末影之眼、药水、火球等）
- `FallingBlockData`（重力方块）
- `PrimedTntData`（点燃 TNT）
- `VehicleData`（船、矿车、马）

#### Layer 4：细粒度物种组件（彻底拆解 `MobData`）

- `CreeperState { fuse: u8, swell_dir: i32, powered: bool }`
- `SheepState { sheared: bool }`
- `SkeletonRangedState { ranged_cooldown, bow_see_ticks, bow_draw_ticks, bow_strafe_ticks, bow_strafe_clockwise, bow_strafe_backwards, attack_goal_ticks }`
- `GuardianState { beam_ticks: u16 }`
- `VillagerState { profession: i32, level: i32, xp: i32, trade_uses: Vec<i32> }`

> **效果对比**：非玩家普通生物从原来的 **~20 KB/实体** 降至 **~300–500 B/实体**；掉落物/经验球/弹射物降至 **~180 B/实体**（内存降低 **40×–100×**），且 `ItemStack` 装箱后玩家自身体积同步压缩 80%+。

---

## 4. 分阶段「绞杀者模式（Strangler Fig）」可执行计划

为避免一次性修改 41 个文件、762 处引用导致长时间无法编译，本方案采用**7 阶段渐进迁移**：**每个 Stage 独立合入，均要求 `cargo fmt`、`cargo clippy`、`cargo test --all-targets` 全绿**。

```mermaid
flowchart LR
    S0["Stage 0: ItemStack装箱<br/>& 测试访问解耦"] --> S1["Stage 1: 引入hecs 0.11<br/>EntityStore + LegacyEntity"]
    S1 --> S2["Stage 2: 抽离基础空间组件<br/>tracker/activation/net/region"]
    S2 --> S3["Stage 3: 抽离6类非生物实体<br/>item/xp/proj/tnt/falling/vehicle"]
    S3 --> S4["Stage 4: 抽离LivingStats<br/>& PlayerState"]
    S4 --> S5["Stage 5: 拆解MobData为正交<br/>& 物种专属组件"]
    S5 --> S6["Stage 6: 拆除LegacyEntity<br/>跨维度take + 组合NBT + 压测"]
```

---

### Stage 0 [P0]：前置减脂与测试解耦（不引入 `hecs`）

- **目标**：消除 `ItemStack` 内联膨胀，将 8 个集成测试文件中 279 处直接操作 `level.entities[&id]` 的耦合收口到稳定方法，避免后续每个 Stage 都大规模改测试。
- **涉及文件**：
  - `src/entity/item.rs`
  - `src/server/level/mod.rs`（新增测试/高层访问辅助方法）
  - `tests/{phase5_smoke,phase6_smoke,phase8_gameplay_smoke,end_progression,server_integration,known_issues_regression,tick_scheduling,placement_validation}.rs`
- **具体任务**：
  1. **Task 0.1（`ItemStack` 瘦身）**：将 `ItemStack.components` 改为 `Option<Box<ItemComponents>>`（提供 `components()` / `components_mut()` 懒初始化方法，保持空物品 `ItemStack::empty()` 为 `const fn` 且仅 16 B）。
  2. **Task 0.2（测试访问面收口）**：在 `ServerLevel` 提供稳定的公开查询/操作方法（如 `entity_count()`、`has_entity(id)`、`entity_position(id)`、`entity_health(id)`、`with_player(id, f)`、`with_player_mut(id, f)`、`find_entities_by_kind(kind)`、`spawn_test_entity(...)` 等），将 `tests/` 中直接下标与字段访问切换至这些方法。
- **验收标准**：`cargo test --all-targets` 全绿；`std::mem::size_of::<ItemStack>() <= 24` 单测断言通过；`tests/` 中不再依赖 `HashMap` 内部结构。

---

### Stage 1 [P0]：引入 `hecs 0.11` 与 `EntityStore` 容器切入

- **目标**：正式引入 `hecs`，将 `ServerLevel.entities` 的底层存储容器从 `HashMap<EntityId, Entity>` 替换为 `EntityStore(hecs::World)`，通过过渡组件 `LegacyEntity(Entity)` 保持全仓一次编过。
- **涉及文件**：
  - `Cargo.toml`
  - 新增 `src/entity/components.rs`、`src/entity/store.rs`
  - `src/entity/mod.rs`
  - `src/server/level/{mod.rs, net.rs, tracker.rs, region.rs, coordinator.rs}`
- **具体任务**：
  1. **Task 1.1**：在 `Cargo.toml` 添加 `hecs = { version = "0.11", features = ["macros"] }`。
  2. **Task 1.2**：实现 `EntityIdentity` 与 `EntityStore`（含 `world: hecs::World`、`by_net_id`、`by_uuid`、`CommandBuffer`）。初期每次 `insert(id, entity)` 向 `hecs::World` spawn `(EntityIdentity::from(&entity), LegacyEntity(entity))`。
  3. **Task 1.3**：为 `EntityStore` 提供过渡期兼容方法（`get(id) -> Option<hecs::Ref<'_, Entity>>`、`get_mut(id) -> Option<hecs::RefMut<'_, Entity>>`、`remove(id) -> Option<Entity>`、`contains_key(&id)`、`len()`、`keys()` 等），并把 `net.rs`、`tracker.rs`、`region.rs` 共 4 个文件的参数签名由 `&HashMap<EntityId, Entity>` 切换为 `&EntityStore` / `&mut EntityStore`。
- **验收标准**：全量单测与集成测试 100% 通过；`EntityStore` 自身单测覆盖 `spawn`/`despawn`/`by_net_id` 与 `by_uuid` 一致性断言；`cargo clippy --all-targets -- -D warnings` 零告警。

---

### Stage 2 [P0]：抽离 Layer 1 核心空间与激活组件

- **目标**：把最高频访问的 `Transform`、`Velocity`、`Collider`、`ActivationState` 从 `LegacyEntity` 拆出为原生 `hecs` 组件，改造空间同步、EAR 激活、网络广播与 `RegionScheduler`。
- **涉及文件**：
  - `src/entity/components.rs`、`src/entity/mod.rs`
  - `src/server/level/{tracker.rs, activation.rs, net.rs, region.rs, dimension.rs, mod.rs}`
  - `src/server/command.rs`（`/perf` 活跃实体计数）
- **具体任务**：
  1. **Task 2.1**：从 `Entity` 中移除 `transform`、`velocity`、`half_width`、`height`、`dirty_transform`、`active`、`active_until_tick`、`activation_dirty` 字段，迁移至独立组件 `Transform`、`Velocity`、`Collider`、`ActivationState`；`EntityIdentity` 独立承担 `id`/`uuid`/`entity_type_id`/`kind`/`dimension`。
  2. **Task 2.2（`tracker.rs` 与 `flush_dirty_transforms`）**：改用 `PreparedQuery<(&EntityIdentity, &mut Transform)>` 遍历维度内实体与脏位移同步；`net.rs` 广播方法直接 `store.query_one::<(&EntityIdentity, &Transform, Option<&PlayerState>)>(id)`。
  3. **Task 2.3（`activation.rs` 与 `region.rs`）**：EAR 激活改用 `query_mut::<(&EntityIdentity, &Transform, &mut ActivationState, Option<&MobCore>)>()`；`RegionPartitioner::partition` 与 `RegionScheduler::{prepare, commit}` 改为直接基于 `EntityStore` Query 读取与批量提交。
  4. **Task 2.4**：所有 UUID 查找改用 `store.id_by_uuid(uuid)` 的 O(1) 查表。
- **验收标准**：`phase7_smoke`、`tick_scheduling` 及 `tracker` / `activation` / `region` 单元测试全绿；确认 `Transform.dirty` 与 `ActivationState.active` 变化不会触发任何 Archetype 迁移。

---

### Stage 3 [P1]：抽离 6 类非生物独立实体组件

- **目标**：将掉落物、经验球、重力方块、点燃 TNT、弹射物、载具彻底独立为无 `LegacyEntity` 字段的原生 `hecs` 实体与 `#[derive(Bundle)]`。
- **涉及文件**：
  - `src/entity/components.rs`（新增 `ItemBundle`、`ExperienceOrbBundle`、`FallingBlockBundle`、`PrimedTntBundle`、`ProjectileBundle`、`VehicleBundle`）
  - `src/server/level/{inventory.rs, xp_orb.rs, projectiles.rs, vehicle.rs}`
  - `src/server/level/world_sim/{falling.rs, piston_tnt.rs, fluid_redstone.rs}`
- **具体任务**：
  1. **Task 3.1**：从 `LegacyEntity` 移除 `item`、`xp_orb`、`falling_block`、`primed_tnt`、`projectile`、`vehicle` 6 个字段。
  2. **Task 3.2**：将 `tick_item_entities`、`tick_experience_orbs`、`tick_falling_blocks`、`tick_primed_tnt`、`tick_projectiles`、`tick_vehicles`、`tick_fluid_push` 全部重写为精准 `hecs` Query（例如 `query_mut::<(&EntityIdentity, &mut Transform, &mut Velocity, &Collider, &ActivationState, &mut ItemEntityData)>()`）。
  3. **Task 3.3**：循环中涉及销毁（过期/拾取/落地/爆炸）或生成新实体（TNT 炸出掉落物、方框落成掉落物）时，统一收集到 `EntityStore` 延迟命令或事件列表，循环结束后 `flush_commands()` 提交，**消除每 tick 扫描无关实体**。
  4. **Task 3.4**：`vehicle.rs` 中同时修改载具与乘客位置时，利用 `store.get_mut::<VehicleData>(vid)` 与 `store.query_one_mut::<&mut Transform>(pid)` 展示无冲突跨组件借用。
- **验收标准**：`phase5_smoke`、`phase8_gameplay_smoke`、`known_issues_regression`、`placement_validation` 全绿。

---

### Stage 4 [P1]：抽离 `LivingStats` 与 `PlayerState(Box<PlayerData>)`

- **目标**：将所有玩家逻辑、战斗与环境伤害迁移至原生 `hecs` 组件，使玩家与非玩家彻底摆脱 20 KB 内联耦合。
- **涉及文件**：
  - `src/entity/components.rs`（`LivingStats`、`PlayerState(Box<PlayerData>)`、`PlayerBundle`）
  - `src/server/level/{player_state.rs, player_data.rs, combat.rs, environment.rs, effects.rs, inventory.rs}`
  - `src/server/level/block_entities/{mod.rs, containers.rs, enchanting.rs, furnace.rs, workstations.rs}`
  - `src/server/level/world_sim/{mining.rs, placement.rs, interactions.rs, end_portal.rs}`
  - `src/server/command.rs`
- **具体任务**：
  1. **Task 4.1**：从 `LegacyEntity` 移除 `living` 与 `player` 字段，注册为 `LivingStats` 与 `PlayerState(Box<PlayerData>)`。
  2. **Task 4.2（`combat.rs` 双实体交互改造）**：
     - 攻击者与受击者同时访问场景（如读取攻击者主手附魔/冷却 + 修改受击者 `LivingStats`/`Velocity` + 反伤/荆棘回写攻击者 `LivingStats`），优先拆分为「① 只读收集攻击参数 → ② `view_mut::<&mut LivingStats>().get_disjoint_mut([attacker, target])` 同步结算」两步，确保同一实体自伤或互相伤害零 panic。
  3. **Task 4.3**：迁移 `player_state.rs`、`player_data.rs`、`environment.rs`、`effects.rs`、`block_entities/*`、`world_sim/*`、`command.rs` 到 `store.query_one_mut::<(&mut Transform, &mut LivingStats, &mut PlayerState)>(pid)` 等精准查询。
  4. **Task 4.4**：玩家存活列表/在线检查直接用 `query::<&EntityIdentity>().with::<&PlayerState>()`（或 `With<&EntityIdentity, &PlayerState>`）。
- **验收标准**：`server_integration`、`end_progression`、`vanilla_headless_client`、`phase5_smoke`、`phase8_gameplay_smoke`、`known_issues_regression` 全绿。

---

### Stage 5 [P1]：拆解 `MobData` 为正交能力组件与物种专属组件

- **目标**：完成最核心的可扩展性改造——将 `MobData` 拆解为 Layer 2 正交组件 + Layer 4 物种小组件，为后续 161 种原版实体建立标准组装范式。
- **涉及文件**：
  - `src/entity/ai.rs`、`src/entity/components.rs`
  - `src/server/level/{mob_ai.rs, villager.rs, spawner.rs, weather.rs, dragon.rs}`
- **具体任务**：
  1. **Task 5.1（组件拆解与工厂）**：
     - 拆分出 `MobCore`、`MobNavigation`、`MobCombatTarget`、`HandEquipment`、`Ageable`、`Tameable`、`Leashable`；
     - 拆分出 `CreeperState`、`SheepState`、`SkeletonRangedState`、`GuardianState`、`VillagerState`；
     - 实现 `build_mob_entity(builder: &mut hecs::EntityBuilder, id, mob_kind, pos)`，按物种组合挂载对应组件（例如 `Creeper` 仅挂 `CreeperState`，不挂 `VillagerState`/`SheepState`/`HandEquipment`；`Skeleton` 挂 `HandEquipment` + `SkeletonRangedState`）。
  2. **Task 5.2（`mob_ai.rs` 模块化重构）**：
     - 将 65 处 `self.entities` 访问按系统职责拆分，例如：
       - `tick_mob_despawn`：`query::<(&EntityIdentity, &Transform, &MobCore)>()`
       - `tick_creeper_fuse`：`query_mut::<(&EntityIdentity, &Transform, &ActivationState, &MobCombatTarget, &mut CreeperState)>()`
       - `tick_skeleton_ranged`：`query_mut::<(&EntityIdentity, &Transform, &MobCombatTarget, &HandEquipment, &mut SkeletonRangedState)>()`
       - `tick_guardian_beam`：`query_mut::<(&EntityIdentity, &Transform, &MobCombatTarget, &mut GuardianState)>()`
       - `tick_villager_restock`：`query_mut::<(&EntityIdentity, &mut VillagerState)>()`
     - 僵尸击杀村民转化为僵尸村民时，通过保留原实体的 `VillagerState` + `Ageable` 组件（或通过 `EntityBuilder` 克隆迁移 + `World::exchange`），自然继承职业、等级、经验、交易次数与幼年状态。
  3. **Task 5.3**：同步迁移 `spawner.rs`、`weather.rs`（雷击充能苦力怕直接 `query_mut::<(&Transform, &mut CreeperState)>()`）、`dragon.rs`。
- **验收标准**：`phase6_smoke`（含全部 AI 行为/寻路/目标优先级测试）、`paper_server_behavior`、`paper_module_behavior` 全部通过。

---

### Stage 6 [P2]：拆除 `LegacyEntity`、升级跨维度零拷贝转移与组合式 NBT 持久化

- **目标**：彻底删除历史包袱，释放 `hecs` 在跨维度转移与实体序列化上的完整架构收益，并用压测数据闭环验收。
- **涉及文件**：
  - `src/entity/{mod.rs, nbt_codec.rs（新增）, store.rs}`
  - `src/server/level/{coordinator.rs, dimension.rs, player_data.rs}`
  - `examples/stress_bench.rs`
- **具体任务**：
  1. **Task 6.1（删除过渡壳）**：此时 `LegacyEntity` 已为空结构体，彻底删除 `LegacyEntity` 与旧单体 `struct Entity` 及所有兼容包装方法。
  2. **Task 6.2（跨维度 `World::take` 零序列化转移）**：
     - `CrossDimensionTransfer` 改为携带 `entity_id: EntityId`、`uuid: Uuid`、`builder: hecs::EntityBuilder`、`target_dimension: String`、`target_pos: Vec3`、`connection: Option<mpsc::UnboundedSender<OutboundPacket>>`（手写 `fmt::Debug`）；
     - `TransferOut` 调用 `store.take_for_transfer(entity_id)`（内部执行 `world.take(handle)` → `builder.add_bundle(taken)`）；
     - `TransferIn` 调用 `store.spawn_transferred(transfer)`，统一修正 `EntityIdentity.dimension`、`Transform` 与 `PlayerState.portal_cooldown`。
     - 收益：未来新增任何物种/载具/组件（如带箱子的驴穿过下界门），**跨维度转移零改动自动完整保留全部组件**。
  3. **Task 6.3（组合式实体 NBT 编解码）**：
     - 将 `Entity::to_nbt` / `from_nbt` 重构为 `entity_to_nbt(entity: hecs::EntityRef<'_>) -> NbtCompound` 与 `entity_from_nbt(id: EntityId, tag: &NbtCompound, out: &mut hecs::EntityBuilder) -> Option<Uuid>`；
     - 每个组件按 `entity.get::<&Component>()` 独立序列化自己的 NBT 键（`Health`、`Item`、`powered`、`HandItems`、`VillagerData` 等），彻底消除巨型 `if/match`。
  4. **Task 6.4（性能与内存回归验证）**：
     - 在 `examples/stress_bench.rs` 新增 5,000 / 10,000 混合实体（玩家 + 生物 + 掉落物 + 经验球 + 弹射物）的 200 tick 基准测试，验证实体内存占用与 tick MSPT 显著优于迁移前基线。
- **验收标准**：`LegacyEntity` 完全清除；跨维度传送（主世界 ↔ 下界 ↔ 末地）与存档重启恢复测试全绿；`stress_bench` 内存占用与 MSPT 达标。

---

## 5. `hecs 0.11` 关键落地代码模式速查

### 5.1 迭代查询 + `CommandBuffer` 延迟变更（`xp_orb.rs` / `inventory.rs` 范式）

> 注意：迭代 `world.query_mut(...)` 期间 `world` 处于独占可变借用，需通过 `EntityStore` 的**字段拆借方法**（如 `split_mut()` 返回 `(&mut hecs::World, &mut hecs::CommandBuffer, &mut Vec<EntityId>)`）同时拿到 `world` 与 `cmd`，避免借用冲突。

```rust
// hecs 0.11: Q 必须显式包含 hecs::Entity 才能获取实体句柄
let mut despawn_ids = Vec::new();
{
    let (world, cmd, pending_despawns) = self.entities.split_mut();
    for (handle, (ident, _transform, orb)) in
        world.query_mut::<(hecs::Entity, (&EntityIdentity, &mut Transform, &mut ExperienceOrbData))>()
    {
        orb.age_ticks += 1;
        if orb.age_ticks >= XP_DESPAWN_AGE {
            cmd.despawn(handle);
            pending_despawns.push(ident.id);
            despawn_ids.push(ident.id);
        }
    }
}
self.entities.flush_commands(); // 先按 pending_despawns 清理 by_net_id/by_uuid，再执行 cmd.run_on(&mut world)
```

### 5.2 双实体同时可变访问（`combat.rs` 范式，使用 `0.11` `get_disjoint_mut`）

```rust
let attacker_h = self.entities.handle(attacker_id)?;
let target_h = self.entities.handle(target_id)?;

// 同一实体自伤需单独走 query_one_mut，避免传入重复句柄触发 disjoint 断言
if attacker_h != target_h {
    let mut living_view = self.entities.view_mut::<&mut LivingStats>();
    if let [Some(attacker_living), Some(target_living)] =
        living_view.get_disjoint_mut([attacker_h, target_h])
    {
        target_living.health = (target_living.health - final_damage).max(0.0);
        if thorns_damage > 0.0 {
            attacker_living.health = (attacker_living.health - thorns_damage).max(0.0);
        }
    }
}
```

### 5.3 跨维度零拷贝实体迁移（`coordinator.rs` 范式）

```rust
pub struct TransferredEntity {
    pub id: EntityId,
    pub uuid: Uuid,
    pub builder: hecs::EntityBuilder,
}

impl EntityStore {
    pub fn take_for_transfer(&mut self, id: EntityId) -> Option<TransferredEntity> {
        let handle = self.by_net_id.remove(&id)?;
        let uuid = self.world.get::<&EntityIdentity>(handle).ok()?.uuid;
        self.by_uuid.remove(&uuid);

        let taken = self.world.take(handle).ok()?;
        let mut builder = hecs::EntityBuilder::new();
        builder.add_bundle(taken); // TakenEntity 实现 DynamicBundle，整包移交所有组件
        Some(TransferredEntity { id, uuid, builder })
    }

    pub fn spawn_transferred(&mut self, mut transferred: TransferredEntity) -> hecs::Entity {
        let handle = self.world.spawn(transferred.builder.build());
        self.by_net_id.insert(transferred.id, handle);
        self.by_uuid.insert(transferred.uuid, transferred.id);
        handle
    }
}
```

### 5.4 新增 161 种原版实体时的零侵入扩展范式（以 `ChestBoat` / `Bee` 为例）

```rust
// 新增箱船：零修改现有实体，直接复用基础组件 + VehicleData + EntityContainer
builder
    .add_bundle((identity, transform, velocity, collider, activation))
    .add(VehicleData::boat())
    .add(EntityContainer::new(27));

// 新增蜜蜂：复用 MobCore / MobNavigation / Ageable，仅新增一个 16 字节的 BeeState
builder
    .add_bundle((identity, transform, velocity, collider, activation))
    .add_bundle((living, mob_core, mob_nav, mob_target, ageable))
    .add(BeeState { has_nectar: false, has_stung: false, hive_pos: None });
```

---

## 6. 风险矩阵与验证门禁

| 风险 | 触发场景 | 预防与兜底策略 |
| :--- | :--- | :--- |
| **`hecs 0.11` 与 `0.10` 语法混淆** | 误把 `query_mut::<&T>()` 当作返回 `(Entity, &T)` 或对 `query_one` 做 `?` 解包 | 统一参考第 2.1 节模板；禁止引入 `0.10` 旧写法 |
| **动态借用冲突导致运行时 panic** | 持有 `store.get_mut::<T>(a)` 期间再调用 `store.get::<T>(b)` 或嵌套调用含 `query_mut` 的 `ServerLevel` 方法 | 优先使用 `query_one_mut`（编译期检查）与 `View::get_disjoint_mut`；遵循「借用最小作用域原则」，绝不跨 `.await` 或跨子方法持 `Ref`/`RefMut` |
| **`by_net_id` / `by_uuid` 与 `World` 漂移** | 某处绕过 `EntityStore` 直接调用 `world.despawn()` | 限制 `world_mut()` 封装边界；在 `#[cfg(debug_assertions)]` 的 tick 末尾加 `debug_assert_eq!(by_net_id.len(), world.len() as usize)` 守卫 |
| **Archetype 碎片化与频繁迁移** | 将 `dirty_transform`、`active`、`on_ground`、`sneaking` 做成 Marker 组件增删 | 严格执行第 2.2 节红线：仅对稳定能力与长周期状态拆分独立组件 |
| **`EntityBuilder` 未实现 `Debug`** | `CrossDimensionTransfer` / `DimensionMessage` 触发派生编译报错 | 在 Stage 6 为这两个结构体手写精简 `fmt::Debug`（打印 `entity_id`、`target_dimension`、`target_pos`） |

### 每阶段必跑验收门禁

每个 Stage 提交前均需全部通过以下检查：

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

并在 Stage 6 收口时额外运行：
- `cargo test --test paper_server_behavior --test paper_module_behavior --test end_progression`
- `cargo run --release --example stress_bench`（对比迁移前后的实体内存 RSS 与单 tick MSPT）
