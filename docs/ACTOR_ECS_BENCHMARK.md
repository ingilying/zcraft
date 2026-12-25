# Actor + ECS 首轮性能对照

在 macOS arm64 上使用 rustc 1.99.1、Cargo release 和同一份 `examples/stress_bench.rs`。基线使用 `cfb336d` 的业务代码，当前版本包含 P0 至 P4 的工作区改动。运行命令为 `cargo run --release --locked --example stress_bench -- --actor-ecs`。首次基线运行与集成测试重叠，仅保留原始输出。下表取 baseline 2–4 和 current 1–3 各三次结果的中位数，单位为毫秒。

## 连续动作

50 名生存玩家，预热 20 tick 后计时 200 tick。持续挖掘在首个 tick 开始，其后每 tick 发送方向变更，反复操作每 tick 交替开始和中止。逐个玩家检查确认包数量和 sequence。延迟从动作入队计到该 tick 刷新完成，包含模拟时间。直接调用 ServerLevel，不经过 TCP 或跨维度路由。每轮每个非空闲场景校验 11,000 次动作确认（含预热）。

| 场景 | 版本 | Tick p50 | Tick p95 | Tick p99 | 确认 p50 | 确认 p95 | 确认 p99 |
|---|---|---:|---:|---:|---:|---:|---:|
| 空闲 | 基线 | 0.593 | 0.702 | 0.732 | — | — | — |
| 空闲 | 当前 | 0.694 | 0.717 | 0.745 | — | — | — |
| 持续挖掘 | 基线 | 0.691 | 0.855 | 1.286 | 0.694 | 0.860 | 1.290 |
| 持续挖掘 | 当前 | 0.729 | 0.849 | 1.466 | 0.731 | 0.853 | 1.470 |
| 反复开始与取消 | 基线 | 1.287 | 1.408 | 1.546 | 1.289 | 1.414 | 1.551 |
| 反复开始与取消 | 当前 | 1.410 | 1.545 | 1.569 | 1.413 | 1.548 | 1.574 |

## 混合实体

每轮预热一次后记录 200 tick。实体数按预热后存活数量统计，含 50 名玩家、生物、掉落物、经验球和弹射物。此场景未固定所有实体随机状态。RSS 采样返回 0，未用作内存结论。

| 起始实体数 | 版本 | 平均 MSPT | Tick p95 | Tick p99 |
|---|---|---:|---:|---:|
| 5000 | 基线 | 32.87 | 60.33 | 102.48 |
| 5000 | 当前 | 33.29 | 57.85 | 115.80 |
| 10000 | 基线 | 82.84 | 137.59 | 238.39 |
| 10000 | 当前 | 84.02 | 131.93 | 227.24 |

## 判断

两种规模的混合负载都存在超过 50 ms 的慢 tick。10,000 实体时平均 tick 时间也超过 20 TPS 的预算。当前测量无法区分 AI、物理、区块和网络广播各自的耗时。保留串行执行，下一步分别计时后再选择并行候选。三次短测不足以证明小幅差异具有统计显著性。

## 原始输出

### baseline-1

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.841/1.902/6.172 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=1.168/5.282/10.706 enqueue-to-flush=1.172/5.288/10.714 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=1.824/7.156/9.941 enqueue-to-flush=1.828/7.161/9.946 max_unacked_after_tick=0
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=35.80 ms | p95=61.42 ms | p99=117.14 ms | max=119.26 ms | Process RSS: 0.0 MiB

