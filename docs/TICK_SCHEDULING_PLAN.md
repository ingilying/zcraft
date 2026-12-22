# 游戏刻（Game Tick）调度重构计划

本文档对比 `Paper/` 源码（`MinecraftServer.java`、`ServerLevel.java`、`LevelTicks.java`）梳理当前 `zcraft` 游戏刻调度的全部缺陷，并按依赖关系与优先级排出可执行任务列表。

---

## 背景与核心差距

| 维度 | 原版 / Paper 实现 | zcraft 当前实现 | 主要影响 |
|---|---|---|---|
| 主循环时钟 | 基于绝对截止时间 `nextTickTimeNanos`，支持有限追赶（默认 `catchup = 5`）与过载告警 | `tokio::time::interval` + `MissedTickBehavior::Skip` | 轻微超过 50ms 即丢相位掉 TPS，无追赶与过载提示 |
| Action 批处理 | tick 开头集中处理网络包，计入 MSPT | `coordinator.rs` 在 `select!` 间隙直接 `handle_message().await` | 破坏 tick 原子性、耗时不计入 MSPT、高频发包饥饿 tick |
| 计划刻队列 | `blockTicks` 与 `fluidTicks` 分离，各上限 `65536`，按 `ChunkPos` 分容器且校验 `tickCheck` | 单一全局 `BinaryHeap`，总上限 `256`，不检查区块加载状态 | 流体更新会饿死红石，且可能访问已卸载区块 |
| 单 tick 顺序 | 天气/时间 -> 计划刻 -> 区块/刷怪 -> 方块事件 -> 实体 -> 方块实体 | 下落方块、TNT、熔炉、漏斗跑在玩家与实体之前，天气在计划刻之后 | 漏斗吸物、TNT 伤害、红石时序与原版错位 1 tick |
| 周期同步与保存 | 每 20 tick 广播时间同步；定时增量保存玩家、脏区块与 `level.dat` | 无 20 tick 客户端时间广播；`mod.rs` 无定时保存，`coordinator.rs` 仅保存玩家 | 客户端昼夜漂移；异常退出丢失地图区块进度 |
| 网络 Flush & 空服休眠 | 帧首 `suspendFlushing` 帧尾 `resumeFlushing`；空服/空维度暂停重负载 tick | 每包直发；0 人在线仍满负荷跑全量 20 TPS | 小包系统调用过多；空服 CPU 空转 |

---

## 排序后的修复任务列表

按依赖关系从底层时钟、队列、阶段顺序到外围同步与优化依次实施：

### Task 1 [P0]：主循环截止时间调度器与有限追赶（Catchup）
- **对照源码**：`Paper/.../server/MinecraftServer.java`（`runServer`、`tickSchedule`、`haveTime`）
- **涉及文件**：
  - 新增或扩展 `src/server/tick.rs`（`TickScheduler`）
  - `src/server/level/mod.rs`（`ServerLevel::run`）
  - `src/server/level/coordinator.rs`（`DimensionActor::run`）
- **具体内容**：
  1. 实现共享 `TickScheduler`，基于绝对截止时间 `next_deadline: Instant` 计算下次 tick 时间，替代 `MissedTickBehavior::Skip`。
  2. 实现 Paper 风格有限追赶：默认 `catchup_ticks = 5`，落后不超过 5 帧时连续追赶，超过时快进截止时间并输出过载告警日志（`Can't keep up!`）。
  3. 提供 `have_time(&self) -> bool` 剩余时间预算接口，供 tick 内限流与 tick 间隙延迟任务消化使用。
- **验收标准**：单次模拟卡顿 80ms 后能在后续 1~2 帧追回至 20 TPS；落后超过 `catchup_ticks` 时正确跳帧并记录日志。

---

### Task 2 [P0]：统一 `coordinator.rs` 与 `mod.rs` 的 Action 批处理边界
- **对照源码**：`Paper/.../server/MinecraftServer.java`（`processPacketsAndTick`、`tickChildren`）
- **涉及文件**：
  - `src/server/level/coordinator.rs`（`DimensionActor::run`、`handle_message`）
  - `src/server/level/mod.rs`（`ServerLevel::run`、`ServerLevel::tick`）
- **具体内容**：
  1. 在 `DimensionActor::run` 的 `tokio::select!` 中，收到 `DimensionMessage::Action(action)` 时仅入队到 `self.level.pending_actions`，不再在 tick 间隙直接 `.await` 执行。
  2. 控制/同步消息（如 `TransferIn`、`QuerySummary`、`SaveDirty`、`SyncClock`）按队列有序在 tick 边界或独立控制路径安全处理，避免与世界状态并发错位。
  3. 保证玩家操作执行耗时完整计入 `TickMetrics` MSPT，且单帧对 `action_rx` 的拉取不会饿死 `ticker`。
