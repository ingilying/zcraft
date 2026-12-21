# Phase 8 可执行实施计划：群组网络、生产级运维与安全加固

本文档是 [`docs/ROADMAP.md`](ROADMAP.md) 中 **Phase 8** 的工程级可执行蓝图，严格基于当前仓库真实代码基线以及 **Paper `26.3`（Protocol `777`、World DataVersion `5023`）** 协议契约编写，目标是将 ZCraft 打造成可接入 Velocity 群组网关、支持 7×24 小时无人值守运维的生产级 Minecraft 服务端。

---

## 1. 当前基线审计与五大生产缺口

对照当前源码逐项排查，距离生产部署存在以下 5 个明确缺口：

| 维度 | 代码位置 | 当前真实缺口 |
| :--- | :--- | :--- |
| **1. 群组代理透传** | [`src/server/connection.rs`](../src/server/connection.rs)、[`src/server/config.rs`](../src/server/config.rs) | Login 阶段仅支持直连离线或 Mojang 在线认证，无 Velocity Modern Forwarding（`velocity:player_info` HMAC-SHA256）、BungeeCord Forwarding 或 HAProxy PROXY v2 真实 IP 透传；虽已识别 `ClientIntent::Transfer`，但尚无 `ClientboundTransferPacket` 下发与 `/transfer` 指令。 |
| **2. 控制台与远程运维** | [`src/server/command.rs`](../src/server/command.rs) | `execute_command(level, entity_id, raw)` 强耦合玩家 `EntityId`，无法从服务端 `stdin` 控制台或 Source RCON 执行命令；仅实现 9 条基础命令，缺少 `/kick`、`/ban`、`/whitelist`、`/op`、`/give`、`/gamerule`、`/weather`、`/difficulty` 等生产指令。 |
| **3. 访问控制持久化** | [`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/config.rs`](../src/server/config.rs) | `ops` 仅从 `zcraft.toml` 只读加载，运行时无动态增删落盘；缺少原版标准 `ops.json`、`whitelist.json`、`banned-players.json`、`banned-ips.json` 校验与登录拦截。 |
| **4. 可观测与防损坏落盘** | [`src/server/tick.rs`](../src/server/tick.rs)、[`src/world/level_data.rs`](../src/world/level_data.rs)、[`src/server/level/player_data.rs`](../src/server/level/player_data.rs) | `TickMetrics` 仅记录最后单次 MSPT 与总 Tick 数（无分位数、分阶段耗时剖析与 Prometheus `/metrics` 导出）；`level.dat` 与 `playerdata/<uuid>.dat` 直接 `fs::write` 原地覆写，异常断电或 `SIGKILL` 易截断损坏存档；缺少周期性错峰自动保存。 |
| **5. 安全与防作弊加固** | [`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/combat.rs`](../src/server/level/combat.rs)、[`src/server/connection.rs`](../src/server/connection.rs) | 生存模式移动无速度/穿墙/悬空飞行校验与拉回（rubber-banding）；挖掘/攻击缺少严格距离与视线校验；单连接无发包速率阈值保护；缺少针对协议解码与 NBT 解析的 Fuzzing 回归目标。 |

### 1.1 架构约束与执行准则

1. **零 `unsafe` 与最小依赖**：保持 `unsafe_code = "forbid"`；HMAC-SHA256 引入纯 Rust `hmac = "0.12"` + `sha2 = "0.10"`（与现有 `sha1`/`aes`/`rsa` 同属 RustCrypto 家族）；Prometheus `/metrics` 端点直接复用 `tokio::net::TcpListener` 实现极简 HTTP/1.1 响应器，避免引入重型 Web 框架。
2. **向后兼容原版文件格式**：`ops.json`、`whitelist.json`、`banned-players.json`、`banned-ips.json` 严格兼容原版/Paper JSON Schema，支持从现有 Paper 服直接迁移。
3. **原子提交与 CI 门禁**：全阶段拆分为 **10 个原子执行步骤（Step 1 – Step 10）**，每步完成后必须全绿通过：
   - `cargo fmt --all -- --check`
   - `cargo clippy --all-targets -- -D warnings`
   - `cargo test --all-targets`

---

## 2. MC 26.3（Protocol 777）与运维协议五大契约陷阱

