# Paper 26.3 生物 AI 逐种验收表

对应[实施计划](AI_PARITY_PLAN.md)。以 Paper `98df9e0251` 的 EntityTypes 注册字段和 Java 继承链为基线，每个 Mob 只归一批。类链接指向本地 Paper 展开源码。★ 表示该类或其 Mob 父类定义了专用 makeBrain，仍需检查运行时条件。Rust 列记录建模入口，枚举指 MobKind 独立分支，通用指 Generic 刷怪蛋路径。两者均可能另有专用逻辑。

[基础跟随范围](../tests/fixtures/ai/follow_ranges.txt) 已由 Paper 属性表导出，包含全部 90 种。属性值通过不代表该物种行为通过。场景仅列首批高风险检查项。每行还须按计划核完全部继承、动态注册及专用分支。完成时把「待核」改成带证据链接的状态。

## A4

八种生物共用[漫步](../tests/phase6_smoke.rs#L6551)、[注视](../tests/phase6_smoke.rs#L5644)和[专服固定场景](../tests/phase6_smoke.rs#L6375)。五种农场动物另有[恐慌寻路](../tests/phase6_smoke.rs#L6958)和[跟亲与繁殖专服对照](../tests/phase6_smoke.rs#L6810)。77/77 条注册均通过固定场景回归。物种整体验收仍在进行。

| 注册名 | Paper 类 | Rust | 重点验收场景 | 进度 |
|---|---|---|---|---|
| `cow` | [Cow](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/cow/Cow.java) | 枚举 | 小麦引诱、受惊抢占、恢复跟随和繁殖 | [浮水](../tests/phase6_smoke.rs#L5309)、[跟亲](../tests/phase6_smoke.rs#L5523)、[引诱与恐慌](../tests/phase6_smoke.rs#L6473)、[让位](../tests/phase6_smoke.rs#L5475)、[繁殖](../tests/phase6_smoke.rs#L2781) |
| `pig` | [Pig](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/pig/Pig.java) | 枚举 | 胡萝卜引诱与骑手控制权交接 | [浮水](../tests/phase6_smoke.rs#L5309)、[跟亲](../tests/phase6_smoke.rs#L5523)、[引诱与恐慌](../tests/phase6_smoke.rs#L6473)、[骑手](../tests/phase6_smoke.rs#L2194)、[双引诱](../tests/phase6_smoke.rs#L2724) |
| `chicken` | [Chicken](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/chicken/Chicken.java) | 枚举 | 种子引诱、幼体跟随、落地后继续寻路 | [浮水](../tests/phase6_smoke.rs#L5309)、[跟亲](../tests/phase6_smoke.rs#L5523)、[引诱与恐慌](../tests/phase6_smoke.rs#L6473) |
| `sheep` | [Sheep](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/sheep/Sheep.java) | 枚举 | 啃草计时、剪毛后长毛、禁止破坏方块 | [浮水](../tests/phase6_smoke.rs#L5309)、[跟亲](../tests/phase6_smoke.rs#L5523)、[引诱与恐慌](../tests/phase6_smoke.rs#L6473)、[啃草](../tests/phase6_smoke.rs#L5706) |
| `mooshroom` | [MushroomCow](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/cow/MushroomCow.java) | 通用 | 继承牛的目标，剪毛转换后清理目标 | [浮水](../tests/phase6_smoke.rs#L5309)、[跟亲](../tests/phase6_smoke.rs#L5523)、[引诱与恐慌](../tests/phase6_smoke.rs#L6473)、[剪毛转换](../tests/phase6_smoke.rs#L5419) |
| `creeper` | [Creeper](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Creeper.java) | 枚举 | 同时避猫和豹猫、遮挡后停止膨胀、点燃 | [避敌](../tests/phase6_smoke.rs#L2084)、[浮水](../tests/phase6_smoke.rs#L5309)、[点燃](../tests/phase6_smoke.rs#L6174)、[索敌与反击](../tests/phase6_smoke.rs#L8003) |
| `zombie` | [Zombie](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/zombie/Zombie.java) | 枚举 | 追村民与玩家、破门条件、转溺尸 | [选敌](../tests/phase6_smoke.rs#L729)、[破门](../tests/phase6_smoke.rs#L5909)、[海龟蛋](../tests/phase6_smoke.rs#L6023)、[长矛](../tests/phase6_smoke.rs#L6076)、[撤退](../tests/phase6_smoke.rs#L6773)、[村庄](../tests/phase6_smoke.rs#L6117)、[转化](../tests/phase6_smoke.rs#L6241)、[选敌与警戒](../tests/phase6_smoke.rs#L7804) |
| `skeleton` | [Skeleton](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/skeleton/Skeleton.java) | 枚举 | 换弓动态切换近战、侧移、避日 | [换装](../tests/phase6_smoke.rs#L870)、[避光与避狼](../tests/phase6_smoke.rs#L5832)、[防晒](../tests/phase6_smoke.rs#L6589)、[索敌与反击](../tests/phase6_smoke.rs#L8003) |

## A5

A5 共 18 种、174 行。172 条 Paper 注册中 167 条通过固定场景回归，女巫继承的 5 条袭击和巡逻目标留给 A9。另有硫磺立方怪自定义索敌 1 条通过，巨人 1 条无目标负例。

| 注册名 | Paper 类 | Rust | 重点验收场景 | 进度 |
|---|---|---|---|---|
| `husk` | [Husk](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/zombie/Husk.java) | 通用 | 近战饥饿与水下转化 | [目标与索敌](../tests/phase6_smoke.rs#L10807)、[饥饿与水下转化](../tests/phase6_smoke.rs#L10960)、[专服对照](../tests/phase6_smoke.rs#L11221) |
| `drowned` | [Drowned](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/zombie/Drowned.java) | 枚举 | 水陆切换、三叉戟与白天追击限制 | [三叉戟与白天规则](../tests/phase6_smoke.rs#L11382)、[入水上岸与空闲](../tests/phase6_smoke.rs#L11513)、[专服对照](../tests/phase6_smoke.rs#L11649) |
| `zombie_villager` | [ZombieVillager](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/zombie/ZombieVillager.java) | 枚举 | 治疗期间目标、转换后职业与仇恨清理 | [目标与索敌](../tests/phase6_smoke.rs#L10807)、[治疗与水下豁免](../tests/phase6_smoke.rs#L11058)、[专服对照](../tests/phase6_smoke.rs#L11221) |
| `giant` | [Giant](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Giant.java) | 枚举 | 召唤后核实无注册目标时的行为，禁止自动追人 | [无目标负例](../tests/phase6_smoke.rs#L1982)、[专服受击对照](../tests/phase6_smoke.rs#L8347) |
| `bogged` | [Bogged](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/skeleton/Bogged.java) | 通用 | 射毒箭、射击间隔和剪切状态 | [弓箭与换装](../tests/phase6_smoke.rs#L9891)、[日照与免疫](../tests/phase6_smoke.rs#L9999)、[索敌与剪菇](../tests/phase6_smoke.rs#L10145)、[专服对照](../tests/phase6_smoke.rs#L10272) |
| `stray` | [Stray](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/skeleton/Stray.java) | 通用 | 远程减速与近战切换 | [弓箭与换装](../tests/phase6_smoke.rs#L9891)、[日照与免疫](../tests/phase6_smoke.rs#L9999)、[索敌](../tests/phase6_smoke.rs#L10145)、[专服对照](../tests/phase6_smoke.rs#L10272) |
| `parched` | [Parched](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/skeleton/Parched.java) | 通用 | 箭矢效果、射击节奏与日照 | [弓箭与换装](../tests/phase6_smoke.rs#L9891)、[日照与免疫](../tests/phase6_smoke.rs#L9999)、[索敌](../tests/phase6_smoke.rs#L10145)、[专服对照](../tests/phase6_smoke.rs#L10272) |
| `wither_skeleton` | [WitherSkeleton](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/skeleton/WitherSkeleton.java) | 枚举 | 石剑凋零、敌对目标优先级 | [弓箭与换装](../tests/phase6_smoke.rs#L9891)、[日照与免疫](../tests/phase6_smoke.rs#L9999)、[索敌](../tests/phase6_smoke.rs#L10145)、[专服对照](../tests/phase6_smoke.rs#L10272) |
| `spider` | [Spider](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/spider/Spider.java) | 枚举 | 亮度影响索敌与脱战、攀墙扑击 | [昼夜与脱战](../tests/phase6_smoke.rs#L9361)、[扑击](../tests/phase6_smoke.rs#L9459)、[避犰狳](../tests/phase6_smoke.rs#L9572)、[爬墙与蛛网](../tests/phase6_smoke.rs#L9612)、[专服对照](../tests/phase6_smoke.rs#L9734) |
| `cave_spider` | [CaveSpider](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/spider/CaveSpider.java) | 通用 | 继承蜘蛛行为、难度影响中毒 | [昼夜与脱战](../tests/phase6_smoke.rs#L9361)、[扑击](../tests/phase6_smoke.rs#L9459)、[中毒与免疫](../tests/phase6_smoke.rs#L9504)、[避犰狳](../tests/phase6_smoke.rs#L9572)、[爬墙与蛛网](../tests/phase6_smoke.rs#L9612)、[专服对照](../tests/phase6_smoke.rs#L9734) |
| `silverfish` | [Silverfish](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Silverfish.java) | 通用 | 钻入方块、受伤唤醒同类 | [战斗与跳跃](../tests/phase6_smoke.rs#L10396)、[钻入与漫步](../tests/phase6_smoke.rs#L10461)、[唤醒与挖掘](../tests/phase6_smoke.rs#L10543)、[专服对照](../tests/phase6_smoke.rs#L10698) |
| `endermite` | [Endermite](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Endermite.java) | 枚举 | 寻敌、脱战与寿命 | [战斗](../tests/phase6_smoke.rs#L8239)、[浮水与细雪](../tests/phase6_smoke.rs#L8276)、[空闲](../tests/phase6_smoke.rs#L8314)、[读档](../tests/phase6_smoke.rs#L8203)、[专服寿命对照](../tests/phase6_smoke.rs#L8347) |
| `enderman` | [Enderman](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Enderman.java) | 枚举 | 对视索敌与冻结、南瓜头伪装、携带/放置方块、末影螨索敌、受水与箭矢瞬移 | [目标与方块交互](../tests/phase6_smoke.rs#L8972)、[对视与南瓜头](../tests/phase6_smoke.rs#L9203)、[专服对照](../tests/phase6_smoke.rs#L11772) |
| `slime` | [Slime](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/cubemob/Slime.java) | 通用 | 尺寸限制攻击、转向跳跃、分裂 | [目标与尺寸](../tests/phase6_smoke.rs#L12081)、[分裂/NBT/岩浆规则](../tests/phase6_smoke.rs#L12091)、[专服对照](../tests/phase6_smoke.rs#L12241) |
| `magma_cube` | [MagmaCube](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/cubemob/MagmaCube.java) | 枚举 | 熔岩浮动、跳跃间隔、分裂 | [目标与尺寸](../tests/phase6_smoke.rs#L12086)、[分裂/NBT/岩浆规则](../tests/phase6_smoke.rs#L12091)、[专服对照](../tests/phase6_smoke.rs#L12241) |
| `sulfur_cube` | [SulfurCube](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/cubemob/SulfurCube.java) | 通用 | 搜索物品、吞食、引信状态与交互中断、浮力与分裂 | [目标与专属机制](../tests/phase6_smoke.rs#L12408)、[交互与引信](../tests/phase6_smoke.rs#L12613)、[专服对照](../tests/phase6_smoke.rs#L13012) |
| `phantom` | [Phantom](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Phantom.java) | 枚举 | 盘旋俯冲、怕猫、重新定位、失眠索敌与日照 | [失眠索敌与配置](../tests/phase6_smoke.rs#L8746)、[盘旋俯冲与怕猫](../tests/phase6_smoke.rs#L8791)、[专服对照](../tests/phase6_smoke.rs#L8887) |
| `witch` | [Witch](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Witch.java) | 枚举 | 喝药与投掷互斥、袭击中治疗队友 | [目标/喝药/投掷/治疗](../tests/phase6_smoke.rs#L8442)、[冷却与魔抗](../tests/phase6_smoke.rs#L8602)、[抗火](../tests/phase6_smoke.rs#L13164)、[专服对照](../tests/phase6_smoke.rs#L8662)；继承 Raider/Patrolling 5 项待 A9 |

## A6

18 种共 228 行目标和 7 行负例，见[固定场景范围与差异](AI_PARITY_PLAN.md#a6-目标清单验收)。马类、羊驼、兔子和北极熊共用[九种动物专服对照](../tests/phase6_smoke.rs#L16027)。

| 注册名 | Paper 类 | Rust | 重点验收场景 | 进度 |
|---|---|---|---|---|
| `wolf` | [Wolf](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/wolf/Wolf.java) | 枚举 | 驯服、护主、群体反击、避让羊驼与捕猎 | [护主](../tests/phase6_smoke.rs#L2538)、[狼群](../tests/phase6_smoke.rs#L2629)、[驯服与跟随](../tests/phase6_smoke.rs#L14063)、[避让](../tests/phase6_smoke.rs#L14129)、[繁殖](../tests/phase6_smoke.rs#L14165)、[猎物筛选](../tests/phase6_smoke.rs#L14293)、[专服对照](../tests/phase6_smoke.rs#L14006) |
| `cat` | [Cat](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/feline/Cat.java) | 枚举 | 驯服前后避人、捕猎、跟随、床边休息与赠礼 | [驯服与跟随](../tests/phase6_smoke.rs#L13713)、[繁殖](../tests/phase6_smoke.rs#L13802)、[扑击](../tests/phase6_smoke.rs#L13836)、[空闲与恐慌](../tests/phase6_smoke.rs#L13873)、[休息](../tests/phase6_smoke.rs#L13902)、[专服对照](../tests/phase6_smoke.rs#L13657) |
| `ocelot` | [Ocelot](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/feline/Ocelot.java) | 通用 | 信任、避人、捕猎鸡与陆上幼龟、繁殖 | [信任](../tests/phase6_smoke.rs#L13449)、[扑击](../tests/phase6_smoke.rs#L13520)、[空闲](../tests/phase6_smoke.rs#L13550)、[水陆与姿态](../tests/phase6_smoke.rs#L13575)、[移除](../tests/phase6_smoke.rs#L13629)、[专服对照](../tests/phase6_smoke.rs#L13377) |
| `parrot` | [Parrot](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/parrot/Parrot.java) | 通用 | 跟随、模仿、落肩与离肩 | [驯服与跟随](../tests/phase6_smoke.rs#L14400)、[落肩与离肩](../tests/phase6_smoke.rs#L14334)、[跟随其他物种](../tests/phase6_smoke.rs#L14455)、[空闲与恐慌](../tests/phase6_smoke.rs#L14477)、[模仿](../tests/phase6_smoke.rs#L14565)、[专服对照](../tests/phase6_smoke.rs#L14515) |
| `rabbit` | [Rabbit](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/rabbit/Rabbit.java) | 通用 | 跳跃控制、偷吃作物、特殊变种敌意 | [目标与繁殖](../tests/phase6_smoke.rs#L14601)、[避敌与偷菜](../tests/phase6_smoke.rs#L14674)、[杀手兔](../tests/phase6_smoke.rs#L14774) |
| `fox` | [Fox](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/fox/Fox.java) | 通用 | 睡眠、信任、扑雪和嘴部物品 | [专服对照](../tests/phase6_smoke.rs#L15678)、[繁殖与信任](../tests/phase6_smoke.rs#L15777)、[避敌](../tests/phase6_smoke.rs#L15869)、[睡眠](../tests/phase6_smoke.rs#L15929)、[移动](../tests/phase6_smoke.rs#L15985)、[捕猎](../tests/phase6_smoke.rs#L16350)、[采食](../tests/phase6_smoke.rs#L16386)、[扑雪](../tests/phase6_smoke.rs#L17025) |
| `panda` | [Panda](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/panda/Panda.java) | 通用 | 性格、竹子条件、翻滚与喷嚏 | [基础目标](../tests/phase6_smoke.rs#L14939)、[性格动作](../tests/phase6_smoke.rs#L15055)、[补充行为](../tests/phase6_smoke.rs#L15166)、[专服对照](../tests/phase6_smoke.rs#L15344) |
| `polar_bear` | [PolarBear](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/polarbear/PolarBear.java) | 通用 | 护幼、警告站立与攻击距离 | [空闲与跟随](../tests/phase6_smoke.rs#L14812)、[目标与近战](../tests/phase6_smoke.rs#L14852)、[护幼与站立](../tests/phase6_smoke.rs#L16820) |
| `bee` | [Bee](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/bee/Bee.java) | 通用 | 花源、授粉、返巢受阻、蜇刺后状态 | [专服对照](../tests/phase6_smoke.rs#L16460)、[授粉返巢](../tests/phase6_smoke.rs#L16585)、[蜇刺](../tests/phase6_smoke.rs#L16619)、[拆巢](../tests/phase6_smoke.rs#L17114) |
| `bat` | [Bat](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/ambient/Bat.java) | 枚举 | 倒挂、惊醒与飞行避障 | [专服对照](../tests/phase6_smoke.rs#L13201)、[视线与读档](../tests/phase6_smoke.rs#L13250)、[碰撞与压力板](../tests/phase6_smoke.rs#L13291)、[重新倒挂与迟加入](../tests/phase6_smoke.rs#L13329) |
| `horse` | [Horse](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/equine/Horse.java) | 通用 | 驯服、甩下骑手与亲子跟随 | [驯服及骑乘](../tests/phase6_smoke.rs#L16104)、[空闲](../tests/phase6_smoke.rs#L16950) |
| `donkey` | [Donkey](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/equine/Donkey.java) | 通用 | 驯服、负箱后移动与杂交 | [杂交](../tests/phase6_smoke.rs#L16027)、[负箱骑乘](../tests/phase6_smoke.rs#L16709) |
| `mule` | [Mule](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/equine/Mule.java) | 通用 | 骑乘、跟随与繁殖限制 | [骑乘](../tests/phase6_smoke.rs#L16709)、[繁殖限制](../tests/phase6_smoke.rs#L17080) |
| `llama` | [Llama](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/equine/Llama.java) | 通用 | 商队断链、吐唾沫和反击 | [商队与唾沫](../tests/phase6_smoke.rs#L16298)、[反击](../tests/phase6_smoke.rs#L17080) |
| `trader_llama` | [TraderLlama](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/equine/TraderLlama.java) | 通用 | 拴绳、保护商人和离场条件 | [保护商人](../tests/phase6_smoke.rs#L16653)、[离场](../tests/phase6_smoke.rs#L16709)、[混合繁殖](../tests/phase6_smoke.rs#L17156) |
| `skeleton_horse` | [SkeletonHorse](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/equine/SkeletonHorse.java) | 通用 | 陷阱触发、骑手生成与控制 | [陷阱与骑手](../tests/phase6_smoke.rs#L16104)、[到期与骑乘](../tests/phase6_smoke.rs#L16709) |
| `zombie_horse` | [ZombieHorse](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/equine/ZombieHorse.java) | 通用 | 骑手上下马与亡灵坐骑行为 | [骑乘](../tests/phase6_smoke.rs#L16709)、[引诱和跟亲](../tests/phase6_smoke.rs#L16211) |
| `strider` | [Strider](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Strider.java) | 通用 | 寻熔岩、寒冷减速与骑乘 | [专服对照](../tests/phase6_smoke.rs#L15406)、[寻熔岩与遇水伤害](../tests/phase6_smoke.rs#L15456)、[目标](../tests/phase6_smoke.rs#L15489)、[鞍具与骑乘](../tests/phase6_smoke.rs#L15574) |

## A7

15 种生物的 66 条注册均已关联回归。各批专服采样范围与待验项目见[计划](AI_PARITY_PLAN.md#L435)。

| 注册名 | Paper 类 | Rust | 重点验收场景 | 进度 |
|---|---|---|---|---|
| `cod` | [Cod](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/fish/Cod.java) | 通用 | 鱼群首领丢失与重新结群 | [专服重组](../tests/phase6_smoke.rs#L17371)、[容量](../tests/phase6_smoke.rs#L17474) |
| `salmon` | [Salmon](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/fish/Salmon.java) | 通用 | 体型与鱼群穿越狭道 | [三种体型通行性](../tests/phase6_smoke.rs#L17518)、[超距脱离](../tests/phase6_smoke.rs#L17428)、[专服重组](../tests/phase6_smoke.rs#L17371) |
| `tropical_fish` | [TropicalFish](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/fish/TropicalFish.java) | 通用 | 入桶放回后重新结群 | [装桶放生](../tests/physics_fluid_p3.rs#L1629)、[专服重组](../tests/phase6_smoke.rs#L17371) |
| `pufferfish` | [Pufferfish](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/fish/Pufferfish.java) | 通用 | 威胁距离、膨胀回落与毒刺 | [专服时序](../tests/phase6_smoke.rs#L17186)、[游泳与避让](../tests/phase6_smoke.rs#L17245)、[毒刺](../tests/phase6_smoke.rs#L17301) |
| `squid` | [Squid](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/squid/Squid.java) | 通用 | 随机游动、逃逸和喷墨 | [游动、逃逸与喷墨](../tests/phase6_smoke.rs#L17671)、[专服生命值](../tests/phase6_smoke.rs#L17594) |
| `glow_squid` | [GlowSquid](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/squid/GlowSquid.java) | 枚举 | 继承游动、受伤熄光再恢复 | [逃逸与暗淡读档](../tests/phase6_smoke.rs#L17671)、[专服恢复计时](../tests/phase6_smoke.rs#L17594) |
| `dolphin` | [Dolphin](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/dolphin/Dolphin.java) | 通用 | 换气、捡物、喂食后引路 | [专服空气与湿度](../tests/phase6_smoke.rs#L17594)、[换气](../tests/phase6_smoke.rs#L17729)、[寻宝](../tests/phase6_smoke.rs#L17771)、[跟游](../tests/phase6_smoke.rs#L17819)、[抛物](../tests/phase6_smoke.rs#L17842)、[闲游](../tests/phase6_smoke.rs#L17867)、[跃水](../tests/phase6_smoke.rs#L17897)、[避敌和反击](../tests/phase6_smoke.rs#L17915)、[跟随骑手](../tests/phase6_smoke.rs#L17957) |
| `turtle` | [Turtle](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/turtle/Turtle.java) | 通用 | 归巢产卵、寻水、成长 | [专服成长与产卵](../tests/phase6_smoke.rs#L18235)、[海草繁殖](../tests/phase6_smoke.rs#L18293)、[返乡与找水](../tests/phase6_smoke.rs#L18330) |
| `guardian` | [Guardian](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Guardian.java) | 枚举 | 光束蓄力、失去视线与水中移动 | [光束选敌](../tests/phase6_smoke.rs#L17994)、[遮挡中断](../tests/phase6_smoke.rs#L18046)、[专服伤害](../tests/phase6_smoke.rs#L18138) |
| `elder_guardian` | [ElderGuardian](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/ElderGuardian.java) | 通用 | 继承光束、疲劳范围与周期 | [近身充能](../tests/phase6_smoke.rs#L18046)、[返家](../tests/phase6_smoke.rs#L18089)、[专服伤害](../tests/phase6_smoke.rs#L18138)、[反伤与疲劳](../tests/phase6_smoke.rs#L18174) |
| `frog` | [Frog](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/frog/Frog.java)★ | 通用 | 舌击不可达记忆、长跳、产卵与蛙明灯 | [活动与长跳](../tests/phase6_smoke.rs#L3954)、[不可达记忆](../tests/phase6_smoke.rs#L4086)、[舌击](../tests/phase6_smoke.rs#L4166)、[专服配对](../tests/phase6_smoke.rs#L18442)、[产卵与孵化](../tests/phase6_smoke.rs#L18536) |
| `tadpole` | [Tadpole](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/frog/Tadpole.java)★ | 通用 | 逃逸、诱食、成长后切换 Brain | [鱼类目标与诱食](../tests/phase6_smoke.rs#L18404)、[专服变形](../tests/phase6_smoke.rs#L18442) |
| `axolotl` | [Axolotl](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/axolotl/Axolotl.java)★ | 通用 | 捕猎冷却、装死中断与助攻 | [专服捕猎](../tests/phase6_smoke.rs#L18587)、[装死](../tests/physics_fluid_p3.rs#L1215)、[助攻](../tests/physics_fluid_p3.rs#L1461)、[跟亲](../tests/phase6_smoke.rs#L18829)、[繁殖](../tests/physics_fluid_p3.rs#L1086) |
| `nautilus` | [Nautilus](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/nautilus/Nautilus.java)★ | 通用 | 驯服、潜水骑乘、冲刺与目标切换 | [专服反击](../tests/phase6_smoke.rs#L18587)、[驯服与骑乘](../tests/phase6_smoke.rs#L18676)、[冲锋中止](../tests/phase6_smoke.rs#L18783)、[繁殖](../tests/phase6_smoke.rs#L18858) |
| `zombie_nautilus` | [ZombieNautilus](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/nautilus/ZombieNautilus.java)★ | 通用 | 骑手变化、敌对条件与水下目标 | [专服反击](../tests/phase6_smoke.rs#L18587)、[驯服与骑乘](../tests/phase6_smoke.rs#L18676)、[冲锋中止](../tests/phase6_smoke.rs#L18783) |

## A8

15 种生物的 42 条注册均已关联回归（含骆驼与尸骆驼 6 条未调用的父类继承项 `absent`）。各批专服采样范围与待验项目见[计划](AI_PARITY_PLAN.md#L444)。

| 注册名 | Paper 类 | Rust | 重点验收场景 | 进度 |
|---|---|---|---|---|
| `armadillo` | [Armadillo](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/armadillo/Armadillo.java)★ | 通用 | 危险感知、蜷缩、解除与刷取 | [专服状态](../tests/phase6_smoke.rs#L19109)、[刷取与减伤](../tests/phase6_smoke.rs#L19042) |
| `goat` | [Goat](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/goat/Goat.java)★ | 通用 | 冲撞准备、失去目标、撞角与长跳 | [专服伤害、失去目标与折角](../tests/phase6_smoke.rs#L19155)、[长跳](../tests/phase6_smoke.rs#L19244) |
| `sniffer` | [Sniffer](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/sniffer/Sniffer.java)★ | 通用 | 嗅探选址、挖掘中断、已探索位置 | [嗅探挖掘](../tests/phase6_smoke.rs#L19349)、[专服配对](../tests/phase6_smoke.rs#L19734) |
| `allay` | [Allay](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/allay/Allay.java)★ | 通用 | 物品匹配、音符盒记忆、递送与跳舞 | [收集递送](../tests/phase6_smoke.rs#L19422)、[跳舞复制](../tests/phase6_smoke.rs#L19509)、[专服递送](../tests/phase6_smoke.rs#L19734) |
| `copper_golem` | [CopperGolem](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/golem/CopperGolem.java)★ | 通用 | 开箱、分类、目标箱消失与氧化 | [箱盖阻挡](../tests/phase6_smoke.rs#L21096)、[分拣](../tests/phase6_smoke.rs#L19604)、[消失与氧化](../tests/phase6_smoke.rs#L19658)、[专服运输](../tests/phase6_smoke.rs#L19734) |
| `camel` | [Camel](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/camel/Camel.java)★ | 通用 | 坐起、冲刺冷却、双乘客控制 | [坐起冲刺与双乘客](../tests/phase6_smoke.rs#L19849)、[专服姿态与繁殖](../tests/phase6_smoke.rs#L20116) |
| `camel_husk` | [CamelHusk](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/camel/CamelHusk.java)★ | 通用 | 继承骆驼活动、骑手组合和卸载 | [骑手控制与卸载](../tests/phase6_smoke.rs#L20003)、[专服姿态](../tests/phase6_smoke.rs#L20116) |
| `happy_ghast` | [HappyGhast](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/happyghast/HappyGhast.java)★ | 通用 | 幼体 Brain 到成体目标切换、乘客与停留 | [成长切换与目标](../tests/phase6_smoke.rs#L20207)、[挽具四乘客与停留](../tests/phase6_smoke.rs#L20292)、[专服成长与云层回血](../tests/phase6_smoke.rs#L20387) |
| `blaze` | [Blaze](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Blaze.java) | 枚举 | 蓄力、连射节奏、高度控制 | [专服连射](../tests/phase6_smoke.rs#L18914)、[限制与反击](../tests/phase6_smoke.rs#L18966) |
| `ghast` | [Ghast](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Ghast.java) | 枚举 | 漂浮、火球蓄力与视线丢失 | [专服发射与预警](../tests/phase6_smoke.rs#L18914) |
| `zombified_piglin` | [ZombifiedPiglin](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/zombie/ZombifiedPiglin.java) | 枚举 | 群体激怒、传播范围、原谅 | [切换与呼援](../tests/phase6_smoke.rs#L19001)、[仇恨](../tests/phase6_smoke.rs#L2535) |
| `piglin` | [Piglin](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/piglin/Piglin.java)★ | 枚举 | 金甲、开箱激怒、以物易物与转化 | [幼体与拾取延迟](../tests/phase6_smoke.rs#L21071)、[金甲、开箱、交易与转化](../tests/phase6_smoke.rs#L20443)、[金甲与交互](../tests/phase6_smoke.rs#L1266)、[开门追击](../tests/phase6_smoke.rs#L405)、[专服易物与转化](../tests/phase6_smoke.rs#L20648) |
| `piglin_brute` | [PiglinBrute](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/piglin/PiglinBrute.java)★ | 通用 | 守卫地点、群体敌意与金甲例外 | [守家、金甲例外与转化](../tests/phase6_smoke.rs#L20557)、[专服仇敌与转化](../tests/phase6_smoke.rs#L20648) |
| `hoglin` | [Hoglin](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/hoglin/Hoglin.java)★ | 通用 | 排斥物、群体战逃与转化 | [排斥、繁殖、群体战逃与转化](../tests/phase6_smoke.rs#L20724)、[专服排斥与转化](../tests/phase6_smoke.rs#L20992) |
| `zoglin` | [Zoglin](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Zoglin.java)★ | 通用 | 转化后重选目标与攻击排除 | [目标排除与抛飞击退](../tests/phase6_smoke.rs#L20938)、[专服索敌排除](../tests/phase6_smoke.rs#L20992) |

## A9

| 注册名 | Paper 类 | Rust | 重点验收场景 | 进度 |
|---|---|---|---|---|
| `villager` | [Villager](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/npc/villager/Villager.java)★ | 枚举 | 床和工作站竞争、日程补货、繁殖、流言、恐慌 | [部分回归](../tests/phase6_smoke.rs#L4143) |
| `wandering_trader` | [WanderingTrader](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/npc/wanderingtrader/WanderingTrader.java) | 通用 | 交易中断、昼夜饮药、避敌与离场 | 待核 |
| `iron_golem` | [IronGolem](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/golem/IronGolem.java) | 枚举 | 村庄防卫、声望、献花和玩家建造例外 | [部分回归](../tests/phase6_smoke.rs#L578) |
| `snow_golem` | [SnowGolem](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/animal/golem/SnowGolem.java) | 通用 | 雪球射击与留雪条件 | 待核 |
| `pillager` | [Pillager](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/illager/Pillager.java) | 通用 | 弩装填、巡逻队长与袭击集结 | 待核 |
| `vindicator` | [Vindicator](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/illager/Vindicator.java) | 通用 | 破门、持斧追击与特殊命名 | 待核 |
| `evoker` | [Evoker](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/illager/Evoker.java) | 通用 | 施法互斥、尖牙、召唤与羊变色 | 待核 |
| `illusioner` | [Illusioner](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/illager/Illusioner.java) | 枚举 | 命令召唤、致盲与分身同步 | 待核 |
| `vex` | [Vex](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Vex.java) | 通用 | 主人目标、穿墙冲锋与限时生命 | 待核 |
| `ravager` | [Ravager](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Ravager.java) | 通用 | 冲撞、盾击眩晕、咆哮与方块破坏 | 待核 |

## A10

| 注册名 | Paper 类 | Rust | 重点验收场景 | 进度 |
|---|---|---|---|---|
| `breeze` | [Breeze](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/breeze/Breeze.java)★ | 通用 | 跳跃落点、吸气、风弹与射击冷却 | 待核 |
| `creaking` | [Creaking](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/creaking/Creaking.java)★ | 通用 | 注视冻结、解除、与核心断连 | 待核 |
| `warden` | [Warden](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/warden/Warden.java)★ | 通用 | 振动、嗅探、愤怒阈值、音波与遁地 | 待核 |
| `shulker` | [Shulker](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/monster/Shulker.java) | 通用 | 附着面失效、开合、追踪弹与传送 | 待核 |
| `wither` | [WitherBoss](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/boss/wither/WitherBoss.java) | 通用 | 出生无敌、多头独立索敌、半血与破坏 | 待核 |
| `ender_dragon` | [EnderDragon](../Paper/paper-server/src/minecraft/java/net/minecraft/world/entity/boss/enderdragon/EnderDragon.java) | 通用及龙战 | 水晶治疗、盘旋、降落、龙息、死亡与重召 | 待核 |
