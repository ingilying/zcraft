# ServerLevel 的 Actor + ECS 实施计划

状态为实施中。本文承接 [hecs 存储迁移](HECS_MIGRATION_PLAN.md)，与 [Tick 调度计划](TICK_SCHEDULING_PLAN.md) 一起使用。所有路径相对仓库根目录，表中的 `level/` 指 `src/server/level/`。勾选任务前记录对应提交、实际运行的测试和结果。

**首个交付目标**是让玩家同一 tick 内的操作按接收顺序生效，并用挖掘验证跨 tick 动作可独立存储、推进和取消。先做 P0 → P1 → P2。P3 依赖 P2，P4 可在 P0 后独立开发，合并时复测所有已迁移组件。P5 只在测量支持时开启并行。

## 首批实施记录

基线提交为 `cfb336d`。首批变更覆盖 P0 至 P2 的动作顺序、冷却与挖掘。原有切槽、放置、攻击、取消、冻结挖掘行为已在迁移前运行测试。空服保存和多人竞争等补充测试在迁移后加入。P5 已在该提交上使用相同的压测程序补测性能基线。

- 调用方从 `PlayerData.mining` 改用 `ServerLevel::mining_session(id)` 获取快照。写入由动作处理器负责，`cancel_mining` 统一处理动作中断及裂纹清除。旧字段已经删除。
- `level/systems/mining.rs` 只计算进度和阶段。延迟完成按 EntityId 升序执行，目标状态已变化时发送方块修正。该检查比较方块状态 ID，无法辨别两次观察之间替换为相同状态的方块。
- 该批交接只清理临时挖掘会话。后续的物品使用与路由改动见下文。

首批验证通过格式、Clippy 和差异空白检查。库测试共 213 项通过（其中回环端口用例在沙箱外单独复测），2 项压力测试默认忽略。集成测试通过 actor_ecs_order 7 项、tick_scheduling 9 项、known_issues_regression 6 项、phase5_smoke 7 项。尚未跑完整集成测试集。

## 第二批实施记录

- `PlayerData.using_item` 已移除。查询当前有效会话使用 `ServerLevel::item_use(id)`。开始和释放分别通过 `PlayerUseItem`、`PlayerReleaseUse` 投递。切槽、死亡、断线、跨维度移出调用 `cancel_player_actions`，取消蓄力时不会触发发射。生存查询直接推进可选的 `UsingItem`，退出查询后统一移除已结束的组件。
- `LevelRouter` 使用 `Active` 和 `Moving`。连接在 `connection.rs` 分配独立的递增 EntityId，重连使用新 ID。常规动作持读锁直到同步入队，切换路由和回放时持写锁，锁内没有异步等待。每次交接最多缓存 4096 个动作，下一条触发一次终止离开，离开后的输入不再转发。
- `TransferOut` 先执行源维度已有的 pending_actions，不推进世界时钟。目标通过新增的 `DimensionMessage::Install` 检查网络 ID 和 UUID，完成安装后发回确认。初次加入仍走原有路径。上层若穷举匹配 DimensionMessage，需处理新增变体。
- 目标通道已关闭或目标拒收时，用退回的唯一载荷恢复源端实体、原位置、冷却和连接，再回放输入。移出时取消的临时动作不会恢复。每次交接使用单独的 oneshot 通道，确认通道中断且未返还载荷时记录错误并撤销路由。尚未实现凭迁移编号二次查询所有权，调用方须等待交接完成，不应取消正在运行的转移 future。
- 针对交接的单测使用独立邮箱按步骤接收消息。执行 `cargo test --lib coordinator`，并用下方 P3、P4 集成测试覆盖真实输入和跨维度传送。

本轮最终复测通过 218 项库测试和 53 项集成测试，覆盖 actor_ecs_order、known_issues_regression、phase5_smoke、phase7_smoke、server_integration 与 tick_scheduling。两项默认忽略的压力测试未执行。P5 的参数、汇总和原始输出见[性能对照](ACTOR_ECS_BENCHMARK.md)。

## 第三批实施记录（P4.1 + P5.1 + P5.2）