> [!WARNING]
> 经核对工作区 [`Paper`](../Paper/paper-server/src/minecraft/java/net/minecraft/network/protocol/) 26.3 源码与 [`VelocityProxy.java`](../Paper/paper-server/src/main/java/com/destroystokyo/paper/proxy/VelocityProxy.java)，实现 Phase 8 时必须严格遵守以下 **5 处协议真值**：
> 1. **Velocity Modern Forwarding v1–v4 二进制载荷**（见 `VelocityProxy.java`）：
>    - 服务端在收到 `ServerboundHelloPacket` 后下发 `ClientboundCustomQueryPacket (Login CB 4)`：`transaction_id: VarInt`、`channel: "velocity:player_info"`、`payload: [4u8]`（`MAX_SUPPORTED_FORWARDING_VERSION = 4`）；
>    - 客户端（Velocity）回复 `ServerboundCustomQueryAnswerPacket (Login SB 2)`：`transaction_id: VarInt`、`has_payload: bool`、若为 `true` 则剩余字节布局为：`[hmac_sha256: 32B] + body`，必须使用**常时间比较（constant-time verify）**校验 `HMAC-SHA256(secret, body) == hmac_sha256`；
>    - `body` 内部依次为：`version: VarInt (1..=4)` → `address: String`（真实客户端 IP）→ `uuid: Uuid (16B)` → `name: String (<=16)` → `properties: VarInt + [name, value, Option<signature>]*`（v2/v3 尾部可能附带可选密钥字段，按需跳过）。
> 2. **Play 断线包与 Login 断线包编码格式不同**：
>    - `ClientboundLoginDisconnectPacket (Login CB 0)` 携带 **JSON 字符串**；
>    - `ClientboundDisconnectPacket (Play CB 32 / Config CB 2)` 在 MC 26.3 携带 **Network NBT TextComponent**（`ComponentSerialization.TRUSTED_CONTEXT_FREE_STREAM_CODEC`），严禁写入 JSON 字符串，否则客户端被踢时触发 `DecoderException` 而非展示踢出原因。
> 3. **`ClientboundChangeDifficultyPacket (Play CB 10)` 使用 `VarInt`**：
>    - 布局为 `difficulty: VarInt`（`0=Peaceful, 1=Easy, 2=Normal, 3=Hard`）+ `locked: bool`（不再是旧版 `u8`）。
> 4. **`ClientboundTransferPacket (Config CB 12 / Play CB 132)`**：
>    - 布局为 `host: String` + `port: VarInt`；发出后应优雅关闭当前连接，由客户端携带 `ClientIntent::Transfer (3)` 重连目标服。
> 5. **Source RCON 与 HAProxy PROXY Protocol v2**：
>    - **Source RCON**：小端序帧 `[length: i32][request_id: i32][packet_type: i32][payload: UTF-8][0x00, 0x00]`（`3 = SERVERDATA_AUTH`, `2 = SERVERDATA_AUTH_RESPONSE / EXECCOMMAND`, `0 = SERVERDATA_RESPONSE_VALUE`），认证失败返回 `request_id = -1`，单包上限 4096 字节（超长响应须分片发送）；
>    - **HAProxy PROXY v2**：TCP 连接建立后、Minecraft `Handshake` 之前先读取 12 字节固定签名 `\r\n\r\n\0\r\nQUIT\n` + 4 字节头（版本/命令/地址族/长度）+ 源/目的 IP 端口，解析出真实 `SocketAddr` 替换 `peer`（仅在显式开启 `proxy_protocol = true` 且来源在受信任代理网段内时启用，防公网伪造 IP）。

### 2.1 Phase 8 新增/扩展数据包清单

| 状态 | Packet ID | 协议标识符 | MC 26.3 精确字段布局 | 所属步骤 |
| :---: | :---: | :--- | :--- | :---: |
| Login CB | `4` | `minecraft:custom_query` | `transaction_id: VarInt`, `channel: Identifier`, `payload: raw bytes` | Step 1 |
| Login SB | `2` | `minecraft:custom_query_answer` | `transaction_id: VarInt`, `payload: Option<raw bytes>` | Step 1 |
| Play CB | `10` | `minecraft:change_difficulty` | `difficulty: VarInt (0..=3)`, `locked: bool` | Step 6 |
| Play CB | `32` | `minecraft:disconnect` | `reason: Network NBT TextComponent` | Step 6 / 9 |
| Play CB | `39` | `minecraft:game_event` | 复用已有编码器（`event=1` 开始下雨、`2` 停雨、`7` 雨强、`8` 雷暴强度） | Step 6 |
| Play CB | `132` | `minecraft:transfer` | `host: String`, `port: VarInt` | Step 2 |

---

