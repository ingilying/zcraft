# 物理引擎补齐计划 · Paper 26.3

基线为 ZCraft `d651622`、本地 Paper `98df9e0251`。复选框表示整项验收状态，部分完成的内容见下表。以无插件、记录配置的 Paper 专服行为为准。源码用于定位原因，默认行为与可选实验特性分开测量。

**建议保留现有碰撞求解器和 ECS。先让两端能回放相同场景，再优先解决传送后回弹、正常移动误判和特殊方块穿透。** 玩家由客户端提交位移，服务端校验并纠正。生物、掉落物等由服务端逐刻积分。两条路径共享几何和环境查询，各自保留输入和同步规则。

## 首批进展

| 工作 | 证据和结论 | 尚未覆盖 |
| --- | --- | --- |
| P0 专服回放 | [复现说明](../tests/fixtures/physics/README.md)及 [12 条参考记录](../tests/fixtures/physics/paper.json)。三轮独立专服输出一致，离线回放和在线核对均通过 | 当前记录掉落物的位置、速度、着地状态和 tick。尚未采集玩家协议事件、生命值或姿态 |
| P0 实测修复 | `da0593b` 修正水中掉落物移动后的第二次水流更新，避免重复气泡柱冲量。普通地面和下半砖首次落地时竖直速度归零 | 黏液块等特殊落地回调、静止后的抽帧更新仍需单独对照 |
| P1 确认和传送 | `acfa6c5`、`ccfa3fd`。[协议测试](../src/protocol/packets.rs)、[移动回归](../tests/known_issues_regression.rs)、[跨维度测试](../tests/server_integration.rs)。登录使用 ID 1，后续序号随玩家跨维度迁移。命令传送穿墙 1024 格，校正和传送只接受当前待确认 ID | 确认包的坐标、角度已完整解码并验证有限性，但未将其中的客户端位姿作为额外移动输入。重复确认在本端忽略，Paper 对已完成的同 ID 确认可能断开连接 |
| P1 移动预算 | `8dbecfc` 接入客户端刻边界、服务端每刻位移、包数与速度校验。原版客户端回放同时检查 ZCraft 和 Paper | 自定义能力速度、配置开关与真实载具轨迹仍需覆盖 |
| P1 碰撞 | 比较起点与落点的方块碰撞箱，保留贴边容差。玩家步高 0.6，马匹 1，船与矿车 0 | 实体间碰撞、动态形状与边界仍待验证 |

### 普通移动对照矩阵

[原版客户端](../tools/vanilla-client-test/VanillaHeadlessClient.java) 的 `movement_parity` 场景在默认生存模式、静止起步、已加载平地上回放。每个位置包后发送 `ClientTickEnd`。首个 10 格位移后的四次校正，以及随后下半砖、贴墙动作产生的校正，都由两端实际返回的位置包验证。

| 输入 | ZCraft 结果 | Paper 依据 |
| --- | --- | --- |
| 玩家从 X = 0.5 前进 10 格 | 接受，X = 10.5 | 由专服实际回退坐标确认 |
| 玩家再分别尝试 11、127、128、129 格 | 均回退至 X = 10.5 | 专服实测一致 |
| 上下半砖后贴近 Z = 3 的墙面 | 接受 Z = 2.700001，拒绝 Z = 2.71 并回退至 2.700001 | 专服实测一致 |
| 船首包 20、21、127、128、129 格 | 20 格通过，其余拒绝 | 默认速度公式和本地回归，尚无专服载具样本 |
| 命令传送 1024 格且沿途有墙 | 直接到达，等待确认 | 玩家命令本地回归，专服长距样本为掉落物 |

运行 `cargo test --test vanilla_headless_client movement_parity` 可复查本端。按[专服环境说明](../tests/fixtures/physics/README.md)配置 JAR 和 EULA 后，相同命令会追加专服对照。设置 `ZCRAFT_REQUIRE_PAPER=1` 和 `ZCRAFT_REQUIRE_PAPER_SERVER=1` 可强制检查依赖。