- **P4.1 跨维度交接异常恢复**：新增 `level/coordinator/handoff.rs`，为每次交接分配递增迁移编号 `TransferTicket` 和共享原子所有权状态机（`Source -> InTransit -> Destination | Closed`），锁仅覆盖状态跃迁、不跨 `await`。`Handoff` 通过 `transfer_timeout`（默认 10 秒，`ServerCoordinator::set_transfer_timeout` 可配）与 `Drop` 守卫处理超时和调用方取消：目标已认领时即使确认丢失或 future 被取消仍发布新所有者，禁止重复认领；未认领时自动向源维度投递 `Restore` 再按序回放暂存输入，迟到的 `Extract` / `Install` 均被关闭后的票据拒绝。`LevelRouter::transfer_backlog()` 暴露迁移中玩家数、总积压与单玩家最长队列。
- **P5.1 分系统 Tick 性能分析**：新增 `level/profile.rs`，提供默认关闭的 256-tick 滚动窗口统计（`ServerLevel::set_tick_profiling` / `tick_profile` 及按维度生效的 `DimensionHandle::set_tick_profiling` / `tick_profile`），输出每个 `TickPhase` 的样本数、`mean_ms`、`p95_ms`、`p99_ms` 和阶段工作量，并将 `Pathfinding` 从 `MobAi` 耗时中单独剥离避免重复记账。
- **P5.2 ECS 热路径优化（保持行为等价）**：
  - `level/mob_ai.rs` + `entity/ai.rs`：目标搜索改用 32×32 空间格（3×3 邻域覆盖 ≥32 格，兼容同 tick 漫步移动，按原始查询序号保序决胜并实时读取 `hecs::Entity` 组件）；合并生物主循环首轮组件读取并跳过无开门记录的门关闭扫描；引入 `OwnedDimChunkCache` 与 `find_path_with_context` + `PathScratch`，在单次寻路内共享区块句柄、高度缓存与 A* 容器；用 `PathBlock` 查表替换剩余 `"minecraft:water"` 字符串分配，射线视线检测移除临时 `HashSet`。
  - `level/projectiles.rs`：懒构建 16×16 区块活体网格（按原始遍历序号保序决胜，`EnderPearl`/`LargeFireball` 命中时失效重建），消除 996 支箭×3,532 活体的 O(P×L) 全量扫描与循环内 `removed.contains` 线性扫描。
  - `level/environment.rs` + `core/block_states.rs`：新增零分配 `BlockStateTable::has_property` 与全状态位标志查表 `env_block_flags`（含全注册表一致性单测），将 `tick_environment` 重写为单趟 `query_mut` + `DimChunkCache` 消除 `Vec<(EntityId, String)>` 与每方块字符串/属性分配。
  - `level/world_sim/interactions.rs` / `fluid_redstone.rs` / `inventory.rs` / `xp_orb.rs`：压力板/绊线与流体推力改用查表和区块句柄缓存，静止经验球不再每 tick 无条件置 `tf.dirty = true`。
  - `level/tracker.rs` + `level/mod.rs`：新增零分配 `encode_transform_update_into` 复用包缓冲并借用观察者集合，`sync_dimension` 通过 `sync_gen` 世代戳在无实体移除的 tick 跳过全量移除回查并复用 `desired` 集合。