## 3. 十步原子执行计划（Step 1 – Step 10）

### Step 1（8.1a）：代理转发配置、Velocity Modern Forwarding（HMAC-SHA256）与 BungeeCord Forwarding

- **目标**：支持将 ZCraft 作为 Velocity 或 BungeeCord 后端子服安全运行，完整透传真实玩家 IP、正版 UUID 与皮肤纹理签名。
- **变更文件**：
  - 修改 [`Cargo.toml`](../Cargo.toml)（新增纯 Rust `hmac = "0.12"`、`sha2 = "0.10"`）
  - 新增 `src/server/proxy.rs`，挂载于 [`src/server/mod.rs`](../src/server/mod.rs)
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)（新增 Login CB `4` / Login SB `2` 编解码）
  - 修改 [`src/server/config.rs`](../src/server/config.rs)、[`src/server/connection.rs`](../src/server/connection.rs)
- **核心设计**：
  - 在 `zcraft.toml` `[server.proxy]` 新增 `ProxyConfig`：
    - `mode: ProxyMode`（`None` | `Velocity { secret: String }` | `BungeeCord`）
    - `proxy_protocol: bool`、`trusted_proxies: Vec<String>`（CIDR/IP 白名单）；
  - **Velocity Modern Forwarding**：
    - 当 `ProxyMode::Velocity` 启用时，跳过 Mojang 加密握手，直接生成随机 `transaction_id` 发送 `ClientboundCustomQueryPacket (4)` (`velocity:player_info`, `[4u8]`)；
    - 读取 `ServerboundCustomQueryAnswerPacket (2)`，校验 `transaction_id` 匹配、载荷非空、HMAC-SHA256 常时间验签通过、版本在 `1..=4`；提取真实 `SocketAddr`、`Uuid`、`name` 与 `Vec<ProfileProperty>`（含皮肤 `textures` 签名）；验签失败立即下发 `LoginDisconnect` 拒绝直连绕过。
  - **BungeeCord Forwarding（可选兼容）**：
    - 解析 `ClientIntentionPacket.host_name` 中 `\0` 分隔的 `host\0client_ip\0uuid_hex[\0properties_json]`，校验直连来源位于 `trusted_proxies` 后覆盖 `peer`、`uuid` 与 `properties`。
- **验证标准**：单测使用标准测试向量校验 Velocity v1/v4 合法签名通过、篡改 1 字节或错误 secret 立即拒绝、BungeeCord 四段载荷完整解析；集成测试模拟 Velocity 代理端完整登录进入 Play 状态。

---

### Step 2（8.1b）：HAProxy PROXY Protocol v2 与 `Transfer` 跨服跳转（`132`）

- **目标**：支持前置负载均衡器（HAProxy / Nginx Stream / FRP）透传真实客户端 IP，并支持 MC 26.3 原生 `Transfer` 跨服指令。
- **变更文件**：
  - 修改 `src/server/proxy.rs`、[`src/server/connection.rs`](../src/server/connection.rs)
  - 修改 [`src/protocol/packets.rs`](../src/protocol/packets.rs)（新增 `encode_transfer (132)` 与 `encode_play_disconnect (32)`）
  - 修改 [`src/server/command.rs`](../src/server/command.rs)
- **核心设计**：
  - **PROXY protocol v2 解析器**：
    - 当 `proxy_protocol == true` 时，在 `handle_connection` 读取首个 Minecraft 包之前，先校验 TCP `peer.ip()` 在 `trusted_proxies` 内，调用 `read_proxy_v2_header(&mut stream)` 解析 12 字节魔数 + 版本/命令（`LOCAL` 保持原 peer，`PROXY` 提取 IPv4/IPv6 源地址与端口），并施加 5 秒首包超时防慢速连接耗尽。
  - **跨服跳转（`/transfer <host> <port> [player]`）**：
    - 实现 `ClientboundTransferPacket (132)` 编码；执行 `/transfer` 时向目标玩家发送 `Transfer(host, port)` 后触发优雅断线清理与存档保存；
    - 在 `zcraft.toml` 增加 `accepts_transfers: bool` 开关，控制 `handle_handshake` 是否接受 `ClientIntent::Transfer (3)` 入站连接。
- **验证标准**：单测验证 PROXY v2 IPv4/IPv6/LOCAL 帧解析与非受信任来源拦截；集成测试验证执行 `/transfer play.example.com 25565` 后客户端收到精确 `PLAY_CB_TRANSFER (132)` 包体。

---

