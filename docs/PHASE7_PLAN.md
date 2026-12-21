# Phase 7 可执行实施计划：Moonrise 级多核并发架构与零拷贝网络引擎

本文档是 [`docs/ROADMAP.md`](ROADMAP.md) 中 **Phase 7** 的工程级可执行蓝图，严格基于当前仓库 **Phase 6 收口 + `b76c32a` 架构拆分后** 的真实代码基线以及 **Paper `26.3`（Protocol `777`、World DataVersion `5023`）** 协议契约编写。

---

## 1. 当前基线审计与五大性能瓶颈

在 `b76c32a` 完成 `ServerLevel` 子模块解耦（`PacketBroadcaster`、`DimensionRuntime`、`world_sim/`、`block_entities/` 与 `DimensionActor` / `ServerCoordinator` 雏形）后，当前基线距离 **「500 并发连接 + 5,000 活跃实体稳定 20.0 TPS（P99 MSPT < 30 ms）」** 仍存在以下 5 个明确瓶颈：

| 瓶颈维度 | 代码位置 | 当前真实问题 |
| :--- | :--- | :--- |
| **1. 发包拷贝与写放大** | [`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/net.rs`](../src/server/level/net.rs)、[`src/protocol/frame.rs`](../src/protocol/frame.rs)、[`src/server/connection.rs`](../src/server/connection.rs) | `OutboundPacket.body` 为 `Vec<u8>`，每次向 $N$ 名玩家广播克隆 $N$ 份字节数组；`spawn_chunk_view_stream` 将已缓存的 `Arc<[u8]>` 再次 `.to_vec()`；`PacketFramer::write_packet` 每包分配 3–4 个临时缓冲、每次重建 `ZlibEncoder` 并逐包 `flush()`；Play 阶段读写复用同一 `select!` 串行循环，未做批量向量写（`write_vectored`）。 |
| **2. 区块热路径异步锁** | [`src/world/manager.rs`](../src/world/manager.rs)、[`src/server/level/world_sim/mod.rs`](../src/server/level/world_sim/mod.rs)、[`src/server/level/mob_ai.rs`](../src/server/level/mob_ai.rs) | `ChunkManager` 缺少 Ticket 等级生命周期管理，区块加载按单块 `spawn_blocking` 调度；流体/红石、3D A* 寻路、投射物与刷怪热路径逐方块 `.await` 获取双层异步 `RwLock`（外层 `chunks` 表 + 内层 `Chunk`）。 |
| **3. 实体广播 $O(E \times P)$** | [`src/server/level/mod.rs`](../src/server/level/mod.rs) `handle_player_join` / `flush_dirty_transforms` | 玩家进服时下发同维度**全部**实体 `AddEntity`（无距离裁剪），移动进出追踪半径不补发 `AddEntity` / `RemoveEntities`；每 Tick 广播实体位移仍全表扫描连接，且高频发送全量 `EntityPositionSync (35)`（~58B）而非增量包。 |
| **4. 维度并发未接线** | [`src/server/mod.rs`](../src/server/mod.rs)、[`src/server/level/coordinator.rs`](../src/server/level/coordinator.rs) | `DimensionActor` / `ServerCoordinator` 已具备雏形，但 `ZCraftServer::run` 仍运行单一 `ServerLevel` 串行 Tick 全部 3 个维度，且缺少跨维度 `Respawn` / `PlayerInfoUpdate` / 全局聊天路由。 |
| **5. 同维度单核上限** | [`src/server/level/mod.rs`](../src/server/level/mod.rs) `tick()` | 当数百名玩家分散在主世界多个相距较远的区域时，所有物理、AI 与计划刻仍在单线程顺序执行，尚未按空间连通区域拆分并行计算。 |

### 1.1 架构约束与执行准则

1. **零 `unsafe` 与严格 DAG**：保持 `unsafe_code = "forbid"`，不引入循环模块依赖（`core -> nbt -> protocol -> entity -> world -> api -> server`）。
2. **现有依赖优先**：`Cargo.toml` 已引入 `bytes = "1"`、`rayon = "1"`、`flate2 = "1"`、`tokio = "1"`，Phase 7 原则上不新增重型第三方依赖。
3. **原子提交与 CI 门禁**：全阶段拆分为 **10 个原子执行步骤（Step 1 – Step 10）**，每步完成后必须全绿通过：
   - `cargo fmt --all -- --check`
   - `cargo clippy --all-targets -- -D warnings`
   - `cargo test --all-targets`

---

## 2. MC 26.3（Protocol 777）Phase 7 四大协议与并发契约陷阱

