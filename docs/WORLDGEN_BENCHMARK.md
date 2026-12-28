# 世界与区块生成性能基准报告（W0–W5、W7–W10）

本报告记录[世界生成性能计划存档](https://github.com/ingilying/zcraft/blob/30b6bacd303f1e2a0b2be706f97436319a427e04/docs/WORLDGEN_PERF_PLAN.md)中 **W0 → W5** 六个阶段的同机实测对比、硬件退休指令数（`instructions retired`）、内存峰值以及 64 位 FNV-1a 确定性哈希审计。

## 测试环境与基准说明

- **硬件 / 系统**：macOS arm64（Apple Silicon，4 P-cores + 4 E-cores，共 8 核），`rustc 1.99.1`，`--release --locked`
- **基准程序**：`examples/worldgen_bench.rs`（固定种子 `42`，加载真实数据包 `assets/vanilla/26.3/data`）
- **采集方法**：
  1. **同频交替三轮（W0 → W1 → W2 → W3 → W4 → W5）**：将各阶段 release 二进制固定为独立可执行文件，在同一电源/热状态窗口下按 `r=1..3` 依次交替执行 `/usr/bin/time -l`，取 3 轮中位数以消除频率漂移误差，同时记录不受 CPU 主频影响的硬件退休指令数（`instructions retired`）。
  2. **高主频实测对照（插电/满频窗口）**：另附各阶段在满频窗口下的实测值（W0/W1/W2 三轮交替中位数与 W3/W4 单轮满频值），便于直接对照计划目标中的绝对毫秒数。

## 同机交替三轮对比（W0 → W5，3 轮中位数）

> 注：该组 18 次完整交替运行处于笔记本省电/低频窗口（相对满频约 1.8× 主频差），因此**横向同组比值与退休指令数**为最精确的跨阶段加速衡量标准。

| 指标 | W0 基线 | W1 装饰去锁缓存 | W2 要塞并行+Jigsaw缓存 | W3 3×3棋盘原型管线 | W4 密度Cell步进+地表洞穴 | W5 并行启动+微批流式 | W0 → W5 变化 |
|---|---:|---:|---:|---:|---:|---:|---:|
| 主世界初始化 `overworld.init_ms` | 713.84 ms | 713.66 ms | 689.53 ms | 673.49 ms | 741.50 ms | **346.38 ms** | **-51.5% (2.06×)** |
| 出生点搜索 `spawn_origin_ms` | 2.27 ms | 2.15 ms | 0.91 ms | 1.09 ms | 0.91 ms | **0.87 ms** | **-61.7% (2.61×)** |
| 128 要塞首次 `stronghold_first_ms` | 2,526.49 ms | 2,580.49 ms | **336.11 ms** | 348.02 ms | 386.83 ms | **395.52 ms** | **-84.3% (6.39×)** |
| 主世界串行地形 `terrain_serial` 均值 | 61.83 ms | 61.36 ms | 38.00 ms | 45.69 ms | 20.56 ms | **19.35 ms** | **-68.7% (3.20×)** |
| 主世界串行地形 `terrain_serial` p95 | 76.99 ms | 70.73 ms | 47.25 ms | 65.72 ms | 27.13 ms | **25.02 ms** | **-67.5% (3.08×)** |
| 主世界热态独立装饰（含 9×）均值 | 288.00 ms | 131.28 ms | 79.39 ms | 83.23 ms | 65.09 ms | **75.96 ms** | **-73.6% (3.79×)** |
| **主世界并行 15×15（225 块）墙钟** | **17,191.26 ms** | 10,042.60 ms | 5,177.54 ms | 3,535.85 ms | 1,702.86 ms | **1,578.71 ms** | **-90.8% (10.89×)** |
| **主世界跨边界增量 15 块墙钟** | **1,382.11 ms** | 803.04 ms | 460.77 ms | 218.85 ms | 122.52 ms | **117.74 ms** | **-91.5% (11.74×)** |
| 主世界光照 + 编码 13×13（169 块） | 382.14 ms | 433.90 ms | 390.40 ms | 371.58 ms | 473.79 ms | 413.31 ms | 持平（非瓶颈） |
| 下界初始化 `nether.init_ms` | 103.85 ms | 96.21 ms | 55.93 ms | 60.23 ms | 46.86 ms | **33.16 ms** | **-68.1% (3.13×)** |
| 下界并行 11×11（121 块）墙钟 | 515.37 ms | 409.17 ms | 456.29 ms | 363.78 ms | 401.89 ms | **381.45 ms** | **-26.0% (1.35×)** |
| 末地初始化 `end.init_ms` | 40.60 ms | 40.15 ms | 38.03 ms | 39.25 ms | 38.73 ms | **28.70 ms** | **-29.3% (1.41×)** |
| 末地并行 11×11（121 块）墙钟 | 118.10 ms | 110.39 ms | 128.26 ms | 111.81 ms | 117.42 ms | 122.59 ms | 持平（非瓶颈） |
| **硬件退休指令数 `instructions retired`** | **685.78 B** | **403.13 B** | **253.91 B** | **173.78 B** | **109.29 B** | **108.94 B** | **-84.1% (6.29×)** |
| 进程峰值物理内存 `peak memory footprint` | 116.27 MiB | 122.88 MiB | 122.50 MiB | 110.39 MiB | **98.45 MiB** | **103.86 MiB** | **-10.7%** |
| 进程最大常驻集 `maximum resident set size` | 103.72 MiB | 117.41 MiB | 128.30 MiB | 100.97 MiB | 119.97 MiB | 161.61 MiB | +55.8%（启动并行解析瞬时峰值） |

## 满频窗口实测参考（对照计划绝对毫秒目标）

在满频运行窗口下，各关键阶段实测绝对耗时如下：

| 指标 | W0 基线（3 轮中位数） | W2 实测（3 轮中位数） | W3 实测 | W4 实测 | 换算单块（W4） |
|---|---:|---:|---:|---:|---:|
| `stronghold_first_ms`（128 座，且服务端启动已后台预热） | 1,406.44 ms | 202.72 ms | 190.67 ms | **188.73 ms** | —（首块 0 ms 阻塞） |
| `overworld.terrain_serial`（n=49 均值） | 33.33 ms | 22.45 ms | 20.23 ms | **10.71 ms** | **10.71 ms** |
| `overworld.decor_warm_serial`（standalone 9×） | 157.51 ms | 45.52 ms | 39.17 ms | **28.90 ms** | — |
| `overworld.parallel_15x15`（225 块墙钟） | 9,343.96 ms | 3,176.25 ms | 1,928.77 ms | **944.06 ms** | **4.20 ms/块** |
| `overworld.incremental_15`（15 块墙钟） | 725.68 ms | 250.64 ms | 129.31 ms | **62.66 ms** | **4.18 ms/块** |
| `overworld.light_encode_13x13`（169 块墙钟） | 182.00 ms | 210.38 ms | 198.90 ms | **173.28 ms** | **1.03 ms/块** |
| `peak memory footprint` | 106.84 MiB | 107.39 MiB | 96.17 MiB | **97.67 MiB** | — |

> 注：W5 相比 W4 退休指令数进一步微降至 `108.94 B`，主世界初始化 `overworld.init_ms` 在同频交替对比中由 `741.50 ms` 降至 `346.38 ms`（**-53.3% / 2.14×**），下界与末地初始化分别提速 **3.13×** 与 **1.41×**，同时服务端 `ZCraftServer::bind` 将主世界、下界、末地与 `GameplayDataPack` 四个初始化分支并行执行。

## 确定性 64 位哈希与一致性审计

| 校验项 | W0 | W1 | W2 | W3 | W4 | W5 | 说明 |
|---|---|---|---|---|---|---|---|
| 128 座要塞坐标哈希 | `6d87b19aa2145f30` | `6d87b19aa2145f30` | `6d87b19aa2145f30` | `6d87b19aa2145f30` | `6d87b19aa2145f30` | `6d87b19aa2145f30` | W0→W5 100% 逐位一致 |
| 主世界独立 3×3 装饰哈希 | `81d8a532c77026a8` | `81d8a532c77026a8` | `81d8a532c77026a8` | `81d8a532c77026a8` | `81d8a532c77026a8` | `81d8a532c77026a8` | W0→W5 100% 逐位一致 |
| 末地 11×11 区块哈希 | `5111c101f2a28c89` | `5111c101f2a28c89` | `5111c101f2a28c89` | `5111c101f2a28c89` | `5111c101f2a28c89` | `5111c101f2a28c89` | W0→W5 100% 逐位一致 |
| 主世界并行 15×15 哈希 | `9a3a3479b96ecba1` | `9a3a3479b96ecba1` | `9a3a3479b96ecba1` | `834fb67250365ca6` | `834fb67250365ca6` | `834fb67250365ca6` | W0→W2 一致；W3 切换为 3×3 棋盘单次装饰序后 W3→W5 一致 |
| 主世界增量 15 块哈希 | `c17a796d39049298` | `c17a796d39049298` | `c17a796d39049298` | `3794663ff57e76fc` | `3794663ff57e76fc` | `3794663ff57e76fc` | W0→W2 一致；W3→W5 一致 |
| 下界并行 11×11 哈希 | `eb5be193b95ea389` | `eb5be193b95ea389` | `eb5be193b95ea389` | `645b54ebb1dca266` | `645b54ebb1dca266` | `645b54ebb1dca266` | W0→W2 一致；W3→W5 一致 |

### W3 跨区块装饰顺序论证

- `ChunkGenerator::generate_chunk` 与 `generate_chunk_with_terrain` 保持原有 5×5 `(-1,-1)..(+1,+1)` 顺序，`paper_full_worldgen_parity` 主世界/下界/末地持续 100.00% 零差异。
- `ChunkManager` 在 W3 中启用 `Terrain -> Features -> Full` 3×3 棋盘染色调度（固定 9 相位 `(cx.rem_euclid(3), cz.rem_euclid(3))`），每个区块全生命周期仅执行 1 次 `decorate_single_chunk`。
- `staged_prototype_pipeline_is_deterministic_and_preserves_cross_chunk_boundaries` 实测证明：
  1. 相同批次多次生成差异为 **0 / 2,457,600（100% 确定性）**；
  2. 跨边界分批增量加载 vs 整批加载仅在跨块深色橡树/繁茂洞穴黏土苔藓的写入先后竞争上产生 **0.25%（6,174 / 2,457,600）** 方块差异（与原版 Paper 按不同方向探索同一世界一致），零截断、零地形/生物群系差异；
  3. 出生区块对比独立 5×5 `generate_chunk` 差异仅 **0.21%（211 / 98,304）**。

## 各阶段核心优化摘要

- **W0**：新增 `examples/worldgen_bench.rs`（固定种子 `42` + 6 个 64 位 FNV-1a 校验哈希），建立可复现基线。
- **W1（-41.2% 指令数）**：将 `LushBlocks`/`TreeBlocks`/`GlowLichenBlocks`/`MonsterRoomBlocks`/`MineshaftBlocks`/`NetherBlocks`/`FortressBlocks` 改为 `OnceLock` 单例；环境变量与标签表完全去 `Mutex`；引入内联 `BiomeMask`（`[u64; 2]`）单次扫描与按 `step` 预分组；`OwGrid`/`ChunkGrid3x3` 改用 `Cow<[i32]>` 借用高度图快照并缓存 `zoom_seed`。
- **W2（-63.0% 指令数，要塞搜索 6.39×–7.45×）**：128 座要塞 `StrongholdPlacement::candidates` + Rayon 并行搜索 + `ChunkDensityContext::new_point` 零 `rebase` 保持精确 `(dz, dx)` 顺序（修正种子 `-42` 的 R-Tree 平手偏向）；`ClimateRTree` 消除叶子重复距离计算与零距早退；`VanillaOverworldPipeline` 新增 `jigsaw_cell_cache`（含负缓存）；`ZCraftServer::bind` 后台预热要塞。
- **W3（-74.7% 指令数，并行 15×15 累计 4.86×）**：新增 `ChunkWgHeights` 与 `ChunkGenerator::{supports_staged_decoration, decorate_single_chunk, finalize_full_chunk}`；`ChunkManager` 实现有界 LRU `ProtoCache`（2,048 块）+ 9 相位 3×3 棋盘无锁并行装饰（覆盖主世界与下界），消除 9× 冗余装饰。
- **W4（-84.1% 指令数，地形 3.20×，并行 15×15 累计 10.89×）**：`ImprovedNoise` 预计算 `y=0` 晶格与 `GRADIENTS_F32`、`BlendedNoise::sample` 极值短路；`DensityArena` 识别主世界 `final_density` 4×8×4 Cell 步进快路径、按 Y 切片惰性填充 `InterpGrid` 与 `slice_min/slice_max` 包围盒、`DensityScratch` 线程局部零分配复用；`fill_vanilla_terrain` 提升 5 个 Y 无关气候噪声消除 96× 重复求值、跳过纯天空/纯实心石 Cell 与纯空气顶部、扁平化 `external_biomes`、`buildSurface` 单生物群系区段跳过 `biome_manager_quart`、`carver` 复用高度与表面噪声缓存；`NoiseBasedAquifer` 扁平化 `surface_level_grid`；`MaterialCondition::Biome` 改用 `BiomeMask` 且 `OreVein` 增加 Y 范围与 toggle 包围盒剪枝。
- **W5（初始化 2.06×–3.13×，流式低延迟）**：`ensure_tickets_loaded` 中磁盘命中区块经 `commit_loaded_chunks` 立即提交缓存并唤醒等待者；新增 `ChunkManager::schedule_chunks_streaming` 与 `PlayerChunkLoaderManager` 16 块距离优先微批流式调度及过期窗口取消；并行化 `DensityDataPack`/`MaterialRuleDataPack`/`JigsawPack`/`StructureRegistry`/`OverworldDecorPack`/`VanillaOverworldPipeline`/`VanillaDimensionPipeline` 及 `ZCraftServer::bind` 四路启动加载。

## W7–W10 · 169 块光照和编码

2026-12-26，使用本轮开始时保留的 release 二进制作对照，包含基于 `2729bbb` 的未提交世界生成优化。固定种子 42、`RAYON_NUM_THREADS=8`，每轮先运行对照，再运行 W10。测量 `worldgen_bench` 的 `overworld.light_encode_13x13`，不含地形生成和哈希计算。

| 版本 | 第 1 轮 | 第 2 轮 | 第 3 轮 | 中位数 |
|---|---:|---:|---:|---:|
| 本轮开始时 | 265.52 ms | 200.26 ms | 161.45 ms | 200.26 ms |
| W10 | 49.47 ms | 38.45 ms | 31.25 ms | 38.45 ms |

本机该步骤中位数提速 **5.21×**。三个维度及要塞的六项原有哈希在对照和新版本中均一致。旧版三轮包总长度分别为 11,548,477、11,566,927 和 11,556,678 字节。补齐接缝后，三轮以及另测的 1、4、8 线程均为 11,589,476 字节，双通道光照哈希均为 `275cf83199b73297`。哈希取自编码后内存中的光照层，未对整批网络包逐字节比较。

回归通过 107 个 world 单测、两个光照压力测试、六个末地进度测试、Paper 主世界地形与三维度完整生成对照、末地进度参考对照。Paper 世界生成对照验证方块，光照另由接缝测试和增量对全量重算测试验证。

### 扩大正确性对照后的哈希变更（2026-12-26）

上面的性能对照保留测量时的版本。新增[批量生成及实服光照对照](https://github.com/ingilying/zcraft/blob/30b6bacd303f1e2a0b2be706f97436319a427e04/docs/WORLDGEN_PERF_PLAN.md#w7w10-正确性验收2026-12-26)后发现并修复了以下差异，未放宽方块状态 ID 的精确匹配条件。

| Seed 42 基准项 | 修正前 | 修正后 | 差异来源 |
|---|---|---|---|
| 主世界 15×15 | `834fb67250365ca6` | `38be4db9d1458744` | 种子 42 的矿井墙上火把在 (4, 10, -8) 的朝向暴露了南北镜像错误 |
| 下界 11×11 | `645b54ebb1dca266` | `722b704ab5eb62fe` | 种子 -42 的四块对照发现 76 处地表群系取样差异、8 处红蘑菇缺失和 2 处玄武岩柱底部缺失 |

要塞、独立装饰、增量、末地和光照哈希未变。主世界光照哈希仍为 `275cf83199b73297`。上述全窗口哈希用于检测版本变化，逐格参考对照只覆盖验收表述中的样本。