- **验收标准**：多维度模式下所有玩家 `Action` 均在 `tick()` 内部统一执行，MSPT 统计准确包含玩家包处理耗时。

---

### Task 3 [P0]：拆分 `block_ticks` / `fluid_ticks` 并按区块容器管理
- **对照源码**：`Paper/.../world/ticks/LevelTicks.java`、`ServerLevel.java`（`blockTicks` / `fluidTicks`）
- **涉及文件**：
  - `src/world/ticks.rs`（`LevelTicks`）
  - `src/server/level/dimension.rs`（`DimensionRuntime`、`schedule_dim_tick`）
  - `src/server/level/world_sim/fluid_redstone.rs`（`process_scheduled_ticks`）
- **具体内容**：
  1. 重构 `LevelTicks` 为按 `ChunkPos` 分容器（`HashMap<ChunkPos, ChunkTicks>`），执行前通过回调 `chunk_is_ticking(ChunkPos) -> bool` 过滤未加载/非 ticking 区块；提供 `remove_chunk(ChunkPos)` 供区块卸载时清理/导出。
  2. 在 `DimensionRuntime` 中将单一 `ticks` 拆分为独立的 `block_ticks`（处理 `Redstone` / `Block`，上限 `65536`）和 `fluid_ticks`（处理 `Fluid`，上限 `65536`）。
  3. `process_scheduled_ticks` 严格按原版顺序先跑完 `block_ticks`，再跑 `fluid_ticks`。
- **验收标准**：单帧注入 >500 个流体计划刻时，红石计划刻不受任何阻塞且同帧按优先级正常触发；已卸载区块内的计划刻不会被错误执行。

---

### Task 4 [P1]：按原版 `ServerLevel.tick` 重排单帧内部阶段顺序
- **对照源码**：`Paper/.../server/level/ServerLevel.java`（`tick` lines 804–930）
- **涉及文件**：
  - `src/server/level/mod.rs`（`ServerLevel::tick`）
- **具体内容**：
  将 `ServerLevel::tick` 重排为与原版一致的确定性阶段顺序：
  1. **输入批处理**：消费本帧 `pending_actions`
  2. **天气与时间**：`tick_weather`（含睡眠跳夜检查） -> 推进 `current_tick` / `day_time`
  3. **计划刻**：`process_block_ticks` -> `process_fluid_ticks`
  4. **区块源刻**：`tick_random_blocks` -> `tick_natural_spawning` -> 受 `have_time` 约束的 `sweep_idle_chunks`
  5. **方块事件**：`run_block_events`（见 Task 5）
  6. **实体阶段**：`tick_dragon_fight` -> `update_entity_activation` -> 玩家挖掘/生存/环境 -> 物品/经验球/流体推力/载具/村民/生物/弹射物 -> **下落方块（`tick_falling_blocks`）** -> **点燃 TNT（`tick_primed_tnt`）**
  7. **方块实体阶段**：`tick_active_furnaces` -> `tick_workstations` -> `tick_hoppers` -> `tick_pressure_plates`
  8. **同步与清理**：`flush_dirty_transforms` -> 批量 flush 网络包（见 Task 7）
- **验收标准**：现有 `phase5_smoke`、`phase8_gameplay_smoke`、`placement_validation` 全部通过；新增顺序测试验证掉落物生成与漏斗吸取、TNT 爆炸与实体结算符合原版同帧顺序。

---

### Task 5 [P1]：引入 `BlockEvent` 队列（`runBlockEvents`）
- **对照源码**：`Paper/.../server/level/ServerLevel.java`（`blockEvents`、`blockEvent`、`runBlockEvents`）
- **涉及文件**：
  - `src/server/level/dimension.rs`（`DimensionRuntime::block_events`）
  - `src/server/level/world_sim/piston_tnt.rs`（活塞动作接入）
  - `src/server/level/mod.rs`（在 `chunkSource` 之后、`entities` 之前调用 `run_block_events`）
- **具体内容**：
  1. 定义 `BlockEvent { pos, block_state_id, event_id, event_param }` 并在 `DimensionRuntime` 中维护去重 FIFO 队列。
  2. 将活塞伸出/收回等方块事件接入队列执行，确保同 tick 多次触发去重且执行时机位于区块刻之后、实体刻之前。
- **验收标准**：活塞连续红石触发不再重复排队，事件按 FIFO 顺序在 `run_block_events` 阶段结算。

---

### Task 6 [P1]：周期性时间同步（20 tick）与全量定时自动保存（6000 tick）
- **对照源码**：`Paper/.../server/MinecraftServer.java`（`forceGameTimeSynchronization`、`autosavePeriod`）
- **涉及文件**：
  - `src/server/level/mod.rs`
  - `src/server/level/coordinator.rs`