> [!WARNING]
> 经核对工作区 [`Paper`](../Paper/paper-server/src/minecraft/java/net/minecraft/network/protocol/game/) 26.3 源码与 [`assets/generated/packets.json`](../assets/generated/packets.json)，实现 Phase 7 差分移动、Bundle 合并与读写拆分时必须严格遵守以下 **4 处 26.3 专属契约**：
> 1. **`ClientboundMoveEntityPacket`（`54` / `55` / `57`）在 MC 26.3 发生破坏性变更**（见 [`ClientboundMoveEntityPacket.java`](../Paper/paper-server/src/minecraft/java/net/minecraft/network/protocol/game/ClientboundMoveEntityPacket.java) 与 [`VecDelta.java`](../Paper/paper-server/src/minecraft/java/net/minecraft/network/protocol/game/VecDelta.java)）：
>    - **`Pos (54)`**：`entity_id: VarInt` → **`properties: VarInt`**（`(on_ground ? 1 : 0) | (step_count << 1)`；线性单步移动 `step_count = 0`）→ `VecDelta.Linear(xa: i16, ya: i16, za: i16)`（**不再**在末尾写 `on_ground: bool`！）；
>    - **`PosRot (55)`**：`entity_id: VarInt` → **`properties: VarInt`** → `xa: i16, ya: i16, za: i16` → `y_rot: i8, x_rot: i8`；
>    - **`Rot (57)`**：`entity_id: VarInt` → **`on_ground: bool`（前置！）** → `y_rot: i8, x_rot: i8`；
>    - **`VecDeltaCodec` 量化规则**（见 [`VecDeltaCodec.java`](../Paper/paper-server/src/minecraft/java/net/minecraft/network/protocol/game/VecDeltaCodec.java)）：编码步长为 `round(coord * 4096.0)`，增量 `delta = encode(new) - encode(base)`；任一轴超出 `[-32768, 32767]`（即位移 $\ge 8$ 格）或距上次全量同步超过 `400 ticks` 时，必须回退发送 `EntityPositionSync (35)` 并重置 `base`。
> 2. **`ClientboundBundleDelimiterPacket (0)` 边界限制**：
>    - 空包体（0 字节），必须严格成对发送 `[BundleDelimiter, pkt_1, ..., pkt_k, BundleDelimiter]`；
>    - 原版客户端硬限制单组 Bundle 最多包含 **4096** 个内部数据包，且**严禁嵌套**（若单次追踪批量超出上限须自动切分多个 Bundle）。
> 3. **读写分离后的 AES-128-CFB8 流状态独立性**：
>    - `TcpStream::into_split()` 将连接拆分为独立读/写任务后，`Aes128Cfb8Cipher` 的加密状态（写半部）与解密状态（读半部）本就是两条独立流状态，拆分时必须将 `decrypt_cipher` 移交 `PacketReaderHalf`、`encrypt_cipher` 移交 `PacketWriterHalf`，严禁共用锁或重新初始化 IV。
> 4. **多维度并行 Actor 的全局一致性**：
>    - Tab 列表（`PlayerInfoUpdate` / `PlayerInfoRemove`）、全局聊天、全局时间（`current_tick` / `day_time`）与跨维度 `/tp` 属于跨维度状态，必须由 `ServerCoordinator` 协调，各 `DimensionActor` 仅独占维护本维度的实体、区块与追踪器。

### 2.1 Phase 7 新增 Clientbound 数据包清单（Play 状态）

| Packet ID | 协议标识符 | MC 26.3 精确字段布局 | 所属步骤 |
| :---: | :--- | :--- | :---: |
| `0` | `minecraft:bundle_delimiter` | 空包体（成对包裹同 Tick 原子实体包，单组 $\le 4096$ 包） | Step 6 |
| `54` | `minecraft:move_entity_pos` | `entity_id: VarInt`, `properties: VarInt((on_ground ? 1 : 0))`, `xa: i16`, `ya: i16`, `za: i16` | Step 6 |
| `55` | `minecraft:move_entity_pos_rot` | `entity_id: VarInt`, `properties: VarInt((on_ground ? 1 : 0))`, `xa: i16`, `ya: i16`, `za: i16`, `y_rot: i8`, `x_rot: i8` | Step 6 |
| `57` | `minecraft:move_entity_rot` | `entity_id: VarInt`, `on_ground: bool`, `y_rot: i8`, `x_rot: i8` | Step 6 |

---

## 3. 十步原子执行计划（Step 1 – Step 10）

### Step 1（7.4a）：`OutboundPacket` 零拷贝 `Bytes` 迁移与区块包零复制直传

