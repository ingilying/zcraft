# ZCraft 演进路线图（Stage 2：Phase 5 – Phase 9）

前序迁移计划（Phase 0–4）已完成从 Paper `26.3`（Protocol `777`、DataVersion `5023`）到纯安全 Rust（`unsafe_code = "forbid"`）的垂直闭环：当前仓库约 **2.17 万行手写 Rust + 0.99 万行编译期生成表**，已具备自包含原版静态数据、双向兼容的 Anvil `.mca` / `level.dat` 持久化、在线加密认证、20 TPS `ServerLevel` 主循环、多维度传送、Anti-Xray、EAR 实体激活治理与基础事件总线。

下一阶段的核心目标，是将 ZCraft 从 **「架构跑通的原型服（Vertical MVP）」** 演进为 **「可替代 Paper 生产部署的高并发完整原版服务端」**。

---

## 1. 当前代码基线审计与五大核心缺口

通过对现有源码逐模块排查，当前基线距离生产级生存/群组服存在以下 5 类明确缺口：

| 维度 | 当前已实现基线 | 代码中定位到的真实缺口 |
| :--- | :--- | :--- |
| **1. 协议表现与组件** | 45 个核心数据包、配置期注册表/标签同步、基础 `ItemStack` | [`src/entity/item.rs`](../src/entity/item.rs) 的 `ItemStack` 网络编解码仍固定写入 `0` 个 `DataComponentPatch`；缺少 `SetEntityData`（`SynchedEntityData`，导致掉落物无物品外观、无潜行/疾跑姿态）、`SetEquipment`、动作/受伤动画、音效粒子与创造飞行包（`PlayerAbilities`）。 |
| **2. 生存玩法闭环** | 46 格玩家背包、配方与战利品表引擎、箱子/告示牌/熔炉 NBT | [`src/server/level/inventory.rs`](../src/server/level/inventory.rs) 仅响应 `container_id == 0`，尚未接通 `OpenScreen` 容器 GUI、工作台合成交互与熔炉烧炼 Tick；[`src/server/level/world_sim.rs`](../src/server/level/world_sim.rs) 为瞬间挖掘且无工具等级/耐久校验，放置方块无朝向/半砖/楼梯状态求解；[`src/server/level/combat.rs`](../src/server/level/combat.rs) 近战固定 `1.0` 伤害，尚无武器/护甲/饥饿进食/附魔/投射物。 |
| **3. 世界引擎深度** | `BlockLight` BFS、6 群系简化噪声地形、`.nbt` 结构模板、4 种基础生物 | [`src/world/light.rs`](../src/world/light.rs) 缺少动态 `SkyLight` 高度图联动与悬崖阴影传播；[`src/world/overworld_gen.rs`](../src/world/overworld_gen.rs) 尚未解析原版 `density_function` AST、6D 气候群系树与 Jigsaw 拼图结构；[`src/entity/ai.rs`](../src/entity/ai.rs) 仅 4 类生物且无自然刷怪/消失循环。 |
| **4. 多核并发扩展** | 独立 Region I/O 线程、`ChunkManager` 异步去重加载、EAR 休眠 | [`src/server/level/world_sim.rs`](../src/server/level/world_sim.rs) 在碰撞/寻路等热路径逐方块 `.await` 获取异步 `RwLock`；所有维度仍在单 `ServerLevel` 内串行 Tick；[`src/server/level/inventory.rs`](../src/server/level/inventory.rs) 等实体广播尚未统一收敛至区块空间网格追踪器（`SpatialEntityTracker`），且发包克隆 `Vec<u8>`。 |
| **5. 运维、代理与插件** | 进程内优先级 `EventBus`、9 条内置命令、`zcraft.toml` 分层配置 | 无服务端 `stdin` 控制台命令与 RCON；缺少 Velocity Modern Forwarding 群组代理透传；`whitelist`/`bans`/`ops` 未独立落盘；插件仅能修改源码重编，尚无独立 `zcraft-api` SDK 或 WASM 沙箱动态加载。 |

