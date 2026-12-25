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