### Step 3（8.2a）：统一 `CommandSource` 抽象与交互式 `stdin` 控制台

- **目标**：彻底解耦命令系统与玩家实体，使服务端终端可以直接输入并实时执行所有管理指令。
- **变更文件**：
  - 修改 [`src/server/command.rs`](../src/server/command.rs)
  - 新增 `src/server/console.rs`，挂载于 [`src/server/mod.rs`](../src/server/mod.rs)
  - 修改 [`src/server/level/mod.rs`](../src/server/level/mod.rs)（`LevelAction::ConsoleCommand`）
- **核心设计**：
  - **统一 `CommandSource`**：
    ```rust
    pub enum CommandSource {
        Player { entity_id: EntityId, name: String, permission: u8 },
        Console,
        Rcon { reply: oneshot::Sender<String> },
    }
    ```
    - `CommandSource::permission()`：`Console` 与 `Rcon` 默认 `permission::ADMIN (4)`；
    - `CommandSource::reply(level, msg)`：`Player` 下发 `PLAY_CB_SYSTEM_CHAT`、`Console` 输出至 `tracing::info!(target: "console", "{msg}")`、`Rcon` 聚合多行输出并在命令结束时经 `oneshot` 回传。
  - **异步 `stdin` 控制台任务**：
    - 在 `ZCraftServer::run` 中可选启动 `spawn_console_reader(level_handle, shutdown_rx)`（使用 `tokio::io::BufReader::new(tokio::io::stdin()).lines()`，非 TTY / EOF 时静默退出，不影响守护进程或集成测试）；
    - 每读取一行非空输入即封装为 `LevelAction::ExecuteCommand { source: CommandSource::Console, command }` 投递到主循环执行（输入 `stop` 可平滑停服）。
- **验证标准**：单测与集成测试验证以 `CommandSource::Console` 与 `CommandSource::Rcon` 执行 `/tps`、`/save-all`、`/stop` 无需任何在线玩家即可正常返回结果与触发停服。

---

### Step 4（8.2b）：标准 Source RCON TCP 远程运维服务

- **目标**：提供兼容 `mcrcon` / Pterodactyl / Docker 健康脚本的标准 Source RCON TCP 远程命令服务。
- **变更文件**：
  - 新增 `src/server/rcon.rs`，挂载于 [`src/server/mod.rs`](../src/server/mod.rs)
  - 修改 [`src/server/config.rs`](../src/server/config.rs)（新增 `[server.rcon]`：`enabled`, `bind_addr`, `password`, `max_connections`）
- **核心设计**：
  - **独立 TCP 监听与协议状态机**：
    - 仅当 `rcon.enabled && !rcon.password.is_empty()` 时绑定 `rcon.bind_addr`（默认 `127.0.0.1:25575`）；
    - 严格按小端序解析 RCON 帧（校验 `10 <= length <= 4096` 与末尾双 `\0`）；
    - 未鉴权连接收到 `SERVERDATA_AUTH (3)` 时使用常时间比较验证密码：失败返回 `request_id = -1` 并计入失败计数（连续失败 5 次断开并短暂退避防爆破）；成功返回同 `request_id` 的 `AUTH_RESPONSE (2)`；
    - 已鉴权连接收到 `SERVERDATA_EXECCOMMAND (2)` 时，经 `CommandSource::Rcon { reply }` 投递到服务端主循环，等待响应并将超过 4000 字节的长文本自动按块分片回发，最后响应客户端的空探针包。
- **验证标准**：集成测试用标准小端 RCON 客户端帧完成「错误密码被拒 (`-1`) → 正确密码登录 → 执行 `tps` / `list` / `seed` 获取准确输出 → 并发连接关闭清理」。

---

### Step 5（8.2c）：原版兼容 JSON 访问控制持久化（`ops` / `whitelist` / `bans`）

- **目标**：实现与原版/Paper 双向兼容的运维名单持久化，并在登录握手阶段强制执行白名单与封禁拦截。
- **变更文件**：
  - 新增 `src/server/access.rs`，挂载于 [`src/server/mod.rs`](../src/server/mod.rs)
  - 修改 [`src/server/config.rs`](../src/server/config.rs)（新增 `white_list: bool`、名单目录配置）
  - 修改 [`src/server/connection.rs`](../src/server/connection.rs)、[`src/server/level/mod.rs`](../src/server/level/mod.rs)