- **验证与性能**：通过 `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 与 `git diff --check`。库测试 **227 项通过**（其中 1 项回环端口用例在沙箱外单独复测，2 项压力测试默认忽略），覆盖 `coordinator` 11 项、`profile`、`tracker`、`block_states`、`environment` 与 `mob_ai` 全注册表一致单测；Rust 集成测试 **105 项通过**（`actor_ecs_order` 10、`end_progression` 6、`known_issues_regression` 6、`phase5_smoke` 7、`phase6_smoke` 30、`phase7_smoke` 7、`phase8_gameplay_smoke` 11、`placement_validation` 4、`server_integration` 14、`tick_scheduling` 10）；6 个 Java/Paper 互操作测试集因本机未安装 JDK 未运行。交替三轮压测显示 5,000 实体中位 MSPT 由 **13.91 ms 降至 5.42 ms**（-61.0%），10,000 实体由 **35.83 ms 降至 10.85 ms**（-69.7%，p99 由 102.95 ms 降至 23.16 ms，无一 tick 超过 50 ms 预算），详见[性能对照](ACTOR_ECS_BENCHMARK.md)。

## 第四批实施记录（P8 · 实体网络同步与出站背压优化）

- **P8.1 统一走 `SpatialEntityTracker` 按视野下发（消除全维度广播与重复 `AddEntity`）**：
  - `level/tracker.rs` + `level/entity_access.rs` + `level/mod.rs`：新增 O(1) 本地分桶增量注册 `SpatialEntityTracker::track_entity` 与热更新位置/分桶接口 `update_entity_position`（通过 `vis_dirty` 标记保留下 tick `sync_dimension` 进出视野差分）；完善 `build_entity_spawn_packets` 覆盖弹射物（`shooter_id` + `SetEntityMotion`）、经验球（`value` + metadata #8）、下落方块（`block_state_id`）、村民/僵尸村民（`VillagerData`）、幼年实体（`DATA_AGEABLE_BABY`）、载具乘客（`SetPassengers`），移除 `AddEntity` 已携带 `head_yaw` 的生物冗余 `RotateHead`，并在 `sync_dimension_tracker` 按观察者合并 `BundleDelimiter` 帧（而非每实体一对分隔符）。新增 `track_spawned_entity`、`untrack_and_notify_removed` 与 `broadcast_to_observers` 统一出口。
  - 全面替换 `mob_ai.rs`、`inventory.rs`、`xp_orb.rs`、`projectiles.rs`、`vehicle.rs`、`world_sim/falling.rs`、`world_sim/piston_tnt.rs`、`activation.rs`、`spawner.rs`、`combat.rs`、`environment.rs`、`player_state.rs`、`effects.rs`、`weather.rs`、`dimension.rs` 与 `world_sim/placement.rs` 中实体出生/移动/移除及实体级元数据、装备、乘客与状态效果的全维度广播：掉落物出生从 O(E) `sync_dimension_tracker` 降为 O(1) `track_spawned_entity`；生物漫步删除重复全维度 `EntityPositionSync`，飞行弹射物改由 `Transform.dirty` 走统一增量同步；实体销毁仅向原观察者打包发送 `RemoveEntities`。
- **P8.2 连接出站队列双上限背压与慢客户端摘除**：
  - `level/net.rs` + `connection.rs` + `level/mod.rs` + `level/coordinator.rs`：将玩家出站通道从无界 `mpsc::UnboundedSender` 替换为包数（`DEFAULT_OUTBOUND_MAX_PACKETS = 8192`）与字节数（`DEFAULT_OUTBOUND_MAX_BYTES = 16 MiB`）双上限的 `OutboundSender` / `OutboundReceiver`（及异步通知 `OutboundOverflowSignal`）。
  - Tick 线程及批处理刷写全程严格非阻塞：慢连接触发任一上限后立即标记溢出并关闭发送端，`PacketBroadcaster` 记录溢出集合且不影响健康玩家；`ServerLevel::tick` 每次刷出后调用 `evict_overflowed_connections` 清理会话，`connection.rs` 写协程即时收到 `OutboundOverflowSignal` 尝试 100 ms 内发送 `Disconnect("Outbound packet queue overflow")` 并断开 TCP。新增 `ServerLevel::outbound_backlog()` 暴露总积压包数、字节数与单玩家最大队列。
- **验证与性能**：通过 `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 与 `git diff --check`。库测试 **233 项通过**（其中 2 项回环 TCP 用例在沙箱外单独复测，2 项压力测试默认忽略），新增出站双上限背压、批处理隔离、连接溢出断连与 `SpatialEntityTracker` O(1) 跟踪单测；Rust 集成测试 **106 项通过**（新增 `phase7_smoke::p8_visibility_scoped_entity_replication_and_outbound_backpressure_eviction`，并更新 `phase6_smoke::despawn_sphere_immediately_removes_distant_non_persistent_mobs` 与 `activation::tests::entities_in_unloaded_chunks_persist_and_restore_on_reload` 校验视野隔离语义）。三轮交替实测显示 `--actor-ecs` 峰值 RSS 由 **77.02 MiB 降至 42.75 MiB**（-44.5%），Peak Memory Footprint 由 **54.53 MiB 降至 37.69 MiB**（-30.9%）；5,000 / 10,000 实体中位 MSPT 再降 **29.8% / 30.7%** 至 **3.58 ms / 7.26 ms**（10k p99 **17.73 ms**，max **21.04 ms**），详见[性能对照](ACTOR_ECS_BENCHMARK.md)。

## P8.3 · 并发计数与慢连接写入

- [x] 发送端和接收端均以 Tokio 有界通道的总容量减去可用容量计算积压包数，消除接收先于计数递增导致的下溢。批处理在追加前检查剩余容量。字节预算继续在发送前预占，发送失败时释放。
- [x] 从握手到初始区块下发，每次写包最多等待 5 秒。进入 Play 循环后，KeepAlive 与普通包共用批次刷写逻辑，每次刷写最多等待 5 秒，队列溢出可提前取消。超时只约束写入，不包含区块加载、生成或等待客户端输入的时间。
- [x] Play 循环在帧边界退出时最多用 100 毫秒发送断开通知。若正在刷写时溢出或超时，直接关闭 TCP，避免重发半帧或在半帧后追加通知。
- [x] 回归测试覆盖多生产者并发收发、接收端关闭后的预算回滚，以及真实回环 TCP 对端停止读取时的两条退出路径。测试通过 `peek` 确认数据已到达，再分别触发队列溢出或等待写入超时。