- **目标**：彻底消除广播聊天、实体更新与区块下发时的 `Vec<u8>` 逐连接深拷贝，让一次编码在百人广播中仅做 `Arc` 原子引用计数加一。
- **变更文件**：
  - 修改 [`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/net.rs`](../src/server/level/net.rs)
  - 修改 [`src/world/chunk.rs`](../src/world/chunk.rs)、[`src/world/manager.rs`](../src/world/manager.rs)
  - 修改 [`src/server/connection.rs`](../src/server/connection.rs) 及调用 `OutboundPacket::new` 的子模块
- **核心设计**：
  - 将 `OutboundPacket.body` 由 `Vec<u8>` 改为 `bytes::Bytes`，`OutboundPacket::new(id: i32, body: impl Into<Bytes>)` 保持所有调用点零侵入兼容（`Vec<u8>` 与 `Bytes` 均可零拷贝转入，空包体用 `Bytes::new()` 零分配）；
  - 将 `Chunk::cached_packet` 由 `Option<Arc<[u8]>>` 改为 `Option<Bytes>`，`ChunkManager::encode_chunk_cached` 直接返回 `Result<Bytes>`；
  - `spawn_chunk_view_stream` 直接将缓存 `Bytes` 塞入 `OutboundPacket::new(ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, body)`，彻底移除 `body.to_vec()`；
  - `PacketBroadcaster` 新增 `broadcast_slice(&self, pkts: &[OutboundPacket])` 与按观测者迭代器发送辅助方法，配合 `Bytes::clone()` 实现真正零拷贝多播。
- **验证标准**：单测断言广播同一 `OutboundPacket` 给 100 个接收者时，所有接收者 `pkt.body.as_ptr()` 指向同一内存地址；全套现有测试零回归。

---

### Step 2（7.4b）：`PacketFramer` 读写拆分、Zlib 缓冲复用与批量向量写（`write_vectored`）

- **目标**：消除每包重建 `ZlibEncoder`、多次临时堆分配与逐包 `flush()` 系统调用，支持高并发连接下低延迟批量吐包。
- **变更文件**：
  - 修改 [`src/protocol/frame.rs`](../src/protocol/frame.rs)
  - 修改 [`src/protocol/crypto.rs`](../src/protocol/crypto.rs)（拆分独立 `DecryptCipher` / `EncryptCipher` 视图或方法）
  - 修改 [`src/server/connection.rs`](../src/server/connection.rs)
- **核心设计**：
  - **拆分 `PacketFramer::into_split(self) -> (PacketReaderHalf, PacketWriterHalf)`**：
    - `PacketReaderHalf` 独占解密 cipher 与可复用读缓冲 `read_buf: BytesMut` + 可复用 `flate2::Decompress` 实例；
    - `PacketWriterHalf` 独占加密 cipher、可复用 `flate2::Compress`（`Compression::fast()` 级或可配置压缩级别）、可复用 `staging_buf: BytesMut` 与 `wire_buf: BytesMut`；
    - 新增 `PacketWriterHalf::encode_into_wire(&mut self, packet_id: i32, body: &[u8]) -> Result<()>` 将多帧连续拼装进 `wire_buf`（单次系统调用 `write_all` 或 `write_vectored` 写出），仅在批次结束时 `flush().await` 一次。
  - **连接 Play 阶段读写分离**：
    - 在 `handle_play` 中调用 `stream.into_split()` 与 `framer.into_split()`，启动独立的异步写任务（`writer_task`）：
      - 等待首个 `out_rx.recv().await` 后，通过 `out_rx.try_recv()` 连续排空当前积压队列（上限 `64` 包或 `256 KiB`），一次性编码进 `wire_buf` 并单次写出 flush；
      - 读任务专注解码入站包并投递 `LevelAction`，写任务阻塞或客户端断流时通过 `JoinHandle` / `CancellationToken` 互相关闭清理；
    - 将出站通道由无界 `unbounded_channel` 升级为可配置上限的背压通道（如 `4096` 包，超限时主动断开慢消费者防 OOM）。
- **验证标准**：单测覆盖明文 / 压缩（阈值上下）/ AES-128-CFB8 加密下 `into_split()` 并发读写与 64 包批量合并帧往返一致性；`tests/vanilla_headless_client.rs` 全绿。

---

### Step 3（7.1a）：Moonrise 风格区块票据（`ChunkTicket`）状态机与 `rayon` 生成/光照流水线

- **目标**：引入票据驱动的区块加载/卸载生命周期，将区块生成与双通道光照传播从零散 `spawn_blocking` 统一迁移至 `rayon` 线程池。
- **变更文件**：
  - 新增 `src/world/ticket.rs`，挂载于 [`src/world/mod.rs`](../src/world/mod.rs)
  - 修改 [`src/world/manager.rs`](../src/world/manager.rs)
  - 修改 [`src/server/level/activation.rs`](../src/server/level/activation.rs)
