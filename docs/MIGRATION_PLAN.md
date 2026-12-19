# Paper → Rust (`zcraft`) 迁移计划

## 1. 上游源码基线分析

当前工作区内的 `Paper/` 仓库基线：

- **Minecraft 版本**：`26.3`（`Paper/gradle.properties`）
- **网络协议版本**：`777`（`SharedConstants.RELEASE_NETWORK_PROTOCOL_VERSION`）
- **存档数据版本**：`5023`（`SharedConstants.WORLD_VERSION`）
- **源码规模**：共 **8,641** 个 Java 文件
  - `paper-server/src/minecraft/java`：**5,529** 文件（已应用 Paper 补丁的 Vanilla 服务端源码）
    - `net/minecraft/world/`：2,715（其中 `level/` 1,418、`entity/` 727、`item/` 323、`inventory/` 64）
    - `net/minecraft/util/`：735（数学、编码、数据修复、并发工具等）
    - `net/minecraft/server/`：432（主循环、命令 111、资源包 57、区块调度 42、网络处理 29、玩家管理 19）
    - `net/minecraft/network/`：416（`protocol/` 298、聊天组件 63、StreamCodec 7、SynchedEntityData 6）
    - `net/minecraft/data/`：174（数据生成器）
    - `net/minecraft/commands/`：124（Brigadier 命令树）
    - `net/minecraft/core/`：123（注册表、BlockPos、DataComponents）
    - `net/minecraft/nbt/`：43（NBT 二进制与 SNBT）
  - `paper-server/src/main/java`：**1,180** 文件（CraftBukkit 适配层、`io.papermc.paper`、`ca.spottedleaf.moonrise` 区块/并发优化）
  - `paper-api/src/main/java`：**1,932** 文件（Bukkit / Paper 插件 API）

---

## 2. 迁移核心原则

1. **单 Crate 模块化起步，按需再拆分**：
   - 前期使用单一 `zcraft` crate，通过 `src/` 下的模块树组织代码，避免多 crate 的依赖管理样板与 orphan rule 摩擦；待后期有独立发布需求（如对外暴露插件 SDK 或独立协议库）时再拆分。
2. **协议与存档格式 100% 兼容，内部架构 Rust 原生化**：
   - Java 版大量使用深度继承树（`Entity -> LivingEntity -> Mob -> ...`）和可变共享引用，在 Rust 中采用 **数据驱动 + 组合/ECS 风格**（如 `SlotMap` / 稀疏数组）和 `enum` + trait 替代继承树。
3. **数据与注册表自动提取（Codegen），绝不手写上千个方块/物品/数据包定义**：
   - 从 Paper/MC 26.3 自动导出 `blocks.json`、`items.json`、`registries.json`、`packets.json`、`tags/`、`biomes/`，通过 `build.rs` 或生成脚本产出静态查找表与状态 ID 映射。
4. **尽早形成「真实客户端可进服」的垂直闭环**：
   - 优先打通 TCP → Handshake/Status → Login/Configuration → Play 最小闭环，再按子系统增量扩充。
5. **吸收 Paper / Moonrise 架构思想**：
   - 借鉴 `ca.spottedleaf.moonrise` 的区块加载状态机、异步 I/O 与无锁/分片读优化，结合 Rust 的 `tokio`（网络与磁盘 I/O）+ `rayon`/区域并行（世界生成、光照）。

---

## 3. 模块架构映射（单 Crate）

| 模块路径 | 对应 Paper / MC 源码模块 | 职责 | 计划引入的核心依赖 |
| :--- | :--- | :--- | :--- |
| `src/core` | `net.minecraft.SharedConstants`, `core`, `resources`, `tags`, `util` | 坐标（`BlockPos`/`ChunkPos`）、`Identifier`、注册表、DataComponents、全局常量、数学/AABB | `glam` / `ahash` / `bitflags` / `serde` |
| `src/nbt` | `net.minecraft.nbt` | 标准 NBT、网络无名根 NBT（1.20.2+ 协议）、SNBT 解析/序列化 | `bytes` / `cesu8` / `thiserror` |
| `src/protocol` | `net.minecraft.network.*`（298 个 packet） | VarInt/VarLong、帧定界、Zlib 压缩、AES-CFB8 加密、5 阶段数据包编解码与聊天组件 | `bytes` / `flate2` 或 `libdeflater` / `aes` / `cfb8` / `rsa` / `sha1` / `serde_json` |
| `src/world` | `net.minecraft.world.level.*`, `ca.spottedleaf.moonrise` | 区块与 `PalettedContainer`、方块状态表、高度图、光照引擎（Starlight 思路）、Anvil `.mca` 读写、世界生成 | `flate2`, `rayon` |
| `src/entity` | `net.minecraft.world.entity`, `item`, `inventory`, `phys`, `effect` | 实体存储、物理与碰撞箱、物品栈与组件、背包/容器、药水效果、伤害系统、Mob AI | `slotmap` |
| `src/server` | `net.minecraft.server.*`, `io.papermc.paper.configuration` | `tokio` 异步网络、连接状态机、20 TPS 主循环、区块视野同步、命令系统、配置 | `tokio`, `tracing`, `toml` |
| `src/api` | `paper-api` (`io.papermc.paper`, `org.bukkit`) | Rust 原生插件/事件/命令/调度器 API（未来可选 WASM 插件沙箱） | — |