可用 `cargo test --lib server::level::net::tests` 和 `cargo test --lib server::connection::tests` 复测。后者需要本机回环端口权限。

## 运行时边界

| 归属 | 负责 | 约束 |
|---|---|---|
| LevelRouter / ServerCoordinator | 输入路由、维度交接、断线 | 同一连接的动作按接收顺序交付，迁移中有明确的暂存位置 |
| DimensionActor / ServerLevel | 独占本维度的写入权，执行动作、校验规则、提交世界变更 | 保留单机直接驱动 ServerLevel 的路径，两条路径共用动作处理函数 |
| EntityStore / hecs | 组件、查询、实体生命周期和网络 ID、UUID 索引 | 每个 ServerLevel 沿用一个 EntityStore。实体增删经由 Store，跨维度只传数据和稳定 ID |
| ECS 系统 | 推进组件状态，返回需要世界交互的结果 | 只传所需数据，查询借用结束后再执行结构变更或 await |
| 世界与网络 | 方块更新、事件回调、协议确认、批量广播 | 保留调度队列和可取消事件的执行点。网络批量发送不延迟服务端状态生效 |

不新增每实体任务、全局 World 锁或通用调度框架。连续动作以组件记录状态，后续 tick 根据状态继续执行，无需为每个动作启动异步任务。

### 必须保留的顺序

1. `level/mod.rs::drain_pending_actions` 逐条等待 `process_action` 完成。切槽 → 放置 → 切槽 → 攻击时，放置和攻击各自读取当时的手持物。禁止按动作类型重排。不同连接以维度实际接收顺序为准。
2. 当下一条动作能观察到本次变更时，在返回前完成写入，包括切槽取消会话、扣减物品、死亡标记和方块变化。只在查询迭代期间暂存必须延后的操作，最迟在首个依赖系统前提交。保留掉落物、经验球等已有的局部 `flush_commands()`。
3. 保留 `ServerLevel::tick` 的调用顺序。正常实体阶段按龙战 → 冷却 → 激活 → 挖掘 → 生存 → 环境 → 掉落物 → 经验球 → 流体 → 载具 → 村民 → 生物 → 弹射物 → 下落方块 → TNT 执行，再处理方块实体和同步。冻结分支仍处理输入、分区、挖掘和同步，且不递增 `current_tick`。全服空置暂停、维度空置和冻结分别测试。
4. 同一批次的冲突结果按显式顺序结算。输入动作沿用队列顺序。对原本无排序约定的同 tick 延迟挖掘完成，拟按 EntityId 升序决胜，提交前重新读取目标。该规则是新增的冲突策略，需独立测试，不依赖 hecs 遍历顺序。

## P0 · 建立可重放的行为基线

- [ ] 新建 `tests/actor_ecs_order.rs`，沿用 `tests/tick_scheduling.rs` 的世界构造和手动 tick 方式。固定坐标、实体 ID、物品、游戏模式和输入序列，关闭自然生成。通过真实 LevelAction 入口投递，同一行的输入全部入队后才推进一次 tick。
- [ ] 每次 tick 断言方块、背包、实体状态和有因果关系的出站包。比较解码后的关键字段，忽略无关广播。不要用 sleep 推断消息已经执行。
- [ ] 记录下表现状。对未满足的新要求，随修复提交回归用例，单独标注行为变化。首个提交只包含测试和必要的只读访问器。

| 输入或场景 | 验收观察点 |
|---|---|
| 选方块槽 → 放置 → 选武器槽 → 攻击 | 放置位置正确，仅方块槽减一，攻击使用武器，最终选中武器槽 |
| 生存模式开始慢速挖掘 → 切槽 → 下一 tick 停止挖掘 | 旧会话清空，方块保留，无掉落、无耐久消耗，检查对应 sequence 确认 |
| 开始 → 取消 → 重新开始另一目标 | 仅第二个目标继续推进，旧裂纹清除 |
| 冻结后输入、单步、恢复 | 分别记录世界时间、挖掘累计值、冷却和确认包，抽取系统后逐项对照 |
| 空置达阈值 → 玩家加入 | 不重复触发进入暂停时的保存，加入后恢复调度 |

从仓库根目录运行现有基线。新增测试文件后再运行最后一行。

```sh
cargo test --test tick_scheduling
cargo test --test phase5_smoke mining_requires_progress_and_tool_tier
cargo test --test known_issues_regression bug05_mining_recalcs_after_landing_and_completes_delayed_destroy
cargo test --test actor_ecs_order
```

## P1 · 抽离第一个同步系统