- **核心设计**：
  - **票据等级体系（`src/world/ticket.rs`）**：
    - 定义 `TicketKind::{Player, Forced, Portal, Spawn}`，每个票据携带 `(center: ChunkPos, radius: i32, ttl_ticks: Option<u64>)`；
    - 根据某区块到所有覆盖票据的最小有效等级映射为 `ChunkLoadLevel`：
      - `EntityTicking`（玩家 `simulation_distance` 内）：执行实体物理、AI、刷怪与计划刻；
      - `Ticking`（`simulation_distance + 1`）：执行方块/流体计划刻与光照传播；
      - `Border`（`view_distance + 1`）：仅加载/缓存发包，不执行实体 Tick；
      - `Unloaded`：无活跃票据且宽限期（`chunk_unload_delay_secs`）到期后自动刷盘卸载。
    - 维护增量票据表 `TicketManager`，提供 `add_ticket` / `remove_ticket` / `move_player_ticket` / `tick_expirations(now)` / `entity_ticking_chunks()` / `drain_unload_candidates()`。
  - **Rayon 后台生成与光照流水线**：
    - 在 `ChunkManager` 中提供批量并发加载接口 `ensure_tickets_loaded(&self, positions: &[ChunkPos])`：先并发查询磁盘 `IoWorker`，未命中的新区块统一派发到 `rayon` 全局线程池并行执行 `generate_chunk` + 初始光照计算，避免阻塞 Tokio Async Worker；
    - 将 `activation.rs` 的 `sweep_idle_chunks` 切换为直接消费 `TicketManager::drain_unload_candidates()`，消除每秒全量遍历所有已加载区块的开销。
- **验证标准**：单测验证玩家移动时票据增删使区块准确在 `Border <-> Ticking <-> EntityTicking -> Unloaded` 之间迁移；`Portal` 临时票据在 TTL 到期后自动回收并触发安全刷盘卸载。

---

### Step 4（7.1b）：Tick 内无锁同步区块视图（`TickChunkCache`）与热路径去 `.await` 化

- **目标**：消除 `ServerLevel` Tick 热路径（物理、寻路、流体、红石、投射物、自然刷怪）中逐方块 `.await` 获取异步 `RwLock` 的调度与锁竞争开销。
- **变更文件**：
  - 新增 `src/world/tick_cache.rs`，挂载于 [`src/world/mod.rs`](../src/world/mod.rs)
  - 修改 [`src/world/manager.rs`](../src/world/manager.rs)
  - 修改 [`src/server/level/world_sim/mod.rs`](../src/server/level/world_sim/mod.rs)、[`src/server/level/world_sim/fluid_redstone.rs`](../src/server/level/world_sim/fluid_redstone.rs)、[`src/server/level/mob_ai.rs`](../src/server/level/mob_ai.rs)、[`src/server/level/projectiles.rs`](../src/server/level/projectiles.rs)、[`src/server/level/spawner.rs`](../src/server/level/spawner.rs)
- **核心设计**：
  - **`ChunkHandle` 同步读写优化**：将 `ChunkManager` 内部单块锁由 `tokio::sync::RwLock<Chunk>` 演进为 `std::sync::RwLock<Chunk>`（单块读写均为纳秒级内存操作，从不跨越 `.await` 点持有锁；磁盘 I/O 与生成在锁外完成），外层索引表亦采用短临界区 `std::sync::RwLock<HashMap<ChunkPos, ChunkHandle>>`！
  - **Tick 级同步缓存视图（`TickChunkCache`）**：
    - 每 Tick 开始前（或按需惰性缓存）收集当前维度已加载区块句柄到本地 `HashMap<ChunkPos, ChunkHandle>`（配合单元素 `last_pos / last_handle` 局部性槽位，相邻方块连续访问命中率 > 90%）；
    - 提供 **完全同步、零 `.await`** 的 API：`get_block(pos) -> u32`、`set_block(pos, state) -> bool`（自动记录 `modified_chunks: HashSet<ChunkPos>`）、`get_sky_light(pos) -> u8`、`get_block_light(pos) -> u8`、`is_solid(pos) -> bool`；
    - Tick 末统一对 `modified_chunks` 批量执行一次去重 `relight_around` 与区块包缓存失效，避免同一 Tick 内多次改块重复重算光照。
  - **热路径去 `.await` 改造**：
    - `world_sim/fluid_redstone.rs`、`mob_ai.rs`（3D 地形寻路 `walkable_cache` 与爆炸拆块）、`projectiles.rs`（射线碰撞）、`spawner.rs`（刷怪候选高度与光照检查）全面切换为同步调用 `&mut TickChunkCache`。