---

## 4. 分阶段实施路线图

### Phase 0：数据提取与基础基础设施（1–2 周）
- **目标**：建立从 Paper 26.3 自动导出静态游戏数据的管线，补齐基础编解码。
- **关键任务**：
  1. 在 `tools/` 下建立数据提取脚本/工具，从 Paper 26.3 导出：
     - 方块状态表（BlockState ID ↔ 方块名 + 属性）
     - 物品、实体类型、生物群系、维度类型、音效、粒子等注册表
     - 协议 777 全部 Clientbound / Serverbound Packet ID 映射表
  2. 完善 `src/core`：`Identifier`、`BlockPos`、`ChunkPos`、`SectionPos`、`Direction`、`Registry<T>`、`BitSet`。
  3. 完善 `src/nbt`：二进制 NBT（含网络无名根格式）与完整单元测试（与 Paper 导出的真实 NBT 样本交叉校验）。
- **验收标准**：能无损读取并回写 Paper 生成的真实 `level.dat` 与玩家 `.dat` NBT 文件。

### Phase 1：网络层与最小可进服闭环（2–3 周）
- **目标**：原版 Minecraft 26.3 客户端可在服务器列表看到 ZCraft，并成功进入一个静态超平坦世界。
- **关键任务**：
  1. `src/protocol`：
     - VarInt / VarLong / String / UUID / Position / BitSet 等基础 `StreamCodec`
     - 帧编解码 + 压缩阈值（zlib）+ 在线模式加密（RSA + AES-128-CFB8）与离线模式支持
     - **Handshake**（6 类）、**Status**（8 类，SLPing + MOTD + 图标）、**Login**（19 类，含压缩/加密/Mojang 会话验证）、**Configuration**（14 类，品牌、注册表同步、标签同步、KnownPacks）
     - **Play 最小集**：`Login`、`SynchronizePlayerPosition`、`GameEvent(StartWaitingForLevelChunks)`、`SetChunkCacheCenter`、`LevelChunkWithLight`、`KeepAlive`、`Disconnect`
  2. `src/server`：
     - `tokio` TCP Listener + 每连接独立读/写任务 + Channel 对接主 Tick 线程
     - 20 TPS 固定步长主循环（`50ms/tick`，含 MSPT 统计）
- **验收标准**：原版 26.3 客户端可正常 Ping、登录并站立在超平坦区块上不掉线、不报协议解码错误。

### Phase 2：世界存储、区块系统与基础交互（3–5 周）
- **目标**：支持真实 Anvil 存档读写、玩家移动同步、多人互见、挖掘与放置方块、聊天与基础命令。
- **细分里程碑**：
  - **2.1 区块数据模型与 `PalettedContainer`**：`PackedLongArray`、`PalettedContainer`（Single/Indirect/Direct + 自动扩容）、`ChunkSection`、`Chunk`、高度图计算与 MC 26.3 `LevelChunkWithLight` 序列化。
  - **2.2 Anvil `.mca` 区域文件持久化**：4KB sector 读写（Gzip/Zlib/Uncompressed/LZ4）、`Chunk` ↔ Anvil NBT（`DataVersion=5023`）双向转换与 Paper 存档兼容校验。
  - **2.3 区块缓存与视野差分推送**：`World`/`ChunkManager` 按需加载与脏盘保存、玩家跨区块移动时增量推送 `LevelChunkWithLight` 与卸载 `ForgetLevelChunk`。
  - **2.4 多人同步与方块交互**：`PlayerInfoUpdate`/`AddEntity`/移动广播、`PlayerAction`（挖方块）与 `UseItemOn`（放方块）+ `BlockChangedAck`/`BlockUpdate`、快捷栏与创造模式物品槽。
  - **2.5 基础光照层、聊天与常用命令**：2048B 4-bit `DataLayer` 天空光/方块光下发、`SystemChat` 聊天广播、`/tps`/`/tp`/`/gamemode`/`/time`/`/save-all`/`/stop` 命令。
- **验收标准**：能直接加载 Paper 26.3 创建的存档；2+ 名玩家联机互见、移动流畅、挖/放方块可持久化落盘并被 Paper 重新打开无损坏。