- [x] 在 `level/mod.rs` 注册私有 `systems` 模块，在 `level/systems/mod.rs` 实现 `tick_cooldowns(entities: &mut EntityStore)`。原样移动 LivingStats 和 PlayerState 的两次查询，保留饱和减法和龙战之后、激活之前的调用点。
- [ ] 用只有 LivingStats 的生物和同时具有两组件的玩家做单测。分别从 0 和 2 开始，验证正常 tick 只减一次，冻结和全部维度暂停时不减。
- [ ] 对照 P0。此阶段不改 Actor 消息、组件布局和任何异步调用。通过后再考虑抽离激活计算，保持 `activation_players` 缓存的加入、移动、离开语义。

验收运行 `cargo test --lib cooldown`、`cargo test --test tick_scheduling` 和 P0 新测试。确认过滤命令实际命中新增测试。

## P2 · 挖掘会话组件化

- [ ] 在 `level/entity_access.rs` 增加读取、开始或替换、取消挖掘的窄接口。先用现有 `PlayerData.mining` 实现，将 `level/world_sim/mining.rs` 和 `level/inventory.rs` 中的直接读写集中起来，验证 P0。
- [ ] 单独提交存储切换。复用 `src/entity/mining.rs::MiningSession` 作为可选组件，用 EntityStore 的 insert_one、remove_one 和 query_one_mut 操作。校验玩家存在，结束 PlayerState 借用后再增删组件。同步删除 `src/entity/mod.rs` 的旧字段和 `src/entity/components.rs` 的初始化，禁止双写。记录公开字段移除对调用方的影响。
- [x] 将 `tick_player_mining` 的全玩家过滤改为查询带 MiningSession 的玩家。先收集 ID、维度、位置、目标状态，再读取世界并按当 tick 工具、落地、水下及效果重算 delta。在 `level/systems/mining.rs` 提取同步函数，输入会话、当前 tick、delta，输出裂纹变化、继续、完成或超时。保留起始进度、提前停止阈值及延迟销毁的 20 tick 超时判断。
- [x] 由 ServerLevel 逐条消费结果。提交前校验玩家、维度和目标状态，失效时清除裂纹并同步真实方块。沿用 `break_block_now` 的事件和世界写入路径。可取消事件被取消时不得扣耐久或生成掉落。协议确认仍在输入处理处发送。
- [x] 明确生命周期。切槽、取消、目标变化、死亡、离开和跨维度时清理会话，留在原维度的观察者收到裂纹清除。跨维度移除必须发生在 `take_for_transfer` 前，同时覆盖本地直接切换。临时会话不写入存档。

验收在 P0 基础上增加两人同 tick 延迟完成同一方块、目标被替换、事件取消、转移后原坐标同种方块四例。检查只有一次有效破坏、掉落和耐久结算，失败方收到修正。运行 `cargo test --test actor_ecs_order` 和 `cargo test --test phase5_smoke --test known_issues_regression`。

## P3 · 迁移持续使用物品

- [x] 复用 `UsingItem`，先迁移 `tests/phase5_smoke.rs` 中手动设置字段的夹具，再替换 `level/player_state.rs` 的开始、释放和每 tick 推进，`level/inventory.rs` 的切槽取消与 `level/combat.rs` 的盾牌判断和失效处理。最后移除旧字段及初始化。
- [x] 保留生存系统中饥饿、效果、物品使用的相对次序。推进时原地更新组件，仅在开始或结束时增删。释放和完成必须消费同一个会话，重复释放不得二次扣物或发射。
- [x] 覆盖进食中断、蓄弓提前释放、举盾后同 tick 受击、盾牌失效、死亡及传送中断。核对存量物品、弹射物数量、伤害和冷却。

验收运行 `cargo test --test phase5_smoke --test actor_ecs_order`。用 `rg '\.(mining|using_item)\b' src tests` 核查剩余匹配，区分测试参考数据和玩家字段。

## P4 · 封闭跨维度交接窗口

原有两个窗口分别位于源端动作执行前和目标安装完成前。以下协议范围限定为进程内正常运行及可恢复的消息失败。