- **验证标准**：单测验证 `TickChunkCache` 连续读写与 `ChunkManager` 数据完全一致且正确触发 `modified_chunks` 光照更新；基准测试确认 100 玩家 + 100 寻路生物场景下 Tick MSPT 显著下降。

---

### Step 5（7.2a）：空间网格实体追踪器（`SpatialEntityTracker`）与进出视野自动同步

- **目标**：将实体广播与可见性维护由全服/全维度线性扫描降为按区块分桶的局部 $O(k)$ 索引，实现玩家移动进出追踪半径时的自动 `AddEntity` / `RemoveEntities` 生命周期管理。
- **变更文件**：
  - 新增 `src/server/level/tracker.rs`，挂载于 [`src/server/level/mod.rs`](../src/server/level/mod.rs)
  - 修改 [`src/server/level/dimension.rs`](../src/server/level/dimension.rs)（将 `SpatialEntityTracker` 挂入 `DimensionRuntime`）
  - 修改 [`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/mob_ai.rs`](../src/server/level/mob_ai.rs)、[`src/server/level/inventory.rs`](../src/server/level/inventory.rs)
- **核心设计**：
  - **空间分桶索引**：
    - `SpatialEntityTracker` 维护：
      - `by_chunk: HashMap<ChunkPos, SmallVec/Vec<EntityId>>`（按区块分桶的所有实体）；
      - `player_chunks: HashMap<ChunkPos, Vec<EntityId>>`（仅按区块分桶的在线玩家，加速观测者查询）；
      - `tracked: HashMap<EntityId, TrackedEntity>`，记录每个实体的 `chunk: ChunkPos`、`tracking_range_chunks: i32`（玩家/生物 `4` 区块 = 64 格、掉落物/投射物 `4` 区块、末影龙 `10` 区块）、`observers: HashSet<EntityId>` 及上次同步的量化位姿状态（供 Step 6 使用）。
  - **增量观测者维护**：
    - 实体生成（`on_entity_spawn`）：仅扫描其 `tracking_range_chunks` 内的 `player_chunks`，加入 `observers` 并只向这些玩家发送 `AddEntity` + 初始 `SetEntityData` + `SetEquipment`；
    - 实体/玩家跨区块移动（`on_entity_move`）：更新 `by_chunk` / `player_chunks` 桶，仅对进出视距差集的玩家派发 `AddEntity`（新进入）或 `RemoveEntities`（离开视野）；
    - 实体销毁/玩家离服（`on_entity_remove`）：仅向其 `observers` 广播 `RemoveEntities` 并清理反向索引；
    - 改造 `handle_player_join`：移除遍历全维度 `self.entities` 的旧逻辑，改为统一由 `SpatialEntityTracker` 按视野派发初始可见实体。
- **验证标准**：集成测试验证玩家 A 与玩家 B 相距 100 格进服时互不收到 `AddEntity`；A 向 B 走近至 `< 64` 格自动触发双向 `AddEntity` + 装备同步；再次走远至 `> 64` 格自动收到 `RemoveEntities`。

---

### Step 6（7.2b）：MC 26.3 差分移动编码（`VecDelta`）与 `BundleDelimiter` 批合并

- **目标**：用紧凑的 MC 26.3 增量移动包替代高频全量 `EntityPositionSync`，并用 `BundleDelimiter` 合并同 Tick 实体状态包，将高密度场景网络带宽降低 **60%–75%**。
- **变更文件**：
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)
  - 修改 [`src/server/level/tracker.rs`](../src/server/level/tracker.rs)、[`src/server/level/mod.rs`](../src/server/level/mod.rs)