每个客户端刻最多一个带位置的玩家移动包。服务端每刻可能收到多个完整客户端刻，因此单独记录起点和包数。水平裁剪误差平方阈值为 0.0625，新碰撞判定将两端包围盒各内缩 1e-5 格。ZCraft 仍保留单包 128 格查询上限、长路径分段和竖直穿层保护。创造模式的大幅穿墙移动也继续校验，不能据此宣称所有模式已等同 Paper。

同维度传送沿用现有异步区块加载器，目标区块未就绪时的处理尚未与专服比较。传送序号已从 `ServerLevel` 迁移到玩家状态，移除了原有的 `ServerLevel::next_teleport_id`，外部集成需要检查调用点。

下一步在专服采集同刻多包、滑翔、冲量、乘骑及未加载区块样本。按模式验证速度豁免和查询成本，再决定是否替换普通移动查询上限。

## 1. 初始基线审计（d651622）

下表中 Paper 路径相对 `Paper/paper-server/src/minecraft/java/net/minecraft/`，Rust 路径相对仓库根目录，省略的服务端目录前缀为 `src/server/level/`。

| 领域 | 已核对的实现 | 差异或待验证项 | Paper 入口 |
| --- | --- | --- | --- |
| 移动包 | `src/server/level/player_movement.rs` 的 `valid_motion` 限制单包 128 格，`clear_path` 每段最多 2 格，传入步高 0 | 固定距离和整段拦截与 Paper 的速度、包数、碰撞前后比较不同。台阶误判需用真实包序列验证 | `server/network/ServerGamePacketListenerImpl.java` 的 `handleMovePlayer`、`handleMoveVehicle`、`hasNewCollision` |
| 传送 | `src/server/command.rs` 直接发位置包并调用 `handle_player_move`。校正路径在 `src/server/level/mod.rs` 设置 `pending_teleport_id` | 命令路径未登记同样的待确认状态。需复现旧移动包覆盖新位置的条件 | 同一 Java 类的 `internalTeleport`、`handleAcceptTeleportPacket` |
| 碰撞 | `src/entity/physics/collision.rs` 已支持按轴裁剪、步高与分段射线。`tools/BlockCollisionDump.java` 在空世界固定位置导出形状 | 静态表的查询参数只有状态 ID，无法单独表达实体装备、下降意图和移动中的方块形状 | `world/entity/Entity.java` 的 `move`、`collide`，`world/phys/shapes/CollisionContext.java` |
| 流体 | `src/entity/physics/environment.rs` 计算浸没，`src/server/level/systems/movement.rs` 施加流速，`world_sim/fluid_redstone.rs` 已处理下坡选路、等长分支和气泡柱 | 分别验证流体状态演化和实体受力，尤其是含水方块、跨格浸没和维度差异 | `world/level/material/FlowingFluid.java` 的 `getFlow`、`spread`、`getNewLiquid`，`world/entity/LivingEntity.java` 的 `travelInFluid` |
| 生物和载具 | `src/server/level/mob_physics.rs` 已分运动模式，`vehicle.rs` 有船沿浸没、乘客和矿车动力轨逻辑 | 生物加速和阻力次序需逐刻比对。矿车现有简化轴向加速不足以证明弯道、坡道对齐 | `world/entity/LivingEntity.java` 的 `travel`、`pushEntities`，`world/entity/vehicle/{boat/AbstractBoat,minecart/AbstractMinecart}.java` |
| 活塞 | `src/server/level/world_sim/piston_tnt.rs` 已有方块事件和推移集合，伸出时直接清空并写入目标格 | 缺少这段运动期间的形状变化和逐刻实体推移 | `world/level/block/piston/PistonMovingBlockEntity.java`，`Entity.limitPistonMovement` |

## 2. 交付顺序

先做 P0，再做 P1 和 P2。P3 依赖 P2 的接触查询，P4 使用 P2、P3 的结果。P5 中活塞依赖 P2，载具依赖 P1–P4。每项先提交能暴露差异的场景与参考结果，再按功能提交实现和回归。若实测一致，仅保留测试并记录结论。