- **核心设计**：
  - 统一由 `AccessControl`（线程安全 `Arc<std::sync::RwLock<AccessLists>>`）管理 4 个标准原版 JSON 文件：
    1. `ops.json`：`[{ uuid, name, level, bypassesPlayerLimit }]`；
    2. `whitelist.json`：`[{ uuid, name }]`；
    3. `banned-players.json`：`[{ uuid, name, created, source, expires, reason }]`（支持 `"forever"` 与 ISO-8601 过期时间自动失效）；
    4. `banned-ips.json`：`[{ ip, created, source, expires, reason }]`。
  - **登录阶段拦截（`connection.rs` `handle_login`）**：
    - 完成认证/代理转发获得最终 `(real_ip, uuid, name)` 后，按顺序检查：
      1. `banned-ips.json` 命中 → `LoginDisconnect("Your IP address is banned: ...")`；
      2. `banned-players.json` 命中 → `LoginDisconnect("You are banned from this server: ...")`；
      3. `white_list == true` 且非 OP 且未在 `whitelist.json` → `LoginDisconnect("You are not white-listed on this server!")`；
      4. 在线人数已满 `max_players` 且非 `bypassesPlayerLimit` OP → `LoginDisconnect("The server is full!")`。
  - 所有变更（`/op`、`/ban`、`/whitelist add` 等）立即通过原子写入（`tmp + fsync + rename`）落盘。
- **验证标准**：单测验证 4 份 JSON 与原版 Paper 样例文件双向序列化兼容、过期封禁自动放行；集成测试验证被封禁玩家/IP 与非白名单玩家在 Login 阶段即被拦截并收到正确拒绝文案。

---

### Step 6（8.2d）：14 条生产级管理与世界控制命令

- **目标**：补全日常开服高频使用的全部 14 条原版命令，并同步更新 `CommandTree` 供客户端 Tab 补全。
- **变更文件**：
  - 修改 [`src/server/command.rs`](../src/server/command.rs)
  - 修改 [`src/world/level_data.rs`](../src/world/level_data.rs)（新增 `difficulty`、`weather` 与 `game_rules` 持久化字段）
  - 修改 [`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/effects.rs`](../src/server/level/effects.rs)、[`src/server/level/inventory.rs`](../src/server/level/inventory.rs)
- **核心设计**：
  - **玩家与访问管理（Admin）**：
    - `/kick <player> [reason...]`：发送 `ClientboundDisconnectPacket (Play CB 32)`（NBT 文本组件）并移除连接；
    - `/ban <player> [reason...]`、`/ban-ip <ip|player> [reason...]`、`/pardon <player>`、`/pardon-ip <ip>`：写入 `AccessControl` 并立即踢出在线目标；
    - `/whitelist <on|off|add <name>|remove <name>|list|reload>`；
    - `/op <player>`、`/deop <player>`：更新 `ops.json` 并立即向目标重发权限过滤后的 `ClientboundCommandsPacket (16)`。
  - **物品、状态与世界控制（Gamemaster）**：
    - `/give <player> <item> [count]`：校验注册表物品名并塞入背包（溢出掉落在脚下），同步背包槽位；
    - `/clear [player] [item]`：清空背包或指定物品；
    - `/effect <give <player> <effect> [seconds] [amplifier] | clear <player> [effect]>`：复用 Phase 5 状态效果系统同步 `UpdateMobEffect` / `RemoveMobEffect`；
    - `/gamerule [rule] [value]`：首批支持核心生产规则（`keepInventory`、`doDaylightCycle`、`doMobSpawning`、`doWeatherCycle`、`fallDamage`、`pvp`、`mobGriefing`）并持久化到 `level.dat` `GameRules` 复合标签；
    - `/weather <clear|rain|thunder> [duration]`：更新天气状态并广播 `PLAY_CB_GAME_EVENT`（`1`/`2`/`7`/`8`）；
    - `/difficulty [peaceful|easy|normal|hard]`：更新难度并广播 `PLAY_CB_CHANGE_DIFFICULTY (10)`（`Peaceful` 自动清除敌对生物并屏蔽敌对刷怪）；
    - `/list`（在线人数与玩家列表，All 权限）、`/seed`（输出世界种子，Gamemaster 权限）。
- **验证标准**：集成测试覆盖全部 14 条命令的权限校验、客户端收包验证（`Disconnect(32)`、`ChangeDifficulty(10)`、`GameEvent(39)`、`Commands(16)` 重发）及 `gamerule` 持久化重启恢复。

---

### Step 7（8.3a）：可观测性——Prometheus `/metrics` 端点与 `/zcraft profile` 内置剖析器

