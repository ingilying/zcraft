# ZCraft 演进路线图（Stage 2：Phase 5 – Phase 10）

前序迁移计划（Phase 0–4）已完成从 Paper `26.3`（Protocol `777`、DataVersion `5023`）到纯安全 Rust（`unsafe_code = "forbid"`）的垂直闭环；随后 **Phase 5 – Phase 7** 已依次落地基础生存闭环、Starlight 双通道光照与原版 6D 群系/Jigsaw 世界生成，以及 Moonrise 级多核并发与零拷贝网络底座。

为避免「底层并发已就绪、运维壳子先堆砌，但真实进服体验仍有明显玩法断层」，本路线图调整推进优先级：**先完成 MC 26.3 协议一致性收口（Phase 7.5），紧接着集中攻坚原版生存玩法深度完善（新 Phase 8），再将群组网络/生产运维（Phase 9）与 Workspace/插件生态（Phase 10）顺延收口**。

---

## 1. 当前基线与核心缺口审计

| 维度 | 当前已落地基线（Phase 0 – 7） | 下一阶段待补齐的核心缺口 |
| :--- | :--- | :--- |
| **1. 协议一致性（Protocol 777）** | 81 个核心数据包 ID 对齐 `packets.json`；`VecDelta` 差分移动、`BundleDelimiter`、`LevelParticles`、`Explode`、`SynchedEntityData` 偏移已对齐 26.3 | 存在 9 项已知不一致：`CONFIG/PLAY_CB_DISCONNECT` 缺 NBT 编码器、`MovePlayer.Rot (32)` 被丢弃且缺 `StatusOnly (33)`、死亡 `Respawn` 硬编码平面世界、`ItemComponents` 仅覆盖 6 项且无法透传未知/移除组件、缺 `PlayerInfoUpdate(UPDATE_GAME_MODE)`、Play 阶段缺 `ClientInformation (13)`、`AddEntity` 硬编码零初速度、`ContainerClick` 未完整解码 `HashedStack`、缺 `UpdateAttributes (134)`。 |
| **2. 生存环境与世界演化** | 摔落/饥饿/中毒/凋零伤害；工作台/箱子/熔炉/附魔台/漏斗/告示牌；6D 群系与 3D 洞穴地形 | 缺失溺水/氧气条、岩浆/火焰灼烧、虚空、窒息、仙人掌/细雪伤害；无床睡觉与个人重生点；鞘翅滑翔误用创造飞行；**无 Random Tick**（作物不长、树叶不腐、草不蔓延）与重力方块下落；无自然天气周期。 |
| **3. 方块交互与红石流体** | 拉杆、中继器、红石灯/火把/粉基础逻辑；水/岩浆基础扩散与石/黑曜石反应 | 门/活板门/栅栏门、按钮/压力板、空桶舀水、打火石点下界门、耕地/去皮/草径/骨粉均未实现；**水流源头消失不干涸、瀑布全变水源**；红石无法上下爬坡且缺强弱充能、活塞、比较器、侦测器、发射器、TNT。 |
| **4. 工作站、物品与生物生态** | 16 种基础生物、自然刷怪、末影龙 Boss 战；2×2/3×3 合成与基础容器点击 | 缺铁砧、酿造台、切石机、锻造台、砂轮、末影箱/潜影盒/木桶、信标；缺拖拽均分（`QUICK_CRAFT`）/双击收集（`PICKUP_ALL`）与合成返还空桶；无真实 `ExperienceOrb` 经验球；村民无交易 GUI；无船/矿车/马匹载具与驯服。 |
| **5. 运维代理与插件生态** | 进程内 `EventBus`、9 条内置命令、`zcraft.toml` 分层配置 | （已延后至 Phase 9–10）Velocity Modern Forwarding、`stdin`/RCON、`ops`/`whitelist`/`bans` JSON、Prometheus `/metrics`、原子落盘、反作弊/Fuzzing 与 Workspace/WASM 插件。 |