> [!IMPORTANT]
> 演进顺序坚持 **「协议表现与数据组件先行 → 玩法/并发双线并进 → 运维加固与插件定型收口」**：只有内部实体、容器与并发模型稳定后，再冻结对外 `zcraft-api` / WIT 插件契约，才能避免反复破坏性重构。

---

## 2. 阶段演进架构路线图

```mermaid
flowchart LR
    Base["已完成基线 (Phase 0-4)"] --> P5["Phase 5: 协议补全与生存闭环"]
    Base --> P7["Phase 7: Moonrise 多核并发引擎"]
    P5 --> P6["Phase 6: Starlight 光照与原版生态"]
    P7 --> P6
    P5 --> P8["Phase 8: 群组代理与生产级运维"]
    P7 --> P8
    P6 --> P9["Phase 9: Workspace 拆分与插件生态"]
    P8 --> P9
```

---

## 3. 分阶段详细实施计划

### Phase 5：协议表现层补全与完整生存玩法闭环（已完成）

> 工程级原子执行计划见 [`docs/PHASE5_PLAN.md`](PHASE5_PLAN.md)（已完成实现并通过原版 26.3 字节码互操作验收）。

- **阶段目标**：消除原版客户端进服后的「半成品感」，跑通从空手砍树、挖矿烧炼、装备附魔到下界探险的完整生存闭环。
- **细分里程碑**：
  - **5.1 `DataComponents` 完整编解码与物品默认属性提取**：
    - 扩展 [`build.rs`](../build.rs) / `tools/` 从 Paper 26.3 导出全部物品的默认组件表（`max_stack_size`、`max_damage`、`tool` 挖掘速度与等级、`attribute_modifiers` 攻击伤害/攻速/护甲、`food`、`equippable`）。
    - 在 [`src/entity/item.rs`](../src/entity/item.rs) 与 [`src/protocol/packets.rs`](../src/protocol/packets.rs) 实现 MC 26.3 标准 `DataComponentPatch` 网络序列化与 NBT 双向无损映射。
  - **5.2 `SynchedEntityData` 实体元数据、装备展示与视听反馈**：
    - 实现类型安全的 `EntityDataAccessor` 与 `ClientboundSetEntityDataPacket`，补齐玩家姿势（潜行/疾跑/游泳）、掉落物实体物品栈渲染、生命值与生物变体状态。
    - 补齐 `SetEquipment`（他人可见手持物品与盔甲）、`Animate`（挥手）、`HurtAnimation`、`Sound`、`LevelParticles`、`SetExperience` 及 `PlayerAbilities`（创造/旁观模式飞行同步）。
  - **5.3 容器菜单体系（`Menu`）、合成界面与方块实体 Tick**：
    - 抽象服务端打开窗口会话（`OpenContainer`：`container_id = 1..=100`），在 [`src/server/level/inventory.rs`](../src/server/level/inventory.rs) 打通 `OpenScreen`、`ContainerClose`、`ContainerSetData`、`PlaceRecipe`（配方书一键填充）。
    - 接入玩家背包 2×2 合成槽与工作台 3×3 合成实时求值（复用 [`src/world/recipe.rs`](../src/world/recipe.rs)）、单/双箱子多玩家并发打开同步、熔炉/高炉/烟熏炉 20 TPS 燃料燃烧与烧炼进度同步，以及告示牌双面文本编辑（`OpenSignEditor` / `SignUpdate`）。
  - **5.4 生存挖掘校验、上下文方块放置与红石/流体进阶**：
    - 实现生存模式挖掘进度计时（结合方块硬度、工具效率、水中/空中惩罚）、工具可采集等级校验、工具耐久消耗与精准采集/时运战利品上下文。
    - 实现 `BlockPlacementContext`：根据点击面、玩家朝向与邻块自动计算方块状态属性（楼梯/半砖/原木朝向/门/床多格联动/含水方块 `waterlogged`）。
    - 解除 [`src/server/level/world_sim.rs`](../src/server/level/world_sim.rs) 仅主世界触发邻块更新的限制；完善流体液面高度（`level=0..15`、无限水、水与岩浆生成石头/圆石/黑曜石）与红石中继器、比较器、漏斗、发射器、活塞基础逻辑。
  - **5.5 完整战斗公式、饥饿循环、投射物与附魔/药水**：
    - 替换 [`src/server/level/combat.rs`](../src/server/level/combat.rs) 的固定 `1.0` 伤害为原版攻击冷却曲线、暴击、横扫之刃、护甲/盔甲韧性/保护附魔/盾牌格挡减伤公式。
    - 实现饥饿消耗（`exhaustion`）驱动的自然回血/饥饿扣血、`UseItem` 长按进食与喝药水、经验球实体与附魔台词条生成、弓箭/三叉戟/雪球/末影珍珠弹道碰撞物理及核心状态效果（速度、力量、生命恢复、抗火、中毒等）Tick。