- **目标**：提供开箱即用的生产监控指标接入与游戏内实时性能诊断能力。
- **变更文件**：
  - 修改 [`src/server/tick.rs`](../src/server/tick.rs)
  - 新增 `src/server/metrics.rs`，挂载于 [`src/server/mod.rs`](../src/server/mod.rs)
  - 修改 [`src/server/config.rs`](../src/server/config.rs)（新增 `[server.metrics]`：`enabled`, `bind_addr`）、[`src/server/command.rs`](../src/server/command.rs)
- **核心设计**：
  - **滚动窗口 `TickProfiler`（`src/server/tick.rs`）**：
    - 维护最近 `1200 ticks`（60 秒）的环形缓冲区，零分配计算真实 1m TPS、MSPT `avg / p50 / p95 / p99 / max`；
    - 按阶段记录每 Tick 微秒耗时（`actions_us`、`chunks_us`、`entities_physics_us`、`mob_ai_us`、`world_sim_us`、`network_flush_us`）及网络读写字节/数据包计数。
  - **轻量 HTTP `/metrics` 端点（`src/server/metrics.rs`）**：
    - 复用 `tokio::net::TcpListener` 监听可选 `metrics.bind_addr`（默认关闭，开启如 `127.0.0.1:9100`）；
    - 响应 `GET /metrics` 输出标准 Prometheus Text Exposition Format (`0.0.4`)：
      - `zcraft_tps`、`zcraft_mspt_milliseconds{quantile="0.5|0.95|0.99"}`、`zcraft_tick_phase_microseconds{phase="..."}`；
      - `zcraft_players_online`、`zcraft_chunks_loaded{dimension="..."}`、`zcraft_entities_total{dimension="...",active="true|false"}`；
      - `zcraft_network_bytes_total{direction="in|out"}`、`zcraft_network_packets_total{direction="in|out"}`。
    - 同时暴露 `GET /healthz` 供 Kubernetes / Docker 存活探针使用。
  - **游戏内 `/zcraft profile` 命令**：
    - 支持 `/zcraft profile [seconds]` 输出分阶段 MSPT 占比、热点维度区块/实体分布与内存摘要（兼容控制台/RCON/OP）。
- **验证标准**：集成测试向 `/metrics` 与 `/healthz` 发 HTTP GET 请求，断言返回 `200 OK`、合法 Prometheus 指标格式且 `zcraft_players_online` / `zcraft_mspt_milliseconds` 数值准确；`/zcraft profile` 输出完整阶段拆解。

---

### Step 8（8.3b）：错峰自动保存（Staggered Autosave）与原子防损坏持久化

- **目标**：确保 7×24 小时运行下即使发生断电或 `SIGKILL`，`level.dat`、`playerdata/<uuid>.dat` 与运维 JSON 永不出现半写截断损坏。
- **变更文件**：
  - 新增 `src/world/atomic_io.rs`，挂载于 [`src/world/mod.rs`](../src/world/mod.rs)
  - 修改 [`src/world/level_data.rs`](../src/world/level_data.rs)、[`src/server/level/player_data.rs`](../src/server/level/player_data.rs)、`src/server/access.rs`
  - 修改 [`src/world/manager.rs`](../src/world/manager.rs)、[`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/config.rs`](../src/server/config.rs)
- **核心设计**：
  - **原子落盘原语（`atomic_write_file(path, bytes)`）**：
    1. 在同目录创建 `<filename>.tmp.<pid>.<seq>` 临时文件；
    2. 写入全部字节并调用 `file.sync_all()`（`fsync` 落盘）；
    3. 备份旧文件（对 `level.dat` 额外维护 `level.dat_old` 原版双份容灾）；
    4. `fs::rename(tmp_path, target_path)` 原子替换，并对父目录执行 `sync_all`（Unix）；
    5. 启动读取 `level.dat` 失败时自动尝试回退读取 `level.dat_old` 并输出警告日志。
  - **错峰增量自动保存（Staggered Autosave）**：
    - 在 `zcraft.toml` 新增 `autosave_interval_secs: u64`（默认 `300` 秒 / `6000 ticks`）与 `max_dirty_chunks_per_tick: usize`（默认 `24`）；
    - 不再在单 Tick 内一次性保存全部数百个脏区块造成 MSPT 尖峰，而是每 Tick 最多从各维度脏区块队列中取出 `max_dirty_chunks_per_tick` 个交由 `IoWorker` 异步刷盘，并按周期轮转保存已变更的在线玩家 `.dat` 与 `level.dat`。