- **核心设计**：
  - **精确 26.3 编码器（`src/protocol/packets.rs`）**：
    - 实现 `VecDeltaCodec`：`encode_coord(v: f64) -> i64 { (v * 4096.0).round() as i64 }`、`try_delta(base, next) -> Option<(i16, i16, i16)>`；
    - 实现 `encode_bundle_delimiter() -> Bytes`（Packet ID `0`，空包体）；
    - 实现 `encode_move_entity_pos(id, dx, dy, dz, on_ground)`（ID `54`：`VarInt(id)`, `VarInt(on_ground as i32)`, `i16(dx)`, `i16(dy)`, `i16(dz)`）；
    - 实现 `encode_move_entity_pos_rot(id, dx, dy, dz, yaw, pitch, on_ground)`（ID `55`：`VarInt(id)`, `VarInt(on_ground as i32)`, `i16(dx..dz)`, `i8(yaw_byte)`, `i8(pitch_byte)`）；
    - 实现 `encode_move_entity_rot(id, yaw, pitch, on_ground)`（ID `57`：`VarInt(id)`, `bool(on_ground)`, `i8(yaw_byte)`, `i8(pitch_byte)`）。
  - **差分决策与 Bundle 合并（`tracker.rs`）**：
    - `TrackedEntity` 维护 `synced_base: Vec3`、`synced_yaw: i8`、`synced_pitch: i8`、`synced_head_yaw: i8`、`ticks_since_full_sync: u16`；
    - `flush_dirty_transforms` 对每个脏实体按需选择最小包：
      - 位移超 `i16` 范围或 `ticks_since_full_sync >= 400`：发 `EntityPositionSync (35)` 并重置 `synced_base`；
      - 仅位移：发 `MoveEntityPos (54)`；仅旋转：发 `MoveEntityRot (57)`；位移+旋转：发 `MoveEntityPosRot (55)`；
      - 仅当 `head_yaw_byte != synced_head_yaw` 时附发 `RotateHead (85)`；
      - 仅向该实体的 `tracked.observers` 广播（零全服遍历！）。
    - **Bundle 打包**：实体新进入玩家视野时的 `[AddEntity, SetEntityData, SetEquipment, RotateHead]` 序列使用 `[BundleDelimiter, ..., BundleDelimiter]` 包裹，确保原版客户端在单帧内原子渲染完整实体与装备（防止闪烁）；自动按 `4096` 子包上限切片。
- **验证标准**：单测验证 `VecDeltaCodec` 边界值（`±7.99` 格走差分、`±8.01` 格自动回退 `EntityPositionSync`）与 3 个移动包字节布局完全匹配 Paper 26.3；高密度 100 玩家移动场景出站字节数下降 $\ge 60\%$。

---

### Step 7（7.3a）：多维度并行 `DimensionActor` 生产接线与跨维度原子协议闭环

- **目标**：将主世界、下界与末地从单一 `ServerLevel` 拆分为 3 个真正并行运行的 20 TPS `DimensionActor`，打通完整生产级跨维度路由与传送协议。
- **变更文件**：
  - 修改 [`src/server/level/coordinator.rs`](../src/server/level/coordinator.rs)
  - 修改 [`src/server/mod.rs`](../src/server/mod.rs)、[`src/server/connection.rs`](../src/server/connection.rs)
  - 修改 [`src/server/level/dimension.rs`](../src/server/level/dimension.rs)、[`src/server/level/mod.rs`](../src/server/level/mod.rs)
- **核心设计**：
  - **统一连接路由句柄（`LevelRouter`）**：
    - 在 `coordinator.rs` 中将 `LevelHandle` 扩展或封装为 `LevelRouter`（支持单 `ServerLevel` 测试模式与多 `DimensionActor` 生产模式）：维护并发可读的 `Arc<std::sync::RwLock<HashMap<EntityId, DimensionHandle>>>` 路由表，使 `connection.rs` 解码 `LevelAction` 后零额外转发直接投递至玩家当前所在维度 Actor；
    - 协调器维护全局 `GlobalPlayerList`（在线玩家 UUID/Name/Properties、全局广播聊天、全局 `PlayerInfoUpdate`/`PlayerInfoRemove`、主世界驱动的 `SyncClock` 时钟同步）。
  - **跨维度传送闭环**：
    - 当某 `DimensionActor` 内玩家触发下界/末地传送门、死亡跨维度重生或 `/tp` 跨维度指令时，发出 `CoordinatorEvent::RequestTransfer { entity_id, target_dim, target_pos, respawn_meta }`；
    - 协调器执行原子交接：源维度移除实体并向其 `observers` 广播 `RemoveEntities` -> 更新 `LevelRouter` 路由表 -> 目标维度接收实体、发送 `ClientboundRespawnPacket (79)` + `PlayerPosition` + 目标维度区块视野流 + 重建 `SpatialEntityTracker` 可见实体（若为末地同步 Boss 血条与末影龙）。
  - **`ZCraftServer::bind` / `run` 切换**：
    - 将 `ZCraftServer` 接入 `ServerCoordinator`，分别独立 spawn `overworld`、`the_nether`、`the_end` 三个 `DimensionActor`，各维度 Tick 耗时互不阻塞。
- **验证标准**：集成测试验证 3 个维度同时在多核下并行执行 20 TPS Tick（主世界重负载不拖慢下界/末地 Tick），玩家穿过下界传送门和末地传送门往返后背包、状态、其他玩家可见性与 Tab 列表 100% 正常。

---

### Step 8（7.3b）：同维度区域化并行 Tick 调度器（`RegionScheduler` — Folia 演进底座）

