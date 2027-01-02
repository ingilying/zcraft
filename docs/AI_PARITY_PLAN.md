# 生物 AI 全量对齐计划

目标为 Paper 26.3 默认配置、无第三方插件下的全部生物 AI。以 zcraft `60d9fc5` 和 Paper `98df9e0251` 为起点。**完成条件为 90/90 种通过，所有可达行为有对应实现和测试，未解释差异为零。** 已完成 A1–A3 的公共模块对照与回归，A4 的 77 条目标注册已全部通过固定场景回归，并已接入专服固定场景和原版 Java 无头客户端交互测试。

[逐种验收表](AI_MOB_MATRIX.md) 给出每种生物的源码、当前入口、批次和重点场景。生物主动行为涉及的方块、物品、战斗、载具、村庄、袭击、Boss 战、存档和客户端表现均在范围内。依赖机制缺失时在对应批次补齐。插件 API 二进制兼容和第三方自定义 AI 单独规划。影响 AI 的 Paper 配置分支须记录默认值、差异及开关测试。

## 基线与缺口

以下 Java 路径相对 [Paper 的 world/entity](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/)，使用带 Paper 补丁的源码。升级版本时重跑盘点，新增或变化的项重新打开验收。

| 源码依据 | zcraft 现状与要补的差异 |
|---|---|
| [EntityTypes.java](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/EntityTypes.java) 的注册类型沿父类追至 Mob | 90 种。与 [刷怪蛋表](../src/entity/spawn_eggs.in) 和 [MobKind](../src/entity/ai.rs) 交叉核对，29 种独立枚举，61 种通用入口。末影龙使用统一实体存储，[龙战](../src/server/level/dragon.rs) 另有阶段逻辑。 |
| [Mob.serverAiStep](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/Mob.java#L818)、ai/goal/GoalSelector、WrappedGoal | [MobGoal](../src/entity/ai.rs#L676) 有 10 类，已支持优先级和控制位。[tick_mobs](../src/server/level/mob_ai.rs#L1035) 已分开目标选择和动作选择，最近目标按候选类别区分实例。普通动作按注册槽位区分实例，仍需在逐族接入时核对各物种的动态注册与生命周期。 |
| ai/sensing、ai/targeting、ai/control、ai/navigation、../level/pathfinder | [感知网格](../src/server/level/systems/mob_ai.rs) 按物种基础跟随范围查询敌对目标，闲逛和引诱仍使用 16 格内的玩家快照。已有视线、A*、门、危险代价和 MoveIntent。需按目标条件查询候选、区分导航器与控制器，逐刻验证真实决策下的运动。 |
| [Brain.tick](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/Brain.java)、ai/behavior、ai/memory、schedule/Activity | 21 种自身或父类有专用 makeBrain。MemoryModuleType、SensorType、Activity 分别有 115、24、26 个公开静态常量，含占位项。青蛙与村民已接入共享 Brain，美西螈装死仍为专用逻辑，[村民交易](../src/server/level/villager.rs) 另行处理。需统一记忆、传感器、活动与行为执行。 |
| 各物种 aiStep、tick、customServerAiStep、内部类及父类 | 注册列表之外还有蝙蝠倒挂、龙的阶段机、装备和年龄引发的行为切换等。检查受伤、交互、转化、骑乘、死亡与卸载回调，保留已有玩法回归。 |

## 实施顺序

先打通可复现对照，再用少数物种验证公共机制，之后逐族替换。每个小批次同时交付代码、测试、Paper 证据和表格更新。按功能拆提交，失败场景先落回归。阶段名对应逐种表，表中场景是起点。

### A1–A3 复查与回归

- **A1**　[蜜蜂](../tests/phase6_smoke.rs#L3352) 只在切换目标时重新计时，锁定同一目标时保留绝对到期刻，按 [Bee.updatePersistentAnger(level, false)](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/bee/Bee.java#L412) 在到期时放弃追击。[闲逛](../tests/phase6_smoke.rs#L1536) 只在完整选择刻启动，半量刻保留已有排队位置。
- **A1 可达性**　活跃与非激活选敌均支持为反击目标启用 [mustReach](../src/server/level/mob_ai.rs#L3519)。这是 zcraft 的可选入口，原版反击保持关闭，普通最近目标仍使用 TargetingConditions。[封墙测试](../tests/phase6_smoke.rs#L3274) 覆盖零预算等待、启用后拒绝隔墙反击、关闭后恢复反击及缓存失效。
- **A2**　[寻路队列](../src/server/level/ai_budget.rs) 按追击、可达性、方块或实体移动目标、舌头探测区分请求。Brain 更新目标后放弃旧请求，预算耗尽时保留记忆并重试。[青蛙](../tests/phase6_smoke.rs#L5131) 不会把等待预算的猎物误记为不可达。
- **A3**　[活跃 Brain](../src/server/level/mob_ai.rs#L2765) 在导航之后、控制器之前运行。新路径从下一刻开始按保存的速度倍率驱动移动。[村民刷新](../src/server/level/brain_ai.rs#L2005) 在打包记忆前停止运行中行为。[集成测试](../tests/phase6_smoke.rs#L5073) 覆盖预算、目标替换、速度和成年状态切换。[记忆测试](../src/entity/brain.rs#L3005) 验证普通和 TTL 写入都拒绝类型不匹配的值，并保留旧值和剩余时间。HurtBy 目前用布尔值记录受伤状态，Dummy 和尚未建模的 SpearStatus 不接受赋值。
- **复现**　使用 JDK 25 和带补丁的 Paper bundler 运行 `python3 tools/check_ai_parity.py`。在原六份轨迹之外，[运行时探针](../tools/AiRuntimeTrace.java) 在内存方块地图上调用 Paper 的 Walk、Swim、Amphibious、Fly 求值器及 PathFinder，记录[四条绕柱路径](../tests/fixtures/ai/terrain.txt)。另调用 Brain.tick 记录[四刻记忆到期、活动切换和退出擦除](../tests/fixtures/ai/brain.txt)。运行 `cargo test --lib -- replays_patched_paper replay_patched_paper invalid_memory_writes` 和 `cargo test --test phase6_smoke` 回放。地形对照核验路径节点，运动输入、速度、位置和到达刻仍为 Rust 场景回归。专服逐刻差分和客户端验证保留在 A0 / A11。

### 首批进度与复现

- [x] A0 静态清单。运行 `python3 tools/check_ai_parity.py --source-only --mob creeper`。检查 [注册 ID](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/EntityTypeIds.java)、工厂、继承链、Brain 标记、Rust 入口、重复与遗漏及批次计数。可替换物种名查看父类和本类的候选调用点。扫描器针对当前 Java 源码格式，条件注册、覆写和调用可达性仍需人工及运行时核验。
- [x] A1 目标抢占顺序。构建 Paper 26.3 bundler 后以 JDK 25 运行 `python3 tools/check_ai_parity.py`，从 JAR 加载带补丁的 GoalSelector 并执行[探针](../tools/AiGoalTrace.java)。运行 `cargo test --lib goal_selector_replays_patched_paper` 回放[六步记录](../tests/fixtures/ai/goal_selector.txt)。手动 Paper CI 选择 `run_ai_probe` 即可运行这两项检查，无需启动专服。
- [x] 修正先排序再竞争、控制位被占用时提前求值 canUse、多个控制位被部分抢占时过早释放其余控制位。记录中的 `?`、`=`、`+`、`-`、`*` 分别表示可启动检查、可继续检查、启动、停止和执行。Rust 端最后一项按注册顺序枚举运行集合。六步记录只覆盖单个选择器。

### A1 第二批进度与复现

- [x] [双选择器回放](../src/entity/ai.rs#L2056) 使用相同的探针命令。Java 驱动按 [Mob.serverAiStep](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/Mob.java#L833) 的分支依次调用两个 Paper GoalSelector。对照 [ID 100 与 101 各六刻](../tests/fixtures/ai/paired_selectors.txt) 的检查、启动、停止和执行顺序。这里的实体年龄和目标可用性由脚本给定，尚未在专服实体上采样。
- [x] 目标选择复用注册顺序和控制位仲裁，独立占用 TARGET。按 [Zombie](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/zombie/Zombie.java) 的受击、玩家、村民和铁傀儡顺序建模。后两项同优先级，保留有效的当前目标。玩家资格在距离比较中筛选，守卫者光束单独记录充能对象。
- [x] 首个活跃 AI 刻全量选择，后续按年龄与 ID 奇偶交错。近战、远程、苦力怕蓄力继续逐刻运行。普通跟随沿用上一刻移动输入。目标失效会清路径，延迟攻击在结算前复核双方存活、维度及玩家模式。
- [x] [NoAI 与 Bukkit.Aware 回归](../tests/phase6_smoke.rs#L609) 覆盖 NBT、悬空下落和迟加入观察者收到的 Mob 标志。两者均可关闭选择器，NoAI 还停止普通 travel 并同步 Mob 标志位。遵循默认 spawnerNerfedMobsShouldJump=false。运行 `cargo test --test phase6_smoke` 可复验本批地面战斗、换装、目标失效和禁用 AI 场景。

### A1 第三批进度与复现

- [x] 运行 `python3 tools/check_ai_parity.py` 从带补丁的 Paper JAR 启动注册表，核对 [90 种基础跟随范围](../tests/fixtures/ai/follow_ranges.txt) 和三份调度记录。运行 `cargo test --lib follow_ranges_match_patched_paper` 对比 Rust 表。90 种均验证名称查找和实际 MobKind 入口。范围不含生成时的随机属性修饰符。
- [x] [跨网格追击](../tests/phase6_smoke.rs#L1708) 覆盖僵尸 35 格边界、超出旧寻路范围的实际路径、潜行缩短发现距离、锁定后进入隐身和超距清理。测试中创造玩家维持生物激活，默认怪物激活半径仍为 32 格。生物激活与跟随属性分开验收。
- [x] 初次选敌按 [LivingEntity.getVisibilityPercent](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/LivingEntity.java) 和 [TargetingConditions](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/targeting/TargetingConditions.java) 计算。潜行乘 0.8，[隐身](../tests/phase6_smoke.rs#L1752) 乘 0.7 和护甲占比（最低 0.1），[对应物种头颅](../src/server/level/systems/mod.rs#L63) 再乘 0.5，发现距离最低 2 格。已锁定目标按完整跟随范围判断。只覆盖原版头部物品，未解析自定义 MOB_VISIBILITY 组件。
- [x] 复用爆炸曝光的逐格碰撞射线。初次索敌与近战检查眼睛之间的视线，受击反击可在遮挡后启动。按 [TargetGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/target/TargetGoal.java) 区分持续追踪是否需要视线。[测试](../tests/phase6_smoke.rs#L1775) 验证连续 30 次完整检查被遮挡仍保留目标，第 31 次放弃，重新看见会重置计数。[玻璃板近战测试](../tests/phase6_smoke.rs#L1870) 验证遮挡时保留目标但无法命中，移除玻璃板后下一刻即可攻击。反击目标上限为 150 次，启动后与受击来源的 100 刻记忆独立。
- [x] [运行时队伍](../tests/phase6_smoke.rs#L1830) 复用 CollisionTeam 的队伍 ID，检查新目标、现有目标和延迟伤害。尚未接入持久化计分板。用 `cargo test --test phase6_smoke` 复验场景。当前行为证据为源码核对及本地测试，未采集真实专服追击轨迹。

### A1 第四批进度与复现

- [x] 注册优先级与控制位按物种核对。用 `cargo test --lib goal_manifest_tracks_rust_registrations` 对比已认领目标的原始参数。清单中 101 行有搜索间隔，141 行有视线记忆时长，含待实现项。工具沿构造器调用追踪间隔，解析默认值和 `setUnseenMemoryTicks`。717 处注册中有 569 处行为目标和 148 处选敌目标。
- [x] [普通选敌](../src/server/level/mob_ai.rs#L67) 在启动前按向上取半的间隔抽样，受击反击跳过抽样。已锁定的目标持续运行，旧目标失效后即使同一轮重新启动也要抽样。[双玩家回归](../tests/phase6_smoke.rs#L2293) 验证失效与重选。第五批已切换到关卡内共享的选敌随机数流。
- [x] [非激活调度](../tests/phase6_smoke.rs#L2210) 每三次非激活更新执行一次目标选择。与活跃路径共用视线记忆逻辑。[边界测试](../src/server/level/mob_ai.rs#L4051) 验证普通目标和反击目标分别在第 31 和第 151 次遮挡检查失效。运行 `cargo test --lib inactive_sight_memory` 和 `cargo test --test phase6_smoke`。
- [x] [幻翼](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Phantom.java) 使用独立的 `PhantomAttackPlayerTargetGoal`。首次跳过 10 次启动检查，以后跳过 30 次。[回归](../tests/phase6_smoke.rs#L2375) 覆盖首次锁定和失效后的重新搜索。玩家搜索区域、按高度排序、失眠条件和飞行动作仍待对齐。

### A1 第五批进度与复现

- [x] [目标注册顺序](../src/entity/ai.rs#L3384) 与清单中已认领的目标行对照。凋灵骷髅先注册猪灵再调用父类。按实体 ID 遍历活跃与非激活列表，避免受伤增加 ECS 组件改变抽样顺序。ID 顺序对手动分配 ID 和跨维度迁移不保证等于 Paper 插入顺序。
- [x] 执行 `python3 tools/check_ai_parity.py` 和 `cargo test --lib shared_target_scans`。用 Paper 的 ThreadUnsafeRandom 生成[三组固定种子](../tests/fixtures/ai/target_scans.txt)，交错普通目标与铁傀儡目标，每组 48 次。Rust 按 canUse 调用顺序消费随机数。关卡从世界种子初始化选敌流，Paper 的全局流使用独立种子并与其他实体行为共享。真实专服的抽样顺序仍需逐刻采样。
- [x] [非激活顺序](../src/server/level/mob_ai.rs#L3556) 按 Mob.inactiveTick 先执行动作再选敌。活跃路径先选敌再执行动作。两条路径均检查[主人、根主人与队伍](../src/server/level/entity_access.rs#L63)。
- [x] [狼的目标竞争](../tests/phase6_smoke.rs#L2409) 覆盖保护主人、协助主人攻击和自身反击。启动时消费对应的伤害事件。主人相关目标需要初次视线，直接反击可隔墙启动。呼救延后至反击启动，[狼群](../tests/phase6_smoke.rs#L2500) 限同主人，已被呼叫者不继续转发。
- [x] [持续愤怒回归](../tests/phase6_smoke.rs#L2535) 覆盖僵尸猪灵、末影人、铁傀儡和狼，验证攻击者 UUID、400–780 刻的绝对到期时间、重载、排除旁观者、切换创造模式及过期。使用 26.3 的 `anger_end_time` 与 `angry_at`。旧版相对计时标签、全局愤怒规则与全 6 种中立物种见第七批。
- [x] 核对 [TargetGoal.canAttack](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/target/TargetGoal.java) 的可达性缓存入口。普通 [NearestAttackableTargetGoal.findTarget](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/target/NearestAttackableTargetGoal.java) 直接查 TargetingConditions。已接入的反击与护主构造器均关闭 mustReach。当前没有给这些目标增加路径检查。
- [x] 同类多实例、动态移除后的输入清理、独立移动与注视控制器、非默认 Paper 配置与 `TargetReachCache` 可达性缓存已在第七批完成核对与回归；真实专服轨迹对照留在 A0 / A11（需显式 EULA 同意后运行专服采样）。

### A1 第六批进度与复现

- [x] 引诱与繁殖按 Paper 拆成独立注册。[update_idle_goals](../src/server/level/mob_ai.rs#L984) 统一评估 Panic、Breed、TemptStick、TemptFood、FollowOwner、RandomStroll，停止任一目标时清理一次导航。猪为 3、4、4，牛、羊、鸡为 2、3。两个引诱目标各自维护减半后的 calmDown，只在 canUse 中递减。[猪的回归](../tests/phase6_smoke.rs#L2610) 验证优先级与独立冷却，[繁殖回归](../tests/phase6_smoke.rs#L2664) 验证 30 次检查、3 格内完成和双方进入冷却。`InLove` 计时随存档读写。
- [x] 实例属性。[apply_random_spawn_bonus](../src/entity/components.rs#L408) 按 Mob.finalizeSpawn 给跟随范围加 `random_spawn_bonus`（ADD_MULTIPLIED_BASE，三角分布 ±0.11485），目标读取一律改用实体值。[spawn_mob_finalized_in](../src/server/level/mob_ai.rs#L763) 只用于自然生成、刷怪蛋、/summon 和村民雷击转女巫；繁殖、转化、桶装生物和猪雷击保持物种基础值。[存档测试](../src/entity/nbt_codec.rs#L687) 按 Paper 的 `attributes` 结构读写并按三种运算求值。运行 `cargo test --lib random_spawn_bonus`、`cargo test --lib follow_range_attributes` 和 `cargo test --test phase6_smoke`。

### A1 第七批进度与复现

- [x] 注册序号调度与物种共享表。`GoalSelector` / `TargetSelector` 改为按注册槽位 `slot: u8` 索引运行实例（保持 `GoalSelector <= 16B`、`MobCore <= 40B`），支持同类不同参数目标并存；[mob_goal_definitions](../src/entity/ai.rs#L1622) 按物种提供只读共享表，骷髅换装保持固定槽位；活跃与非激活路径统一调用 `update_mob_action_goals` 并在停止或动态移除（`remove_mob_goal` / `restore_mob_goals`）时仅停一次并清理残留输入与状态（[动态移除回归](../tests/phase6_smoke.rs#L2864)）。
- [x] 控制器、逐刻感知与 `Mob.serverAiStep` 阶段顺序。实现 [MoveControl](../src/entity/ai.rs#L1740)（`Wait`/`MoveTo`/`Strafe`/`Jumping`、90° 转向限幅、台阶与方块阻挡起跳）、[LookControl](../src/entity/ai.rs#L1893)（2 刻冷却、独立 `head_yaw`/`pitch`、10°/刻回正、导航中 ±75° 钳制并通过 `PLAY_CB_ROTATE_HEAD` 同步）、`JumpControl` 与每刻清缓存的 `MobSensing`；`tick_mobs` 按 `sensing.tick() -> targetSelector -> goalSelector -> navigation.tick() -> customServerAiStep -> moveControl -> lookControl -> jumpControl` 执行（[头部注视与同步回归](../tests/phase6_smoke.rs#L2974)）。[AiGoalTrace.java](../tools/AiGoalTrace.java) 新增 `controls` 探针直接调用带补丁的 Paper 26.3 JAR 输出 [controls.txt](../tests/fixtures/ai/controls.txt)，由 `python3 tools/check_ai_parity.py` 与 `cargo test --lib controls_replay_patched_paper` 逐行核对。
- [x] `mustReach` 缓存、`Mob.canAttack` 覆写与目标失效防重伤。实现 [TargetReachCache](../src/entity/ai.rs#L2020)（三态缓存、`reducedTickDelay(10..=14)` = `5..=7` 次检查、终点水平半径平方 `<= 2.25`、`TargetGoal.start()` 重置，[回归](../tests/phase6_smoke.rs#L3248)）；补齐 `LivingEntity.canAttack`（和平玩家）、`Mob.canAttack`（禁恶魂）、`IronGolem.canAttack`（禁苦力怕）、`AbstractIllager.canAttack`（禁幼年村民）规则（[回归](../tests/phase6_smoke.rs#L3140)）以及目标死亡防双倍伤害与跨维度清追击（[回归](../tests/phase6_smoke.rs#L3057)）。
- [x] 全 6 种 `NeutralMob`、旧版 `AngerTime` NBT 与游戏规则。`uses_persistent_anger` 覆盖 `bee`、`enderman`、`iron_golem`、`polar_bear`、`wolf`、`zombified_piglin`；`entity_from_nbt_at` 在无 `anger_end_time` 时按 `current_tick + AngerTime` 换算相对计时并兼容旧 `AngryAt`（[回归](../tests/phase6_smoke.rs#L3300)）；接入 `forgive_dead_players`（默认 `true`，死亡通知盒 `(32, 10, 32)`，关闭时保留愤怒并在重生后恢复追击，[回归](../tests/phase6_smoke.rs#L3316)）与 `universal_anger`（默认 `false`）及无控制位 `ResetUniversalAngerTargetGoal`（`HurtBy` 跳过玩家，`ZombifiedPiglin`/`Wolf`/`Bee` 呼救同族，`IronGolem`/`Enderman`/`PolarBear` 不呼救，[回归](../tests/phase6_smoke.rs#L3430)），清单 6 行均已升级为 `pass:ResetUniversalAnger`。
- [x] Paper AI 配置分支默认值、差异与开关测试：
  - `spawner_nerfed_mobs_should_jump`（默认 `false`，与 Paper 一致）：开启后未察觉（`Bukkit.Aware=0`）且注册了 `FloatGoal` 的生物在深水/岩浆中按 80% 概率起跳漂浮，同时 `NoAI=1` 仍完全冻结、无 `FloatGoal` 的僵尸仍下沉（[默认/开启回归](../tests/phase6_smoke.rs#L3523)）。
  - `inactive_mob_goal_selector_throttle_rate`（默认 `None`/关闭，与 Paper `DISABLED` 一致）：开启后在非激活刻按 `counter++ % rate != 0` 跳过 `goalSelector`，但不节流 `targetSelector`（[默认/开启回归](../tests/phase6_smoke.rs#L3638)）。
  - [EntityActivationConfig](../src/server/config.rs#L47)（Paper 默认值：`monsters=32`、`animals=32`、`raiders=64`、`villagers=32`、`water=16`、`flying_monsters=32`、`misc=16`、`items=16`、`ignore_spectators=false`、`tick_inactive_villagers=true`；末影龙、凋灵、投射物/载具/方块实体类与范围 `0` 恒激活；差异：`items` 保留独立字段，默认同 `misc=16`）。[EAR 分类与旁观开关单测](../src/server/level/activation.rs#L555) 与 [非激活村民开关回归](../tests/phase6_smoke.rs#L3638) 覆盖默认与非默认路径。
- [x] 复现命令：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --test phase6_smoke`（70 通过）、`PATH=/Library/Java/JavaVirtualMachines/microsoft-25.jdk/Contents/Home/bin:$PATH cargo test --test paper_module_behavior`（6 通过）、`PATH=/Library/Java/JavaVirtualMachines/microsoft-25.jdk/Contents/Home/bin:$PATH python3 tools/check_ai_parity.py`（90 物种注册表、801 行清单及 5 份 Paper 26.3 JAR 轨迹全通过）。

### A2 进度与复现

- [x] Paper `PathFinder` A* 与基础控制器。[paper_find_path](../src/entity/ai.rs#L2770) 实现索引最小堆 `BinaryHeap`、欧氏 `f32` 代价、`FUDGING = 1.5`、`walkedDistance < maxPathLength` 严格上界、`reachRange` 曼哈顿到达判定、不可达时的最近节点部分路径与 `PaperPath::entity_pos_at_node` 体型中心对齐；同时在 [src/entity/ai.rs](../src/entity/ai.rs#L1900) 实现 `FlyingMoveControl`、`SmoothSwimmingMoveControl`、`SmoothSwimmingLookControl` 与 `BodyRotationControl`（10 刻静置等待 + 10 刻线性转体 + 移动瞬间对齐），保持 `MobCore <= 40B`。
- [x] 27 种 `PathType`、4 类 `NodeEvaluator` 与 5 类 `PathNavigation`。[src/world/path_type.rs](../src/world/path_type.rs) 对齐全部 27 个 `PathType` 常量、默认 malus、切角与部分碰撞规则；[src/server/level/navigation.rs](../src/server/level/navigation.rs) 实现 `WalkNodeEvaluator`（水平四向 + 顺时针斜向、3×3×3 邻格危险检查、`STICKY_HONEY` 禁跳、`BIG_MOBS_CLOSE_TO_DANGER` 封顶、宽体 AABB 与落差）、`SwimNodeEvaluator`（6 向 + 4 水平斜向、海豚 `BREACH` 跃出水面）、`AmphibiousNodeEvaluator`（`WATER=0`/`WALKABLE=6`/`WATER_BORDER=4` + 垂直水邻格 + 浅水偏好）、`FlyNodeEvaluator`（26 邻格逐面/棱检查与 `+1` 贴地罚分）、全部 7 个 Paper `setRequiredPathLength` 物种覆写（`Bee`/`Allay`/`Villager`/`CopperGolem`/`HappyGhast`=48、`Llama`/`TraderLlama`=40、`Fox`=32）、`trimPath`（炼药锅 `y+1` 与骷髅系白天 `avoidSun` 截断）、方块变更触发的 `shouldRecomputePath` 与 20 刻延迟重算、连续失败 10 次后 40 刻退避、`effective_speed` 卡住超时、`WallClimberNavigation` 沿墙直爬，以及寻路不触发未加载区块加载（[单测](../src/server/level/navigation.rs#L1560)与[集成回归](../tests/phase6_smoke.rs#L3814)）。
- [x] 运动与物种控制器接入 [mob_physics](../src/server/level/mob_physics.rs) 及地形轨迹回归。`mob_ai` 第六阶段按物种分派 `FlyingMoveControl`、`SmoothSwimmingMoveControl`/`SmoothSwimmingLookControl` 与标准 `MoveControl`/`LookControl`（传入 `body_yaw`）；`mob_physics` 接入物种 `maxUpStep`（铁傀儡/马/劫掠兽等 `1.0`、其余 `0.6`）、`BodyRotationControl`、`no_gravity` 悬停、`travelInWater` 单位方向推进与蜘蛛 `0.2`/刻爬墙速度；[地形轨迹回归](../tests/phase6_smoke.rs#L4433) 在同图核对路径节点、输入、速度、位置与到达刻，覆盖半砖与 1 格铁傀儡迈步、窄木门开关穿越、动态堵路重算、浮冰与石头跑道加速差异、蜘蛛 3 格竖墙攀爬、溺尸水陆边界上岸、烈焰人绕飞实心柱、海豚平滑游动浮力与猪身头对齐。
- [x] AI 预算防过期与跨维度公平调度。[WorkQueue](../src/server/level/ai_budget.rs) 新增按维度 FIFO 分桶的轮转（round-robin）排位与按目标键 `request_key` 校验：目标在排队期间失效或切换时立即丢弃陈旧请求并计入 `AiWork::paths_dropped_stale`，避免执行过期寻路；单测与 [集成测试](../tests/phase6_smoke.rs#L4817) 分别验证 `AiBudget::default()` 与 `AiBudget::UNLIMITED` 在常规密度下路径/位置/到达刻完全一致、耗尽预算时的过期丢弃以及 12 只主世界僵尸不会饿死下界僵尸。
- [x] Paper 26.3 JAR 导航探针与全量复现。[AiGoalTrace.java](../tools/AiGoalTrace.java) 新增 `navigation` 子命令直接调用带补丁 Paper 26.3 JAR 的 `PathType`、`PathFinder`、`BinaryHeap`、`Path` 与 `Mth.rotateIfNecessary`，生成 54 行 [navigation.txt](../tests/fixtures/ai/navigation.txt)（27 个 `PathType` malus、5 组 `PathFinder` 绕行/`reachRange`/部分路径/`maxPathLength` 场景与 22 刻 `BodyRotationControl`），由 `navigation_and_pathfinder_replay_patched_paper` 与 `tools/check_ai_parity.py` 逐行核对。复现命令：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --lib -- --skip server::connection::tests`（361 通过）、`cargo test --test phase6_smoke`（81 通过）、`cargo test --test physics_p4`（21 通过）、`PATH=/Library/Java/JavaVirtualMachines/microsoft-25.jdk/Contents/Home/bin:$PATH cargo test --test paper_module_behavior`（全通过）、`PATH=/Library/Java/JavaVirtualMachines/microsoft-25.jdk/Contents/Home/bin:$PATH python3 tools/check_ai_parity.py`（6 份 Paper JAR 轨迹全通过）。

### A0 进度与复现

- [x] 目标注册清单。运行 `python3 tools/check_ai_parity.py --source-only` 核对 [goal_manifest.txt](../tests/fixtures/ai/goal_manifest.txt)：776 行，覆盖 90 种的 717 处 `addGoal`、`makeBrain`、自定义项和无目标注册的物种，状态为 563 通过、63 近似、141 待办、9 无目标或未调用的父类注册。[goal_rows](../tools/check_ai_parity.py#L454) 按 Mob 继承链扫描，未调用 `super` 的覆写会遮蔽父类注册，嵌套目标的方法名记为 `?`。`--write-goals` 只重写生成列，状态和证据列手工维护。生成列与 Paper 不一致、重复、行号过期或顺序不规范都会失败。
- [x] 控制位。生成列 `flags` 记录每个注册目标的 `Goal.Flag` 集合：把注册表达式解析到 Paper 目标类，沿 `extends` 取最近一个在构造器中调用 `setFlags` 的类，并应用同一方法内后续对同一接收者的 `setFlags`，即 Guardian 对闲逛目标的改写。共解析 189 个目标类，41 个不占控制位。类名无法解析、重名或继承链不以 `Goal` 结尾时失败。
- [x] Rust 侧对照。运行 `cargo test --lib goal_manifest_tracks_rust_registrations`（[测试](../src/entity/ai.rs#L3384)）：每个已建模的 Rust 注册必须有清单行认领，每个认领必须真实存在，`pass` 必须给出测试名，近似和通过行的控制位必须等于该物种在 Rust 中的声明。[mob_goal_flags](../src/entity/ai.rs#L848) 和 [target_goal_flags](../src/entity/ai.rs#L1119) 按物种取值，此项查出 14 行控制位与 Paper 不一致并已按 Paper 修正。
- [ ] 清单仍缺触发与停止条件、其余构造参数、记忆读写和物种实际绑定测试。静态解析不处理字符串和注释中的括号。

### A0　建立可核查清单与双端回放

- [ ] 在 tools 下固化注册表与继承链扫描。核对注册 ID、工厂、父类、覆写和 super 调用，追踪 addGoal/removeGoal、嵌套目标、Brain 构造、活动包和独立 tick 分支。静态结果再与运行时注册快照交叉核对，覆盖幼体、装备、变体和骑手。给无行为、占位、不可达项附源码依据。
- [ ] 在 tests/fixtures/ai 下按物种、场景存清单和快照。每条行为记录来源类与方法、触发与停止条件、优先级和参数、控制位或记忆读写、Rust 落点、测试名、差异和证据。公共行为可引用共享测试，另验物种实际绑定。CI 检查遗漏、重复、无证据关闭及回退到默认行为。
- [ ] 复用 [专服采样工具](../tools/paper_server_behavior.py) 的临时世界和固定步进，固定配置、难度、时间、天气、区块、实体创建顺序和输入脚本。用测试探针采集内部目标、活动和路径，客户端另采元数据和事件。先跑空场、牛受惊、苦力怕隔墙和青蛙捕猎，验证能定位首个分歧刻。

### A1　调度、目标与感知

- [x] 保持 ServerLevel 对世界状态的所有权。按物种共享只读定义，按实体存运行实例和冷却。目标实例用注册序号区分，允许同类不同参数。实现失效清理、禁用控制位、按注册顺序检查、严格优先级抢占、不可中断、停止释放和动态增删。删除行为时停止一次并清除残留输入。
- [x] 按 Mob 顺序执行感知刷新 → targetSelector → goalSelector → 导航 → customServerAiStep → 移动、注视、跳跃控制。tickCount 大于 1 且与实体 ID 之和为奇数时，两选择器只更新要求每刻执行的运行项。单测首刻、奇偶、同优先级竞争及同时运行。另核 NoAI、aware、inactiveTick、激活范围与乘客限制。
- [x] 扩展空间索引，依跟随范围、隐身、队伍、主人、游戏模式、视线和可达性筛选。覆盖受击记忆、呼救、持续愤怒、目标死亡与跨维度失效。提交攻击前重新确认目标有效，避免重复伤害。

### A2　导航与运动

- [x] 逐项核 PathFinder、Walk/Swim/Amphibious/FlyNodeEvaluator、Ground/WaterBound/Amphibious/Flying/WallClimber 导航。覆盖起终点、邻居顺序、代价、部分路径、路径裁剪、重算、卡住超时、门与日照、体型、落差和未加载区块。
- [x] 把移动、跳跃、头身朝向和物种专用控制接入 [mob_physics](../src/server/level/mob_physics.rs)。在同一地图比较路径节点、输入、速度、位置与到达刻。覆盖台阶、窄门、动态堵路、冰、墙、水陆边界和飞行障碍，衔接[物理计划](PHYSICS_PARITY_PLAN.md)。
- [x] 分别测试无预算干扰和 [AI 预算](../src/server/level/ai_budget.rs) 耗尽。排队期间目标改变要丢弃过期请求，禁止跨维度饥饿。默认配置若改变可观察行为，须修正后验收。

### A3　Brain 与共享行为

- [x] 按物种注册类型化记忆，区分未注册、已注册为空和有值。对齐 TTL 边界、传感器初始相位与扫描周期、编解码和实体引用失效。仅持久化 Paper 可保存的字段，加载后重建瞬态缓存。实现见 [brain.rs](../src/entity/brain.rs#L1626)，回归见 [brain.rs 测试](../src/entity/brain.rs#L3018) 与 [该行](../src/entity/brain.rs#L3092)。
- [x] 按 Brain.tick 先清过期记忆，再运行传感器、启动行为、更新运行中行为。实现核心与非核心活动、进入条件、退出擦除、日程、行为时限、组合、权重及一次性行为。活动切换位置按各物种调用点确定。实现见 [brain.rs tick_with](../src/entity/brain.rs#L1727) 与 [brain_ai.rs](../src/server/level/brain_ai.rs#L1927)，行为顺序回归见 [brain.rs 测试](../src/entity/brain.rs#L3357)。
- [x] 先迁移青蛙验证闭环。按 animal/frog/FrogAi 的 TONGUE、LAY_SPAWN、LONG_JUMP、SWIM、IDLE 顺序测试活动竞争，验证不可达猎物、舌头同步和掉落只触发一次。再用村民验证跨日程和读档。A7、A9 负责逐种最终验收。运行时入口见 [mob_ai.rs](../src/server/level/mob_ai.rs#L2765) 与 [brain_ai.rs](../src/server/level/brain_ai.rs#L1927)；回归见 [phase6_smoke.rs 活动竞争](../tests/phase6_smoke.rs#L3836)、[不可达猎物](../tests/phase6_smoke.rs#L3968)、[舌头同步与单次掉落](../tests/phase6_smoke.rs#L4090)、[村民日程与读档](../tests/phase6_smoke.rs#L4154) 和 [physics_fluid_p3.rs 舌头延迟](../tests/physics_fluid_p3.rs#L1511)。验证命令：`cargo test --lib`、`cargo test --test phase6_smoke`、`cargo test --test physics_fluid_p3`、`cargo test`、`cargo clippy --all-targets -- -D warnings`、`cargo fmt --all -- --check`。

### A4 第一批　浮水

- [x] 牛、猪、鸡、羊、哞菇按优先级 0，苦力怕按优先级 1 注册 [FloatGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/FloatGoal.java)。只占 JUMP，运行中每刻抽样。水深必须严格超过眼高决定的阈值，岩浆中始终允许启动。移除该目标保留同行的移动目标。
- [x] [JAR 探针](../tools/AiRuntimeTrace.java) 固定眼高、流体高度和随机种子，直接调用 FloatGoal.canUse、tick 和 JumpControl.tick，核对[十二组输入](../tests/fixtures/ai/float.txt)。探针跳过需要完整世界配置的构造器。[八种生物回归](../tests/phase6_smoke.rs#L5309) 检查深水、回到陆地、动态移除和恢复，僵尸与骷髅作负例。运行 `python3 tools/check_ai_parity.py`、`cargo test --lib float_goal_replays_patched_paper` 和 `cargo test --test phase6_smoke a4_float`。物种级专服轨迹仍待核验。

### A4 第二批　幼体跟亲和哞菇

- [x] 牛、猪、鸡、羊、哞菇注册 [FollowParentGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/FollowParentGoal.java)。按幼体碰撞箱水平扩展 8 格、垂直扩展 4 格查找同种成年个体。先选最近者，距离不足 3 格时不启动。续跟范围为 3 至 16 格，首次及之后每 5 次完整目标更新请求一次导航，搜索复用全局预算。
- [x] [JAR 探针](../tools/AiRuntimeTrace.java) 注入已选定的成年牛，用 [20 组记录](../tests/fixtures/ai/parent.txt) 核对续跟边界和导航请求节奏。选亲、预算恢复、实际靠近和动态移除由 [Rust 场景](../tests/phase6_smoke.rs#L5523) 覆盖。哞菇复用牛的目标注册，补充[小麦引诱和受伤恐慌](../tests/phase6_smoke.rs#L5384)及[繁殖](../tests/phase6_smoke.rs#L2781)回归。
- [x] 跟亲不占控制标志（`mob_goal_flags = 0`）。当前恐慌和引诱优先驱动移动，漫步仅在启动时写入路径、跟亲每次重算覆盖导航。多目标同时写入导航的顺序由[跟亲让位回归](../tests/phase6_smoke.rs#L5475)验证；哞菇剪毛转换为牛、掉落五朵蘑菇并由新实体清理目标由[剪毛转换回归](../tests/phase6_smoke.rs#L5419)验证。第八批补充五种动物的专服对照。

### A4 第三批　注视、环顾和啃草

- 八种生物接入 [LookAtPlayerGoal 和 RandomLookAroundGoal](../tests/phase6_smoke.rs#L5644)。注视只占 LOOK，随机环顾同时占 MOVE 和 LOOK，逐刻更新。漫步、注视、环顾和索敌共用关卡随机源。[73 条 JAR 记录](../tests/fixtures/ai/idle.txt)核对启动概率、注视时长、转角和环顾时长。完整世界中的随机调用顺序仍需比对。
- [羊啃草](../tests/phase6_smoke.rs#L5706) 按完整选择器更新计时，啃草事件触发后重新核对食物。持久化 `mob_griefing`（默认开启），关闭时保留方块并恢复羊毛。补充剪毛和迟加入元数据，客户端动画仍需实测。

### A4 第四批　骷髅避光、避狼和幼海龟

- [骷髅](../tests/phase6_smoke.rs#L5832) 白天限制暴晒路径，燃烧且没有目标时寻找阴影，避狼先于弓和近战，换装保留其他注册。避敌使用路径预算。寻找阴影时最多采样十次。[头部装备](../tests/phase6_smoke.rs#L6589)可遮挡日晒，可损耗的装备会消耗耐久。燃烧伤害复用环境计时。
- [骷髅和僵尸](../tests/phase6_smoke.rs#L5789) 增加陆地幼海龟目标，分别使用优先级 3、5。成年与水中幼体作为负例。

### A4 第五批　僵尸专用目标

- 僵尸在困难难度、`mobGriefing` 和 `CanBreakDoors` 权限同时满足时破门，按 NBT 与实体类型配置难度过滤；[破门进度和广播回归](../tests/phase6_smoke.rs#L5909)覆盖权限、难度和配置列表负例。[寻路和动态移除](../tests/phase6_smoke.rs#L6701)检查路径经过门、破门进度取消和实体碰撞。
- `ZombieAttackTurtleEggGoal` 在 `mobGriefing` 与 `zombies-target-turtle-eggs` 允许时搜索、接近并踩碎海龟蛋；[海龟蛋规则回归](../tests/phase6_smoke.rs#L6023)覆盖禁用分支和距离要求。
- `SpearUseGoal` 按长矛物品的蓄力/持续刻数与移速倍率切换近战，目标丢失或换装普通物品立即退出；[长矛切换回归](../tests/phase6_smoke.rs#L6076)。
- `MoveThroughVillageGoal` 在夜间查找同维度存活村民记忆中的床、[工作站和钟](../tests/phase6_smoke.rs#L6649)，校验方块并记录最近 15 个到访点；[夜间村庄回归](../tests/phase6_smoke.rs#L6117)。第二十批补充选点、截断和到访队列的固定场景。

### A4 第六批　导航、转化和专服对照

- 八种生物共 77 条[目标注册](../tests/fixtures/ai/goal_manifest.txt)，每条均关联测试。第二十一批后，77/77 条均通过固定场景回归。检查脚本核对每种生物的注册数量，并要求每条 A4 注册标为 `pass` 并引用存在的测试。
- [随机漫步](../tests/phase6_smoke.rs#L6551)先申请漫步启动预算，再申请寻路预算。[五种动物](../tests/phase6_smoke.rs#L6473)在没有近距离玩家时也能受惊逃跑，引诱和繁殖通过地面导航移动。[三种敌对生物](../tests/phase6_smoke.rs#L6525)覆盖主动索敌和反击。
- [苦力怕](../tests/phase6_smoke.rs#L6174)支持打火石和火焰弹，保存点燃和引信配置。关闭生物破坏时仍造成实体伤害。[僵尸](../tests/phase6_smoke.rs#L6241)按眼部浸水累计转化时间，离水取消，读档恢复，转为溺尸时保留幼体状态和装备。
- [生命周期对照](../tests/phase6_smoke.rs#L6375)默认回放[八帧快照](../tests/fixtures/ai/a4_server.json)。指定 `ZCRAFT_PAPER_SERVER_JAR` 后，[采样脚本](../tools/paper_a4.py)启动临时专服并冻结世界。第 2 刻五只幼体成年、僵尸转化，第 3 刻苦力怕消失且脚下泥土保留，在第 20、40、60 刻等采样点检查骷髅与狼的水平距离是否曾从 2 格增至 3 格以上。
- 运行 `cargo test --locked --test phase6_smoke` 和 `cargo test --locked --test vanilla_headless_client a4_shearing`。后者需要 Paper 本地类缓存和 JDK，使用[原版协议类](../tools/vanilla-client-test/VanillaHeadlessClient.java)经 TCP 剪羊毛、点燃苦力怕，校验两个实体的元数据和爆炸包。
- 专服测试需接受 Minecraft EULA。可设置 `ZCRAFT_PAPER_EULA_ACCEPTED=1`，或在本地忽略文件 `.zcraft/paper-test-eula.txt` 写入 `eula=true`。显式环境变量优先，设为 `0` 禁用。仅临时测试世界使用此配置。
- 固定场景覆盖注册目标的关键分支。尚未逐刻比对复杂地形下多目标竞争的完整生命周期，无头客户端也无法检查图形动画。物种级验收仍按 A11 执行。

### A4 第七批　避敌路径和长矛计时

- [避敌回归](../tests/phase6_smoke.rs#L2084)覆盖启动视线、同优先级竞争、预算等待和导航结束。苦力怕与骷髅保留触发避敌的实体和目的地。目标离开视野或距离超过 6 格时继续原路径，距离达到 7 格时撤销冲刺倍率。
- [方向探针](../tests/fixtures/ai/escape.txt)使用四个种子调用 Paper 的 `RandomPos.generateRandomDirectionWithinRadians`，核对 72 次水平拒绝与三维取整，包括拒绝后不消耗高度随机数的分支。地形筛选、权重和完整随机序列仍需逐场景对照。
- [长矛探针](../tests/fixtures/ai/spear.txt)向 `SpearUseState` 输入九组时长，包括七种长矛的六种不同总时长，核对蓄力结束和撤退超时。目标按完整选择器更新计时，武器接触逐刻检查。[近距离重新定位](../tests/phase6_smoke.rs#L6773)使用寻路预算，换装后立即停止。多目标穿刺、坐骑和命中碰撞尚未逐刻对照。
- 运行 `python3 tools/check_ai_parity.py`、`cargo test --lib -- escape_directions_replay_patched_paper spear_counters_replay_patched_paper` 和 `cargo test --test phase6_smoke -- creeper_avoids skeleton_seeks zombie_spear`。

### A4 第八批　注视、引诱和动物繁殖

- [注视与环顾](../tests/fixtures/ai/looking.txt)在四个种子下核对更新频率、目标坐标、持续次数、存活与距离边界。首次查找用脚部距离判断范围，用眼部位置排序。环顾结束时保留跟亲路径。
- [引诱](../tests/fixtures/ai/temptation.txt)核对四档移速、2.5 格停步边界和 50 次冷却检查。按 Paper [食物标签](../tests/fixtures/ai/farm_food.json)核对五种动物，哞菇复用牛的标签。[副手引诱](../tests/phase6_smoke.rs#L6868)覆盖 10 格范围和撤下食物后的停步。
- [繁殖](../tests/fixtures/ai/breeding.txt)在五个距离下检查伴侣存活、求偶与恐慌状态。每次完整更新都请求一格到达范围的路径。第 30 次起距离严格小于 3 格才产仔，第 60 次结束本轮。
- [专服回放](../tests/phase6_smoke.rs#L6810)在五条独立通道放置固定亲本、幼体和另一对求偶成体。[六帧采样](../tests/fixtures/ai/a4_families.json)记录每种动物数量。幼体初始相距 6 格，第 40 刻水平距离在 4 格内。每种动物第 57 刻仍为 4 只，第 60、80 刻为 5 只。未比较每刻坐标或精确出生刻。
- 运行 `python3 tools/check_ai_parity.py` 和 `cargo test --locked --test phase6_smoke dedicated_paper`。提供 `ZCRAFT_PAPER_SERVER_JAR` 时逐场景串行启动临时专服，未提供时默认回放快照。清单的 `pass` 表示目标通过列出的场景，物种整体验收仍须核对其他目标和并发行为。

### A4 第九批　苦力怕膨胀与引信时序

- [32 组 JAR 记录](../tests/fixtures/ai/swell.txt)覆盖 3 格启动边界、7 格维持边界、死亡、遮挡和正负膨胀方向。启动时停止导航并保存当时目标。目标改变后仍检查原目标，失去视线时反向。
- [场景回归](../tests/phase6_smoke.rs#L6917)先在远处索敌，再近距离隔墙启动，撤墙后恢复视线，最后切换创造模式。引信在 AI 前按上一刻方向变化，手动点燃仍覆盖该方向。专服生命周期场景覆盖 NoAI 点燃，未逐刻采样真人玩家切换模式。

### A4 第十批　羊啃草

- [八组 JAR 记录](../tests/fixtures/ai/grazing.txt)使用四个种子和两种年龄，核对首次命中的检查次数、启动事件 10、20 次完整更新的动画时长，以及第 18 次更新时重新读取方块。探针在启动后撤去草方块，未触发 Bukkit 事件。
- [羊毛回归](../tests/phase6_smoke.rs#L5706)检查剪毛、啃草事件和方块破坏事件 2001。开启生物破坏时广播一次原方块状态，关闭时保留方块并恢复羊毛。若草已消失，羊毛保持剪去状态，不发送破坏事件。

### A4 第十一批　动物受伤与逃跑

- 五种农场动物受伤后解除求偶。最近一次有效伤害属于 `minecraft:panic_causes` 且距今不超过 40 刻时，才可自然启动恐慌。无攻击者的环境伤害也参与判断。着火时先按曼哈顿距离查找水平 5 格、垂直 1 格内的水，否则尝试十次随机选点，全部失败时让其他目标继续。
- [15 组 JAR 记录](../tests/fixtures/ai/panic.txt)核对伤害时效、三档移速、找水次序和导航结束。探针注入有效伤害，使用 Paper 的方块迭代器代替区块缓存，关闭随机备选路径。[五种动物回归](../tests/phase6_smoke.rs#L6958)检查伤害标签、无预算等待、原目的地保留和抵达后结束。未逐刻比较复杂地形上的逃跑轨迹。

### A4 第十二批　随机漫步与选点权重

- 八种生物的 [WaterAvoidingRandomStrollGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/WaterAvoidingRandomStrollGoal.java) 按原版 `LandRandomPos` 与 `DefaultRandomPos` 采样：先校验世界高度与脚下方块稳定性，陆地模式从实心块向上抬升并排除水格，再按静态 `PathType` 零罚分筛选。候选权重按 `LevelReader.getPathfindingCostFromLightLevels` 计算：动物偏好草方块、哞菇偏好菌丝（`10.0`），怪物取负光照值偏好暗处。
- 漫步仅在启动/准入时发起一次 `reach=1` 寻路，不再每刻覆写并发跟亲路径，也不再额外拦截非控制骑手。[被动骑手回归](../tests/phase6_smoke.rs#L7020)验证玩家空手骑猪时允许漫步、换持胡萝卜钓竿后立即禁用 `MOVE` 停步。[27 组 JAR 记录](../tests/fixtures/ai/strolling.txt)覆盖 9 个种子与陆地、水中、空中三种模式，核对选点与后续随机流状态。

### A4 第十三批　避敌筛选与变速节奏

- 苦力怕（豹猫/猫）与骷髅（狼）的 [AvoidEntityGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/AvoidEntityGoal.java) 统一按自身碰撞箱扩展 `(6.0, 3.0, 6.0)` 筛查实体，并经 `TargetingConditions.forCombat().range(6.0)` 校验同队豁免、`Mob.canAttack` 与每刻缓存的 `MobSensing` 视线。
- 启动时以步速 `1.0` 发起路径，后续仅在完整目标更新刻按 `distanceToSqr < 49.0` 切换冲刺倍率 `1.2` 与步速 `1.0`。[五组 JAR 记录](../tests/fixtures/ai/avoidance.txt)覆盖垂直包络边界（`4.69` / `4.71`）、水平距离边界（`6.0` / `6.01`）、`start`/`tick` 移速切换与无路拒绝；[骷髅避狼回归](../tests/phase6_smoke.rs#L7052)核对同队、垂直包络和视线遮挡。

### A4 第十四批　骷髅避光、避日与日晒点燃

- 按 Paper `Timelines`、`WeatherAttributes` 与 `Level.isBrightOutside()` 实现精确的 `skyDarken` 线性插值与雨/雷天气混合（正午晴 `0`、雨 `3` 仍为白天，雷暴 `5` 关闭避光），`MONSTERS_BURN` 窗口按 `12542` / `23460` 关键帧判定，`Mob.isSunBurnTick` 使用眼部高度实际光照曲面 `br > 0.5F` 与原版短路顺序。
- [RestrictSunGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/RestrictSunGoal.java) 核对 `isBrightOutside`、头盔空位与地面导航；[FleeSunGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/FleeSunGoal.java) 在 `canUse` 内采样 10 次随机偏移，按 `!canSeeSky && getWalkTargetValue < 0.0F`（含 `f32` 光照 `12` 临界）选点并以 `reach=1` 寻路。[十二组 JAR 记录](../tests/fixtures/ai/sunlight.txt)核对 `RestrictSunGoal` 八种状态组合及 `FleeSunGoal` `11..=14` 光照阈值，[场景回归](../tests/phase6_smoke.rs#L7129)验证晴/雨/雷暴切换与暗箱拒绝。

### A4 第十五批　近战攻击范围、重算冷却与举臂时序

- 苦力怕、骷髅与僵尸的 [MeleeAttackGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/MeleeAttackGoal.java) / [ZombieAttackGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/ZombieAttackGoal.java) 按原版实现 `COOLDOWN_BETWEEN_CAN_USE_CHECKS = 20` 冷却、每刻执行、仅在 `hasLineOfSight && repath_ticks == 0 && (目标移动>=1格 || 5%随机)` 触发重算与分档退避（`4..=10`、`>256` 加 `5`、`>1024` 加 `10`、失败加 `15`）、攻击时不中断追击路径，并按 `Mob.isWithinMeleeAttackRange`（`sqrt(2.04f) - 0.6f` 水平扩展碰撞箱、含坐骑并集、无垂直扩展）判定命中、广播主手挥臂 `PLAY_CB_ANIMATE(0)`。骷髅近战使用 `1.2` 移速倍率，苦力怕 `doHurtTarget` 仅挥臂不造成直接近战伤害，僵尸按 `raiseArmTicks >= 5 && ticksUntilNextAttack < 10` 同步举臂标志。
- [三十五条 JAR 记录](../tests/fixtures/ai/melee.txt)核对 0.6/1.4 宽体与垂直碰撞箱边界、20 刻 `canUse` 冷却、22 刻僵尸举臂与攻击节奏及四档重算延迟；[近战场景回归](../tests/phase6_smoke.rs#L7199)验证宽体铁傀儡命中、垂直隔离、举臂回落与苦力怕零伤挥臂。

### A4 第十六批　骷髅远程拉弓、侧移与箭矢物理

- 骷髅 [RangedBowAttackGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/RangedBowAttackGoal.java) 按原版分离 `hasLineOfSight` 与射程 `15` 格，视线翻转时 `seeTime` 立即归零；`attackTime` 初值 `-1`，仅在非拉弓时递减，拉弓第 20 刻（`pullTime >= 20`）发射后按难度重置为困难 `20` 刻或普通 `40` 刻，仅在 `!hasLineOfSight && seeTime < -60` 中断拉弓；`strafingTime` 初值 `-1`，使用关卡随机源 `nextFloat() < 0.3` 翻转侧移方向，并支持副手持弓及 `AbstractSkeleton.performRangedAttack`（`1.6` 初速、`+0.2*dist` 抬角、`triangle(0, 0.0172275*(14-4*diff))` 散布）。
- [二十一条 JAR 记录](../tests/fixtures/ai/bow.txt)核对普通/困难发射周期、`-60`/`-61` 失视中断与重获视线重置、以及 5/14/16 格三段侧移方向；[拉弓回归](../tests/phase6_smoke.rs#L7269)验证第 19 刻不射、第 20 刻发射及普通 `40`/困难 `20` 冷却。

- [换装和骑手接管](../tests/phase6_smoke.rs#L2979)检查拉弓中断后使用状态、攻击计时和侧移计时的清理。[近距离射击与日晒](../tests/phase6_smoke.rs#L1199)分别验证箭矢伤害和随机着火。

### A4 第十七批　僵尸长矛穿刺、生物射程与接触冷却

- 僵尸 [SpearUseGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/SpearUseGoal.java) 与 [KineticWeapon](../Paper/paper-server/src/minecraft/java/net/minecraft/world/item/component/KineticWeapon.java) 补全七档长矛的蓄力延迟、击落马/击退/伤害窗口与移速阈值，并按 `AttackRange` 的 `mobFactor = 0.5` 将生物有效射程对齐至 `1.0..=2.25` 格（碰撞箱边距 `0.125`）。
- 蓄力期间每刻 `lookAt(target, 30, 30)` 沿视线射线做多目标穿刺检测与 `10` 刻接触冷却，按 `entityFactor = 0.2` 分别判定击落马、击退和 `attackDamage + floor(relSpeed * multiplier)` 伤害，每刻命中后单次广播 `EntityEvent.KINETIC_HIT`；坐骑速度取根载具速度且重定位距离叠加 `+2.0`。[十一条 JAR 记录](../tests/fixtures/ai/spear_kinetic.txt)核对 `AttackRange` 生物射程与 `KineticWeapon.Condition` 阈值，[长矛穿刺回归](../tests/phase6_smoke.rs#L7303)验证双目标穿刺、3.6 格越界豁免与 10 刻冷却后二次穿刺。

### A4 第十八批　僵尸破门碰撞、进度与世界事件

- 僵尸 [DoorInteractGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/DoorInteractGoal.java) 与 [BreakDoorGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/BreakDoorGoal.java) 接入物理步 `horizontalCollision`：仅在发生水平碰撞且存在未完成路径时，扫描 `0..min(nextNodeIndex + 2, nodeCount)` 路径节点上方 `node.y + 1`（角距平方 `<= 2.25`）及自身头顶 `mob.blockPosition().above()` 的可交互木门（`minecraft:mob_interactable_doors`），并允许可破门僵尸沿 `WALKABLE_DOOR` 路径走到闭门前产生碰撞。
- 持续条件对齐 `breakTime <= 240 && !isOpen() && closerToCenterThan(2.0) && validDifficulty`；每刻以 `1/20` 概率广播 `SOUND_ZOMBIE_WOODEN_DOOR (1019)` 与主手挥臂 `PLAY_CB_ANIMATE(0)`，按 `(int)((float)breakTime / 240.0F * 10.0F)` 变更时发送 `0..=10` 破坏进度，第 `240` 刻移除双格门并广播 `SOUND_ZOMBIE_DOOR_CRASH (1021)` 与 `PARTICLES_AND_SOUND_DESTROY_BLOCK (2001, oldState)`，结束时重置破坏进度 `255`。[二十条 JAR 记录](../tests/fixtures/ai/door.txt)核对碰撞/路径/角距/难度/开门/进度步进与停止边界，[破门回归](../tests/phase6_smoke.rs#L7404)验证碰撞启动、开门中断与完整事件序列。

### A4 第十九批　僵尸踩海龟蛋螺旋搜索、计时与音效

- 僵尸 [ZombieAttackTurtleEggGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/zombie/Zombie.java#L579)（[MoveToBlockGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/MoveToBlockGoal.java) / [RemoveBlockGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/RemoveBlockGoal.java)）按原版 `(y, r, x, z)` 螺旋次序搜索水平 `24` 格、垂直 `y = 0, 1, -1, 2, -2, 3, -3`（偏移 `-4..=+2`）内已加载区块的 `turtle_egg` 且上方两格为空气，命中冷却 `reducedTickDelay(20) = 10`、未命中冷却 `reducedTickDelay(200 + rng.nextInt(200))`、`maxStayTicks = rng.nextInt(rng.nextInt(1200) + 1200) + 1200`，并修复 `mob_node_y_cached` 以支持小于 `max_up_step` 的矮方块（海龟蛋、地毯、矮雪）踏上通行。
- 接近阶段按 `egg.above().closerToCenterThan(pos, 1.14)` 判定抵达、每 `tryTicks % 40 == 0` 重算 `reach=1` 路径并在 `tryTicks > 1200` 放弃；抵达后按 `[pos, below, W, E, N, S, below(2)]` 查找脚下蛋体，每刻设置 `vy = 0.3 / -0.3` 跳踩、每 `6` 刻播放 `entity.zombie.destroy_egg`，第 `61` 刻移除蛋体并播放 `entity.turtle.egg_break`，停止时设置 `fallDistance = 1.0`。[十四条 JAR 记录](../tests/fixtures/ai/turtle_egg.txt)核对螺旋优先级、搜索边界、随机冷却、40 刻重算与踩踏节奏，[踩蛋回归](../tests/phase6_smoke.rs#L7571)验证上方遮挡过滤、踏上踩碎与音效广播。

### A4 第二十批　僵尸夜间入村选点、木门截断与到访队列

- 僵尸 [MoveThroughVillageGoal](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ai/goal/MoveThroughVillageGoal.java) 按原版先执行 `updateVisited()`（FIFO 队列超过 `15` 条时移除最早条目），再校验 `onlyAtNight`（`!isBrightOutside`）与 `isCloseToVillage(pos, 6)`（6 个区块段切比雪夫距离），经 `LandRandomPos.getPos(15, 7)` 对 `1` 段村庄范围内 10 格内未到访的已占用村庄 POI（床、工作站、钟）按 `-poiPos.distSqr(mobPos)` 打分选点；直达路径为空时回退 `DefaultRandomPos.getPosTowards(10, 7, PI/2)`，扫描路径节点上方 `node.y + 1` 遇木门时截断重算至该门节点。
- 持续条件对齐 `!nav.isDone() && !poiPos.closerToCenterThan(pos, bbWidth + 4.0)`（成体僵尸 `4.6` 格），停止时仅在 `nav.isDone() || poiPos.closerToCenterThan(pos, 4.0)` 将该 POI 记入到访队列。[九条 JAR 记录](../tests/fixtures/ai/village.txt)核对昼夜、村庄距离、4.55/4.60 持续边界、3.90/4.00 停止记录与 16→15 FIFO 淘汰，[入村回归](../tests/phase6_smoke.rs#L7642)验证木门截断路径、4.6 格停步与已访 POI 跳过。

### A4 第二十一批　敌对生物索敌与反击

- 苦力怕、骷髅和僵尸共 11 条索敌注册。按攻击者眼部位置排序候选目标，用实体位置判定跟随距离。村民和流浪商人首次入选需要视线，续追允许遮挡。普通索敌和受伤反击分别容忍 30 和 150 次连续失视检查，激活和非激活更新使用相同规则。
- [十组 JAR 记录](../tests/fixtures/ai/targeting.txt)通过注入实体和视线条件核对候选排序、失视上限、海龟幼体筛选和反击。超出跟随范围的攻击者仍可触发一次反击，续追时检查距离。僵尸警戒范围以自身位置为单位立方体的下角，水平扩展跟随距离，垂直扩展 10 格。
- [选敌与群体警戒](../tests/phase6_smoke.rs#L7804)覆盖眼高排序、村民和流浪商人的视线条件及警戒边界。[三种敌对生物的优先级](../tests/phase6_smoke.rs#L8003)覆盖玩家与反击目标竞争、苦力怕排除山羊、铁傀儡和陆地幼年海龟。

### A5 覆盖检查

A5 共 18 种、174 行。172 条 Paper 注册中 167 条通过固定场景回归，女巫继承的 5 条袭击和巡逻目标留给 A9。另有硫磺立方怪自定义索敌 1 条通过，巨人 1 条无目标负例。运行 `python3 tools/check_ai_parity.py --source-only` 检查各物种行数、测试证据和 A9 例外。

### A5 第一批　末影螨与巨人

- [末影螨](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Endermite.java)的 8 条注册接入固定场景。[战斗](../tests/phase6_smoke.rs#L8239)覆盖追击、近战伤害、玩家切换创造模式、同类反击与目标移除。[空闲行为](../tests/phase6_smoke.rs#L8314)覆盖注视、环顾、漫步和动态移除。[跳跃](../tests/phase6_smoke.rs#L8276)检查浮水、细雪上方空气或细雪允许起跳、实心顶阻断及离开后停止。
- [读档回归](../tests/phase6_smoke.rs#L8203)检查 `Lifetime`。激活时即使开启 `NoAI` 仍计时，`PersistenceRequired` 暂停递增。达到 2400 刻直接移除，已达到上限的持久化个体也会移除。
- [专服五帧](../tests/fixtures/ai/a5_endermite.json)记录第 0、1、2、3、30 刻的三只末影螨寿命（-1 表示已移除），以及巨人受到 4 点无击退伤害后的生命值和水平位置。[巨人负例](../tests/phase6_smoke.rs#L1982)另查生存玩家靠近及攻击后均不索敌。巨人保留 `absent` 表示没有目标注册。
- 运行 `cargo test --locked --test phase6_smoke a5_endermite`。指定 `ZCRAFT_PAPER_SERVER_JAR` 后[测试](../tests/phase6_smoke.rs#L8347)会先用临时专服验证快照。末影螨战斗、细雪和空闲行为目前只有 Rust 场景，未逐刻对照专服运动轨迹。

### A5 第二批　蜘蛛与洞穴蜘蛛

- [蜘蛛](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/spider/Spider.java)与[洞穴蜘蛛](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/spider/CaveSpider.java)共 20 条注册接入固定场景并全部升级为 `pass`。对齐 `SpiderTargetGoal` 眼部光照 `< 0.5` 索敌、`SpiderAttackGoal` `!isVehicle()` 守卫与日间 `1/100` 脱战、`HurtByTargetGoal.targetMob` 日间受击恢复、`LeapAtTargetGoal` `4..=16` 平方距离与 `(0.4, 0.4f, 0.2*old)` 起跳速度、`AvoidEntityGoal` 仅避开 `idle` 犰狳（`Armadillo.state` NBT 读写）、`WallClimberNavigation` 沿墙直爬与 `DATA_SPIDER_FLAGS` 同步、蛛网免疫及洞穴蜘蛛按难度施加中毒（简单 0 / 普通 140 / 困难 300 刻）。同时修正凋灵骷髅近战凋零效果时长/等级参数顺序。
- 接入 Paper 配置分支 `spiders_immune_to_poison_effect`（默认 `true`，与 Paper `entities.mob-effects.spiders-immune-to-poison-effect` 一致），覆盖默认免疫与关闭后可中毒的[开关测试](../tests/phase6_smoke.rs#L9504)。
- [十四条 JAR 记录](../tests/fixtures/ai/spider.txt)核对 `LeapAtTargetGoal` 边界、随机节奏与起跳速度、`SpiderAttackGoal` 骑乘与 `0.49/0.50` 亮度阈值及 `HurtByTargetGoal` 日间恢复（[单测回放](../src/server/level/mob_ai.rs#L7005)）。[专服快照](../tests/fixtures/ai/a5_spiders.json)验证中毒免疫、蛛网下落、三档难度中毒时长、带乘客与无乘客攻击及爬墙（[专服回归](../tests/phase6_smoke.rs#L9734)）。
- 运行 `cargo test --lib spider_goals_replay_patched_paper`、`cargo test --locked --test phase6_smoke a5_spider` 与 `PATH=/Library/Java/JavaVirtualMachines/microsoft-25.jdk/Contents/Home/bin:$PATH python3 tools/check_ai_parity.py`。指定 `ZCRAFT_PAPER_SERVER_JAR` 时会先用临时专服核验快照。

### A5 第三批　骷髅变体（沼骸、流浪者、焦骨骷髅、凋灵骷髅）

- [沼骸](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/skeleton/Bogged.java)、[流浪者](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/skeleton/Stray.java)、[焦骨骷髅](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/skeleton/Parched.java)与[凋灵骷髅](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/skeleton/WitherSkeleton.java)共 49 条注册接入固定场景并全部升级为 `pass`。共享 `AbstractSkeleton` 的避日、寻阴、避狼、漫步、注视、环顾、弓/近战动态换装（近战移速 `1.2`）以及受击、玩家、铁傀儡、陆地幼海龟索敌。
- 对齐各变体专用行为：沼骸与焦骨骷髅使用普通 `70` / 困难 `50` 刻射击间隔，沼骸射中毒箭（`100` 刻）、流浪者射缓慢箭（`600` 刻）、焦骨骷髅射虚弱箭（`600` 刻）且免疫虚弱不畏日晒，凋灵骷髅持弓射火焰箭、默认石剑施加 `200` 刻凋零、优先按注册顺序索敌 `AbstractPiglin`（含猪灵蛮兵）、设置 `PathType.LAVA = 8.0` 并按 `Entity.isOnFire()` 防火免疫不触发 `FleeSunGoal` 且免火焰伤害。沼骸接入剪刀剪切状态（`sheared` NBT、`DATA_BOGGED_SHEARED` 同步与迟加入、掉落两朵蘑菇且禁止重复剪切）。
- 接入 Paper 配置分支 `wither_skeleton_immune_to_wither_effect`（默认 `true`，与 Paper `entities.mob-effects.immune-to-wither-effect.wither-skeleton` 一致）与亡灵 `minecraft:ignores_poison_and_regen` 免疫，覆盖默认与关闭开关的[回归测试](../tests/phase6_smoke.rs#L9999)。
- [专服快照](../tests/fixtures/ai/a5_skeletons.json)核验四种变体的箭矢效果与火焰、石剑凋零、虚弱/凋零免疫以及正午日晒 `Fire` 标志（[专服回归](../tests/phase6_smoke.rs#L10272)）。运行 `cargo test --locked --test phase6_smoke a5_skeleton_variants` 与 `python3 tools/check_ai_parity.py --source-only`。

### A5 第四批　蠹虫

- [蠹虫](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Silverfish.java)的 7 条目标与索敌注册全部升级为 `pass`，对齐浮水、`ClimbOnTopOfPowderSnowGoal`、`SilverfishWakeUpFriendsGoal`（优先级 3、无标记）、`MeleeAttackGoal`（优先级 4）、`SilverfishMergeWithStoneGoal`（优先级 5、`MOVE` 标记）以及同族群体反击与玩家索敌。
- 对齐方块交互细节：无目标且寻路完成时按 `mob_griefing` 与 `reducedTickDelay(10)` 钻入 7 种可虫蚀宿主方块并保留 `deepslate` 的 `axis` 属性、广播 `EntityEvent(60)` 并移除自身，否则执行 `RandomStroll`；受实体或 `#minecraft:always_triggers_silverfish`（如 `minecraft:magic`）伤害触发 `adjustedTickDelay(20) = 10` 倒计时，按 `y ∈ [-5..5]`、`x,z ∈ [-10..10]` 螺旋扫描唤醒周围虫蚀方块（`mob_griefing = true` 破坏并生成新蠹虫，`false` 还原宿主方块与 `axis` 且不生成新蠹虫）；补全玩家非精准采集挖毁虫蚀方块生成蠹虫、蠹虫宿主方块寻路偏好值 `10.0` 与 `#minecraft:immune_to_infested` 免疫。
- [专服快照](../tests/fixtures/ai/a5_silverfish.json)分别在 `mob_griefing = true/false` 下核验钻入石头、唤醒虫蚀石头与 `infested_deepslate[axis=x]` 及生成数量（[专服回归](../tests/phase6_smoke.rs#L10698)）。运行 `cargo test --locked --test phase6_smoke a5_silverfish` 与 `python3 tools/check_ai_parity.py --source-only`。

### A5 第五批　尸壳与僵尸村民

- [尸壳](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/zombie/Husk.java)与[僵尸村民](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/zombie/ZombieVillager.java)共 26 条目标与索敌注册全部升级为 `pass`，复用僵尸的踩海龟蛋、注视、环顾、长矛穿刺、近战举臂、夜间入村、避水漫步、破门以及同族反击、玩家、村民、铁傀儡与陆地幼海龟索敌。
- 对齐尸壳专用规则：正午不惧日晒；空手近战按原版 `DifficultyInstance.calculateDifficulty` 施加 `140 * (int)effectiveDifficulty` 刻饥饿效果，持武器近战不施加饥饿；水下淹没转化生成 `Zombie` 并广播 `SOUND_HUSK_TO_ZOMBIE (1041)`（不跳变为溺尸），且纳入村民感染判定。
- 对齐僵尸村民治疗周期与水下豁免：`convertsInWater() == false` 永不水下转化；虚弱状态下右键金苹果消耗物品、`3600..=6000` 刻倒计时、移除虚弱并施加力量、同步 `DATA_ZOMBIE_VILLAGER_CONVERTING (19)` 与 `EntityEvent(16)`；治疗期间保留攻击目标并受半径 4 内最多 14 个 `#minecraft:speeds_up_zombie_villager_curing`（铁栏杆/床）加速；治疗中或 `Xp > 0` 豁免远距清除；读档支持 `VillagerData`、`Xp`、`ConversionTime`、`ConversionPlayer`；完成转化后生成 `Villager` 保留类型/职业/等级/经验/幼体、清空战斗目标、施加 200 刻反胃并广播 `SOUND_ZOMBIE_CONVERTED (1027)`。
- [专服快照](../tests/fixtures/ai/a5_zombies.json)核验尸壳空手/持剑饥饿、正午日晒、水下转僵尸，以及僵尸村民水下不转化、治疗力量、反胃和 `VillagerData`/`Xp` 保留（[专服回归](../tests/phase6_smoke.rs#L11221)）。运行 `cargo test --locked --test phase6_smoke a5_husk`、`cargo test --locked --test phase6_smoke a5_zombie_villager` 与 `python3 tools/check_ai_parity.py --source-only`。

### A5 第六批　溺尸

- [溺尸](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/zombie/Drowned.java)的 16 条目标与索敌注册全部升级为 `pass`，对齐 `DrownedGoToWaterGoal`（优先级 1，`MOVE`）、`DrownedTridentAttackGoal`（优先级 2，`MOVE|LOOK`，`RangedAttackGoal(1.0, 40, 10.0F)`）、`DrownedAttackGoal`（优先级 2，`MOVE|LOOK`）、`DrownedGoToBeachGoal`（优先级 5，`MOVE|JUMP`）、`DrownedSwimUpGoal`（优先级 6，无标记）、`RandomStrollGoal`（非避水，优先级 7）、继承自僵尸的踩海龟蛋/注视/环顾/破门，以及反击（忽略溺尸）、玩家（`okTarget`）、村民、铁傀儡、美西螈与陆地幼海龟索敌。
- 对齐水陆与昼夜细节：`okTarget` 仅按 `isBrightOutside`（雷暴亦视为暗）与目标入水状态约束玩家索敌与 `DrownedAttackGoal`，不阻断 `DrownedTridentAttackGoal` 或对村民/铁傀儡/美西螈索敌；补全 `STEP_HEIGHT = 1.0`、两栖基础寻路代价 `mob_base_path_malus`（使陆地漫步不受 `AmphibiousNodeEvaluator` 临时 `WALKABLE = 6.0` 惩罚阻塞），并修正陆地实体向低格水面寻路时 `water_landing` 仅在离地降落阶段生效。
- [专服快照](../tests/fixtures/ai/a5_drowned.json)核验夜间三叉戟远程命中、水池索敌攻击美西螈、忽略溺尸反击、正午寻水入池、正午无武装近战不伤干陆目标及正午三叉戟命中干陆目标（[专服回归](../tests/phase6_smoke.rs#L11649)）。运行 `cargo test --locked --test phase6_smoke a5_drowned` 与 `python3 tools/check_ai_parity.py --source-only`。

### A5 第七批　末影人

- [末影人](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Enderman.java)的 12 条目标与索敌注册全部升级为 `pass`，对齐 `EndermanFreezeWhenLookedAt`（优先级 1，`MOVE|JUMP`，距离 ≤256 且被注视时冻结）、`EndermanLeaveBlockGoal`（优先级 10，`mob_griefing` 与 1/2000 随机）、`EndermanTakeBlockGoal`（优先级 11，`mob_griefing`、`#minecraft:enderman_holdable` 与 1/20 随机）、`EndermanLookForPlayerGoal`（优先级 1，5 刻延迟激怒、注视触发、近距离瞬移与远程 30 刻逼近瞬移）、`NearestAttackableTargetGoal(Endermite)`、反击与通用愤怒重置，以及继承的近战、避水漫步、注视、环顾和浮水。
- 对齐末影人专属交互与伤害规则：`carriedBlockState` NBT 持久化、携带方块时阻止自然清除并在死亡时掉落；`#minecraft:gaze_disguise_equipment`（雕刻南瓜）阻断对视；受水/雨 `Drown` 伤害与 90% 单次瞬移；箭矢/三叉戟/风弹免疫并最多 64 次尝试瞬移；瞬移落点需为已加载区块、`#minecraft:entities_can_teleport_to`、非水且非 `#minecraft:enderman_does_not_teleport_to`；水生溅射药水伤害与水敏感触发。
- [专服快照](../tests/fixtures/ai/a5_enderman.json)核验水中受伤并瞬移、箭矢无伤并瞬移、索敌并攻击末影螨以及 `mob_griefing=true` 时拾取可携带泥土方块（[专服回归](../tests/phase6_smoke.rs#L11772)）。Rust 场景另覆盖互动目标、带/放方块、`mob_griefing=false` 负例、末影螨索敌、注视冻结、南瓜头伪装、近战与受水/箭矢瞬移。运行 `cargo test --locked --test phase6_smoke a5_enderman` 与 `python3 tools/check_ai_parity.py --source-only`。

### A5 第八批　史莱姆与岩浆怪

- [史莱姆](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/cubemob/Slime.java)与[岩浆怪](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/cubemob/MagmaCube.java)的 12 条目标与索敌注册全部升级为 `pass`，对齐 `AbstractCubeMob` 的 `CubeMobFloatGoal`（优先级 1，`MOVE|JUMP`）、`CubeMobAttackGoal`（优先级 2，`LOOK`，150 刻疲劳计时与 `canDealDamage` 方向标记）、`CubeMobRandomDirectionGoal`（优先级 4，`LOOK`，40+rand(60) 刻换向）、`CubeMobKeepOnJumpingGoal`（优先级 5，`MOVE|JUMP`），以及玩家索敌的 `|dy| <= 4` 过滤与铁傀儡索敌（优先级 3）。
- 对齐方块生物机制：`Size` 属性缩放生命值 `size²`、攻击力（史莱姆 `size`，岩浆怪 `size+2`）、岩浆怪护甲 `size*3`、碰撞箱与移动速度；跳跃移动控制、转向偏航、落地/离地挤压动画（岩浆怪 `decreaseSquish *= 0.9`）；死亡分裂为 `2+rand(3)` 个半尺寸子体，按父体宽度偏移并落在 `y+0.5`；`Size`、`wasOnGround`、`Paper.canWander` 与 `PersistenceRequired` NBT 持久化；自然生成尺寸随难度 `DifficultyInstance.getSpecialMultiplier` 取 1/2/4。
- 对齐岩浆怪熔岩与火焰规则：`jumpFromGround` 按尺寸增加跳跃初速、`jumpInLiquid(LAVA)` 垂直速度 `0.22 + size*0.05`、熔岩浮力与 `CubeMobFloatGoal`，以及 `#minecraft:fall_damage_immune` 与 `fireImmune` 免疫；补全史莱姆与岩浆怪自然生成规则（难度、沼泽地表高度与月相概率、史莱姆区块种子与 Paper/Spigot 配置项 `allChunksAreSlimeChunks`/`seed-slime`/高度上限）。
- [专服快照](../tests/fixtures/ai/a5_cubes.json)核验尺寸生命值与 `Size` NBT、铁傀儡接触伤害与微小史莱姆无伤/微小岩浆怪伤害、死亡分裂、摔落与熔岩免疫及岩浆怪熔岩浮力（[专服回归](../tests/phase6_smoke.rs#L12241)）。Rust 场景另覆盖目标与 `|dy|<=4` 过滤、和平难度、目标/转向/跳跃/挤压、NBT 重载、自然生成尺寸与生成规则。运行 `cargo test --locked --test phase6_smoke a5_slime_cube_goals_targeting_and_sizes`、`cargo test --locked --test phase6_smoke a5_magma_cube_goals_targeting_and_sizes`、`cargo test --locked --test phase6_smoke a5_cube_split_nbt_persistence_spawn_and_magma_rules`、`cargo test --locked --test phase6_smoke a5_cubes_match_dedicated_paper` 与 `python3 tools/check_ai_parity.py --source-only`。

### A5 第九批　硫磺立方体

- [硫磺立方体](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/cubemob/SulfurCube.java)的 6 条目标与索敌注册全部升级为 `pass`，对齐 `SulfurCubeTemptGoal`（优先级 2，`LOOK`，非寻路 `TemptGoal.ForNonPathfinders`，成体以 `#minecraft:sulfur_cube_swallowable`、幼体以 `#minecraft:sulfur_cube_food` 为饵且 `TEMPT_RANGE=8`、停距 1.0）、`SulfurCubeSearchForItemsGoal`（优先级 3，`LOOK`，成体且拾取冷却为 0 时搜索自身碰撞箱外扩 8 格内无拾取延迟的可吞物品）、继承 `AbstractCubeMob` 的 `CubeMobFloatGoal`（优先级 1，`MOVE|JUMP`）、`CubeMobRandomDirectionGoal`（优先级 4，`LOOK`）与 `CubeMobKeepOnJumpingGoal`（优先级 5，`MOVE|JUMP`），以及 zcraft 既有最近玩家索敌行。
- 对齐硫磺立方体专属机制：尺寸限制 `MIN_SIZE=1`/`MAX_SIZE=2` 与 `4 * size` 生命值、自然生成固定为成体尺寸 2 或幼体尺寸 1、死亡仅分裂 2 个半尺寸幼体（已引信时为 0）、被剪/吐物设置 100 刻拾取冷却；`BODY` 装备槽吞食物品、按 `sulfur_cube_archetype` 标签刷新浮力/爆炸/热接触/击退与音效参数，穿戴 `BODY` 后清空全部目标并停止移动、锁定 90° 偏航，卸下后恢复目标；10 种原型标签匹配与 `sulfur_cube_content` 桶组件、`Age`/`AgeLocked`/`fuse`/`pickup_timer`/`from_bucket`/装备 NBT 持久化及入桶/放生保留。
- 对齐伤害与交互顺序：穿戴 `BODY` 时按 `sulfur_cube_with_block_immune_to` 免疫箭矢、近战、爆炸、仙人掌、摔落、冰冻、热地板、甜浆果、三叉戟与风弹，火焰或燃烧箭使爆炸原型按普通引信点燃、爆炸伤害按短引信 `fuse/8 + rand(fuse/4)` 点燃；`TNT_EXPLODES=false` 阻断点燃与爆炸；`mob_griefing` 决定爆炸破坏方块；引信归零在 `y+0.0625` 触发爆炸并移除实体；剪刀/吞食/引火/水桶交互顺序、幼体喂食与成年尺寸切换、热接触伤害、流体振动浮力与 `travelInFluid`、非上浮原型沉降。
- [专服快照](../tests/fixtures/ai/a5_sulfur_cubes.json)核验尺寸与生命值、物品吞食入体、红石块引信与爆炸破方块、`tnt_explodes=false` 负例、死亡双幼体分裂与浮力（[专服回归](../tests/phase6_smoke.rs#L13012)）。Rust 场景另覆盖引诱/搜寻/随机转向/跳跃/浮水目标、目标索敌、吞食/剪毛/水桶捕获放生与 NBT 保留、引信与伤害免疫、热接触、幼体喂食与浮力对照。运行 `cargo test --locked --test phase6_smoke a5_sulfur_cube_goals_and_mechanics`、`cargo test --locked --test phase6_smoke a5_sulfur_cube_interactions_fuse_bucket_and_fluid`、`cargo test --locked --test phase6_smoke a5_sulfur_cubes_match_dedicated_paper` 与 `python3 tools/check_ai_parity.py --source-only`。

### A5 第十批　幻翼

- [幻翼](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Phantom.java)的 4 条目标与索敌注册全部升级为 `pass`，对齐 `PhantomAttackStrategyGoal`（优先级 1，无标记，`reducedTickDelay(10)` 首轮俯冲与 `8+rand(4)` 秒冷却）、`PhantomSweepAttackGoal`（优先级 2，`MOVE`，每 20 刻外扩 16 格搜索存活猫并中断俯冲、清除目标）、`PhantomCircleAroundAnchorGoal`（优先级 3，`MOVE`，5+rand(10) 半径、-4+rand(9) 高度、随机顺逆时针及 350/250/450 刻节奏）和 `PhantomAttackPlayerTargetGoal`（优先级 1，无标记，`reducedTickDelay(20)` 首扫与 30 刻冷却、按 Y 降序扫描 64 格内玩家并应用 `TargetingConditions.forCombat().range(64)` 与 `DEFAULT` 检查）。
- 对齐专属机制：`PhantomMoveControl` 三维转向、4° 偏航逼近、速度 0.1→1.8/0.2 收敛、碰撞掉头与俯仰/移动向量；`PhantomLookControl` 空实现与 `PhantomBodyRotationControl` 同步；`PhantomSweepAttackGoal` 以 `inflate(0.2)` 碰撞箱造成 `6+size` 伤害、受伤或水平碰撞中断；`PhantomAttackStrategyGoal` 停止时将锚点重置到 `MOTION_BLOCKING` 高度上 `10+rand(20)` 格并抬高到海平面以上；`size` 缩放 `1+0.15*size` 碰撞箱且 NBT 持久化 `anchor_pos`/`size`/`Paper.ShouldBurnInDay`；`shouldBurnInDay=false` 阻断日照点燃；`#minecraft:fall_damage_immune` 与无摔落伤害。
- 接入 Paper 配置分支 `phantoms_only_attack_insomniacs`（默认 `true`）、`player_insomnia_start_ticks`（默认 `72000`）与 `phantoms_do_not_spawn_on_creative_players`（默认 `true`），以玩家 `time_since_rest` 统计（存活非睡眠逐刻递增、入睡/死亡清零）判定失眠；`TargetingConditions` 排除创造/旁观/和平并检查视线。
- [专服快照](../tests/fixtures/ai/a5_phantom.json)核验 `size`/`anchor_pos`/`Paper.ShouldBurnInDay` NBT、`size=2` 攻击伤害 8.0、盘旋水平移动与留空、`ShouldBurnInDay=false` 不燃烧及默认白昼燃烧（[专服回归](../tests/phase6_smoke.rs#L8887)）。Rust 场景另覆盖 20/30 刻扫描节奏、失眠与配置开关、俯冲伤害、猫打断、锚点重置、NBT 重载与日照规则。运行 `cargo test --locked --test phase6_smoke a5_phantom`（含 `a5_phantom_target_scan_insomnia_and_config`、`a5_phantom_circle_swoop_bite_cat_and_relocation`、`a5_phantom_matches_dedicated_paper`）、`cargo test --locked --test phase6_smoke phantom_scans` 与 `python3 tools/check_ai_parity.py --source-only`。

### A5 第十一批　女巫

- [女巫](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Witch.java)的 8 条专属目标与索敌注册升级为 `pass`，对齐 `FloatGoal`（优先级 1，`JUMP`）、`RangedAttackGoal`（优先级 2，`MOVE|LOOK`，`1.0, 60, 10.0F`，逐刻计时与 60 刻间隔）、`WaterAvoidingRandomStrollGoal`（优先级 2，`MOVE`）、`LookAtPlayerGoal`/`RandomLookAroundGoal`（优先级 3）、`HurtByTargetGoal`（优先级 1，忽略 `Raider` 类）、`healRaidersGoal`（优先级 2，`interval 500`、`unseen 60`，`reducedTickDelay(200)=100` 刻冷却期间禁用 `attackPlayersGoal`）与 `attackPlayersGoal`（优先级 3，`interval 10`）。继承自 `Raider`/`PatrollingMonster` 的 5 条袭击/巡逻注册保持 `pending`，由 A9 批次接入袭击波次与 POI 后回测。
- 对齐喝药与投掷互斥：`Witch.aiStep` 在目标选择前递减治疗冷却，`NoAI` 也会喝药。主手装备和布尔元数据 17 同步饮用状态；按序判定水下 `15%` 水肺、着火或最近 40 刻受到火焰伤害 `15%` 抗火、低血量 `5%` 治疗、目标距离 `>121` 且无速度 `50%` 迅捷；开始饮用后第 32 刻仍持有药水，第 33 刻读取实际手持药水、施加效果并清空主手；饮用中 `performRangedAttack` 直接返回且攻击计时仍按 `RangedAttackGoal` 重置。
- 对齐投掷药水选择与效果：默认 `harming`；目标为 `Raider` 时按生命 `<=4` 选 `healing` 否则 `regeneration` 并在投掷后清除目标；玩家目标按距离/效果依次选 `slowness`（`>=8` 且无缓慢）、`poison`（生命 `>=8` 且无中毒）、`weakness`（`<=3` 且 `25%` 随机）、否则 `harming`；投掷速度 `0.75`（`<=2` 格 `0.45`）、不确定度语义与 `eyeY - 1.1` 瞄准；溅射药水补齐 `slowness`/`weakness`/`water_breathing`/`fire_resistance`/`healing`/`harming` 映射及 `#minecraft:inverted_healing_and_harm` 瞬时治疗/伤害反转与 4/6 点数值。
- 对齐女巫减伤：`getDamageAfterMagicAbsorb` 对 `#minecraft:witch_resistant_to`（`magic` 等）减伤至 `15%`，且自身来源伤害归零；`WitchState` 记录最近火焰伤害来源供抗火判定，并暴露 `raid_active`/治疗冷却 A9 接入钩子。
- [专服快照](../tests/fixtures/ai/a5_witch.json)核验封闭水柱中 `NoAI` 女巫的第 32、33 刻持药状态，饮用时移动速度从 0.25 降至 0，水肺生效后 5 刻恢复 20 点空气，以及 10 点魔法伤害只扣 1.5 点生命（[专服回归](../tests/phase6_smoke.rs#L8662)）。Rust 场景另覆盖空闲目标、喝药状态包、[抗火效果与移除](../tests/phase6_smoke.rs#L13164)、投掷互斥与近距离毒药选择、袭击状态治疗受伤灾厄村民、治疗冷却禁用玩家索敌、`HurtBy` 忽略灾厄村民、魔抗与自伤免疫。运行 `cargo test --locked --test phase6_smoke a5_witch`（含 `a5_witch_goals_potions_drinking_and_raider_heal`、`a5_witch_heal_raider_cooldown_and_magic_resistance`、`a5_witch_matches_dedicated_paper`）、`cargo test --locked --test phase6_smoke witch_throws_potion_instead_of_arrow` 与 `python3 tools/check_ai_parity.py --source-only`。

### A6 目标清单验收

[逐种表](AI_MOB_MATRIX.md#a6)的 18 种都已接入 Rust 回归及 Paper 固定场景。共 235 行，其中 228 行关联目标测试，另有 7 行负例。蝙蝠没有注册目标，羊驼和行商羊驼各有 3 行父类辅助方法未被调用。狐狸的两套变种优先级分别计行。清单统计的是注册行，不能据此推断全部运行分支已逐刻一致。

- 运行 `python3 tools/check_ai_parity.py` 校验继承链、注册表和公共轨迹。运行 `cargo test --locked --lib goal_manifest` 核对注册参数，运行 `cargo test --locked --test phase6_smoke a6_` 重放固定场景。设置 `ZCRAFT_PAPER_SERVER_JAR` 后可重新采样十组 Paper 对照。
- 真实客户端动作、随机行为分布、多维度重启和整批逐刻差分列入 A11。商人离场时序与袭击交互在 A9 复验。

### A6 第一批　蝙蝠

- [Bat.java](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ambient/Bat.java) 没有注册目标。移除通用 `RandomStroll`，由[独立 AI](../src/server/level/bat_ai.rs)检查倒挂、四格内的可见玩家和飞行目标。保留 `BatFlags` 的其他位，目标位置只在内存中维护。受伤时直接惊醒，失去支撑或发现附近玩家时播放起飞事件 1025，静音时跳过事件。
- [顶块判断](../tools/BlockLightDump.java)使用 Paper 导出的 `isRedstoneConductor`。35,723 个状态中有 215 个与 `isSolidRender` 不同。[专服场景](../tests/phase6_smoke.rs#L13201)和[快照](../tests/fixtures/ai/a6_bat.json)覆盖石头、黏液块、荧石，检查倒挂高度（误差小于 0.00001 格）、受伤、撤去支撑、`NoAI` 和起飞后的水平位移。
- Rust 回归覆盖[四格感知、视线遮挡与重载](../tests/phase6_smoke.rs#L13250)、[墙体碰撞、静音与压力板](../tests/phase6_smoke.rs#L13291)、[重新倒挂和迟加入同步](../tests/phase6_smoke.rs#L13329)。运行 `cargo test --locked --test phase6_smoke a6_bat`，设置 `ZCRAFT_PAPER_SERVER_JAR` 可重新采样。飞行随机轨迹尚未逐刻比对，真实客户端表现留待 A11。

### A6 第二批　豹猫

- [Ocelot.java](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/feline/Ocelot.java) 的 8 条行为和 2 条索敌注册已接入。[信任回归](../tests/phase6_smoke.rs#L13449)覆盖鳕鱼、鲑鱼、近处转头惊吓、避人和重载。未建立信任时，正在受引诱且距玩家不足 3 格的豹猫每次吃鱼有三分之一概率建立信任。保存 `Trusting`，同步元数据 18 和事件 40、41，不绑定主人。
- [猎物与扑击](../tests/phase6_smoke.rs#L13520)和[水陆切换](../tests/phase6_smoke.rs#L13575)检查鸡、成年海龟、水中和陆上幼龟，验证扑击高度、潜行、冲刺和 3 点攻击伤害。另测[浮水、漫步和注视](../tests/phase6_smoke.rs#L13550)及[远距离移除条件](../tests/phase6_smoke.rs#L13629)。
- [专服对照](../tests/phase6_smoke.rs#L13377)读取[固定场景](../tests/fixtures/ai/a6_ocelot.json)，检查初始信任标志以及 100 刻内鸡与陆上幼龟受伤、亲代进入繁殖冷却。运行 `cargo test --locked --test phase6_smoke a6_ocelot`，设置 `ZCRAFT_PAPER_SERVER_JAR` 可重新采样。喂鱼交互、惊吓与动作包只在 Rust 场景验证，随机概率分布及真实客户端表现留待 A11。

### A6 第三批　猫

- [Cat.java](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/feline/Cat.java) 的 14 条行为与 2 条索敌注册已接入。[驯服与跟随](../tests/phase6_smoke.rs#L13713)检查近距离惊吓、避人、喂鱼消耗与事件 6、7、主人治疗、空手切换坐下和远距离传送。野猫每次吃鱼有三分之一概率驯服，成功后清除猎物并下达坐下指令。[繁殖](../tests/phase6_smoke.rs#L13802)检查幼猫继承主人。
- [休息](../tests/phase6_smoke.rs#L13902)区分主人指令与实际坐姿，检查箱子上坐下、床上卧倒、睡眠陪伴的元数据 18、21、22 和起身。主世界全员睡满 100 刻跳到清晨时，陪睡的猫有 70% 概率尝试传送并按内置赠礼表掉落物品。另测[扑击与取消捕猎](../tests/phase6_smoke.rs#L13836)和[浮水、恐慌、漫步、注视](../tests/phase6_smoke.rs#L13873)。
- [专服对照](../tests/phase6_smoke.rs#L13657)读取[固定场景](../tests/fixtures/ai/a6_cat.json)，核对 100 刻后野猫身边的兔子和陆上幼龟受伤、坐下的家猫保留主人与位置且旁边的兔子无伤。运行 `cargo test --locked --test phase6_smoke a6_cat`，设置 `ZCRAFT_PAPER_SERVER_JAR` 可重新采样。交互、跟随、休息和赠礼仅有 Rust 回归。未覆盖自定义时间线、随机分布、花色和项圈继承或真实客户端显示。

### A6 第四批　狼

- [Wolf.java](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/wolf/Wolf.java) 的 12 条行为和 8 条索敌注册均有回归。[护主与协助](../tests/phase6_smoke.rs#L2538)、[同主狼群反击](../tests/phase6_smoke.rs#L2629)优先于自主捕猎。野狼捕猎羊、兔子、狐狸及陆上幼龟。[驯服后](../tests/phase6_smoke.rs#L14293)清除猎物，仍会攻击骷髅系生物。
- [驯服与跟随](../tests/phase6_smoke.rs#L14063)检查乞食、骨头驯服、坐下、喂食治疗、重载和远距离传送。未愤怒的野狼每根骨头有三分之一概率驯服，成功时生命值和上限升至 40。距主人至少 10 格开始跟随，2 格内停止，达到 12 格尝试安全传送。[近战反击](../tests/phase6_smoke.rs#L14269)与[环境伤害恐慌](../tests/phase6_smoke.rs#L14236)分开处理。另测[避开羊驼](../tests/phase6_smoke.rs#L14129)、[幼狼继承主人](../tests/phase6_smoke.rs#L14165)和[扑击](../tests/phase6_smoke.rs#L14199)。
- [专服对照](../tests/phase6_smoke.rs#L14006)读取[固定场景](../tests/fixtures/ai/a6_wolf.json)，核对 100 刻后野狼身边的羊、骷髅和陆上幼龟受伤，坐下的家狼保持原位且身边的羊无伤。运行 `cargo test --locked --test phase6_smoke wolf`，设置 `ZCRAFT_PAPER_SERVER_JAR` 可重新采样。其余交互和目标切换仅做 Rust 回归。羊驼强度读取 `Strength`，缺省为 1，生成分布留到羊驼批次。未验证狼铠、项圈、甩水动画或真实客户端表现。

### A6 第五批　鹦鹉

- [Parrot.java](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/parrot/Parrot.java) 的 8 条目标注册已接入。[驯服与跟随](../tests/phase6_smoke.rs#L14400)检查种子驯服（每次十分之一概率、成功不坐下）、空手切换坐下、主人跟随与饼干致死；驯服后距主人 25 格开始跟随，1 格内停止。另测[空闲与恐慌](../tests/phase6_smoke.rs#L14477)：浮水、注视玩家、树木附近的巡飞与受击逃跑。
- [落肩与离肩](../tests/phase6_smoke.rs#L14334)检查落肩条件（在地面、与主碰撞箱重叠、未坐下、未拴绳、主人未骑乘且未飞行）、左右肩槽位与元数据 19/20 变种同步、玩家受伤或飞行、睡眠、摔落与溺水时释放并恢复原 UUID、主人、变种和生命值。[跟随其他物种](../tests/phase6_smoke.rs#L14455)排除同类，仅跟随附近其他生物。[模仿](../tests/phase6_smoke.rs#L14565)检查夜间靠近僵尸时播放对应模仿音效。
- [专服对照](../tests/phase6_smoke.rs#L14515)读取[固定场景](../tests/fixtures/ai/a6_parrot.json)，核对野鹦鹉 10 刻的下落高度，以及 100 刻后坐下家鹦鹉的位置、变种、主人与坐姿。运行 `cargo test --locked --test phase6_smoke a6_parrot`，设置 `ZCRAFT_PAPER_SERVER_JAR` 可重新采样。其余交互、落肩与模仿仅做 Rust 回归。未验证唱片机跳舞、饼干毒药效果、肩部挂载位置或真实客户端表现。

### A6 第六批　兔子

- [Rabbit.java](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/rabbit/Rabbit.java) 的 12 条目标和 3 条索敌注册已接入。[目标测试](../tests/phase6_smoke.rs#L14601)覆盖浮水、粉雪攀行、恐慌、繁殖、胡萝卜引诱、注视观察、randomStroll 与 `RabbitType`/`MoreCarrotTicks` 保存。[避敌与偷菜测试](../tests/phase6_smoke.rs#L14674)检查避开玩家 8 格、狼 10 格、怪物 4 格，以及在 `mobGriefing` 开启时啃食成熟胡萝卜、年龄减一、`MoreCarrotTicks=40` 并关闭时阻止。
- [杀手兔测试](../tests/phase6_smoke.rs#L14774)用 `RabbitType=99` 读取后启用近战、受击反击和对玩家、狼的索敌；未覆盖生物群系变种分布、跳跃动画细节与胡萝卜掉落随机。[专服样本](../tests/fixtures/ai/a6_equines.json)另核验兔子繁殖。

### A6 第七批　北极熊

- [PolarBear.java](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/polarbear/PolarBear.java) 的 7 条目标与 5 条索敌注册已接入。[空闲与幼熊跟随](../tests/phase6_smoke.rs#L14812)覆盖浮水、近战、恐慌、跟亲、漫游、注视与随机张望；[目标与近战](../tests/phase6_smoke.rs#L14852)检查成年熊索敌狐狸并造成近战伤害、幼熊不索敌狐狸、成年熊护幼时索敌玩家、受击反击和幼熊受击不索敌；原有[中立愤怒与通用愤怒](../tests/phase6_smoke.rs#L3428)用例继续覆盖愤怒索敌与重置。
- [护幼回归](../tests/phase6_smoke.rs#L16820)验证幼熊被蜘蛛攻击后成年熊接管目标并同步站立标志。[专服对照](../tests/phase6_smoke.rs#L16027)验证成年熊捕猎狐狸。生成群系与客户端警告动画未核验。

### A6 第八批　熊猫

- [Panda.java](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/panda/Panda.java) 的 15 条目标和 1 条索敌注册已接入。[基础测试](../tests/phase6_smoke.rs#L14939)覆盖浮水、环境伤害恐慌、繁殖、竹子引诱、担忧性格避玩家与怪物、激怒性格近战与受击反击和基因存档。[性格测试](../tests/phase6_smoke.rs#L15055)检查竹子坐下进食至吃完、懒熊猫躺倒、虚弱幼崽喷嚏 20 刻后结束、顽皮熊猫翻滚 32 刻结束、幼崽跟随及基因读写。
- [补充行为测试](../tests/phase6_smoke.rs#L15166)覆盖无竹子时繁殖失败计数与 `cant_breed` 提示、成年熊猫从地面拾取竹子、担忧性格的 `worried_ambient` 音效、喷嚏结束时的 `1/700` 史莱姆球礼物与周边成年熊猫跳跃，以及懒熊猫移速降低；[专服对照](../tests/phase6_smoke.rs#L15344)读取[固定场景](../tests/fixtures/ai/a6_panda.json)，核对 100 刻后两只冻结熊猫的位置与 `MainGene`/`HiddenGene` 字符串。运行 `cargo test --locked --test phase6_smoke a6_panda`，设置 `ZCRAFT_PAPER_SERVER_JAR` 可重新采样。未覆盖繁殖失败时注视最近玩家、喷嚏粒子与真实客户端表现。

### A6 第九批　炽足兽

- [Strider.java](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Strider.java) 的 9 条注册包括[寻熔岩](../tests/phase6_smoke.rs#L15456)及[恐慌、繁殖、引诱、跟亲、漫步、注视玩家、随机环顾和注视同类](../tests/phase6_smoke.rs#L15489)。[骑乘测试](../tests/phase6_smoke.rs#L15574)检查幼体拒绝鞍具、成年装备与重载、上鞍后骑乘和诡异菌钓竿连续使用只扣一次耐久。[加速曲线测试](../src/server/level/strider_ai.rs#L141)检查峰值倍率和结束刻。
- [专服对照](../tests/phase6_smoke.rs#L15406)使用[快照](../tests/fixtures/ai/a6_strider.json)核对温暖和寒冷时的移动速度属性 0.175 和 0.1155、单层熔岩上的脚部高度 79.5、从岸上向熔岩移动时第 40 至 80 刻的位移 1.1754 格，以及第 240 刻的浮起与回暖状态。运行 `cargo test --locked --lib --test phase6_smoke strider`。尚未核对首次入熔岩的精确刻数、流动熔岩中的轨迹、自然生成的骑手组合与真实客户端骑乘同步。

### A6 第十批　狐狸

- [Fox.java](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/fox/Fox.java) 的 28 行注册已关联回归。[捕猎](../tests/phase6_smoke.rs#L16350)覆盖追踪、潜行、扑击和近战，[幼龟与跳跃](../tests/phase6_smoke.rs#L16992)覆盖两种变种。移除目标的位图扩为 32 位，支持狐狸的 21 条行为注册。
- [繁殖与信任](../tests/phase6_smoke.rs#L15777)覆盖甜浆果、发光浆果、喂食者 UUID 在存档重载后的保留、幼狐跟亲和信任元数据。双亲由同一人喂食时幼狐只信任一人，两名喂食者各占一个槽位。[避敌](../tests/phase6_smoke.rs#L15869)覆盖站立与潜行玩家、野狼与驯服的狼、北极熊。[移动](../tests/phase6_smoke.rs#L15985)覆盖浮水、爬出细雪、受击恐慌、注视玩家和漫步。
- [睡眠](../tests/phase6_smoke.rs#L15929)覆盖受惊醒来、移除目标时清理姿态、夜晚不入睡。[专服对照](../tests/phase6_smoke.rs#L15678)使用[快照](../tests/fixtures/ai/a6_fox.json)核对雪狐繁殖与冷却、读入三个信任 UUID 时保留首尾两项，以及白天封闭泥土屋中狐狸保持清醒、换成荧石顶后入睡、附近出现鸡后醒来。运行 `cargo test --locked --test phase6_smoke a6_fox`。
- [采食](../tests/phase6_smoke.rs#L16386)验证采摘成熟浆果和拾取物品。[村庄与观察](../tests/phase6_smoke.rs#L16777)、[扑雪与避晒](../tests/phase6_smoke.rs#L17025)和[保护信任对象](../tests/phase6_smoke.rs#L16653)覆盖独立分支。扑雪测试固定落点，未比较随机弹道分布。

### A6 第十一批　马类与羊驼

- [坐骑行为](../src/server/level/mob_ai/equine.rs)接入马、驴、骡、骷髅马、僵尸马、羊驼及行商羊驼。[驯服与骑乘](../tests/phase6_smoke.rs#L16104)验证喂食增加驯服度、保存主人和鞍具、方向与蓄力跳跃、下马及陷阱生成四组骑手。[生存期](../tests/phase6_smoke.rs#L16709)验证负箱标志、上下马和到期清理。箱子物品菜单、随机属性遗传和陷阱骑手附魔未比对。
- [商队与投射物](../tests/phase6_smoke.rs#L16298)验证加入和断链、野狼、僵尸及灾厄村民索敌、唾沫命中扣 1 点生命。[保护商人](../tests/phase6_smoke.rs#L16653)用拴绳 UUID 恢复关联。[反击与繁殖限制](../tests/phase6_smoke.rs#L17080)验证羊驼反击和骡、亡灵马不繁殖。[混合繁殖](../tests/phase6_smoke.rs#L17156)验证普通羊驼和行商羊驼只产一只幼崽及其力量范围。
- [专服场景](../tests/phase6_smoke.rs#L16027)按[快照](../tests/fixtures/ai/a6_equines.json)核对 100 刻后马驴杂交、亲代冷却、羊驼及兔子繁殖、驯服度、骷髅马计时与北极熊捕猎。骑手输入和商队在 Rust 场景验证。

### A6 第十二批　蜜蜂

- [蜜蜂行为](../src/server/level/mob_ai/bee.rs)接入花源、授粉、巢址、返巢和作物生长。[授粉到入巢](../tests/phase6_smoke.rs#L16585)及[满巢与拆巢](../tests/phase6_smoke.rs#L17114)检查巢内容量与释放。区块 NBT 保留蜜蜂和停留计时，已加载蜂巢每刻更新。出口受阻时按 Paper 默认设置将重试计数重置为最短停留时间的一半，实际停留时间继续累计。
- [专服对照](../tests/phase6_smoke.rs#L16460)使用[快照](../tests/fixtures/ai/a6_bee.json)检查入巢、等待时保留花蜜、冷却及繁殖。自由飞行的等待蜜蜂曾在 100 世界刻后分别余 109 和 100 刻，固定在独立蜂巢入口后按 100 刻精确断言。Rust 另验存档恢复、阻塞出口、疏通后离巢和蜂蜜等级。
- [蜇刺](../tests/phase6_smoke.rs#L16619)检查普通难度中毒、清除愤怒、已蜇刺状态重载和死亡。[其余目标](../tests/phase6_smoke.rs#L16858)覆盖被移除的巢与花、回访、引诱、跟亲、游荡、浮水及作物催熟。

### A7 第一批　河豚

- 河豚的 4 条目标注册已关联测试。优先级依次为恐慌 0、膨胀 1、避开玩家 2、随机游泳 4。膨胀不占用移动控制。[水中移动](../tests/phase6_smoke.rs#L17245)检查水中寻路、避让抢占游泳、恐慌抢占避让。随机选点分布和逐刻游速尚未对照。
- [Paper 专服场景](../tests/phase6_smoke.rs#L17186)用石墙隔开河豚和两格外的猪，第 44 刻采样后移走猪。[12 个采样点](../tests/fixtures/ai/a7_pufferfish.json)中第 1 刻未膨胀，第 41 刻半膨胀，第 42 刻完全膨胀，第 108 刻回到半膨胀，第 148 刻恢复原状。设置 `ZCRAFT_PAPER_SERVER_JAR` 后运行 `cargo test --locked --test phase6_smoke a7_pufferfish_matches_dedicated_paper` 可复测。
- [威胁与毒刺](../tests/phase6_smoke.rs#L17301)检查鳕鱼豁免、距离、动态移除膨胀目标和禁用 AI 的满膨胀河豚读档后仍可刺伤生物。[玩家接触](../tests/physics_fluid_p3.rs#L1189)检查伤害被免疫时不施毒。运行 `cargo test --locked --test phase6_smoke --test physics_fluid_p3 pufferfish`。

### A7 第二批　鳕鱼、鲑鱼和热带鱼

- 三种鱼各有 4 条目标注册。共用[游泳、避让和恐慌测试](../tests/phase6_smoke.rs#L17348)，[跟随首领](../src/server/level/mob_ai/school.rs)不占用移动控制。首领搜索使用鱼群空间索引，按物种、维度、距离和空位过滤。运行时的首领关系不写入存档或桶。
- [临时 Paper 插件](../tools/PaperSchoolProbe.java)读取每条鱼的群体上限、当前群体大小和跟随状态。[专服对照](../tests/phase6_smoke.rs#L17371)按[快照](../tests/fixtures/ai/a7_schools.json)检查第 100 刻独游、第 240 刻各自三条成群、移除首领后第 480 刻各自两条重新结群。设置 `ZCRAFT_PAPER_SERVER_JAR` 后运行 `cargo test --locked --test phase6_smoke a7_schools_matches_dedicated_paper` 可重新采样。
- [容量与动态移除](../tests/phase6_smoke.rs#L17474)验证鳕鱼与热带鱼上限 8、鲑鱼上限 5，跟随目标移除后释放空位。[小型鲑鱼狭道](../tests/phase6_smoke.rs#L17428)验证沿一格宽水道跟进、超出 11 格后脱离。[体型对照](../tests/phase6_smoke.rs#L17518)在两个水池间设置一格宽通道，小型和中型鲑鱼能跟过去，宽 1.05 格的大型鲑鱼留在原侧。[热带鱼装桶放生](../tests/physics_fluid_p3.rs#L1629)验证原群体释放空位、放生标志和重新结群。
- 四种鱼接入水中转向、速度插值、浮力和阻力。运行 `cargo test --locked --lib --test phase6_smoke --test physics_fluid_p3 -- a7_ pufferfish goal_manifest`。狭道、装桶和移动控制使用 Rust 回归。未验证自然生成时的整群初始化、逐刻速度及随机分布。

### A7 第三批　鱿鱼、发光鱿鱼和海豚

- A7 已覆盖 7/15 种。本批新增 19 条目标注册验证。两种鱿鱼各 2 条，海豚 15 条。[海洋生物逻辑](../src/server/level/mob_ai/marine.rs)处理鱿鱼游动、受击逃逸和喷墨，以及海豚换气、找水、跟游、寻宝、拾物与抛物等行为。
- [专服对照](../tests/phase6_smoke.rs#L17594)在第 1、50、99、100 刻检查鱿鱼生命值、发光鱿鱼暗淡倒计时、海豚水下空气和水中、离水湿度。[快照](../tests/fixtures/ai/a7_marine.json)由 `tools/paper_a4.py --marine` 采集。设置 `ZCRAFT_PAPER_SERVER_JAR` 后运行 `cargo test --locked --test phase6_smoke a7_marine_matches_dedicated_paper` 可重采。
- [鱿鱼回归](../tests/phase6_smoke.rs#L17671)检查逃逸位移、脱离范围、喷墨次数和暗淡计时读档。[海豚回归](../tests/phase6_smoke.rs#L17729)检查上浮换气、干燥伤害、喂鱼后游向沉船、海豚的恩惠、物品数量与拾取延迟、跃水、避让守卫者、反击和跟随骑手。运行 `cargo test --locked --test phase6_smoke -- a7_squid a7_dolphin a7_marine`。
- 寻宝只检索周围 50 区块范围内已加载的结构起点。跟随船和鹦鹉螺使用模拟骑手输入。随机动作、逐刻移动轨迹和真实客户端表现尚未做专服对照。

### A7 第四批　守卫者、远古守卫者和海龟

- A7 已覆盖 10/15 种。本批核对 23 条 Paper 注册，移除 3 条通用占位注册。两种[守卫者](../src/server/level/mob_ai/guardian.rs)在 3 格外的玩家、鱿鱼、发光鱿鱼和美西螈中选敌。光束预热 10 刻，普通种再充能 80 刻，远古种再充能 60 刻。两者都会因遮挡中断，只有远古种能对贴近的目标继续充能。
- [光束专服对照](../tests/phase6_smoke.rs#L18138)检查普通难度下两只鱿鱼在第 65 刻均有 10 点生命，第 130 刻分别剩 4 和 2 点。[其他回归](../tests/phase6_smoke.rs#L17994)覆盖目标选择、事件、充能中断、闲游与返家、反伤和远古守卫者的挖掘疲劳。
- [海龟](../src/server/level/mob_ai/turtle.rs)由海草引诱和繁殖。配对后其中一只携卵，保存出生地和携卵状态。回到出生地附近后寻找沙地，产下 1–4 枚蛋。幼龟成年掉落海龟鳞甲。[产卵专服场景](../tests/phase6_smoke.rs#L18235)将 Paper 母龟的基础移动速度设为零，检查第 200 刻仍携卵、第 201 刻出现龟蛋，同时验证年龄 −2 的幼龟在第 2 刻成年。[自由移动测试](../tests/phase6_smoke.rs#L18330)另测返乡、找水、恐慌和游动。
- 运行 `cargo test --locked --test phase6_smoke -- guardian turtle`。设置 `ZCRAFT_PAPER_SERVER_JAR` 可重采[守卫者](../tests/fixtures/ai/a7_guardians.json)与[海龟](../tests/fixtures/ai/a7_turtles.json)快照。专服未对照随机路线、逐刻转向、带护甲目标的伤害或真实客户端显示。海龟远行使用分段水路导航，未验证跨未加载区块的长距离迁徙。

### A7 第五批　蝌蚪和青蛙

- A7 已覆盖 12/15 种。清单分别验证蝌蚪继承的 3 条鱼类目标和两种生物的 `makeBrain`，删除两条通用闲逛占位。注册测试检查 `MobBrain` 能否实际创建，行为验收由下列场景覆盖。
- [蝌蚪](../tests/phase6_smoke.rs#L18404)保留恐慌、避开玩家和游动目标，同时运行 CORE 和 IDLE，感知黏液球与攻击者。已有[喂食和锁龄](../tests/physics_fluid_p3.rs#L1383)及[放生后变形](../tests/physics_fluid_p3.rs#L1051)覆盖年龄、名称和持久化。
- [专服对照](../tests/phase6_smoke.rs#L18442)从年龄 23998 开始，第 1 刻仍为蝌蚪，第 2 刻变为持久化青蛙。另一组成年青蛙在第 50 刻仍未完成配对，第 150 刻已完成。[快照](../tests/fixtures/ai/a7_frogs.json)由 `tools/paper_a4.py --frogs` 采集。Paper 直接设置繁殖状态，ZCraft 通过玩家喂食触发。Rust 另查双亲冷却、单只携卵和新青蛙的长跳冷却。
- [蛙卵测试](../tests/phase6_smoke.rs#L18536)检查岸边产卵、水源消失后移除、定时孵化 2–5 只持久化蝌蚪和防止重复孵化。通过推进服务器时钟验证时间边界。运行 `cargo test --locked --test phase6_smoke --test physics_fluid_p3 -- frog tadpole`。设置 `ZCRAFT_PAPER_SERVER_JAR` 可重采专服快照。孵化、逐刻游动、配对路线和长跳轨迹未做实时专服对照。

### A7 第六批　美西螈、鹦鹉螺和僵尸鹦鹉螺

- A7 已覆盖 15/15 种，清单的 66/66 条注册均关联回归。本批接入 3 个 Brain，移除 5 条通用占位注册，包括僵尸鹦鹉螺无条件追击玩家的目标。注册及下列固定场景已覆盖，完整行为验收仍按 A11 跟踪。
- [美西螈](../src/server/level/brain_ai.rs#L151)按装死、战斗、空闲的优先级切换活动，感知 8 格内的水中猎物，退出战斗后保留 2400 刻捕猎冷却。回归检查[装死与再生](../tests/physics_fluid_p3.rs#L1215)、[助攻](../tests/physics_fluid_p3.rs#L1461)、[入桶与放生](../tests/physics_fluid_p3.rs#L946)、[幼体跟随](../tests/phase6_smoke.rs#L18829)和[配对延迟、归还水桶与繁殖冷却](../tests/physics_fluid_p3.rs#L1086)。
- [两种鹦鹉螺](../src/server/level/mob_ai/nautilus.rs)共享 400 刻仇恨和 80 刻冲锋冷却。[反击与中止](../tests/phase6_smoke.rs#L18783)检查野生成年个体受击后冲锋、诱食中断和驯服后的目标清理。[水下骑乘](../tests/phase6_smoke.rs#L18676)覆盖河豚桶驯服、装鞍、重载、潜游、冲刺冷却、氧气保持和下马后效果到期。[普通种繁殖](../tests/phase6_smoke.rs#L18858)检查幼体继承主人。两项繁殖测试固定亲本位置。
- [Paper 专服对照](../tests/phase6_smoke.rs#L18587)将每种生物与无 AI 鱿鱼分别放在单格水室，双方关闭水生激活距离限制。第 1 刻均未命中，第 45 刻仅美西螈已造成伤害，此时让鱿鱼攻击两种鹦鹉螺，第 65 刻其各自的鱿鱼生命值均从 10 降到 7。传感器初相位随机，[快照](../tests/fixtures/ai/a7_hunters.json)只比较美西螈是否已命中。运行 `cargo test --locked --test phase6_smoke --test physics_fluid_p3 -- a7_ axolotl`，设置 `ZCRAFT_PAPER_SERVER_JAR` 可重采。水下骑乘仅验证服务端输入和状态，真实客户端、多人抢乘、自由游动轨迹及随机捕猎分布尚未对照。

### A8 第一批　烈焰人、恶魂和僵尸猪灵

- [烈焰人与恶魂](../src/server/level/mob_ai/nether_fire.rs)分开计算蓄力、攻击、冷却和视线丢失。烈焰人另有近战、升高和限制区域，恶魂按飞行方向或近处目标转头。[实测快照](../tests/fixtures/ai/a8_fire.json)中，恶魂第 20、80 刻发射，烈焰人第 61、67、73 刻发射。[Paper 插件](../tools/PaperFireProbe.java)指定静止铁傀儡为目标，记录发射后取消弹体。[Rust 回归](../tests/phase6_smoke.rs#L18914)固定发射者位置，按攻击目标运行刻核对发射事件，另查恶魂预警。未对照弹道、命中或飞行轨迹。
- [僵尸猪灵](../tests/phase6_smoke.rs#L19001)接入长矛和近战切换、愤怒加速及视线内周期呼援，沿用中立生物仇恨、原谅和群体激怒回归。仅做 Rust 行为回归，未实测专服传播边界。

### A8 第二批　犰狳

- A8 已覆盖 4/15 种，22 条注册已关联回归。
- [犰狳 Brain](../src/server/level/brain_ai/armadillo.rs)感知亡灵、攻击者、疾跑或乘坐载具的玩家，保留 80 刻危险记忆。尸壳第 45 刻移走，[Paper 快照](../tests/fixtures/ai/a8_armadillo.json)和 [Rust 回归](../tests/phase6_smoke.rs#L19109)在第 45、105、135 刻依次记录蜷缩、展开中和空闲。[交互回归](../tests/phase6_smoke.rs#L19042)另查再次受惊、蜷缩减伤、刷取、耐久和掉落。未逐刻比对随机探头、繁殖、寻路或客户端动画。
- 运行 `cargo test --locked --test phase6_smoke -- a8_` 可重放本批和上批快照。设置 `ZCRAFT_PAPER_SERVER_JAR` 可重采专服场景。

### A8 第三批　山羊

- A8 已覆盖 5/15 种，23 条注册已关联回归。剩余嗅探兽、悦灵、铜傀儡、骆驼、尸骆驼、快乐恶魂、猪灵、猪灵蛮兵、疣猪兽和僵尸疣猪兽。
- [山羊 Brain](../src/server/level/brain_ai/goat.rs)选择 4–7 格直线跑道，在起点准备 20 刻。准备期间目标换格会重新选路，目标消失会停止准备。冲出后按既定方向检查接触和折角方块。[碰撞回归](../tests/phase6_smoke.rs#L19155)在 7 格平地上使用静止牛，[Paper 专服](../tests/fixtures/ai/a8_goat.json)第 20、100 刻生命值分别为 10 和 8。设置 `ZCRAFT_PAPER_SERVER_JAR` 可重采。
- Rust 另查[长跳与落地冷却](../tests/phase6_smoke.rs#L19244)、[山羊与犰狳成长及繁殖冷却](../tests/phase6_smoke.rs#L19319)。山羊长跳优先排除步行可达的落点，按 65°、70°、75°、80° 试算弹道并检查碰撞，准备 40 刻后起跳。回归覆盖跨沟、平地和低顶遮挡。冲撞途中导航提前结束时继续追踪已锁定的冲撞终点。未实测专服逐刻轨迹、复杂地形跑道选择、持盾击退或号角音色。折角当前掉落基础山羊角物品。

### A8 第四批　嗅探兽、悦灵与铜傀儡

- A8 已覆盖 8/15 种，26 条注册已关联回归。剩余骆驼、尸骆驼、快乐恶魂、猪灵、猪灵蛮兵、疣猪兽和僵尸疣猪兽。
- [嗅探兽 Brain](../src/server/level/brain_ai/sniffer.rs)接入嗅探选点、120 刻挖掘与受击/状态中断、9600 刻冷却和已探索方块记忆持久化，繁殖产出嗅探兽蛋。[挖掘与中断回归](../tests/phase6_smoke.rs#L19349)。
- [悦灵 Brain](../src/server/level/brain_ai/allay.rs)接入主手样本匹配拾取、600 刻音符盒记忆、在范围内每刻向音符盒或喜爱玩家投递一件物品、唱片机跳舞与紫水晶碎片复制（6000 刻冷却）。[递送](../tests/phase6_smoke.rs#L19422)与[复制回归](../tests/phase6_smoke.rs#L19509)。
- [铜傀儡 Brain](../src/server/level/brain_ai/copper.rs)接入铜箱取物（单次最多 16 个）、空箱或同类物品普通箱/陷阱箱分类存入、60 刻交互与箱盖广播、箱盖阻挡和视线检查、目标箱被移除后的冷却回退、空手取物、蜂蜡涂蜡与斧头除锈/刮蜡，以及完全氧化后概率化为氧化铜傀儡雕像。[分拣](../tests/phase6_smoke.rs#L19604)与[交互/氧化回归](../tests/phase6_smoke.rs#L19658)。
- [三物种专服快照](../tests/fixtures/ai/a8_helpers.json)与[回归](../tests/phase6_smoke.rs#L19734)在第 1、50、230 刻同时核对嗅探兽产蛋、悦灵投递苹果与复制冷却归零、铜傀儡氧化为暴露状态并将 16 个苹果从铜箱搬入普通箱。两个箱子紧邻傀儡两侧，用玻璃限制冷却期的随机走动。第 230 刻位于首次搬运完成与第二次取物之间，避开出生冷却 60–99 刻造成的采样波动。设置 `ZCRAFT_PAPER_SERVER_JAR` 可重采。未覆盖逐刻移动轨迹、铜傀儡剪天线的花朵掉落或真实客户端动画。

### A8 第五批　骆驼、尸骆驼与快乐恶魂

- [骆驼与尸骆驼 Brain](../src/server/level/brain_ai/camel.rs)接入 `LastPoseTick` 坐起/起身过渡（40/52 刻）、遇水或受击瞬时起身、55 刻冲刺冷却、1.5 格迈步高度、多乘客 `MobMount` 双座晋升与乘客免互推，以及尸骆驼受怪物骑手控制、禁拴绳与卸载清理。[骆驼坐起、冲刺与双乘客回归](../tests/phase6_smoke.rs#L19849)、[尸骆驼骑手与卸载回归](../tests/phase6_smoke.rs#L20003)。[专服快照](../tests/fixtures/ai/a8_camels.json)与[回归](../tests/phase6_smoke.rs#L20116)在第 1、10、150 刻核对遇水起身、受击瞬起与繁殖产崽。未调用的 `AbstractHorse.addBehaviourGoals` 在清单中标为 `absent`。
- [快乐恶魂](../src/server/level/brain_ai/happy_ghast.rs)实现幼体 Brain（`HappyGhastAi`）与成体三目标（`Float`、`TemptFood`、`GhastFloat`）在成长边界上的动态切换，接入挽具穿戴/剪下、4 乘客飞行操控、`still_timeout`（加载 60 刻宽限、站立顶面检测、下马静止与 90° 朝向对齐）、归家半径（64/32 格）以及主世界云层高度 `[192, 196]` 持续回血。[成长切换回归](../tests/phase6_smoke.rs#L20207)、[挽具四乘客与停留回归](../tests/phase6_smoke.rs#L20292)。[专服快照](../tests/fixtures/ai/a8_happy_ghast.json)与[回归](../tests/phase6_smoke.rs#L20387)在第 1、2、25、45、65、75 刻核对幼体成年、`still_timeout` 递减归零与云层回血。未覆盖真实客户端视角插值与多骑手同步渲染。

### A8 第六批　猪灵、猪灵蛮兵、疣猪兽与僵尸疣猪兽（A8 结项 15/15）

- A8 已接入 15/15 种生物。清单中 36 条为 `pass`，另有 6 条骆驼与尸骆驼未调用的继承目标为 `absent`。全部 42 条均已关联回归并通过 `check_ai_parity.py` 校验。
- [猪灵与猪灵蛮兵 Brain](../src/server/level/brain_ai/piglin.rs)接入 `PiglinSpecificSensor` / `PiglinBruteSpecificSensor`、金甲中立与金甲例外、开箱/破坏 `#minecraft:guarded_by_piglins` 激怒及 Paper 世界配置 `piglins_guard_chests`（默认 `true`）、119 刻副手端详与 `piglin_bartering` 掉落、地上金制品拾取、弩/近战战斗、狩猎疣猪兽、躲避僵尸化同类与灵魂火排斥物、猪灵蛮兵归家守卫与群体仇恨广播，以及主世界 >300 刻转化为僵尸猪灵并附带 200 刻反胃。[猪灵回归](../tests/phase6_smoke.rs#L20443)、[猪灵蛮兵回归](../tests/phase6_smoke.rs#L20557)、[开门追击](../tests/phase6_smoke.rs#L405)、[金甲与交互](../tests/phase6_smoke.rs#L1266)。[专服快照](../tests/fixtures/ai/a8_piglins.json)与[回归](../tests/phase6_smoke.rs#L20648)在第 1、10、90、180 刻核对双族转化、地上金锭易物与蛮兵主动攻击凋灵骷髅。
- [疣猪兽与僵尸疣猪兽 Brain](../src/server/level/brain_ai/hoglin.rs)接入 `HoglinSpecificSensor`、8×4×8 `#minecraft:hoglin_repellents` 排斥与 200 刻温顺（阻止绯红菌繁殖）、成体远离成年猪灵、幼体跟随与受击逃跑、受击群体呼援与人少退避（100–400 刻）、`HoglinBase` 抛飞击退与攻击事件广播、主世界 >300 刻转化为僵尸疣猪兽（保留 `IsBaby` 与 200 刻反胃），以及僵尸疣猪兽无差别攻击但排除苦力怕与同类僵尸疣猪兽。[疣猪兽回归](../tests/phase6_smoke.rs#L20724)、[僵尸疣猪兽回归](../tests/phase6_smoke.rs#L20938)。[专服快照](../tests/fixtures/ai/a8_hoglins.json)与[回归](../tests/phase6_smoke.rs#L20992)在第 1、10、90 刻核对主世界转化、诡异菌驱离与僵尸疣猪兽仅攻击牛而忽略苦力怕和同类。未覆盖猪灵庆功跳舞概率分布、持盾格挡抛飞与客户端动画。
- [幼年猪灵拾取回归](../tests/phase6_smoke.rs#L21071)检查拾取延迟与端详后主手保留金锭。[易物组件测试](../src/server/level/brain_ai/piglin.rs)检查灵魂疾行附魔书和铁靴、抗火药水、喷溅抗火药水及水瓶。[铜箱阻挡回归](../tests/phase6_smoke.rs#L21096)覆盖开始前和搬运途中封住箱盖。这些边界场景使用 Rust 测试。

### A4–A10　逐族接入

| 批次 | 数量 | 该批必须交付的共用机制与联动 |
|---|---:|---|
| A4 农场与基础敌对 | 8 | 浮水、恐慌、引诱、繁殖、跟亲、注视、漫步、避敌、近战与弓。用 Creeper 的两条优先级 3 避让验证同类实例，用 AbstractSkeleton.reassessWeaponGoal 验证换装。 |
| A5 战斗变体 | 18 | 特殊攻击、投射物与效果、昼夜、转化、攀爬、跳跃分裂、瞬移、飞行和方块交互。验证 Giant 无目标时的负例。 |
| A6 动物与坐骑 | 18 | 主人关系、信任、坐下、守护、群体、巢穴、驯服、繁殖、骑手输入与商队。 |
| A7 水生及两栖 | 15 | 群游、换气、捕猎、产卵、成长、装死、入桶和放生、光束与水下骑乘。复验已有水生逻辑。 |
| A8 专用 Brain 与下界 | 15 | 嗅探、冲撞、递送、容器访问、成长切换、群体战逃、交易、愤怒传播、维度转化与空中攻击。 |
| A9 村庄与袭击 | 10 | POI 索引和占用释放、日程、工作补货、流言、繁殖、防卫、巡逻、袭击波次、施法和召唤。回测 A5 女巫与 A6 行商羊驼。 |
| A10 特殊感知与 Boss | 6 | 振动和遮挡、注视、风弹、附着、凋灵多头和龙的全部阶段。验证战斗控制器、死亡、重载及重召。 |

### A11　全量验收与退出条件

- [ ] **行为覆盖**。逐种表从待核或部分回归 → 已映射 → Rust 回归通过 → Paper 对照通过。每种核对进入、持续、抢占或中止、恢复、卸载重载及相关变体。每个可达分支关联场景。无专用行为的负例也要通过。删除已替代的旧分支，检查同刻双重执行。
- [ ] **差异判定**。对齐实体别名和调度奇偶，逐刻比较目标、阶段、记忆、事件顺序、伤害、方块和物品结果。离散量精确一致，连续量按场景预先声明误差与理由。随机行为优先注入相同抽样序列，另用多种子检验概率、等待时间和分布，预先登记样本量、统计标准与失败种子。只看最终位置不能通过。
- [ ] **端到端**。临时 Paper 与 zcraft 重放相同场景，覆盖多人争夺目标、创造与旁观、和平难度、游戏规则、维度切换、重启。真实客户端验证动画、姿态、声音、装备、骑乘和迟加入同步。分别记录单测、专服差分和客户端证据。
- [ ] **性能与回归**。A0 先录同机同负载基线，按空闲、战斗、村庄、混合多维度复测 MSPT P50/P95/P99、内存、寻路次数、最长等待与 TPS。记录硬件、实体密度、预热和采样时长，分开报告模拟与 TCP。目标负载下保持 20 TPS，处理饥饿和未解释退化。每批运行相关测试，合并前全量 cargo test、cargo fmt --all -- --check、cargo clippy --all-targets -- -D warnings。
- [ ] **结项**。重新扫描 Paper，核对 90 行和全部行为清单。缺失依赖、未验证分支、跳过的必要测试或未解决差异均保持开放。将最终报告和可复现命令链接回本页。