- [x] 在 `LevelRouter` 中把玩家路由表示为 Active 或 Moving。路由选择与同步入队在同一临界区完成，锁内不 await。切入迁移态后缓存该玩家的新动作，保留 FIFO 和连接代次。设置队列上限，溢出时按断线清理，禁止静默丢弃后继续游戏。
- [x] 将 TransferOut 作为有序屏障放入源维度输入队列，在它之前的动作执行后才取出实体和连接。屏障不额外推进世界 tick。源端失败时恢复原路由并按序回放暂存输入。
- [x] 目标端安装实体、索引和连接后通过 oneshot 确认。在确认前不发布新路由。成功时在同一临界区内先投递暂存动作再开放直达，更新 coordinator 的 entity_routes、global_players。迁移中收到 Leave 时记录终止标记，后续动作拒收，最终所有者只清理一次。
- [x] 修改仅返回 bool 的转移发送路径，发送失败时取回消息中的实体和连接，目标拒收也要返还载荷。保留源位置及恢复信息，回装确认后再恢复路由。确认丢失时通过迁移编号核实目标是否已接管，禁止盲目复制。无法确认归属时关闭该会话并记录故障，进程崩溃恢复另立方案。

验收在 coordinator 单测中用通道屏障控制取出前、安装前、确认前各窗口，分别注入切槽、移动、离开和目标关闭。断言动作不丢不重、稳定状态仅一个所有者、路由与 UUID 索引一致、断线无残留。运行以下命令。

```sh
cargo test --lib coordinator
cargo test --test phase7_smoke
cargo test --test server_integration server_level_portal_trigger_transfers_with_coordinate_scale
cargo test --test actor_ecs_order
```

## P5 · 测量后决定是否并行

- [x] 在 P0 之前的提交和 P4 工作区按相同条件复测。运行 `cargo run --release --locked --example stress_bench -- --actor-ecs`，记录机器、构建版本、在线玩家数、混合实体 5k / 10k 的实际存活数与 MSPT。每组至少三次，保留原始输出。
- [x] 在 `examples/stress_bench.rs` 增加固定输入的连续动作负载，分别模拟空闲、持续挖掘和频繁开始取消。采集逐 tick 耗时和动作入队到 tick 刷新完成的耗时，报告 p50、p95、p99 和最大积压。新增负载也要在迁移前版本运行，不能用混合实体均值推断输入延迟。
- [ ] 仅当分析显示计算占主要成本时，在 `level/region.rs` 试验只读快照并行计算。按稳定顺序回到维度线程重新校验和提交。先选独立的 AI 感知计算，保留串行路径。禁止工作线程直接修改世界、发送协议包或执行可取消回调。（注：P5.2 热路径优化后 10,000 实体单线程中位 MSPT 已降至 10.85 ms、p99 23.16 ms，远低于 50 ms 预算，当前保持串行，优先推进 P6 System 拆分后再按更高规模实测决定是否启用并行。）
- [ ] 固定输入对比串行和并行的逐 tick 状态、事件顺序及包序列。任何语义差异均阻止启用。若收益未超出重复测量波动或输入尾延迟恶化，保留串行实现。

## P6 · 拆分同步 ECS 系统

`ServerLevel::tick` 继续串行调度。下表按调用顺序列出 `src/server/level/systems/` 下的同步步骤，省略未变动的阶段。系统只接收本步依赖，不能跨 `.await` 持有 hecs 查询。工作量仍计入原来的 `TickPhase`。

| 模块 | 同步职责 | 由维度线程继续处理 |
| --- | --- | --- |
| cooldown | 递减生物无敌时间和玩家传送冷却 | 冻结与空维度暂停条件 |
| activation | 更新玩家位置缓存、脏区块和激活宽限期 | 区块卸载、持久化与生成上限 |
| mining（已有） | 推进破坏进度并返回阶段 | 事件、方块变更和裂纹广播 |
| survival | 推进睡眠、状态效果、物品使用、饥饿和滑翔，收集本轮结果 | 查询释放后按原顺序移除组件、结算伤害、同步背包和跳过夜晚 |
| movement | 从区块缓存读取水位，更新活跃掉落物和生物的速度及位置 | 玩家移动输入、载具与其他物理逻辑 |
| mob_ai | 构建可见玩家、可攻击玩家和各类生物的候选索引 | 读取实时位置、选择目标、寻路及执行攻击 |
| projectile | 按需构建活体碰撞索引，同距离按原查询顺序选择目标 | 方块与末地特殊目标判定、命中处理、传送和爆炸后的索引失效 |
| replication | 向已有观察者发送位置增量并更新同步基准 | 随后计算视野进出，刷新出站队列并清理慢连接 |

回归时运行 `cargo test --lib --tests --no-fail-fast`。重点检查 `systems::tests` 的延后伤害、跨维度睡眠统计、AI 目标筛选和弹射物同距离命中，以及 `actor_ecs_order`、`tick_scheduling` 和 `phase7_smoke` 的动作顺序、冻结、暂停与观察者同步。

## P7 · 持续动作生命周期