- **目标**：在单个维度内按活跃区块连通分量动态划分子区域（Region），使分散在不同区域的玩家集群随 CPU 核心数线性扩展，为 Folia 级区域化并行奠定无数据竞争底座。
- **变更文件**：
  - 新增 `src/server/level/region.rs`，挂载于 [`src/server/level/mod.rs`](../src/server/level/mod.rs)
  - 修改 [`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/mob_ai.rs`](../src/server/level/mob_ai.rs)、[`src/server/level/projectiles.rs`](../src/server/level/projectiles.rs)
- **核心设计**：
  - **动态区域划分（`RegionPartitioner`）**：
    - 基于当前维度 `TicketManager::entity_ticking_chunks()`，将任意中心距（Chebyshev）$\le 4$ 区块（含 2 区块安全缓冲半径）的活跃区块通过 **并查集（Union-Find）** 合并为互不相交的连通区域 `Vec<TickRegion>`；
    - 每个 `TickRegion` 拥有不相交的区块集合 `chunks: HashSet<ChunkPos>` 与落在该区域内的实体 ID 列表 `entities: Vec<EntityId>`。
  - **安全分阶段并行执行（零 `unsafe`）**：
    - 当 `regions.len() == 1` 时走零开销单区域快路径；
    - 当 `regions.len() >= 2` 时，将各区域的只读快照（实体位姿、区块句柄集合、世界配置）与独立可写输出缓冲 `RegionTickDelta`（实体新位置/速度、伤害意图、方块变更、生成/销毁请求、待发数据包）交给 `rayon::scope` 并行计算（覆盖 Mob AI 3D 寻路、投射物弹道步进、掉落物物理与局部流体计划刻）；
    - **屏障归并（Barrier Commit）**：`rayon::scope` 结束后在主 Actor 顺序应用各区域的 `RegionTickDelta`（包含极少数跨区交互事件如长距离箭矢飞入相邻区域），彻底规避跨区域死锁与借用冲突。
- **验证标准**：单测验证 4 组相距 500 格的玩家+生物集群被稳定划分为 4 个独立 `TickRegion`；对比串行与并行执行结果（实体最终坐标、方块变更、伤害结算）完全确定一致，且 4 区域并行吞吐明显高于单区域串行。

---

### Step 9（验证 1）：原版 26.3 字节码互操作回归与 Phase 7 综合集成测试