- **验收标准**：2 名以上原版 26.3 客户端玩家可在 `Survival` 模式下完整进行采集、合成、箱子共享、烧矿、穿戴装备战斗与进食回血，且重启存档后所有组件与容器状态 100% 保留。

---

### Phase 6：世界引擎深化——Starlight 天空光、原版地形与自然生态（预计 5–8 周）

> 工程级原子执行计划见 [`docs/PHASE6_PLAN.md`](PHASE6_PLAN.md)。

- **阶段目标**：补齐天空光传播、原版密度函数世界生成与自然刷怪生态，让野外探索与原版体验高度一致。
- **细分里程碑**：
  - **6.1 Starlight 风格双通道光照引擎（SkyLight + BlockLight）**：
    - 在 [`src/world/light.rs`](../src/world/light.rs) 增加 `MOTION_BLOCKING` / 透光高度图维护，实现列式天空光直达快速填充与洞穴口/悬崖下方横向 BFS 衰减传播。
    - 支持挖开/封堵洞顶时的增量天空光亮化与暗化队列，同步下发 `LightUpdate` 天空光 BitSet。
  - **6.2 原版 `DensityFunction` AST 求值器与 6D 多噪声群系**：
    - 编译/求值 `assets/vanilla/26.3/data/minecraft/worldgen/` 下的 `density_function` 与 `noise_settings` JSON 表达式树（支持 `Interpolated` 4×8×4 网格三线性插值加速、`Beardifier` 结构地形融合）。
    - 实现 6 维气候参数（温度、湿度、大陆性、侵蚀度、奇异度、深度）R-Tree / 区间树最近邻查找，支持全部 67 个原版生物群系、`SurfaceRules` 地表材质规则、意面/奶酪洞穴与局部含水层（Aquifer）。
  - **6.3 Jigsaw 拼图多部件结构管线**：
    - 升级 [`src/world/structure.rs`](../src/world/structure.rs) 支持 Jigsaw `template_pool` 递归拼装与跨区块边界裁剪（覆盖村庄、要塞、试炼密室、下界堡垒、猪灵堡垒、末地城），并在区块 Anvil NBT 中持久化结构包围盒供特定生物刷怪判定。
  - **6.4 自然刷怪循环与数据驱动生物 AI 扩充**：
    - 实现按 Mob Category（Monster / Creature / Ambient / Water）分区块上限的自然刷怪器（结合 SkyLight/BlockLight、群系刷怪权重表与 24–128 格球形生成/消失规则）。
    - 将 [`src/entity/ai.rs`](../src/entity/ai.rs) 升级为模块化 Goal 选择器（`MeleeAttackGoal`、`RangedBowAttackGoal`、`SwellGoal`、`TemptGoal`、`BreedGoal`、`FleeSunGoal`），扩充骷髅、苦力怕、蜘蛛、末影人、基础村民、猪灵、烈焰人及末影龙战斗框架。
- **验收标准**：洞穴内部白天自然黑暗并正常刷新敌对生物；输入相同种子生成的群系分布、海陆轮廓与多部件村庄/要塞结构符合原版数据包规则。

---

### Phase 7：Moonrise 级多核并发架构与零拷贝网络引擎（预计 4–6 周）