- **验证标准**：单测验证 `atomic_write_file` 断写中断不污染原文件、`level.dat` 损坏时自动从 `level.dat_old` 恢复；集成测试验证启用短周期自动保存后，模拟 `SIGKILL` / 未调用 `shutdown()` 直接丢弃服务器实例重启，玩家背包与世界修改 100% 保留。

---

### Step 9（8.4a）：基础移动/交互反作弊与单连接限流保护

- **目标**：在不误杀正常玩家（疾跑、跳跃、末影珍珠、击退、创造飞行、梯子/水泳）的前提下，拦截常见加速/飞行外挂、超距挖掘攻击与发包洪水 DoS。
- **变更文件**：
  - 新增 `src/server/anticheat.rs`，挂载于 [`src/server/mod.rs`](../src/server/mod.rs)
  - 修改 [`src/server/config.rs`](../src/server/config.rs)（新增 `[server.security]` 配置项）
  - 修改 [`src/server/level/mod.rs`](../src/server/level/mod.rs)、[`src/server/level/combat.rs`](../src/server/level/combat.rs)、[`src/server/level/world_sim/mining.rs`](../src/server/level/world_sim/mining.rs)、[`src/server/connection.rs`](../src/server/connection.rs)
- **核心设计**：
  - **单连接发包速率保护（`connection.rs`）**：
    - 为每个连接维护令牌桶/滑窗计数器（默认 `max_packets_per_second = 500`、突发上限 `200`，且校验 `MAX_PACKET_SIZE` 与登录前握手超时 `10s`），超限立即发送 `Disconnect("Too many packets")` 并断开。
  - **生存模式移动校验与服务端拉回（Rubber-banding）**：
    - 对 `Survival` / `Adventure` 且 `!player.flying` 的玩家：
      1. **异常单包位移检测**：计算水平位移 $\Delta_{xz}$ 与垂直位移 $\Delta_y$（结合速度药水等级与最近受击击退/传送宽限窗口 `grace_ticks = 20`），若单步超出物理上限（如 `> 10.0` 格/包或连续多 Tick 持续超速），取消该移动并下发 `ClientboundPlayerPositionPacket` 拉回上次合法坐标；
      2. **悬空飞行检测（`allow_flight == false`）**：若玩家脚下 3×3 区域无实心块/梯子/藤蔓/流体且 $\Delta_y \ge -0.03$ 持续超过 `80 ticks`（4 秒，对齐原版 `floatingTickCount`），拉回地面或按配置踢出（`Flying is not enabled on this server`）。
  - **交互距离与视线校验**：
    - 挖掘/放置方块：眼部坐标到目标方块中心距离 $\le 6.0$ 格（创造模式 $\le 7.0$ 格），否则静默拒绝并回同步方块状态；
    - 近战攻击：眼部坐标到目标实体 AABB 最近点距离 $\le 6.0$ 格（结合 3D 射线粗检防隔整堵实心墙穿墙攻击）。
- **验证标准**：单测与集成测试验证：正常疾跑/跳跃/受击击退/创造飞行零误报；生存模式瞬移 50 格或悬空 5 秒被精确拉回；隔 20 格攻击/挖方块被拒绝；单连接 1 秒发送 1000 个畸形/高频包被限流踢出。

---

### Step 10（8.4b & 验证）：`cargo-fuzz` 协议/NBT 模糊测试与 Phase 8 全链路验收