`level/player_actions.rs` 负责在维度线程上开始、替换和结束动作。`MiningSession` 和 `UsingItem` 仍是独立的临时组件。每名玩家同时只有一个持续动作。普通移动、空闲和重复选择当前槽位保留进度。

| 输入或阶段 | 行为 |
| --- | --- |
| 开始挖掘非空气方块 | 清掉旧裂纹，结束持续用物。生存模式需要累计进度时挂载挖掘会话 |
| 开始持续用物 | 清除旧挖掘或用物会话。同一只手、槽位、物品的重复请求保留计时 |
| 正常 tick | 先推进挖掘。生存系统在效果倒计时之后、饥饿结算之前调用 `systems::item_use::advance`。进食、饮用和牛奶完成后移除会话 |
| 冻结 | 继续处理输入和挖掘，停止用物计时。换手和切槽仍立即生效 |
| 主动释放 | 先移除会话并清除标志，再校验玩家和手持物。弓、弩、三叉戟分别至少需要 3、5、10 tick。重复释放无副作用 |
| 提前停止挖掘 | 以首次提前停止为延迟销毁计时起点。重复 STOP 保留 20 tick 截止时间，每个序号仍单独确认 |
| 中断 | 换手、切换快捷栏槽位、编辑当前动作物品、切换游戏模式、死亡、离开、指令传送、末影珍珠传送和维度交接都清理动作。中断不触发武器释放 |

背包操作逐条对照动作槽位的物品、数量和组件。即使同一批次随后恢复物品，旧会话也已失效。死亡或旁观玩家不能开始挖掘和用物。盾牌禁用或损坏复用相同的用物结束入口。

`DATA_LIVING_FLAGS` 的主手使用值为 1，副手为 3，结束后为 0。新观察者首次收到玩家元数据时也能看到当前动作。维度切换先向旧观察者清理动作，再移除跟踪关系。

回归运行 `cargo test --test actor_ecs_order --test phase5_smoke --test tick_scheduling`。重点检查同 tick 输入顺序、断线和跨维度清理、冻结时换手、重复释放、延迟销毁截止时间及观察者元数据。

## P9 · 多维度 Actor 压测

- [x] 用 `examples/actor_stress.rs` 启动三个真实的 20 TPS 维度 Actor、路由器和协调器。使用内存客户端队列，覆盖主世界集中入服和三维度均分两种分布。
- [x] 每轮批量请求跨维度交接，交接期间继续投递输入。按客户端收到的 Respawn 计时。检查每轮玩家 ID 唯一且归属正确，结束时用全员移动验证路由。
- [x] 让三个玩家反复跨区块移动，正常客户端确认区块批次。额外加入一个停读连接，验证服务器将其摘除，健康连接保持在线。
- [x] 记录各维度 TPS 和 MSPT、交接耗时、路由积压、出站积压、区块集合变化和进程 RSS。短测与持续运行数据分开报告。
- [x] `cargo test --example actor_stress` 覆盖实际 Actor 交接、摘除和关服。另运行 `cargo test --lib server::level::coordinator::tests` 回归交接失败与取消路径。

新增 `DimensionHandle::player_positions()` 和 `DimensionMessage::QueryPlayerPositions`。外部对消息枚举的穷尽匹配需处理新变体。快照只包含该 Actor 已提交的玩家 ID 和位置，不会提前执行等待下一个 tick 的输入。跨维度核对须等当前批次交接完成。

复测命令、采样范围及结果见[多维度压测报告](ACTOR_STRESS.md)。

## P10 · 减少 tick 内分配和 ECS 查询

- [x] 已按优先级排序的目标定义直接遍历。乱序输入保留稳定排序，同优先级仍按定义顺序竞争。
- [x] 每个 ServerLevel 复用寻路缓冲区。A* 用同一张表记录父节点与代价。每次搜索重新计算地形与路径，保留 512 节点扩展预算。
- [x] 生物筛选候选时利用实体存储的独占借用读取组件，保留实时位置和同距离选择规则。无路点时合并导航查询与重置。
- [x] 观察者同步直接扫描区块桶，原地清理双向索引。回归测试覆盖远距离传送、单次离开通知和重新进入。
- [x] 同机交替运行 P9 与 P10 各三轮，核对工作量、阶段耗时、尾延迟和峰值内存。记录到[性能对照](ACTOR_ECS_BENCHMARK.md)。

## P11 · 实体同步与网络复制