- **目标**：用真实 MC 26.3 客户端 `StreamCodec` 验证所有新增差分移动包、Bundle 合并包与多维度并行传送零解码异常，并建立 Phase 7 回归安全网。
- **变更文件**：
  - 修改 [`tools/vanilla-client-test/VanillaHeadlessClient.java`](../tools/vanilla-client-test/VanillaHeadlessClient.java)
  - 修改 [`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs)
  - 新增 `tests/phase7_smoke.rs`
- **核心设计**：
  - **MC 26.3 真实客户端互操作（`"phase7"` 场景）**：
    - 启动 ZCraft 服务并连接 2 个无头客户端：
      1. 触发小幅移动（验证 `MoveEntityPos (54)` / `MoveEntityPosRot (55)`）、原地转头（验证 `MoveEntityRot (57)` + `RotateHead (85)`）与大距离瞬移（验证回退 `EntityPositionSync (35)`）；
      2. 触发远近拉扯验证 `SpatialEntityTracker` 自动 `RemoveEntities` 与重新进入视野的 `BundleDelimiter (0)` 包裹批次（`AddEntity + SetEntityData + SetEquipment`）；
      3. 触发跨维度 `DimensionActor` 传送至下界并返回主世界；
      4. 断言真实 MC 26.3 客户端 `packetErrors == 0` 且客户端解码后的实体最终坐标误差 `< 1 / 4096`。
  - **`tests/phase7_smoke.rs`**：
    - 覆盖 `Bytes` 零拷贝广播、`PacketFramer::into_split()` 批量压缩加密、票据状态机生命周期、`TickChunkCache` 同步读写与去重重算光照、`SpatialEntityTracker` 视野进出、`ServerCoordinator` 3 维度并行运行与跨维原子转移、`RegionScheduler` 多区域并行一致性。
- **验证标准**：`cargo test --all-targets`（含 Java 无头客户端互操作用例）100% 通过。

---

### Step 10（验证 2）：500 并发连接 + 5,000 活跃实体极限压测与内存剖析

- **目标**：扩展 [`examples/stress_bench.rs`](../examples/stress_bench.rs) 兑现 [`docs/ROADMAP.md`](ROADMAP.md) Phase 7 性能验收标准，形成可复现的 Release 基准报告。
- **变更文件**：
  - 修改 [`examples/stress_bench.rs`](../examples/stress_bench.rs)
- **核心设计**：
  - 在 `stress_bench.rs` 中新增 3 组 Phase 7 专项基准：
    1. **`[5] 500 Players + 5,000 Active Entities Tick MSPT & RSS`**：在分散多区域世界模拟 500 名移动玩家 + 5,000 个活跃生物/掉落物持续 100 Ticks，统计 avg / P95 / P99 / max MSPT、每 Tick 出站字节数与进程常驻内存（RSS，通过 `getrusage` / `/proc/self/statm` 或 `ps` 采样）；
    2. **`[6] Multi-Dimension & Regionized Parallel Scaling`**：对比 4 个相距 500 格集群在单区域串行 vs `RegionScheduler` 并行下的 MSPT 加速比，以及主世界+下界+末地 3 个 `DimensionActor` 并行吞吐；
    3. **`[7] 500 Concurrent TCP Bots Broadcast & Compression Throughput`**：真实 loopback TCP 上 500 并发连接（启用 Zlib 压缩）同时登录并高频移动广播，测量端到端延迟与带宽压缩收益。
- **验收标准**：
  - 500 并发连接 + 5,000 活跃实体场景稳定维持 **20.0 TPS（P99 MSPT < 30.0 ms）**；
  - 进程常驻内存（RSS）控制在同负载 Paper 26.3 的 **25% 以内**（目标 `< 512 MiB`）。

---

## 4. 全链路回归与验收测试矩阵

| 测试层级 | 目标文件 | 核心验收用例 |
| :--- | :--- | :--- |
| **底层并发与协议单测** | `src/protocol/frame.rs`, `src/protocol/packets.rs`, `src/world/ticket.rs`, `src/world/tick_cache.rs`, `src/server/level/tracker.rs`, `src/server/level/region.rs` | 1. `Bytes` 零拷贝指针复用与 `PacketFramer::into_split()` 批量压缩加密；<br>2. `VecDeltaCodec` 量化精度与 `54`/`55`/`57`/`0` 字节布局；<br>3. `TicketManager` 等级跃迁与 TTL 自动卸载；<br>4. `TickChunkCache` 同步读写零 `.await`；<br>5. `RegionPartitioner` 并查集连通分量划分与并行/串行结果等价性。 |
| **Phase 7 综合集成测试** | `tests/phase7_smoke.rs`（新增） | 1. 玩家进出 64 格追踪半径自动 `AddEntity` / `RemoveEntities`；<br>2. 3 个 `DimensionActor` 并行 20 TPS 与跨维度传送状态闭环；<br>3. 多区域并发移动、寻路与投射物命中一致性。 |
| **原版 26.3 字节码互操作** | [`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs), [`tools/vanilla-client-test/VanillaHeadlessClient.java`](../tools/vanilla-client-test/VanillaHeadlessClient.java) | 真实 MC 26.3 客户端 `StreamCodec` 解码 `MoveEntityPos (54)`、`MoveEntityPosRot (55)`、`MoveEntityRot (57)`、`BundleDelimiter (0)` 及跨维度 `DimensionActor` 传送，断言 `packetErrors == 0`。 |
| **极限性能与内存压测** | [`examples/stress_bench.rs`](../examples/stress_bench.rs) | Release 模式 `500 连接 + 5,000 活跃实体` 稳定 `20.0 TPS`、`P99 MSPT < 30 ms`、RSS 内存 `< 25% Paper`。 |

---

## 5. 推荐执行顺序依赖图

```mermaid
flowchart TD
    S1["Step 1: OutboundPacket 零拷贝 Bytes 与区块包直传"] --> S2["Step 2: PacketFramer 读写拆分、Zlib 复用与批量 write_vectored"]
    S3["Step 3: Moonrise 票据状态机与 Rayon 生成/光照流水线"] --> S4["Step 4: TickChunkCache 同步区块视图与热路径去 .await"]
    S1 --> S5["Step 5: SpatialEntityTracker 空间分桶与视野进出同步"]
    S4 --> S5
    S5 --> S6["Step 6: MC 26.3 VecDelta 差分移动包与 BundleDelimiter 合并"]
    S2 --> S7["Step 7: 多维度并行 DimensionActor 生产接线与跨维协议闭环"]
    S4 --> S7
    S6 --> S7
    S4 --> S8["Step 8: 同维度 RegionScheduler 区域化并行 Tick 调度器"]
    S7 --> S8
    S6 --> S9["Step 9: 原版 26.3 字节码互操作回归与 phase7_smoke"]
    S8 --> S9
    S9 --> S10["Step 10: 500 连接 + 5,000 实体压测与内存验收"]
```