- **具体内容**：
  1. 每 20 tick 向在线玩家广播 `PLAY_CB_SET_TIME`（包含最新 `current_tick` 与 `day_time`）；在 `coordinator.rs` 中主世界每 20 tick 广播给自身玩家并通过 `ClockSync` -> `SyncClock` 同步并广播给其他维度玩家。
  2. 统一 `ServerLevel::run` 与 `DimensionActor::run` 的定时自动保存（默认每 6000 tick，可配置）：保存玩家数据（`save_all_players`）、`level.dat`（`save_level_data`）与所有脏区块（`save_all_dimensions` / `save_local_dimensions`）。
- **验收标准**：集成测试验证连续 tick 20 次后在线玩家收到 `PLAY_CB_SET_TIME`；达到自动保存间隔后脏区块和 `level.dat` 被正确落盘。

---

### Task 7 [P2]：网络包按 tick 批量 Flush（`suspendFlushing` / `resumeFlushing`）
- **对照源码**：`Paper/.../server/MinecraftServer.java`（`suspendFlushing` / `resumeFlushing`）
- **涉及文件**：
  - `src/server/level/net.rs`（`PacketBroadcaster`）
  - `src/server/level/mod.rs`
- **具体内容**：
  1. 在 `PacketBroadcaster` 中增加帧内缓冲模式（`begin_tick_batch` / `flush_tick_batch`），将单 tick 内发给同一玩家的多个数据包合并批量投递，减少 channel 唤醒与 socket 写入次数。
  2. 在 `ServerLevel::tick` 开头开启缓冲、末尾统一 flush。
- **验收标准**：单 tick 内向同一玩家发送多个包时仅触发一次批量 flush，且包顺序严格保持不变。

---

### Task 8 [P2]：空服休眠与维度 `emptyTime` 暂停机制
- **对照源码**：`Paper/.../server/MinecraftServer.java`（`pauseWhenEmptySeconds`）、`ServerLevel.java`（`emptyTime < 300`）
- **涉及文件**：
  - `src/server/level/mod.rs`
  - `src/server/level/coordinator.rs`
  - `src/server/config.rs`（可选配置 `pause_when_empty_seconds`）
- **具体内容**：
  1. 为每个维度维护 `empty_ticks: u32`：当维度无在线玩家且无活跃强加载 ticket 时递增，有玩家加入时清零。
  2. 达到 `empty_ticks >= 300` 时跳过实体、方块实体与自然刷怪 tick；全服持续无人超过 `pause_when_empty_seconds`（默认 60s）时触发一次自动保存并进入休眠（仅处理区块卸载、控制消息与新连接接入）。
- **验收标准**：无玩家超过阈值后实体/方块实体/刷怪停止消耗 CPU；新玩家加入时立即唤醒恢复正常 20 TPS。

---

### Task 9 [P2]：`TickRateManager` 与游戏规则联动
- **对照源码**：`Paper/.../world/TickRateManager.java`、`MinecraftServer.java`
- **涉及文件**：
  - `src/server/tick.rs`（`TickRateManager`）
  - `src/server/level/mod.rs`
  - `src/server/command.rs`（可选：`/tick rate`、`/tick freeze`、`/tick unfreeze`、`/tick sprint`）
- **具体内容**：
  1. 实现基础 `TickRateManager`，管理 `tick_rate`（默认 20.0）、`frozen` 与 `sprint_ticks_remaining`。
  2. 与 `TickScheduler` 联动（sprint 时跳过等待、rate 变化时动态调整 `tick_duration`），并在 `frozen` 时暂停世界时间、天气、计划刻与非玩家实体 tick。
- **验收标准**：`frozen = true` 时玩家移动与交互仍正常响应，世界时间/计划刻/生物暂停；`sprint` 模式下可无等待快速推进指定 tick 数。

---

### Task 10 [贯穿验证]：调度专项单元测试与集成测试
- **涉及文件**：
  - `src/server/tick.rs`（`TickScheduler` / `TickRateManager` 单元测试）
  - `src/world/ticks.rs`（分区块 `LevelTicks`、双队列隔离、卸载清理单元测试）
  - 新增 `tests/tick_scheduling.rs`（端到端调度集成测试）
- **覆盖场景**：
  1. 追赶与跳帧边界（1~5 帧追赶、>5 帧跳帧）。
  2. 流体刻洪峰不阻塞红石计划刻。
  3. 实体先于方块实体执行的同帧确定性顺序。
  4. 每 20 tick 自动向客户端广播 `PLAY_CB_SET_TIME`。
  5. 自动保存触发脏区块、玩家与 `level.dat` 落盘。
  6. 空维度 `emptyTime >= 300` 休眠与玩家进入唤醒。
  7. 全量现有测试套件（`cargo test`）与 `cargo clippy -- -D warnings` 零回归。