> [!IMPORTANT]
> **核心推进原则（机制引擎 + 数据查表）**：
> 数据层（`assets/vanilla/26.3` 配方、标签、战利品表、伤害类型、附魔、物品属性）已基本完备；新 Phase 8 避免为单个方块/物品写零散特判，而是集中建设 **6 个通用玩法机制引擎**（环境接触、方块交互注册表、Random Tick、流体/红石完整图、通用容器/工作站、实体扩展），与已有数据表结合批量解锁完整原版体验。

---

## 2. 阶段演进架构路线图

```mermaid
flowchart LR
    P04["Phase 0–4: 垂直 MVP 基线 (已完成)"] --> P5["Phase 5: 协议表现与基础生存 (已完成)"]
    P5 --> P6["Phase 6: Starlight 光照与原版生态 (已完成)"]
    P6 --> P7["Phase 7: Moonrise 多核并发与零拷贝 (核心完成)"]
    P7 --> P75["Phase 7.5: MC 26.3 协议一致性全量收口"]
    P75 --> P8["Phase 8: 原版生存玩法深度完善 (当前重点)"]
    P8 --> P9["Phase 9: 群组网络、生产运维与安全加固 (延后)"]
    P9 --> P10["Phase 10: Workspace 拆分与双模插件生态"]
```

---

## 3. 分阶段详细实施计划

> 下列分阶段计划与审计记录链接到删除前的历史版本。物理引擎的最新进度见[物理对齐计划](PHYSICS_PARITY_PLAN.md)。生物 AI 的实施顺序与验收标准见[全量对齐计划](AI_PARITY_PLAN.md)和[逐种验收表](AI_MOB_MATRIX.md)。

### Phase 5：协议表现层补全与基础生存玩法闭环（已完成）