### Phase 3：核心玩法机制（实体、物品、红石与流体）（6–10 周）
- **目标**：达到日常生存/创造服可玩状态。
- **细分里程碑**：
  - **3.1 Paper 26.3 静态注册表提取**：提取 `entity_types`（161）、`blocks`（1,286）、`items`（1,658）、`biomes`（67）到 `data/generated/registries.json`，替换硬编码实体/方块 ID 与 Anvil 映射。
  - **3.2 `ServerLevel` 20 TPS 主循环与统一实体模型**：网络会话与世界状态彻底解耦，`ServerLevel` 在 20 TPS 主循环无锁推进实体与方块逻辑，Tick 末统一 Diff 广播。
  - **3.3 物品栈、背包与容器基础**：`ItemStack`（基础 DataComponents）、46 格玩家 `Inventory`、`ContainerSetContent`/`SetSlot`/`SetCreativeModeSlot`/`ContainerClick`、掉落物与箱子存取。
  - **3.4 实体物理、AABB 碰撞与战斗系统**：重力、阻力、轴分离 AABB 碰撞求解、摔落伤害、近战攻击、击退、血量/饥饿同步与死亡重生。
  - **3.5 计划刻、流体、红石基础与方块实体**：`LevelTicks` 优先队列、随机刻、水/岩浆流动、红石基础电路、箱子/告示牌/熔炉方块实体持久化。
  - **3.6 生物 AI、寻路与 Brigadier 命令树/权限**：基础被动/敌对生物 AI 与 A* 寻路、Brigadier 风格命令树与 `ClientboundCommandsPacket` 客户端补全、OP/白名单权限。
- **验收标准**：可进行完整生存循环（采集、合成、烧炼、战斗、箱子存取、红石基础电路）。

### Phase 4：世界生成、多维度与 Paper 特色优化（8–12 周）
- **目标**：支持在线生成新区块、下界/末地切换，并落地 Paper 级别的高并发与防作弊能力。
- **细分里程碑**：
  - **4.1 分层配置与存档元数据（`zcraft.toml` + `level.dat`）**：对标 Paper `paper-global.yml` + `paper-world-defaults.yml` 实现全局与按维度覆盖的 `zcraft.toml` 配置，以及原版 `level.dat` Gzip NBT（`DataVersion=5023`、种子、出生点、世界时间、游戏模式）持久化。
  - **4.2 噪声引擎、异步地形与数据驱动结构生成管线（`NoiseChunkGenerator`）**：`Xoroshiro128++` 随机数、多八度 Perlin 噪声、基础密度函数、生物群系分布、地表覆层、海平面、洞穴雕刻、矿脉/树木装饰、纯数据驱动 `.nbt` 结构模板加载与旋转/跨区块放置（兼容原版 datapack 建筑物）以及 `rayon` 异步并行生成。
  - **4.3 多维度架构与跨维度传送（Overworld / Nether / The End）**：多维度管理（`region/`、`DIM-1/region/`、`DIM1/region/`）、`ClientboundRespawnPacket` 切图流程、下界门/末地门与跨维度传送命令。
  - **4.4 Paper Anti-Xray 与方块光照传播**：Anti-Xray Engine Mode 1/2（区块发包前替换隐藏矿石 + 挖块还原邻块）与 4-bit `BlockLight` 光源 BFS 传播/衰减。
  - **4.5 实体激活范围（EAR）与高负载治理**：按距离与实体类型的动态激活休眠、单区块实体上限、无人区区块定时卸载回收与压测对比。
  - **4.6 原版协议与存档互操作回归扩展**：扩展原版 26.3 `.class` 无头测试客户端覆盖自然地形、跨维度 `Respawn`、Anti-Xray 还原及 `.mca` 双向互操作校验。
- **验收标准**：探索未生成区域能稳定高 TPS 生成地形；支持下界门/末地门跨维度传送。

### Phase 5：插件生态与运维完善（持续演进）
- **目标**：提供可扩展的插件体系与生产级运维工具。
- **关键任务**：
  1. `src/api`：事件总线（支持优先级与取消）、自定义命令、任务调度器、实体/世界句柄。
  2. 插件加载方式选型：
     - **Rust 动态/静态编译插件**（零开销）
     - **WASM / WIT 插件沙箱**（安全、跨平台、支持多语言编写）
     - *注：不建议在核心内嵌 JVM 兼容旧 Bukkit JAR 插件（会丧失 Rust 内存与延迟优势）；如有强需求可作为独立外部桥接层。*
  3. 运维能力：RCON、Prometheus/OpenTelemetry 指标、Packet 抓包回放回归测试套件、代理协议支持（BungeeCord / Velocity Modern Forwarding）。

---

## 5. 质量保障与验证策略

1. **协议一致性测试**：录制原版 26.3 客户端与 Paper 26.3 服务端之间的真实数据包流量（pcap / hex fixture），对 `src/protocol` 做逐字节编解码往返测试。
2. **存档双向互操作测试**：同一份世界存档在 `Paper 26.3` 与 `ZCraft` 间交替加载/保存，校验区块与实体 NBT 零数据丢失。
3. **压测基准**：内置无头压测机器人（模拟 100 / 500 / 1000 并发玩家登录、移动、加载区块），持续跟踪 MSPT、内存占用与发包吞吐，与 Paper 基线对比。

---

## 6. 建议的下一步（立即行动项）

在进入编码前，建议确认以下 3 个关键决策：
1. **首批目标玩法模式**：先做「纯协议转发/大厅服（Limbo/Lobby）」还是直接冲「完整生存服（Survival）」？
2. **数据提取方式**：是否允许编写一个小工具直接解析 `Paper/` 源码或运行一次 Paper 数据生成器导出 JSON 注册表？
3. **插件体系方向**：优先纯 Rust Trait API、WASM 插件，还是暂缓插件先做完整原版玩法？