### P0 · 建立可重复的 Paper 对照

- [x] 扩展 `tools/paper_server_behavior.py` 和 `tests/paper_server_behavior.rs` 的定刻快照。新增 `tests/fixtures/physics/` 保存场景和参考输出。先实现静止落地、半砖碰撞、水流推动和跨墙传送四个样本。
- [ ] 固定 Paper 构建、配置、游戏规则、维度、区块加载范围、实体初始状态、随机种子和每刻输入。冻结后布置场地，逐刻推进，统一在实体更新结束后采样。网络用例另外记录收发包顺序和确认时点。
- [ ] 记录实体别名、tick、位置、速度、着地、姿态、摔落距离、生命值、乘骑关系及有关方块状态。协议 ID 按出现顺序映射。无法从命令或存档获取的临时字段用只读探针补齐，未观测项不计入通过。
- [ ] 确定性场景连续重跑三次。离散状态、事件顺序和发生刻严格一致。初始建议双精度分量绝对误差 ≤ 1e-6、单精度 ≤ 1e-5，网络字段按协议量化后比较。按字段记录放宽依据。输出首个偏差 tick、对应输入、前后状态和两端差值。

**验收** 读取已提交的快照可离线回归。主动改动一个速度分量或推迟一次落地事件，比较器能准确报告首个差异。Paper 更新时单独审阅快照变化。

### P1 · 传送、客户端移动与校正

- [x] **先修传送确认。** 抽出命令传送与位置校正共用的发包、登记和确认逻辑，保留各自的位置、旋转、速度和摔落状态语义。核对登录、复活、跨维度交接对旧确认的处理。收到旧 ID 不得解除新等待，重复确认无副作用。
- [x] **保持 `/tp` 直达。** 有效目标不做 128 格检查或沿途碰撞扫描。独立校验非有限值和目标坐标范围。测试穿墙 1024 格、连续两次传送、确认前旧移动、确认后正常行走。检查高延迟时的行为，注意本版 Paper 禁用了旧的 20 tick 重发分支。
- [ ] 比较传送目标区块未就绪时的票据和加载顺序。普通移动和载具分开记录每刻起点、最近可接受位置、速度和包数。逐项比对 Paper 的速度阈值、滑翔、飞行、旁观、骑乘、已重叠与新增碰撞。覆盖 127/128/129 格、短距离高速、同刻多包和未加载区块。保留有限值与查询成本保护，先验证替代方案再调整固定上限。
- [x] 复用 `tests/known_issues_regression.rs`、`tests/actor_ecs_order.rs` 和原版客户端。压力测试继续发送正常移动包，另设独立的命令传送测试。

**验收** 两端接受、拒绝、回退坐标和确认顺序一致。正常上台阶不回弹，穿墙移动按参考处理。长距传送的候选方块查询量不随沿途距离增长。

### P2 · 几何、动态形状与方块接触

- [ ] 保留静态形状表作为常规路径，仅对依赖上下文的方块传入实体类别、脚底高度、装备、下降意图和邻格。覆盖脚手架上下行、皮靴与细雪、睡莲、含水台阶。对照 `CollisionContext` 及各方块的 `getCollisionShape`。
- [ ] 对照 `Entity.move/collide` 验证贴边、负坐标、跨区块、高速斜撞、低顶台阶、潜行边缘和世界边界。将支撑面、水平碰撞、垂直碰撞与最终位移分别断言。
- [ ] 对照 `Entity.applyEffectsFromBlocks` 区分踩踏、落地、穿过和停留。验证黏液块反弹与潜行抑制、蜂蜜侧滑、蛛网减速、梯子和粉雪。记录同刻接触多格时的执行顺序。

**验收** 在同一方块状态下改变装备或下降输入能得到对应的参考结果。普通静态形状路径无额外全世界查询，穿过薄接触区不会丢事件或重复伤害。

### P3 · 流体传播与实体受力