> 工程级执行计划见 [`docs/PHASE5_PLAN.md`](https://github.com/ingilying/zcraft/blob/30b6bacd303f1e2a0b2be706f97436319a427e04/docs/PHASE5_PLAN.md)。

- 已完成 `DataComponents` 基础编解码、`SynchedEntityData` 实体表现、工作台/箱子/熔炉/附魔台/告示牌容器 GUI、生存挖掘与上下文放置、基础战斗/饥饿/投射物/附魔/药水。

---

### Phase 6：世界引擎深化——Starlight 天空光、原版地形与自然生态（已完成）

> 工程级执行计划见 [`docs/PHASE6_PLAN.md`](https://github.com/ingilying/zcraft/blob/30b6bacd303f1e2a0b2be706f97436319a427e04/docs/PHASE6_PLAN.md)，审计修复记录见 [`docs/PHASE6_AUDIT.md`](https://github.com/ingilying/zcraft/blob/30b6bacd303f1e2a0b2be706f97436319a427e04/docs/PHASE6_AUDIT.md)。

- 已完成 Starlight 双通道光照与 Anvil 光照持久化、6D 气候 `ClimateRTree`（67 群系）、扁平 AST `DensityFunction` + `Aquifer` + `MaterialRule` 3D 地形、Jigsaw 多部件结构与 `Beardifier`、自然刷怪循环与 16 种生物、末影龙 Boss 战闭环。

---

### Phase 7：Moonrise 级多核并发架构与零拷贝网络引擎（核心完成）

> 工程级执行计划见 [`docs/PHASE7_PLAN.md`](https://github.com/ingilying/zcraft/blob/30b6bacd303f1e2a0b2be706f97436319a427e04/docs/PHASE7_PLAN.md)。

- 已推进 `OutboundPacket` 零拷贝 `Bytes`、`PacketFramer` 读写拆分与批量写、`TicketManager` 票据状态机、`TickChunkCache` 同步区块视图、`SpatialEntityTracker` + MC 26.3 `VecDelta` 差分移动与 `BundleDelimiter`、多维度并行 `DimensionActor` / `ServerCoordinator` 与同维度 `RegionScheduler`。

---

### Phase 7.5（前置收口）：MC 26.3（Protocol 777）协议一致性全量对齐

> 工程级原子执行计划见 [`docs/PROTOCOL_PARITY_PLAN.md`](https://github.com/ingilying/zcraft/blob/30b6bacd303f1e2a0b2be706f97436319a427e04/docs/PROTOCOL_PARITY_PLAN.md)。

- **阶段目标**：在开展大规模原版玩法扩充前，彻底消除当前 9 项与 Paper 26.3 `STREAM_CODEC` 的真实协议不一致，建立 `packets.json` 自动防漂移单测与真实 26.3 客户端 `"protocol_parity"` 回归门禁。
- **核心交付**：
  - `packets.json` 全量 ID 双向自动断言 + `CONFIG/PLAY_CB_DISCONNECT` Network NBT 编码器；
  - `ServerboundMovePlayerPacket.Rot (32)` 与 `StatusOnly (33)` 完整接线；
  - 统一 `CommonPlayerSpawnInfo`，修复死亡 `Respawn (84)` 硬编码失真；
  - `ItemComponents` 补齐 `lore`/`stored_enchantments`/`dyed_color`/`custom_data`/`max_stack_size`/`repair_cost`/`removed_components` 及未知组件透传；
  - `PlayerInfoUpdate (71)` 补全 `UPDATE_GAME_MODE` / `UPDATE_LATENCY` / `UPDATE_DISPLAY_NAME` + Play 阶段 `ClientInformation (13)` 9 字段完整解码与动态视距；
  - `AddEntity (1)` 透传 `LpVec3` 初速度与 `data`、`ServerboundContainerClick (18)` 完整消费 `HashedStack` 并校验 `state_id`、`ClientboundUpdateAttributesPacket (134)` 属性修饰符同步。

---

### Phase 8（当前核心重点）：原版生存玩法深度完善（Vanilla Gameplay Parity）（预计 5–8 周）

> 工程级原子执行计划见 [`docs/PHASE8_PLAN.md`](https://github.com/ingilying/zcraft/blob/30b6bacd303f1e2a0b2be706f97436319a427e04/docs/PHASE8_PLAN.md)。下一批交付按 [生存通关计划](https://github.com/ingilying/zcraft/blob/30b6bacd303f1e2a0b2be706f97436319a427e04/docs/PHASE8_END_PROGRESSION_PLAN.md)推进入口激活、自然要塞和末影龙通关验收。

- **阶段目标**：补齐真实原版 26.3 生存服中最影响体感与红石/建筑/探索深度的玩法缺失与行为偏差，让 ZCraft 在生存还原度上达到可日常长期开服的水准。
- **细分里程碑**：
  - **8.1 生存环境伤害、床/重生点与鞘翅物理**：
    - 在 [`src/server/level/player_state.rs`](../src/server/level/player_state.rs) 构建统一**环境接触检测引擎**：实现水下氧气条与溺水伤害（`DATA_AIR_SUPPLY_ID`）、岩浆与火焰持续燃烧及入水灭火（`FLAG_ON_FIRE`）、虚空伤害（`y < min_y - 64`）、实心方块窒息、仙人掌/甜浆果丛/岩浆块/细雪冻伤，全部接入数据驱动 `DamageType`。
    - 实现床右键入睡（夜间跳昼、多人睡眠比例、绑定个人重生点并持久化至 `playerdata/<uuid>.dat`，下界/末地右键床爆炸）与下界重生锚（`RespawnAnchor` 充能与重生）。
    - 修正 `START_FALL_FLYING` 行为：校验胸甲槽鞘翅耐久，接入真实滑翔姿态（`FLAG_FALL_FLYING` / `POSE_FALL_FLYING`）、耐久消耗与烟花火箭推进。
  - **8.2 常规方块右键交互与工具动作注册表**：
    - 升级 [`src/server/level/world_sim/placement.rs`](../src/server/level/world_sim/placement.rs) 为数据/标签驱动的**方块交互分发器**：支持全部木/铁门、活板门、栅栏门开关联动；按钮、压力板、拌线钩触发与红石信号输出。
    - 补齐高频工具与物品交互：空桶舀取水源/岩浆（含水方块取放水）、打火石点火与**黑曜石框泛洪检测手动激活下界传送门**、锄头耕地、斧头原木去皮、铲子铺草径、骨粉催熟、剪刀剪羊毛/树叶。
  - **8.3 Random Tick（随机刻）、重力方块与自然天气周期**：
    - 在 `ServerLevel::tick()` 接入 `randomTickSpeed`（默认 `3`）区块随机刻调度器：驱动小麦/胡萝卜/马铃薯/甜菜/甘蔗/仙人掌/树苗/下界疣生长、草方块与菌丝蔓延、砍树后树叶 `distance=1..=7` 自然腐烂、火焰蔓延与熄灭、冰块/雪融化。
    - 实现沙子、沙砾、混凝土粉末、铁砧、龙蛋的重力失稳检测与 `FallingBlock` 下落实体物理。
    - 实现自然降雨/雷暴周期（`GameEvent` 天气同步、雨天扑灭实体火焰、闪电劈中苦力怕/村民/猪转化、钓鱼竿抛钩与原版 `fishing.json` 战利品表）。
  - **8.4 流体物理修正与红石完整图引擎**：
    - 重构 [`src/server/level/world_sim/fluid_redstone.rs`](../src/server/level/world_sim/fluid_redstone.rs) 流体状态机：修复**水源移除后水流干涸回退**、下落水流改为原版 `level = 8`（不再把整列瀑布变成水源）、流体冲毁火把/红石粉/植物并掉落物品、对实体施加水流推力。
    - 升级红石引擎支持 **3D 垂直上下爬坡**、强充能/弱充能区分与半透明块隔离、中继器锁存（`locked`）；补齐**活塞/粘性活塞**（12 格推拉上限、粘液块/蜂蜜块联动）、**比较器**（读容器满度与减法模式）、**侦测器**、**发射器/投掷器**、**音符盒**与 **TNT 点燃/链式引爆实体**。
  - **8.5 通用容器点击状态机、剩余工作站与真实经验球**：
    - 在 [`src/entity/menu.rs`](../src/entity/menu.rs) 与 [`src/server/level/inventory.rs`](../src/server/level/inventory.rs) 补齐左/右键**拖拽分摊（`QUICK_CRAFT`）**、**双击汇总（`PICKUP_ALL`）**、热键交换与合成返还容器残余物（`crafting_remainder`，如牛奶桶合成蛋糕返空桶）；挂钩疾跑/跳跃/游泳/挖掘饥饿消耗（`exhaustion`）。
    - 补全高频功能台 GUI：**铁砧**（改名、合并附魔、修补与 `PriorWorkCost`）、**酿造台**（3 瓶炼药状态机）、**切石机**（直连 `stonecutting` 配方）、**锻造台**（直连 `smithing_transform` / `smithing_trim`）、**砂轮**（去附魔返经验）、**木桶/潜影盒/末影箱**（个人跨箱存储持久化）、**堆肥桶**与**信标**。
    - 实现真实 `ExperienceOrb` 经验球实体（挖矿/杀怪/熔炉取物掉落、靠近吸附合并、优先触发 `Mending` 经验修补）。
  - **8.6 村民交易、载具驯服与生物生态扩充**：
    - 实现村民 `MerchantMenu` 交易界面、职业工作站点认领与每日补货、交易解锁升级。
    - 实现基础载具（船、矿车、马匹骑乘控制 `SetPassengers`）与宠物驯服（狼/猫喂食驯服、坐下/跟随、拴绳）。
    - 补齐高辨识度生物与战斗物品：烈焰人真实小火球、恶魂大火球（可打回）、凋灵骷髅、岩浆怪、铁傀儡、溺尸、守卫者、幻翼、凋灵 Boss；补齐弩、三叉戟、牛奶桶清效果、不死图腾防死、滞留药水与盾牌正前方扇形格挡判定。
- **验收标准**：玩家在纯粹 `Survival` 模式下可完成「跳入岩浆/水下真实扣血与灭火 → 睡床设重生点 → 耕地种麦等 Random Tick 成熟 → 搭红石活塞/TNT 机关与正常干涸的水流 → 铁砧合附魔/酿造台炼药/切石锻造 → 村民交易与骑马划船」全套原版核心体验，并通过 MC 26.3 无头客户端互操作测试。

---

### Phase 9（原 Phase 8 延后）：群组网络、生产级运维与安全加固（预计 3–4 周）

> 工程级原子执行计划已沉淀于 [`docs/PHASE9_PLAN.md`](https://github.com/ingilying/zcraft/blob/30b6bacd303f1e2a0b2be706f97436319a427e04/docs/PHASE9_PLAN.md)。

- **阶段目标**：具备接入 Velocity 群组网关与 7×24 小时无人值守生产环境运行能力。
- **细分里程碑**：
  - **9.1 代理转发协议与跨服跳转**：Velocity Modern Forwarding（`velocity:player_info` 常时间 HMAC-SHA256）、BungeeCord Forwarding、HAProxy `PROXY protocol v2` 与 `Transfer (132)` 跨服指令。
  - **9.2 统一 `CommandSource`、交互式控制台与 RCON**：解耦 `CommandSource::{Player, Console, Rcon}`，接入 `stdin` 控制台与标准 Source RCON TCP 服务；原版兼容 `ops.json`、`whitelist.json`、`banned-players.json`、`banned-ips.json` 持久化及 14 条生产运维指令（`/kick`、`/ban`、`/pardon`、`/whitelist`、`/op`、`/deop`、`/give`、`/clear`、`/effect`、`/gamerule`、`/weather`、`/difficulty`、`/list`、`/seed`）。
  - **9.3 可观测性、内置 Profiler 与原子防损坏存储**：轻量 HTTP `/metrics`（Prometheus）+ `/healthz`、`/zcraft profile` 阶段耗时拆解、错峰增量自动保存（Staggered Autosave）与 `level.dat` / `playerdata` `tmp + fsync + atomic rename` 防损坏落盘。
  - **9.4 基础移动/交互反作弊与协议 Fuzzing**：生存模式异常位移/悬空飞行拉回、挖掘/攻击合法距离与视线校验、单连接发包速率阈值保护，以及 `src/protocol` / `src/nbt` / 代理与 RCON 的 `cargo-fuzz` 回归目标。
- **验收标准**：可作为 Velocity 后端子服稳定运行，支持 RCON 远程运维、Prometheus 指标采集，并通过畸形数据包 Fuzzing 与强制杀进程存档恢复测试。

---

### Phase 10（原 Phase 9 顺延）：Workspace 拆分与双模插件生态（预计 4–6 周）

- **阶段目标**：在协议、并发、玩法与运维接口全面稳定后，冻结对外契约，拆分 Cargo Workspace 并提供原生 Rust SDK 与 WASM 热插拔插件生态。
- **细分里程碑**：
  - **10.1 Cargo Workspace 模块化拆分**：`crates/zcraft-core`、`crates/zcraft-nbt`、`crates/zcraft-protocol`、`crates/zcraft-api`、`crates/zcraft-server`。
  - **10.2 原生 Rust 静态编译插件（Zero-Overhead Native Plugins）**：定义 `Plugin` 生命周期 trait（`on_enable` / `on_disable` / `on_reload`），支持通过 Cargo 组合编译单一零开销二进制。
  - **10.3 WASM Component Model（WIT + `wasmtime`）沙箱插件**：设计 `zcraft.wit` 标准接口，支持 `plugins/*.wasm` 多语言插件动态加载、CPU Fuel 预算、独立线性内存上限、细粒度权限隔离与 `/zcraft plugin reload` 热重载。
- **验收标准**：不修改 `zcraft-server` 源码即可通过独立 `.wasm` 插件或 `zcraft-api` 实现「出生点领地保护 + 登录欢迎计分板 + 虚拟商店菜单」示例插件。

---

## 4. 当前推荐执行顺序

1. **立即执行**：先按 [`docs/PROTOCOL_PARITY_PLAN.md`](https://github.com/ingilying/zcraft/blob/30b6bacd303f1e2a0b2be706f97436319a427e04/docs/PROTOCOL_PARITY_PLAN.md) 收口 **Phase 7.5（MC 26.3 协议一致性）**，消除全部 9 项已知协议不一致并锁定 `packets.json` 自动化校验；
2. **核心主线**：全面推进 **新 Phase 8（8.1 → 8.2 → 8.3 → 8.4 → 8.5 → 8.6）**，按 6 个通用机制引擎补齐原版生存玩法与物理还原度；
3. **上线收口**：随后执行 **Phase 9（群组代理/RCON/监控/防损坏/反作弊）** 与 **Phase 10（Workspace 拆分与双模插件）**，进入生产级对外发布。