- **阶段目标**：彻底发挥 Rust 无 GC 与无数据竞争优势，突破单主线程与热路径异步锁瓶颈，在数百人同服场景下达成远超 JVM Paper 的 MSPT 与内存表现。
- **细分里程碑**：
  - **7.1 区块票据（Ticket）状态机与 Tick 内同步区块视图**：
    - 对标 Moonrise `ChunkSystem` 重构 [`src/world/manager.rs`](../src/world/manager.rs)：引入 Ticket 等级驱动区块生命周期（`Border -> Ticking -> EntityTicking`），将区块生成、结构放置与光照计算完全卸载至 `rayon` 线程池流水线。
    - 为 `ServerLevel` 当前 Tick 内的 `EntityTicking` 区块建立主线程独占/世代快照视图（`TickChunkCache`），使物理碰撞、A* 寻路、流体和红石具备 **零 `.await`、零锁竞争的同步 O(1) 方块读写**。
  - **7.2 空间网格实体追踪器（`SpatialEntityTracker`）与差分协议包**：
    - 引入按 `(Dimension, ChunkPos)` 分桶的实体空间索引与每实体观测者集合（`TrackedEntity`），自动在玩家进出追踪半径时派发 `AddEntity` / `RemoveEntities`，消除全服遍历。
    - 用 `MoveEntityPos` / `MoveEntityPosRot` / `MoveEntityRot`（短整型增量编码）替代高频全量 `EntityPositionSync`，并使用 `ClientboundBundleDelimiter` 合并单 Tick 实体更新包。
  - **7.3 多维度并行 Actor 与区域化并行（Folia 演进路线）**：
    - 第一步：将单 `ServerLevel` 拆分为 **每维度独立 20 TPS Actor**（主世界、下界、末地各自独占线程并行 Tick，跨维度传送通过通道原子转移 `Entity` 所有权）。
    - 第二步：在同一维度内预留按活跃区块连通分量动态划分子区域（Region）的并行 Tick 调度器（对标 PaperMC/Folia），使分散在不同区域的玩家集群随 CPU 核心数线性扩展。
  - **7.4 `Bytes` 零拷贝广播与批处理压缩流水线**：
    - 将 `OutboundPacket.body` 由 `Vec<u8>` 迁移至 `bytes::Bytes`，使区块包、聊天与实体包向百名玩家广播时零内存拷贝；在连接写任务中引入批量 `write_vectored` 与高性能 deflate 压缩缓冲复用。
- **验收标准**：扩展 [`examples/stress_bench.rs`](../examples/stress_bench.rs) 基准套件——单机模拟 **500 并发连接 + 5,000 活跃实体** 稳定维持 **20.0 TPS（P99 MSPT < 30ms）**，常驻内存控制在同负载 Paper 的 25% 以内。

---

### Phase 8：群组网络、生产级运维与安全加固（预计 3–4 周）

- **阶段目标**：具备接入现代 Minecraft 群组网关（Velocity）与 7×24 小时无人值守生产环境运行能力。
- **细分里程碑**：
  - **8.1 代理转发协议与跨服跳转**：
    - 在 [`src/server/connection.rs`](../src/server/connection.rs) Login 阶段支持 **Velocity Modern Forwarding**（`Login Custom Query` `velocity:player_info` HMAC-SHA256 校验，透传真实客户端 IP、UUID 与正版皮肤纹理签名），可选支持 BungeeCord Forwarding、HAProxy `PROXY protocol v2` 与 `Transfer` 跨服指令。
  - **8.2 统一 `CommandSource`、交互式控制台与 RCON**：
    - 解耦 [`src/server/command.rs`](../src/server/command.rs) 对玩家 `EntityId` 的强依赖，抽象 `CommandSource::{Player, Console, Rcon}`；接入 `tokio::io::stdin()` 控制台实时交互与标准 Source RCON TCP 服务。
    - 补齐 `ops.json`、`whitelist.json`、`banned-players.json`、`banned-ips.json` 持久化及生产常用指令（`/kick`、`/ban`、`/pardon`、`/whitelist`、`/op`、`/deop`、`/give`、`/clear`、`/effect`、`/gamerule`、`/weather`、`/difficulty`、`/list`、`/seed`）。
  - **8.3 可观测性、内置 Profiler 与原子防损坏存储**：
    - 提供可选 HTTP `/metrics`（Prometheus 格式导出 TPS、MSPT 分位数、各维度区块/实体统计、通道积压、网络流量）与游戏内 `/zcraft profile` 阶段耗时拆解（网络接收 / 区块同步 / 实体物理 / AI / 方块计划刻）。
    - 实现周期性增量自动保存（Autosave staggered flush），对 `level.dat` 和玩家 `.dat` 采用 `tmp + fsync + atomic rename` 防止断电损坏。
  - **8.4 基础移动/交互反作弊与协议 Fuzzing**：
    - 增加生存模式异常位移/悬空飞行检测与服务端拉回（rubber-banding）、挖掘/攻击合法距离与视线校验、单连接发包速率阈值保护，以及针对 `src/protocol` 和 `src/nbt` 的 `cargo-fuzz` 回归目标。