[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=91.45 ms | p95=155.05 ms | p99=301.57 ms | max=391.30 ms | Process RSS: 0.0 MiB
```

### baseline-2

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.695/0.734/0.760 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=0.813/0.955/1.510 enqueue-to-flush=0.816/0.960/1.516 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=1.379/1.527/1.590 enqueue-to-flush=1.382/1.530/1.595 max_unacked_after_tick=0
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=33.33 ms | p95=61.95 ms | p99=109.75 ms | max=118.87 ms | Process RSS: 0.0 MiB

[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=83.76 ms | p95=137.59 ms | p99=238.91 ms | max=295.21 ms | Process RSS: 0.0 MiB
```

### baseline-3

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.593/0.702/0.732 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=0.691/0.855/1.286 enqueue-to-flush=0.694/0.860/1.290 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=1.287/1.408/1.546 enqueue-to-flush=1.289/1.414/1.551 max_unacked_after_tick=0
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=32.87 ms | p95=60.33 ms | p99=102.48 ms | max=126.93 ms | Process RSS: 0.0 MiB

[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=82.84 ms | p95=142.53 ms | p99=238.39 ms | max=283.31 ms | Process RSS: 0.0 MiB
```

### baseline-4

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.593/0.619/0.643 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=0.689/0.720/1.243 enqueue-to-flush=0.691/0.725/1.246 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=1.109/1.281/1.313 enqueue-to-flush=1.111/1.284/1.317 max_unacked_after_tick=0
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=28.04 ms | p95=48.47 ms | p99=88.44 ms | max=106.85 ms | Process RSS: 0.0 MiB

[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=75.24 ms | p95=117.43 ms | p99=205.99 ms | max=244.17 ms | Process RSS: 0.0 MiB
```

### current-1

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.696/0.744/0.794 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=0.805/0.992/1.480 enqueue-to-flush=0.808/0.998/1.485 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=1.410/1.545/1.566 enqueue-to-flush=1.413/1.548/1.571 max_unacked_after_tick=0
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=33.29 ms | p95=57.85 ms | p99=115.91 ms | max=117.50 ms | Process RSS: 0.0 MiB

[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=84.26 ms | p95=135.40 ms | p99=262.83 ms | max=297.80 ms | Process RSS: 0.0 MiB
```

### current-2

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.694/0.717/0.745 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=0.723/0.849/1.466 enqueue-to-flush=0.728/0.853/1.470 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=1.438/1.587/1.683 enqueue-to-flush=1.440/1.592/1.687 max_unacked_after_tick=0
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=34.40 ms | p95=58.52 ms | p99=115.80 ms | max=122.21 ms | Process RSS: 0.0 MiB

[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=84.02 ms | p95=131.93 ms | p99=227.24 ms | max=277.80 ms | Process RSS: 0.0 MiB
```

### current-3

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.624/0.660/0.676 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=0.729/0.778/1.319 enqueue-to-flush=0.731/0.781/1.323 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=1.267/1.391/1.569 enqueue-to-flush=1.270/1.394/1.574 max_unacked_after_tick=0
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=28.51 ms | p95=48.17 ms | p99=89.18 ms | max=115.97 ms | Process RSS: 0.0 MiB

[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=73.92 ms | p95=117.19 ms | p99=198.11 ms | max=261.62 ms | Process RSS: 0.0 MiB
```

---

# P5.1 + P5.2 分阶段分析与 ECS 热路径优化对照

在 macOS arm64 上使用 `rustc 1.99.1`、Cargo release（`--release --locked --example stress_bench -- --actor-ecs`），对**基线（`e3cc527` 仅接入 P5.1 分阶段计时）**与**优化后（P4.1 + P5.1 + P5.2 工作区）**执行三轮交替测试（`before-1 / after-1 / before-2 / after-2 / before-3 / after-3`）。下表取三轮结果的中位数，单位为毫秒。

## 连续动作（50 玩家 × 200 tick）

| 场景 | 版本 | Tick p50 | Tick p95 | Tick p99 | 确认 p50 | 确认 p95 | 确认 p99 |
|---|---|---:|---:|---:|---:|---:|---:|
| 空闲 | 优化前 | 0.284 | 0.323 | 0.329 | — | — | — |
| 空闲 | 优化后 | 0.246 | 0.283 | 0.290 | — | — | — |
| 持续挖掘 | 优化前 | 0.330 | 0.356 | 0.593 | 0.331 | 0.358 | 0.595 |
| 持续挖掘 | 优化后 | 0.290 | 0.338 | 0.572 | 0.291 | 0.341 | 0.573 |
| 反复开始与取消 | 优化前 | 0.621 | 0.668 | 0.708 | 0.622 | 0.670 | 0.710 |
| 反复开始与取消 | 优化后 | 0.567 | 0.596 | 0.642 | 0.568 | 0.597 | 0.645 |

## 混合实体（200 tick，开启分阶段采样）

| 起始实体数 | 版本 | 平均 MSPT | Tick p95 | Tick p99 | Tick max | 加速比（avg） |
|---|---|---:|---:|---:|---:|---:|
| 5000 | 优化前 | 13.91 | 25.12 | 50.54 | 54.94 | — |
| 5000 | 优化后 | 5.42 | 8.60 | 13.45 | 15.10 | **2.57×** (-61.0%) |
| 10000 | 优化前 | 35.83 | 58.14 | 102.95 | 118.27 | — |
| 10000 | 优化后 | 10.85 | 16.61 | 23.16 | 27.58 | **3.30×** (-69.7%) |

## 10,000 实体分阶段耗时对照（三轮中位数）

| 阶段 | 优化前 mean | 优化前 p99 | 优化前 work | 优化后 mean | 优化后 p99 | 优化后 work |
|---|---:|---:|---:|---:|---:|---:|
| Partitions | 0.343 | 0.555 | 8944.7 | 0.334 | 0.479 | 8944.7 |
| WorldSimulation | 0.308 | 0.580 | 0.0 | 0.300 | 0.561 | 0.0 |
| Activation | 0.221 | 0.728 | 8944.7 | 0.207 | 0.715 | 8944.7 |
| Environment | 1.299 | 1.715 | 1445.3 | 0.240 | 0.320 | 1445.3 |
| Items | 0.621 | 0.728 | 906.8 | 0.327 | 0.405 | 906.8 |
| Experience | 0.382 | 0.574 | 1870.3 | 0.349 | 0.542 | 1870.3 |
| FluidPush | 0.450 | 0.525 | 2301.9 | 0.108 | 0.134 | 2301.9 |
| MobAi | 16.519 | 22.540 | 1395.3 | 4.577 | 7.234 | 1395.3 |
| Pathfinding | 9.670 | 72.859 | 12.2 | 1.674 | 11.758 | 12.2 |
| Projectiles | 2.177 | 24.874 | 94.6 | 0.497 | 5.798 | 94.6 |
| BlockEntities | 0.681 | 0.856 | 0.0 | 0.140 | 0.203 | 2782.6 |
| Replication | 3.143 | 6.074 | 2764.2 | 2.037 | 3.962 | 1009.9 |

> 注：优化后补全了 `BlockEntities`（压力板/方块实体检查数）、`Cooldowns` 与 `ChunkStreaming` 的 `work` 计数；`Replication` 工作量由 2764.2 降至 1009.9 是因为静止经验球不再无条件置 `tf.dirty = true`。其余模拟阶段的 `work` 完全一致，验证了行为等价性。

## 结论

1. 5,000 与 10,000 混合实体场景均远超预期目标（目标 ≤ 20 ms / ≤ 45 ms，实测中位 **5.42 ms / 10.85 ms**）。
2. 在 10,000 实体三轮共 600 个 tick 中，单 tick 最大耗时 40.27 ms（中位 max 27.58 ms，p99 23.16 ms），无一 tick 超出 20 TPS 的 50 ms 预算。
3. 连续玩家动作（空闲 / 持续挖掘 / 反复开始取消）的 p50/p95/p99 延迟亦同步降低，且 `max_unacked_after_tick` 保持为 0。
4. 当前单线程模拟仍有近 4× 预算余量，暂不引入并行模拟复杂度；下一步优先推进 **P6 System 拆分**，随后再针对 `MobAi` / `Replication` 评估更高实体规模下的并行收益。

## 交替测量原始输出

### p5-before-1

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.296/0.517/0.530 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=0.344/0.361/0.625 enqueue-to-flush=0.345/0.362/0.627 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=0.625/0.644/0.672 enqueue-to-flush=0.626/0.646/0.674 max_unacked_after_tick=0
  Input n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Pause n=200 mean=0.002 p95=0.003 p99=0.004 ms work=0.0
  Clock n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Partitions n=200 mean=0.168 p95=0.220 p99=0.231 ms work=4471.5
  ScheduledBlocks n=200 mean=0.000 p95=0.001 p99=0.002 ms work=0.0
  ChunkStreaming n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  WorldSimulation n=200 mean=0.289 p95=0.409 p99=0.473 ms work=0.0
  Cooldowns n=200 mean=0.004 p95=0.005 p99=0.006 ms work=0.0
  Activation n=200 mean=0.116 p95=0.340 p99=0.415 ms work=4471.5
  Mining n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Survival n=200 mean=0.001 p95=0.002 p99=0.004 ms work=50.0
  Environment n=200 mean=0.636 p95=0.749 p99=0.804 ms work=745.1
  Items n=200 mean=0.301 p95=0.337 p99=0.358 ms work=446.9
  Experience n=200 mean=0.185 p95=0.216 p99=0.283 ms work=927.5
  FluidPush n=200 mean=0.221 p95=0.243 p99=0.254 ms work=1141.9
  Vehicles n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Villagers n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  MobAi n=200 mean=4.927 p95=6.455 p99=6.961 ms work=695.1
  Pathfinding n=200 mean=4.703 p95=13.711 p99=32.927 ms work=6.0
  Projectiles n=200 mean=0.602 p95=6.460 p99=7.177 ms work=47.1
  FallingBlocks n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Tnt n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  BlockEntities n=200 mean=0.341 p95=0.380 p99=0.401 ms work=0.0
  Replication n=200 mean=1.413 p95=2.021 p99=2.806 ms work=1376.0
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=13.91 ms | p95=25.12 ms | p99=45.62 ms | max=54.94 ms | Process RSS: 0.0 MiB

  Input n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  Pause n=200 mean=0.003 p95=0.004 p99=0.005 ms work=0.0
  Clock n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Partitions n=200 mean=0.337 p95=0.457 p99=0.531 ms work=8944.7
  ScheduledBlocks n=200 mean=0.001 p95=0.002 p99=0.002 ms work=0.0
  ChunkStreaming n=200 mean=0.001 p95=0.001 p99=0.001 ms work=0.0
  WorldSimulation n=200 mean=0.300 p95=0.340 p99=0.540 ms work=0.0
  Cooldowns n=200 mean=0.009 p95=0.010 p99=0.010 ms work=0.0
  Activation n=200 mean=0.216 p95=0.250 p99=0.728 ms work=8944.7
  Mining n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  Survival n=200 mean=0.002 p95=0.003 p99=0.004 ms work=50.0
  Environment n=200 mean=1.272 p95=1.560 p99=1.699 ms work=1445.3
  Items n=200 mean=0.607 p95=0.680 p99=0.691 ms work=906.8
  Experience n=200 mean=0.374 p95=0.433 p99=0.533 ms work=1870.3
  FluidPush n=200 mean=0.442 p95=0.487 p99=0.503 ms work=2301.9
  Vehicles n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Villagers n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  MobAi n=200 mean=16.124 p95=19.361 p99=20.892 ms work=1395.3
  Pathfinding n=200 mean=9.525 p95=27.732 p99=69.113 ms work=12.2
  Projectiles n=200 mean=2.039 p95=22.516 p99=24.475 ms work=94.6
  FallingBlocks n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  Tnt n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  BlockEntities n=200 mean=0.672 p95=0.782 p99=0.856 ms work=0.0
  Replication n=200 mean=3.131 p95=4.528 p99=5.367 ms work=2764.2
[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=35.06 ms | p95=53.79 ms | p99=96.68 ms | max=118.27 ms | Process RSS: 0.0 MiB
```

### p5-after-1

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.262/0.416/0.432 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=0.290/0.346/0.545 enqueue-to-flush=0.291/0.348/0.547 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=0.567/0.596/0.642 enqueue-to-flush=0.568/0.597/0.645 max_unacked_after_tick=0
  Input n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Pause n=200 mean=0.001 p95=0.001 p99=0.002 ms work=0.0
  Clock n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Partitions n=200 mean=0.168 p95=0.222 p99=0.233 ms work=4471.5
  ScheduledBlocks n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  ChunkStreaming n=200 mean=0.000 p95=0.000 p99=0.001 ms work=50.0
  WorldSimulation n=200 mean=0.283 p95=0.315 p99=0.444 ms work=0.0
  Cooldowns n=200 mean=0.001 p95=0.002 p99=0.003 ms work=1782.0
  Activation n=200 mean=0.108 p95=0.119 p99=0.379 ms work=4471.5
  Mining n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Survival n=200 mean=0.001 p95=0.001 p99=0.001 ms work=50.0
  Environment n=200 mean=0.127 p95=0.149 p99=0.153 ms work=745.1
  Items n=200 mean=0.165 p95=0.182 p99=0.192 ms work=446.9
  Experience n=200 mean=0.183 p95=0.197 p99=0.283 ms work=927.5
  FluidPush n=200 mean=0.064 p95=0.071 p99=0.074 ms work=1141.9
  Vehicles n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Villagers n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  MobAi n=200 mean=1.966 p95=2.929 p99=3.131 ms work=695.1
  Pathfinding n=200 mean=0.841 p95=2.464 p99=6.141 ms work=6.0
  Projectiles n=200 mean=0.229 p95=2.518 p99=2.581 ms work=47.1
  FallingBlocks n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Tnt n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  BlockEntities n=200 mean=0.089 p95=0.107 p99=0.114 ms work=1409.6
  Replication n=200 mean=0.897 p95=1.343 p99=1.828 ms work=506.9
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=5.12 ms | p95=7.71 ms | p99=11.86 ms | max=12.18 ms | Process RSS: 0.0 MiB

  Input n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Pause n=200 mean=0.002 p95=0.002 p99=0.003 ms work=0.0
  Clock n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Partitions n=200 mean=0.334 p95=0.441 p99=0.469 ms work=8944.7
  ScheduledBlocks n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  ChunkStreaming n=200 mean=0.000 p95=0.001 p99=0.001 ms work=50.0
  WorldSimulation n=200 mean=0.295 p95=0.332 p99=0.518 ms work=0.0
  Cooldowns n=200 mean=0.004 p95=0.005 p99=0.005 ms work=3532.0
  Activation n=200 mean=0.205 p95=0.225 p99=0.705 ms work=8944.7
  Mining n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Survival n=200 mean=0.001 p95=0.002 p99=0.003 ms work=50.0
  Environment n=200 mean=0.238 p95=0.296 p99=0.298 ms work=1445.3
  Items n=200 mean=0.324 p95=0.372 p99=0.377 ms work=906.8
  Experience n=200 mean=0.346 p95=0.381 p99=0.526 ms work=1870.3
  FluidPush n=200 mean=0.107 p95=0.118 p99=0.125 ms work=2301.9
  Vehicles n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Villagers n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  MobAi n=200 mean=4.442 p95=6.327 p99=6.727 ms work=1395.3
  Pathfinding n=200 mean=1.620 p95=4.629 p99=11.758 ms work=12.2
  Projectiles n=200 mean=0.497 p95=5.332 p99=5.798 ms work=94.6
  FallingBlocks n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Tnt n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  BlockEntities n=200 mean=0.137 p95=0.156 p99=0.170 ms work=2782.6
  Replication n=200 mean=1.939 p95=2.953 p99=3.802 ms work=1009.9
[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=10.49 ms | p95=15.85 ms | p99=22.59 ms | max=26.07 ms | Process RSS: 0.0 MiB
```

### p5-before-2

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.284/0.323/0.329 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=0.330/0.347/0.593 enqueue-to-flush=0.331/0.348/0.595 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=0.621/0.668/0.711 enqueue-to-flush=0.622/0.670/0.712 max_unacked_after_tick=0
  Input n=200 mean=0.000 p95=0.001 p99=0.002 ms work=0.0
  Pause n=200 mean=0.003 p95=0.005 p99=0.012 ms work=0.0
  Clock n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Partitions n=200 mean=0.177 p95=0.233 p99=0.410 ms work=4471.5
  ScheduledBlocks n=200 mean=0.001 p95=0.002 p99=0.003 ms work=0.0
  ChunkStreaming n=200 mean=0.001 p95=0.001 p99=0.002 ms work=0.0
  WorldSimulation n=200 mean=0.311 p95=0.427 p99=0.762 ms work=0.0
  Cooldowns n=200 mean=0.005 p95=0.006 p99=0.010 ms work=0.0
  Activation n=200 mean=0.121 p95=0.355 p99=0.421 ms work=4471.5
  Mining n=200 mean=0.000 p95=0.001 p99=0.002 ms work=0.0
  Survival n=200 mean=0.002 p95=0.004 p99=0.005 ms work=50.0
  Environment n=200 mean=0.673 p95=0.813 p99=1.787 ms work=745.1
  Items n=200 mean=0.319 p95=0.344 p99=0.816 ms work=446.9
  Experience n=200 mean=0.199 p95=0.232 p99=0.306 ms work=927.5
  FluidPush n=200 mean=0.230 p95=0.255 p99=0.318 ms work=1141.9
  Vehicles n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  Villagers n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  MobAi n=200 mean=5.186 p95=6.639 p99=10.098 ms work=695.1
  Pathfinding n=200 mean=5.319 p95=17.225 p99=37.070 ms work=6.0
  Projectiles n=200 mean=0.625 p95=6.739 p99=7.479 ms work=47.1
  FallingBlocks n=200 mean=0.000 p95=0.001 p99=0.002 ms work=0.0
  Tnt n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  BlockEntities n=200 mean=0.370 p95=0.441 p99=0.747 ms work=0.0
  Replication n=200 mean=1.559 p95=2.283 p99=3.002 ms work=1376.0
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=15.10 ms | p95=28.81 ms | p99=60.87 ms | max=64.49 ms | Process RSS: 0.0 MiB

  Input n=200 mean=0.001 p95=0.001 p99=0.002 ms work=0.0
  Pause n=200 mean=0.004 p95=0.007 p99=0.010 ms work=0.0
  Clock n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Partitions n=200 mean=0.353 p95=0.484 p99=0.558 ms work=8944.7
  ScheduledBlocks n=200 mean=0.001 p95=0.002 p99=0.004 ms work=0.0
  ChunkStreaming n=200 mean=0.001 p95=0.002 p99=0.002 ms work=0.0
  WorldSimulation n=200 mean=0.322 p95=0.505 p99=0.608 ms work=0.0
  Cooldowns n=200 mean=0.009 p95=0.011 p99=0.013 ms work=0.0
  Activation n=200 mean=0.227 p95=0.400 p99=0.742 ms work=8944.7
  Mining n=200 mean=0.001 p95=0.001 p99=0.002 ms work=0.0
  Survival n=200 mean=0.003 p95=0.005 p99=0.005 ms work=50.0
  Environment n=200 mean=1.348 p95=1.720 p99=1.969 ms work=1445.3
  Items n=200 mean=0.633 p95=0.695 p99=0.847 ms work=906.8
  Experience n=200 mean=0.404 p95=0.481 p99=0.666 ms work=1870.3
  FluidPush n=200 mean=0.477 p95=0.519 p99=1.109 ms work=2301.9
  Vehicles n=200 mean=0.000 p95=0.001 p99=0.002 ms work=0.0
  Villagers n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  MobAi n=200 mean=17.429 p95=23.417 p99=32.467 ms work=1395.3
  Pathfinding n=200 mean=10.036 p95=29.784 p99=72.859 ms work=12.2
  Projectiles n=200 mean=2.474 p95=24.978 p99=34.893 ms work=94.6
  FallingBlocks n=200 mean=0.001 p95=0.002 p99=0.002 ms work=0.0
  Tnt n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  BlockEntities n=200 mean=0.720 p95=0.842 p99=1.172 ms work=0.0
  Replication n=200 mean=3.431 p95=5.224 p99=7.006 ms work=2764.2
[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=37.88 ms | p95=71.62 ms | p99=103.47 ms | max=164.07 ms | Process RSS: 0.0 MiB
```

### p5-after-2

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.246/0.283/0.290 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=0.279/0.295/0.572 enqueue-to-flush=0.280/0.297/0.573 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=0.588/0.670/0.694 enqueue-to-flush=0.589/0.672/0.695 max_unacked_after_tick=0
  Input n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Pause n=200 mean=0.001 p95=0.002 p99=0.006 ms work=0.0
  Clock n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Partitions n=200 mean=0.174 p95=0.233 p99=0.245 ms work=4471.5
  ScheduledBlocks n=200 mean=0.000 p95=0.001 p99=0.002 ms work=0.0
  ChunkStreaming n=200 mean=0.000 p95=0.001 p99=0.002 ms work=50.0
  WorldSimulation n=200 mean=0.293 p95=0.421 p99=0.475 ms work=0.0
  Cooldowns n=200 mean=0.002 p95=0.003 p99=0.005 ms work=1782.0
  Activation n=200 mean=0.111 p95=0.336 p99=0.369 ms work=4471.5
  Mining n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  Survival n=200 mean=0.001 p95=0.002 p99=0.004 ms work=50.0
  Environment n=200 mean=0.132 p95=0.155 p99=0.170 ms work=745.1
  Items n=200 mean=0.173 p95=0.192 p99=0.285 ms work=446.9
  Experience n=200 mean=0.192 p95=0.221 p99=0.291 ms work=927.5
  FluidPush n=200 mean=0.067 p95=0.074 p99=0.077 ms work=1141.9
  Vehicles n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Villagers n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  MobAi n=200 mean=2.099 p95=2.986 p99=3.711 ms work=695.1
  Pathfinding n=200 mean=0.883 p95=2.719 p99=6.249 ms work=6.0
  Projectiles n=200 mean=0.240 p95=2.641 p99=2.701 ms work=47.1
  FallingBlocks n=200 mean=0.002 p95=0.000 p99=0.002 ms work=0.0
  Tnt n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  BlockEntities n=200 mean=0.093 p95=0.121 p99=0.142 ms work=1409.6
  Replication n=200 mean=0.970 p95=1.657 p99=1.997 ms work=506.9
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=5.44 ms | p95=8.60 ms | p99=14.09 ms | max=26.35 ms | Process RSS: 0.0 MiB

  Input n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Pause n=200 mean=0.002 p95=0.003 p99=0.007 ms work=0.0
  Clock n=200 mean=0.000 p95=0.000 p99=0.002 ms work=0.0
  Partitions n=200 mean=0.330 p95=0.444 p99=0.510 ms work=8944.7
  ScheduledBlocks n=200 mean=0.001 p95=0.001 p99=0.002 ms work=0.0
  ChunkStreaming n=200 mean=0.000 p95=0.001 p99=0.001 ms work=50.0
  WorldSimulation n=200 mean=0.300 p95=0.354 p99=0.561 ms work=0.0
  Cooldowns n=200 mean=0.004 p95=0.006 p99=0.007 ms work=3532.0
  Activation n=200 mean=0.211 p95=0.393 p99=0.723 ms work=8944.7
  Mining n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  Survival n=200 mean=0.002 p95=0.004 p99=0.005 ms work=50.0
  Environment n=200 mean=0.244 p95=0.295 p99=0.335 ms work=1445.3
  Items n=200 mean=0.332 p95=0.379 p99=0.465 ms work=906.8
  Experience n=200 mean=0.354 p95=0.411 p99=0.542 ms work=1870.3
  FluidPush n=200 mean=0.109 p95=0.125 p99=0.134 ms work=2301.9
  Vehicles n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Villagers n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  MobAi n=200 mean=4.577 p95=6.692 p99=7.234 ms work=1395.3
  Pathfinding n=200 mean=1.687 p95=5.154 p99=11.796 ms work=12.2
  Projectiles n=200 mean=0.517 p95=5.515 p99=6.244 ms work=94.6
  FallingBlocks n=200 mean=0.000 p95=0.001 p99=0.002 ms work=0.0
  Tnt n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  BlockEntities n=200 mean=0.145 p95=0.168 p99=0.220 ms work=2782.6
  Replication n=200 mean=2.037 p95=3.169 p99=3.962 ms work=1009.9
[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=10.85 ms | p95=16.61 ms | p99=23.16 ms | max=27.58 ms | Process RSS: 0.0 MiB
```

### p5-before-3

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.283/0.292/0.298 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=0.330/0.356/0.591 enqueue-to-flush=0.331/0.358/0.593 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=0.620/0.703/0.708 enqueue-to-flush=0.621/0.705/0.710 max_unacked_after_tick=0
  Input n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Pause n=200 mean=0.002 p95=0.003 p99=0.004 ms work=0.0
  Clock n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Partitions n=200 mean=0.166 p95=0.226 p99=0.233 ms work=4471.5
  ScheduledBlocks n=200 mean=0.000 p95=0.001 p99=0.002 ms work=0.0
  ChunkStreaming n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  WorldSimulation n=200 mean=0.285 p95=0.328 p99=0.482 ms work=0.0
  Cooldowns n=200 mean=0.004 p95=0.005 p99=0.005 ms work=0.0
  Activation n=200 mean=0.112 p95=0.121 p99=0.386 ms work=4471.5
  Mining n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Survival n=200 mean=0.001 p95=0.001 p99=0.003 ms work=50.0
  Environment n=200 mean=0.629 p95=0.749 p99=0.809 ms work=745.1
  Items n=200 mean=0.298 p95=0.337 p99=0.359 ms work=446.9
  Experience n=200 mean=0.181 p95=0.208 p99=0.292 ms work=927.5
  FluidPush n=200 mean=0.221 p95=0.245 p99=0.253 ms work=1141.9
  Vehicles n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Villagers n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  MobAi n=200 mean=4.795 p95=6.406 p99=7.012 ms work=695.1
  Pathfinding n=200 mean=4.875 p95=14.294 p99=35.211 ms work=6.0
  Projectiles n=200 mean=0.585 p95=6.395 p99=6.709 ms work=47.1
  FallingBlocks n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Tnt n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  BlockEntities n=200 mean=0.337 p95=0.381 p99=0.413 ms work=0.0
  Replication n=200 mean=1.375 p95=1.909 p99=2.568 ms work=1376.0
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=13.87 ms | p95=24.65 ms | p99=50.54 ms | max=52.11 ms | Process RSS: 0.0 MiB

  Input n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Pause n=200 mean=0.003 p95=0.004 p99=0.005 ms work=0.0
  Clock n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Partitions n=200 mean=0.343 p95=0.514 p99=0.555 ms work=8944.7
  ScheduledBlocks n=200 mean=0.001 p95=0.001 p99=0.002 ms work=0.0
  ChunkStreaming n=200 mean=0.001 p95=0.001 p99=0.001 ms work=0.0
  WorldSimulation n=200 mean=0.308 p95=0.350 p99=0.580 ms work=0.0
  Cooldowns n=200 mean=0.009 p95=0.010 p99=0.010 ms work=0.0
  Activation n=200 mean=0.221 p95=0.246 p99=0.708 ms work=8944.7
  Mining n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  Survival n=200 mean=0.002 p95=0.003 p99=0.003 ms work=50.0
  Environment n=200 mean=1.299 p95=1.644 p99=1.715 ms work=1445.3
  Items n=200 mean=0.621 p95=0.685 p99=0.728 ms work=906.8
  Experience n=200 mean=0.382 p95=0.448 p99=0.574 ms work=1870.3
  FluidPush n=200 mean=0.450 p95=0.504 p99=0.525 ms work=2301.9
  Vehicles n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Villagers n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  MobAi n=200 mean=16.519 p95=20.826 p99=22.540 ms work=1395.3
  Pathfinding n=200 mean=9.670 p95=28.175 p99=74.388 ms work=12.2
  Projectiles n=200 mean=2.177 p95=23.921 p99=24.874 ms work=94.6
  FallingBlocks n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  Tnt n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  BlockEntities n=200 mean=0.681 p95=0.818 p99=0.847 ms work=0.0
  Replication n=200 mean=3.143 p95=4.432 p99=6.074 ms work=2764.2
[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=35.83 ms | p95=58.14 ms | p99=102.95 ms | max=115.45 ms | Process RSS: 0.0 MiB
```

### p5-after-3

```text
=== ZCraft Stress & Performance Benchmark (release) ===

[actions] idle players=50 ticks=200 p50/p95/p99 ms tick=0.233/0.247/0.249 enqueue-to-flush=n/a max_unacked_after_tick=0
[actions] mining players=50 ticks=200 p50/p95/p99 ms tick=0.293/0.338/0.612 enqueue-to-flush=0.295/0.341/0.614 max_unacked_after_tick=0
[actions] restart players=50 ticks=200 p50/p95/p99 ms tick=0.559/0.581/0.593 enqueue-to-flush=0.561/0.582/0.595 max_unacked_after_tick=0
  Input n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Pause n=200 mean=0.001 p95=0.002 p99=0.006 ms work=0.0
  Clock n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Partitions n=200 mean=0.175 p95=0.230 p99=0.236 ms work=4471.5
  ScheduledBlocks n=200 mean=0.000 p95=0.001 p99=0.002 ms work=0.0
  ChunkStreaming n=200 mean=0.000 p95=0.001 p99=0.002 ms work=50.0
  WorldSimulation n=200 mean=0.294 p95=0.420 p99=0.485 ms work=0.0
  Cooldowns n=200 mean=0.002 p95=0.004 p99=0.005 ms work=1782.0
  Activation n=200 mean=0.113 p95=0.125 p99=0.393 ms work=4471.5
  Mining n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Survival n=200 mean=0.001 p95=0.003 p99=0.005 ms work=50.0
  Environment n=200 mean=0.131 p95=0.150 p99=0.157 ms work=745.1
  Items n=200 mean=0.170 p95=0.192 p99=0.194 ms work=446.9
  Experience n=200 mean=0.189 p95=0.214 p99=0.280 ms work=927.5
  FluidPush n=200 mean=0.065 p95=0.074 p99=0.076 ms work=1141.9
  Vehicles n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  Villagers n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  MobAi n=200 mean=2.075 p95=3.220 p99=3.597 ms work=695.1
  Pathfinding n=200 mean=0.884 p95=2.790 p99=6.077 ms work=6.0
  Projectiles n=200 mean=0.229 p95=2.503 p99=2.570 ms work=47.1
  FallingBlocks n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  Tnt n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  BlockEntities n=200 mean=0.094 p95=0.117 p99=0.138 ms work=1409.6
  Replication n=200 mean=0.998 p95=1.466 p99=1.920 ms work=506.9
[6b] hecs ECS Mixed Workload (5000 entities: 50 players + 1732 mobs + 1732 items + 990 XP orbs + 496 projectiles, 200 ticks):
    MSPT avg=5.42 ms | p95=8.72 ms | p99=13.45 ms | max=15.10 ms | Process RSS: 0.0 MiB

  Input n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Pause n=200 mean=0.002 p95=0.003 p99=0.007 ms work=0.0
  Clock n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Partitions n=200 mean=0.360 p95=0.465 p99=0.479 ms work=8944.7
  ScheduledBlocks n=200 mean=0.001 p95=0.001 p99=0.004 ms work=0.0
  ChunkStreaming n=200 mean=0.001 p95=0.001 p99=0.002 ms work=50.0
  WorldSimulation n=200 mean=0.301 p95=0.499 p99=0.594 ms work=0.0
  Cooldowns n=200 mean=0.004 p95=0.006 p99=0.007 ms work=3532.0
  Activation n=200 mean=0.207 p95=0.218 p99=0.715 ms work=8944.7
  Mining n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Survival n=200 mean=0.002 p95=0.003 p99=0.005 ms work=50.0
  Environment n=200 mean=0.240 p95=0.286 p99=0.320 ms work=1445.3
  Items n=200 mean=0.327 p95=0.377 p99=0.405 ms work=906.8
  Experience n=200 mean=0.349 p95=0.401 p99=0.557 ms work=1870.3
  FluidPush n=200 mean=0.108 p95=0.122 p99=0.137 ms work=2301.9
  Vehicles n=200 mean=0.000 p95=0.000 p99=0.001 ms work=0.0
  Villagers n=200 mean=0.000 p95=0.000 p99=0.000 ms work=0.0
  MobAi n=200 mean=4.728 p95=6.568 p99=9.195 ms work=1395.3
  Pathfinding n=200 mean=1.674 p95=5.218 p99=11.751 ms work=12.2
  Projectiles n=200 mean=0.496 p95=5.444 p99=5.564 ms work=94.6
  FallingBlocks n=200 mean=0.000 p95=0.001 p99=0.002 ms work=0.0
  Tnt n=200 mean=0.000 p95=0.001 p99=0.001 ms work=0.0
  BlockEntities n=200 mean=0.140 p95=0.164 p99=0.203 ms work=2782.6
  Replication n=200 mean=2.061 p95=3.286 p99=4.147 ms work=1009.9
[6b] hecs ECS Mixed Workload (10000 entities: 50 players + 3482 mobs + 3482 items + 1990 XP orbs + 996 projectiles, 200 ticks):
    MSPT avg=11.00 ms | p95=18.44 ms | p99=31.02 ms | max=40.27 ms | Process RSS: 0.0 MiB
```

---

# P8 实体网络同步与出站背压优化对照（内存 + MSPT）

在 macOS arm64 上使用 `rustc 1.99.1`、Cargo release（`/usr/bin/time -l <bin> --actor-ecs`），对 **P5.2 优化后（`b391d16`）**与 **P8 工作区（统一 `SpatialEntityTracker` 按视野下发 + 连接出站双上限背压）**执行三轮交替测试（`p5.2-1 / p8-1 / p5.2-2 / p8-2 / p5.2-3 / p8-3`）。下表取三轮结果的中位数。

## 进程内存与总体开销（`/usr/bin/time -l`，完整 `--actor-ecs` 含 5k + 10k 负载）

| 指标 | P5.2 (`b391d16`) | P8 | 变化 |
|---|---:|---:|---:|
| Maximum Resident Set Size (Max RSS) | 77.02 MiB (80,756,736 B) | **42.75 MiB** (44,826,624 B) | **-34.27 MiB (-44.5%)** |
| Peak Memory Footprint (`phys_footprint`) | 54.53 MiB (57,181,376 B) | **37.69 MiB** (39,519,296 B) | **-16.84 MiB (-30.9%)** |
| 用户态总 CPU 时间 (`user`) | 4.13 s | **2.63 s** | **-36.3%** |
| 退休指令数 (`instructions retired`) | 44.56 B | **30.70 B** | **-31.1%** |

## 混合实体 MSPT 对照（200 tick，开启分阶段采样，单位 ms）

| 起始实体数 | 版本 | 平均 MSPT | Tick p95 | Tick p99 | Tick max | 相对 P5.2 | 相对 P5 优化前 |
|---|---|---:|---:|---:|---:|---:|---:|
| 5000 | P5.2 | 5.10 | 7.70 | 11.27 | 12.23 | — | 2.73× |
| 5000 | **P8** | **3.58** | **5.46** | **9.11** | **9.65** | **-29.8% (1.42×)** | **3.89×** |
| 10000 | P5.2 | 10.47 | 15.78 | 23.54 | 27.17 | — | 3.42× |
| 10000 | **P8** | **7.26** | **11.25** | **17.73** | **21.04** | **-30.7% (1.44×)** | **4.94×** |

## 10,000 实体关键阶段耗时对照（三轮中位数，单位 ms）

| 阶段 | P5.2 mean | P5.2 p99 | P5.2 work | P8 mean | P8 p99 | P8 work | 降幅（mean / p99） |
|---|---:|---:|---:|---:|---:|---:|---:|
| Survival | 0.001 | 0.004 | 50.0 | 0.001 | 0.002 | 50.0 | — |
| MobAi | 4.433 | 6.705 | 1395.3 | **2.311** | **2.789** | 1395.3 | **-47.9% / -58.4%** |
| Pathfinding | 1.620 | 11.768 | 12.2 | 1.622 | 11.761 | 12.2 | 0.0% |
| Projectiles | 0.494 | 5.636 | 94.6 | **0.126** | **1.477** | 94.6 | **-74.5% / -73.8%** |
| Replication | 1.948 | 3.765 | 1009.9 | **1.227** | **2.533** | 1099.5 | **-37.0% / -32.7%** |

> 注：所有 50 名玩家与 10,000 个实体均保持在线且模拟工作量（`Survival=50.0`、`MobAi=1395.3`、`Pathfinding=12.2`、`Projectiles=94.6`）完全一致；`Replication` 工作量由 1009.9 增至 1099.5（+89.6）是因为飞行弹射物已统一转入 `Transform.dirty` 增量同步（取代原先 `Projectiles` 阶段内的 `broadcast_chunk_in_dimension`），但得益于消除重复 `AddEntity` 与按观察者合并 `BundleDelimiter`，`Replication` 耗时仍下降 37.0%。

## P8 交替测量原始摘要

```text
p5.2-1: 5k avg=5.15 p95=7.70 p99=11.41 max=12.11 | 10k avg=10.50 p95=15.94 p99=24.21 max=27.17 | RSS=81084416 (77.33 MiB) | footprint=57443520 (54.78 MiB)
p8-1:   5k avg=3.58 p95=5.49 p99=9.50  max=9.65  | 10k avg=7.27  p95=11.25 p99=17.73 max=20.80 | RSS=44810240 (42.73 MiB) | footprint=39502912 (37.67 MiB)
p5.2-2: 5k avg=5.10 p95=7.60 p99=11.27 max=12.23 | 10k avg=10.45 p95=15.78 p99=22.75 max=25.91 | RSS=80543744 (76.81 MiB) | footprint=57099392 (54.45 MiB)
p8-2:   5k avg=3.59 p95=5.46 p99=9.11  max=9.57  | 10k avg=7.19  p95=11.03 p99=17.60 max=21.47 | RSS=44826624 (42.75 MiB) | footprint=39535744 (37.70 MiB)
p5.2-3: 5k avg=5.10 p95=7.85 p99=10.85 max=12.33 | 10k avg=10.47 p95=15.78 p99=23.54 max=27.70 | RSS=80756736 (77.02 MiB) | footprint=57181376 (54.53 MiB)
p8-3:   5k avg=3.57 p95=5.44 p99=9.10  max=9.72  | 10k avg=7.26  p95=11.31 p99=18.61 max=21.04 | RSS=44826624 (42.75 MiB) | footprint=39519296 (37.69 MiB)
```

## P10 · AI 查询、寻路与观察者同步

在同一台 macOS arm64 机器上，用 rustc 1.99.1 分别构建 P9（`78f27c3`）和 P10。使用相同的 `cargo build --locked --release --example stress_bench`，保存各自的可执行文件。编译和回归测试结束后，按 P9、P10 顺序交替运行三轮 `/usr/bin/time -l <binary> --actor-ecs`。下表取各指标三轮中位数，时间单位为毫秒。每个规模每轮采样 200 tick。

| 实体数 | 版本 | 平均 MSPT | p95 | p99 | 最大值 | AI 均值（扣除寻路） | 寻路均值 | 同步均值 |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 5,000 | P9 | 3.71 | 5.73 | 9.83 | 10.25 | 0.945 | 0.852 | 0.651 |
| 5,000 | P10 | 3.50 | 5.51 | 9.02 | 9.81 | 0.786 | 0.783 | 0.673 |
| 10,000 | P9 | 7.59 | 11.62 | 17.95 | 21.46 | 2.404 | 1.639 | 1.401 |
| 10,000 | P10 | 6.95 | 10.58 | 17.34 | 20.50 | 1.837 | 1.555 | 1.413 |

六次运行的每 tick 平均工作量一致。按活跃生物、寻路次数、同步工作量排列，5,000 实体为 695.1、6.0、551.6，10,000 实体为 1395.3、12.2、1099.5。连续动作各场景 tick 结束时未确认数均为零。

10,000 实体平均 MSPT 降低 8.4%，主要来自 AI 阶段（降低 23.6%）。两个规模的同步均值均略升。整个进程的峰值 RSS 中位数从 41.88 增至 42.52 MiB，峰值 memory footprint 从 36.85 增至 37.55 MiB。每个 ServerLevel 会保留寻路缓冲区容量。本次未统计分配次数，无法单独归因内存变化。三轮短测只反映该混合负载。

| 轮次 | 版本 | 5k 平均 / p95 / p99 | 10k 平均 / p95 / p99 | 峰值 RSS（MiB） |
|---:|---|---|---|---:|
| 1 | P9 | 3.71 / 5.73 / 9.03 | 7.55 / 11.62 / 17.72 | 42.39 |
| 1 | P10 | 3.52 / 5.51 / 9.02 | 6.95 / 10.58 / 18.47 | 42.52 |
| 2 | P9 | 3.70 / 5.58 / 9.83 | 7.63 / 11.66 / 17.95 | 41.84 |
| 2 | P10 | 3.50 / 5.64 / 9.55 | 6.91 / 10.96 / 17.07 | 42.36 |
| 3 | P9 | 3.86 / 6.48 / 10.89 | 7.59 / 11.57 / 19.21 | 41.88 |
| 3 | P10 | 3.48 / 5.17 / 8.85 | 6.95 / 10.39 / 17.34 | 42.80 |

## P11 · 实体同步与网络复制

在同一台 macOS arm64 机器上用 rustc 1.99.1 构建 release。沿用 P10（`3a34505`）可执行文件，与 P11 交替运行三轮 `/usr/bin/time -l <binary> --actor-ecs`。每个规模每轮 200 tick，关闭同步分项计时。表中时间单位为毫秒，各列单独取三轮中位数。同步包含可见性变更、出站批量发送和溢出处理。

| 实体数 | 版本 | 平均 MSPT | p95 | p99 | 同步均值 | 同步 p95 | 同步 p99 |
|---:|---|---:|---:|---:|---:|---:|---:|
| 5,000 | P10 | 3.48 | 5.43 | 8.71 | 0.671 | 1.167 | 1.671 |
| 5,000 | P11 | 3.03 | 4.96 | 8.78 | 0.333 | 0.585 | 0.653 |
| 10,000 | P10 | 6.99 | 10.81 | 17.56 | 1.449 | 2.619 | 3.415 |
| 10,000 | P11 | 6.06 | 9.83 | 16.66 | 0.800 | 1.300 | 1.484 |

每轮每 tick 脏变换均值为 551.6 和 1099.5，连续动作场景 tick 结束时未确认数均为零。P11 额外断言所有混合负载客户端均未触发队列溢出。下表列出三轮原始均值及整个进程的峰值 RSS。

| 轮次 | 版本 | 5k MSPT | 5k 同步 | 10k MSPT | 10k 同步 | RSS（MiB） |
|---:|---|---:|---:|---:|---:|---:|
| 1 | P10 | 3.48 | 0.676 | 6.91 | 1.399 | 42.52 |
| 1 | P11 | 3.00 | 0.329 | 6.06 | 0.800 | 42.92 |
| 2 | P10 | 3.50 | 0.671 | 7.03 | 1.470 | 42.95 |
| 2 | P11 | 3.08 | 0.341 | 6.06 | 0.778 | 42.86 |
| 3 | P10 | 3.48 | 0.660 | 6.99 | 1.449 | 42.78 |
| 3 | P11 | 3.03 | 0.333 | 6.11 | 0.801 | 42.42 |

10,000 实体平均 MSPT 下降 13.3%，同步均值下降 44.8%，峰值 RSS 中位数从 42.78 增至 42.86 MiB（约 +0.2%），达到 P11 三项目标。5,000 实体的整 tick p99 略升 0.07 ms。三轮短测不代表长期运行或真实 TCP 吞吐。

### 同步分项诊断

单独执行 `ZCRAFT_PROFILE_REPLICATION=1 cargo run --locked --release --example stress_bench -- --actor-ecs`。对照版本为只加入分项计时和客户端溢出断言的 P10。下表为各一次诊断运行中 10,000 实体的每 tick 均值。逐实体计时有开销，不参与上述验收。

| 阶段 | 对照（ms） | P11（ms） | 两版平均工作量 |
|---|---:|---:|---|
| ReplicationTransforms | 0.724 | 0.520 | 8,938.8 个存活实体 |
| ↳ ReplicationEncode | 0.122 | 0.080 | 1,065.9 个移动相关包 |
| ↳ ReplicationBroadcast | 0.507 | 0.180 | 11,189.2 份面向观察者的包 |
| ReplicationVisibility | 0.520 | 0.084 | 1 个维度 |
| ReplicationFlush | 0.283 | 0.218 | 11,952.1 个出站包 |

编码和广播包含在 Transforms 内。P11 将空间索引更新从 Visibility 移到 Transforms，合并两项比较为 1.244 → 0.604 ms。Flush 包括其他系统暂存的包及溢出摘除。P11 三轮 5k 和 10k 计时窗口中，玩家出站向量每轮分别扩容 9 和 20 次。该计数只覆盖这些向量，不代表全部堆分配或分配耗时。

## P12 · AI 与寻路预算

在 macOS arm64、rustc 1.99.1 上用 `cargo build --locked --release --example stress_bench` 构建。按 P11（`df45c33`）、P12 无限制、P12 默认顺序交替测量三轮，每轮每个规模 200 tick。使用 `/usr/bin/time -l` 记录整个进程峰值 RSS。时间为毫秒，各指标独立取三轮中位数。本节使用同期重测的 P11 数据。

```sh
ZCRAFT_AI_UNLIMITED=1 target/release/examples/stress_bench --actor-ecs
target/release/examples/stress_bench --actor-ecs
```

基准程序也接受 `ZCRAFT_AI_BUDGET=24,160`，依次指定寻路和漫步额度。设置 `ZCRAFT_AI_UNLIMITED` 优先。正式服务器使用[世界配置](CONFIG.md)。

| 实体数 | 版本 | 平均 MSPT | p95 | p99 | 最大值 | 寻路均值 | 寻路 p99 |
|---:|---|---:|---:|---:|---:|---:|---:|
| 5,000 | P11 | 3.33 | 5.64 | 9.25 | 9.42 | 0.868 | 6.641 |
| 5,000 | P12 无限制 | 3.36 | 5.46 | 9.78 | 10.29 | 0.879 | 5.876 |
| 5,000 | P12 默认 | 3.17 | 5.36 | 10.18 | 11.16 | 0.808 | 5.462 |
| 10,000 | P11 | 7.13 | 11.42 | 20.17 | 23.31 | 1.824 | 13.978 |
| 10,000 | P12 无限制 | 6.77 | 10.89 | 19.68 | 20.39 | 1.765 | 13.963 |
| 10,000 | P12 默认 | 6.85 | 12.12 | 15.28 | 16.27 | 1.771 | 9.802 |

10,000 实体默认配置相对 P11 的整 tick p99 下降 24.2%，p95 上升 0.70 ms。相对同一可执行文件的无限制模式，p99 下降 22.4%，平均 MSPT 增加 0.08 ms。5,000 实体的整 tick p99 相对 P11 上升 0.93 ms。三组峰值 RSS 中位数依次为 42.55、41.91、41.05 MiB。短测中每轮 p99 仅取决于少数 tick，不能推断所有负载都会改善。

### 工作量和等待

下表每格依次为 A* 搜索和随机漫步启动。三轮计数相同。延后量按每 tick 等待的请求数累计，同一生物连续等待会重复计数。

| 实体数 | 模式 | 单 tick 启动峰值 | 启动总数 | 延后累计 | 最长等待（tick） |
|---:|---|---:|---:|---:|---:|
| 5,000 | 无限制 | 28 / 718 | 1200 / 1614 | 0 / 0 | 0 / 0 |
| 5,000 | 默认 | 24 / 160 | 1158 / 1623 | 4 / 1272 | 1 / 4 |
| 10,000 | 无限制 | 56 / 1441 | 2432 / 3242 | 0 / 0 | 0 / 0 |
| 10,000 | 默认 | 24 / 160 | 2421 / 3135 | 155 / 5769 | 1 / 9 |

选择 24 / 160 兼顾战斗响应和突发负载。在本场景中寻路最多延后 1 tick，漫步最多延后 9 tick。调参时 24 / 64 会使同时就绪的 1441 次漫步需要至少 23 tick 才能全部启动。实际等待随请求量和目标变化而变化。随机漫步目的地取决于启动 tick，延后会改变后续路径及工作量。连续动作确认与客户端队列溢出检查均通过。

### 10,000 实体原始数据

| 轮次 | P11 平均 / p95 / p99 | P12 无限制平均 / p95 / p99 | P12 默认平均 / p95 / p99 |
|---:|---|---|---|
| 1 | 6.89 / 11.66 / 19.52 | 6.85 / 10.89 / 19.68 | 6.97 / 12.12 / 15.28 |
| 2 | 7.13 / 11.14 / 20.48 | 6.65 / 10.26 / 20.25 | 6.85 / 12.01 / 14.58 |
| 3 | 7.34 / 11.42 / 20.17 | 6.77 / 11.53 / 19.67 | 6.65 / 12.84 / 15.62 |

## P13 · ECS 组件布局与缓存局部性

在 macOS arm64、rustc 1.99.1 上用 `cargo build --locked --release --example stress_bench` 分别构建 P12（`c97ebd7`）与 P13。编译与回归测试结束后，按 P12、P13 顺序交替执行 5 轮 `/usr/bin/time -l <binary> --actor-ecs`（每规模每轮 200 tick，默认 AI 预算 24 / 160）。表中时间单位为毫秒，各指标独立取 5 轮中位数。

### 实测组件大小与对齐

| 组件 | 变更前（字节 / 对齐） | P13（字节 / 对齐） | 说明 |
|---|---:|---:|---|
| `GoalSelector` | 32 / 8 | **14 / 2** | `Vec<MobGoal>` 改为 `tinyvec::ArrayVec<[MobGoal; 9]>`，消除单生物堆分配 |
| `MobCore` | 48 / 8 | **32 / 4** | 内联 `GoalSelector` 后缩减 16 字节 |
| `EntityIdentity` | 56 / 8 | 56 / 8 | — |
| `Transform` | 40 / 8 | 40 / 8 | — |
| `Velocity` / `Collider` / `ActivationState` | 24 / 16 / 16（对齐 8） | 同左 | — |
| `LivingStats` / `PlayerState` | 48 / 8（对齐 8） | 同左 | `PlayerState` 保持指针大小 |
| `MobNavigation` / `MobCombatTarget` | 112（对齐 8）/ 40（对齐 4） | 同左 | — |
| `ItemEntityData` / `ExperienceOrbData` | 24（对齐 8）/ 12（对齐 4） | 同左 | — |
| `ProjectileData` | 96 / 8 | 96 / 8 | — |

### 混合实体与阶段耗时（5 轮中位数）

| 实体数 | 版本 | 平均 MSPT | p95 | p99 | 最大值 | Items | Experience | MobAi | Pathfinding | Replication |
|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 5,000 | P12 | 3.00 | 4.92 | 8.49 | 10.81 | 0.166 | 0.187 | 0.782 | 0.752 | 0.322 |
| 5,000 | P13 | **2.78** | **4.71** | **8.35** | **10.39** | **0.115** | **0.101** | **0.720** | 0.756 | 0.316 |
| 10,000 | P12 | 6.03 | 9.99 | 13.06 | 13.47 | 0.327 | 0.349 | 1.814 | 1.557 | 0.770 |
| 10,000 | P13 | **5.63** | **9.56** | **12.47** | **13.18** | **0.221** | **0.178** | **1.712** | 1.564 | 0.747 |

10,000 实体平均 MSPT 下降 **6.6%**（6.03 → 5.63 ms），p95 下降 **4.3%**，p99 下降 **4.5%**；5,000 实体平均 MSPT 下降 **7.3%**（3.00 → 2.78 ms）。主要收益来自按维度线性分组（`PlayerGroups<T>`）免除每实体字符串哈希与冗余维度过滤、AI 单份玩家网格同时求最近可见与可攻击目标，以及内联 `GoalSelector` 后的更紧凑 `MobCore`：10,000 实体下 `Items` 均值下降 **32.4%**（0.327 → 0.221 ms），`Experience` 均值下降 **49.0%**（0.349 → 0.178 ms），`MobAi` 均值下降 **5.6%**（1.814 → 1.712 ms）。整进程峰值 RSS 中位数由 **42.17 MiB 降至 41.55 MiB**（-1.5%），峰值 memory footprint 由 **37.22 MiB 降至 36.53 MiB**（-1.9%）。

10 次运行的工作量计数完全一致：5,000 实体为 `Items=446.9`、`Experience=927.5`、`MobAi=697.8`、`Pathfinding=5.8`、`Replication=545.7`，AI 寻路/漫步启动总数 `1158 / 1623`、延后累计 `4 / 1272`、最长等待 `1 / 4` tick；10,000 实体为 `Items=906.8`、`Experience=1870.3`、`MobAi=1391.6`、`Pathfinding=12.1`、`Replication=1081.7`，AI 启动总数 `2421 / 3135`、延后累计 `155 / 5769`、最长等待 `1 / 9` tick。连续动作 `idle`/`mining`/`restart` tick 结束时未确认数均为 0，所有客户端无出站队列溢出。

### 5 轮原始数据

| 轮次 | 版本 | 5k 平均 / p95 / p99 | 10k 平均 / p95 / p99 | 10k Items / Exp / MobAi | 峰值 RSS（MiB） |
|---:|---|---|---|---|---:|
| 1 | P12 | 3.01 / 4.96 / 9.07 | 5.98 / 10.49 / 12.89 | 0.322 / 0.344 / 1.792 | 42.17 |
| 1 | P13 | 2.77 / 4.71 / 8.35 | 5.63 / 9.55 / 12.47 | 0.221 / 0.178 / 1.712 | 41.58 |
| 2 | P12 | 2.97 / 4.92 / 8.49 | 6.01 / 9.87 / 13.36 | 0.327 / 0.348 / 1.814 | 42.39 |
| 2 | P13 | 2.76 / 4.62 / 8.24 | 5.61 / 9.80 / 12.25 | 0.221 / 0.177 / 1.708 | 41.55 |
| 3 | P12 | 2.96 / 4.95 / 8.84 | 6.03 / 9.80 / 12.56 | 0.327 / 0.349 / 1.809 | 42.00 |
| 3 | P13 | 2.78 / 4.71 / 8.98 | 5.61 / 9.56 / 12.28 | 0.221 / 0.177 / 1.702 | 41.52 |
| 4 | P12 | 3.00 / 4.87 / 8.43 | 6.08 / 9.99 / 13.25 | 0.333 / 0.353 / 1.824 | 42.12 |
| 4 | P13 | 2.85 / 4.77 / 8.24 | 5.81 / 10.43 / 13.39 | 0.226 / 0.183 / 1.752 | 41.44 |
| 5 | P12 | 3.01 / 4.92 / 8.47 | 6.12 / 10.87 / 13.06 | 0.335 / 0.355 / 1.839 | 42.33 |
| 5 | P13 | 2.78 / 4.68 / 8.80 | 5.69 / 9.37 / 13.11 | 0.223 / 0.179 / 1.719 | 41.64 |