- [ ] 先固定场地只测流体。在主世界和下界比对水源回填、源头移除、瀑布、熔岩延迟、液体相遇、等长下坡、半砖及活板门阻流。记录每次计划刻和实际变化的状态，按 Paper 的面遮挡规则验证流通性。
- [ ] 再固定流场只测实体。验证脚底、身体、眼睛三种浸没判定，水面临界、多个流向抵消、瀑布下拉、气泡柱柱顶和进出水瞬间。分开比较生物、物品、箭和船的速度增量，检查同刻重复施力。
- [ ] 联合回放水桶放置与舀取、含水方块破坏、水流冲刷掉落物、游泳姿态与氧气恢复。原版客户端确认服务端推力和客户端预测不会叠加。

**验收** 对每个场景分别比较方块变化序列和实体轨迹。已通过的深水池、最短下坡、气泡柱、船只持续浸没用例保留。

### P4 · 实体运动、冲量与命中

- [ ] 生物按 `LivingEntity.travelInAir`、`travelInWater` 和 `travelInLava` 对照输入、加速、裁剪、重力和阻力次序。覆盖冰面起停、跳跃、攀爬、击退、缓降、漂浮和滑翔撞墙。玩家验证状态与校正，避免再次积分客户端位移。
- [ ] 对照 `Entity.push` 和 `LivingEntity.pushEntities` 验证实体互推、队伍碰撞规则、乘客排除、挤压及爆炸冲量。检查邻近查询的跨区块去重和密集场景成本。
- [ ] 核对 `inventory.rs`、`projectiles.rs`、`systems/projectile.rs`、`world_sim/falling.rs` 和 `piston_tnt.rs`。验证掉落物与经验球浮力、箭先撞墙或先命中实体、投掷物入水、落沙遇火把、铁砧伤害和 TNT 落地。对照各实体的 `tick` 与 `ProjectileUtil`。

**验收** 固定输入回放 100 tick 或直至实体移除，逐刻比较位置和速度，并检查首次命中对象、伤害、拾取、掉落与移除次数。

### P5 · 载具与活塞

- [ ] 船按 `AbstractBoat` 核对水面切换、划桨、气泡柱、冰面摩擦、浸没弹客及上下船空间。马匹核对控制权、跳跃蓄力、步高和下马位置。
- [ ] 矿车先确认目标世界选用的 `OldMinecartBehavior` 或 `NewMinecartBehavior`。优先完成默认模式的直轨、弯轨、坡道、动力轨、制动、脱轨和车辆碰撞。实验模式单列结果。
- [ ] 活塞在现有方块事件后引入移动进度，按移动形状扫过的区域推实体。核对黏液弹射、蜂蜜携带、同刻多活塞位移限制、黏性回拉及移动中卸载再加载。

**验收** 对照乘客和载具双方的逐刻位置、控制权、轨道切换和下车时点。活塞同时比较中间帧和最终方块状态，重复加载不复制方块或重复施力。

## 3. 合入与回归

| 层级 | 执行方式 | 通过条件 |
| --- | --- | --- |
| 每个功能提交 | `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --all-targets` | Linux 与 macOS 基础 CI 通过。离线物理回放纳入常规测试 |
| Paper 对照 | 扩展 `.github/workflows/paper-parity.yml`，复用现有专服与原版客户端环境 | 必需依赖缺失时明确失败。记录实际执行场景数、跳过项和首个偏差，不用跳过代替通过 |
| 性能 | `cargo test --release --lib physics_benchmark -- --ignored --nocapture` 和 `cargo run --release --example actor_stress -- 100 20 12 split` | 同机同配置至少三轮，比较基线与改动后的查询耗时、区块读取数、MSPT p95/p99 和内存。建议中位耗时退化超过 10% 时先定位原因 |
| 收尾 | 每阶段回填场景、参考版本、结果、差异原因和提交号 | 未验证、已一致、有意偏离分别列出。任何有意偏离需写清兼容性影响及对应测试 |

**下一批提交建议** 补录载具、滑翔和区块未加载场景，核对玩家与载具的速度豁免。根据回放和性能结果决定如何替换普通移动的 128 格保护。