- **验收标准**：可作为 Velocity 后端子服稳定运行，支持 RCON 远程运维、Prometheus 指标采集，并通过畸形数据包 Fuzzing 与强制杀进程存档恢复测试。

---

### Phase 9：Workspace 拆分与双模插件生态（预计 4–6 周）

- **阶段目标**：兑现「单 Crate 起步，成熟期按需拆分」原则，对外提供零开销原生 Rust SDK 与跨语言安全的 WASM 热插拔插件生态。
- **细分里程碑**：
  - **9.1 Cargo Workspace 模块化拆分**：
    - `crates/zcraft-core` & `crates/zcraft-nbt`：基础数学、注册表 ID 与 NBT/SNBT 库。
    - `crates/zcraft-protocol`：独立的 MC 26.3 协议编解码 crate（可独立用于构建代理、压测机器人或抓包分析工具）。
    - `crates/zcraft-api`：稳定插件开发 SDK（事件模型、Brigadier 命令注册构建器、同步/异步 `TaskScheduler`、世界/区块/实体安全操作句柄、富文本/计分板/BossBar/虚拟箱子 GUI API）。
    - `crates/zcraft-server`：服务端核心二进制与运行时。
  - **9.2 原生 Rust 静态编译插件（Zero-Overhead Native Plugins）**：
    - 定义 `Plugin` 生命周期 trait（`on_enable` / `on_disable` / `on_reload`），支持高定制服直接通过 Cargo 依赖组合并编译成单一高性能静态二进制。
  - **9.3 WASM Component Model（WIT + `wasmtime`）沙箱插件**：
    - 设计 `zcraft.wit` 标准接口，支持从 `plugins/*.wasm` 动态扫描加载多语言编译的插件（Rust / Go / TypeScript / C#）。
    - 提供单插件 CPU Fuel 预算（防死循环卡死 20 TPS 主线程）、独立线性内存上限、细粒度文件系统/网络权限隔离，以及不重启主服的插件热重载（`/zcraft plugin reload`）。
- **验收标准**：不修改 `zcraft-server` 源码即可通过独立 `.wasm` 插件或 `zcraft-api` 实现完整的「出生点领地保护 + 登录欢迎计分板 + 虚拟商店菜单」示例插件，且单事件跨 WASM 边界调用延迟控制在微秒级。

---

## 4. 实施优先级与推荐推进路线

根据目标场景不同，可按以下三条主线切入实施：

1. **路线 A —— 生存完整度优先（推荐默认主线）**：优先推进 **Phase 5（5.1 → 5.3 → 5.4 → 5.5）**，先打通 `DataComponents`、`SynchedEntityData` 实体表现与工作台/箱子/熔炉容器 GUI，最快让真实客户端进服获得完整的原版生存体验。
2. **路线 B —— 高并发与群组大厅/小游戏底座优先**：优先推进 **Phase 7 + Phase 8.1**，先落地无锁区块视图、`SpatialEntityTracker`、`Bytes` 零拷贝发包与 Velocity Modern Forwarding，打造千人级高并发群组子服底座。
3. **路线 C —— 原版世界探索还原度优先**：优先推进 **Phase 6（6.1 → 6.2 → 6.3 → 6.4）**，集中攻克 Starlight 动态天空光与原版 `DensityFunction` 67 群系地形及 Jigsaw 结构生成。