- [x] P11.1 在已有 tick 性能采样中按需启用同步分项，记录移动包编码、广播、可见性和批量发送耗时。统计玩家出站缓冲区扩容次数。
- [x] P11.2 tick 末只遍历一次实体，处理脏变换并更新各维度的存活记录。保留未标脏的位置变化、同 tick 增删、转移以及入服时的显式同步。
- [x] P11.3 单维度直接核对维度名。只有跨区块时更新桶，跨区块或累计位移达到一格时重新判定可见性。按玩家桶容量与搜索范围选用遍历或坐标查找。
- [x] P11.4 延用每实体一次编码和共享包体，打包时移动已有包。先给已有观察者发位移，再核对进出视野。批量发送一次申请队列槽位及字节预算，竞争失败时回到逐包路径。
- [x] P11.5 复用移动包、待检查实体和观察者集合。高峰后缩小空闲的大向量，玩家队列仍受包数与字节双限额约束。只对服务端分配的整数 ID 索引使用 rustc-hash。
- [x] P11.6 回归 FIFO、队列溢出、稀疏与密集玩家桶、维度切换和观察者增删。交替测量 P10 与 P11 各三次，记录[性能对照](ACTOR_ECS_BENCHMARK.md)。

验收目标为 10,000 实体平均 MSPT ≤ 6.5 ms，同步阶段均值下降至少 20%，峰值 RSS 增幅不超过 5%。保持原有客户端可见性及包顺序，不增加全局锁。

## P12 · AI 与寻路预算调度

- [x] 每个 ServerLevel 每个模拟 tick 默认最多启动 24 次 A* 搜索、选择 160 个随机漫步目的地。单次 A* 仍最多扩展 512 个节点。生产环境三个维度 Actor 各有独立额度。手动在同一 ServerLevel 注册的多个维度共享额度。
- [x] 按首次请求顺序为仍需工作的生物预留名额，保持 ECS 遍历和副作用顺序。队列只保存带代数的实体句柄与排队状态。每 tick 重新判断目标、地形和动作，失活、移除或取消的请求在本轮结束时清理，未使用的预留名额当轮不补发。
- [x] 限流只影响新搜索和随机漫步目的地。已有追击路径在目标相同时继续走，仍执行碰撞与卡住检测。近战、引信、射击、恐慌、跟随和计时器照常运行。冻结期间不推进队列，统计归零。
- [x] 在 `zcraft.toml` 的 `[world_defaults]` 或单维度配置中设置 `max_path_searches_per_tick` 和 `max_stroll_starts_per_tick`，详见[配置说明](CONFIG.md)。设为 0 暂停对应新工作。程序内用 `AiBudget::UNLIMITED` 关闭两项限制。新增公开配置字段，完整构造两个配置结构体的调用方需补字段或使用默认值。
- [x] `ServerLevel::ai_work()` 返回上一 tick 启动量、延后量和待处理请求最长连续等待 tick 数。计数限制不能保证固定毫秒耗时。
- [x] 验证预算耗尽、查询顺序改变、实体 ID 复用、取消、冻结恢复、维度覆盖及引信连续性，交替测量默认与无限制负载。记录[性能对照](ACTOR_ECS_BENCHMARK.md)。

## P13 · ECS 组件布局与缓存局部性

- [x] 实测常用组件的大小和对齐。将 `GoalSelector` 的运行目标按启动顺序内联到 `MobCore`，用锁文件已有的 `tinyvec::ArrayVec`。九种目标各最多运行一次。新增目标放在 `NetherMob` 之前，并更新满容量顺序测试。
- [x] 每次 AI 感知按维度和空间格存储一份玩家记录，同时计算最近可见玩家、最近可攻击玩家。保留存活与游戏模式过滤、16 格边界和 ECS 原始查询顺序平局规则。
- [x] 物品和经验球各自在本阶段采集玩家快照。维度名每组存一次，内层循环只遍历同维度的碰撞箱或位置。保留各自的生命值、死亡、旁观者过滤和事件顺序。
- [x] 目标满容量后停止与重新启动、跨格等距离玩家、跨维度同位置物品与经验球拾取均有回归测试。组件大小测试限制 `GoalSelector` ≤ 16 字节、`MobCore` ≤ 32 字节。
- [x] 复跑战斗、寻路、预算、激活、拾取、网络与跨维度测试。同机交替测量 P12 和 P13，核对工作量及[性能对照](ACTOR_ECS_BENCHMARK.md)。

## 合并与回退

每阶段独立提交。先执行阶段验收，再按项目要求在提交前运行以下检查。合并前运行完整测试，记录被忽略或因环境未运行的用例。

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
git diff --check
```

回退时按依赖逆序撤销。会话存储与所有读写方一起回退，保留行为测试。路由协议需同时回退发送端和接收端，先停止新迁移并等在途交接完成。并行试验可直接恢复串行路径。