- **目标**：建立针对外部不可信网络字节流与 NBT 载荷的 Fuzzing 回归护城河，并完成 MC 26.3 字节码互操作与断电恢复全链路验收。
- **变更文件**：
  - 新增 `fuzz/Cargo.toml` 及 4 个 Fuzz Target：
    - `fuzz/fuzz_targets/protocol_decode.rs`（覆盖所有 Serverbound Handshake/Login/Config/Play 包解码器）
    - `fuzz/fuzz_targets/packet_framer.rs`（覆盖变长帧、Zlib 炸弹防线 `MAX_UNCOMPRESSED_SIZE`、加密流）
    - `fuzz/fuzz_targets/nbt_read.rs`（覆盖 Gzip/Zlib/原始 NBT、嵌套深度与 `NbtAccounter` 内存上限防线）
    - `fuzz/fuzz_targets/proxy_and_rcon.rs`（覆盖 Velocity 载荷、PROXY v2 头与 RCON 帧解码）
  - 修改 [`tools/vanilla-client-test/VanillaHeadlessClient.java`](../tools/vanilla-client-test/VanillaHeadlessClient.java)、[`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs)（新增 `"phase8"` 场景）
  - 新增 `tests/phase8_smoke.rs`
- **核心设计**：
  - **确定性语料回归（CI 可在稳定版 Rust 无 `libFuzzer` 环境下直接跑通）**：在 `tests/phase8_smoke.rs` 中内置针对协议/NBT/RCON/PROXY v2 的边界与随机变异语料测试（零 `panic` 断言），同时 `fuzz/` 目录支持夜间 `cargo +nightly fuzz run` 长时间持续压测；
  - **真实 MC 26.3 字节码互操作（`"phase8"` 场景）**：验证客户端真实解码 `ClientboundDisconnectPacket (Play CB 32)`（NBT 文本）、`ClientboundTransferPacket (132)`、`ClientboundChangeDifficultyPacket (10)` 与天气 `GameEvent (39)`，断言 `packetErrors == 0`。
- **验证标准**：`cargo test --all-targets`（含 `"phase8"` 互操作用例、RCON、Velocity、Prometheus、反作弊与崩溃恢复测试）100% 通过，且全部 4 个 Fuzz Target 在短时语料回归中零 Panic / 零 OOM。

---

## 4. 全链路回归与验收测试矩阵

| 测试层级 | 目标文件 | 核心验收用例 |
| :--- | :--- | :--- |
| **协议与安全单测** | `src/server/proxy.rs`, `src/server/rcon.rs`, `src/server/access.rs`, `src/server/anticheat.rs`, `src/world/atomic_io.rs` | 1. Velocity HMAC-SHA256 验签与篡改拒绝、BungeeCord/PROXY v2 解析；<br>2. Source RCON 帧编码、鉴权失败 `-1` 与长响应分片；<br>3. `ops`/`whitelist`/`bans` JSON 原版双向兼容与过期自动解除；<br>4. 移动/悬空/超距反作弊零误报与精确拉回；<br>5. `atomic_write_file` 与 `level.dat_old` 损坏回退。 |
| **Phase 8 综合集成测试** | `tests/phase8_smoke.rs`（新增） | 1. 模拟 Velocity 代理端登录透传 IP/UUID/皮肤；<br>2. RCON 与控制台执行 `/op`、`/whitelist`、`/ban`、`/kick`、`/give`、`/gamerule`、`/weather`、`/difficulty`；<br>3. HTTP `/metrics` & `/healthz` 指标采集与 `/zcraft profile`；<br>4. 限流踢出、强制停服无损重启恢复、畸形字节流零 Panic 回归。 |
| **原版 26.3 字节码互操作** | [`tests/vanilla_headless_client.rs`](../tests/vanilla_headless_client.rs), [`tools/vanilla-client-test/VanillaHeadlessClient.java`](../tools/vanilla-client-test/VanillaHeadlessClient.java) | 真实 MC 26.3 客户端 `StreamCodec` 解码 `Play Disconnect (32)` NBT 组件、`Transfer (132)`、`ChangeDifficulty (10)` 及天气 `GameEvent (39)`，断言 `packetErrors == 0`。 |
| **Fuzzing 安全回归** | `fuzz/fuzz_targets/*.rs` | 协议解码、帧解压（防 Zlib 炸弹）、NBT 解析（防深度/内存溢出）、PROXY v2 与 RCON 帧解析全量模糊测试零崩溃。 |

---

## 5. 推荐执行顺序依赖图

```mermaid
flowchart TD
    S1["Step 1: Velocity Modern Forwarding & BungeeCord"] --> S2["Step 2: HAProxy PROXY v2 & Transfer (132)"]
    S3["Step 3: 统一 CommandSource 与 stdin 控制台"] --> S4["Step 4: Source RCON TCP 远程服务"]
    S5["Step 5: ops/whitelist/bans 原版 JSON 持久化与登录拦截"] --> S6["Step 6: 14 条生产管理与世界控制命令"]
    S3 --> S6
    S1 --> S5
    S7["Step 7: Prometheus /metrics 与 /zcraft profile"] --> S10["Step 10: cargo-fuzz、MC 26.3 互操作与全链路验收"]
    S8["Step 8: 错峰自动保存与原子防损坏落盘"] --> S5
    S8 --> S10
    S9["Step 9: 移动/交互反作弊与单连接限流"] --> S10
    S2 --> S10
    S4 --> S10
    S6 --> S10
```
