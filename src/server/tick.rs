//! Atomic tick metrics, rolling MSPT percentiles, and process memory sampling
//! shared between `ServerLevel`, `/perf`, and the interactive console.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tracing::warn;

use crate::core::TICKS_PER_SECOND;

/// Default maximum number of ticks to catch up after a stall before fast-forwarding (Paper default = 5).
pub const DEFAULT_CATCHUP_TICKS: u32 = 5;

/// Default nominal tick duration (50ms at 20 TPS).
pub const DEFAULT_TICK_DURATION: Duration =
    Duration::from_nanos(1_000_000_000 / TICKS_PER_SECOND as u64);

/// Minimum interval between repeated overload warning logs (vanilla = 15 seconds).
const OVERLOAD_WARN_INTERVAL: Duration = Duration::from_secs(15);

/// Minimum configurable tick rate (vanilla `TickRateManager.MIN_TICKRATE`).
pub const MIN_TICK_RATE: f32 = 1.0;

/// Maximum configurable tick rate.
pub const MAX_TICK_RATE: f32 = 10_000.0;

/// Vanilla-style tick rate controller (`net.minecraft.world.TickRateManager`).
///
/// Manages nominal TPS (`tick_rate`), world freeze (`frozen`), and zero-wait tick sprinting
/// (`sprint_ticks_remaining`), driving [`TickScheduler`] and `ServerLevel::tick`.
#[derive(Debug, Clone)]
pub struct TickRateManager {
    tick_rate: f32,
    frozen: bool,
    sprint_ticks_remaining: u64,
}

impl Default for TickRateManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TickRateManager {
    pub fn new() -> Self {
        Self {
            tick_rate: TICKS_PER_SECOND as f32,
            frozen: false,
            sprint_ticks_remaining: 0,
        }
    }

    /// Returns the configured target ticks per second (default `20.0`).
    pub fn tick_rate(&self) -> f32 {
        self.tick_rate
    }

    /// Sets target TPS (clamped to `MIN_TICK_RATE..=MAX_TICK_RATE`) and returns the effective value.
    pub fn set_tick_rate(&mut self, rate: f32) -> f32 {
        let clamped = if rate.is_finite() {
            rate.clamp(MIN_TICK_RATE, MAX_TICK_RATE)
        } else {
            TICKS_PER_SECOND as f32
        };
        self.tick_rate = clamped;
        clamped
    }

    /// Returns the nominal duration of a single tick at the current `tick_rate`.
    pub fn tick_duration(&self) -> Duration {
        let nanos = (1_000_000_000.0 / f64::from(self.tick_rate))
            .round()
            .max(1.0) as u64;
        Duration::from_nanos(nanos)
    }

    /// Returns `true` when world simulation is frozen.
    pub fn is_frozen(&self) -> bool {
        self.frozen
    }

    /// Freezes or unfreezes world time, weather, scheduled ticks, and non-player entities.
    pub fn set_frozen(&mut self, frozen: bool) {
        self.frozen = frozen;
    }

    /// Returns `true` while tick sprinting is active.
    pub fn is_sprinting(&self) -> bool {
        self.sprint_ticks_remaining > 0
    }

    /// Returns the remaining number of sprint ticks.
    pub fn sprint_ticks_remaining(&self) -> u64 {
        self.sprint_ticks_remaining
    }

    /// Starts sprinting for `ticks` game ticks with zero sleep between ticks.
    pub fn start_sprint(&mut self, ticks: u64) {
        self.sprint_ticks_remaining = ticks;
    }

    /// Stops any active sprint and returns the remaining ticks that were cancelled.
    pub fn stop_sprint(&mut self) -> u64 {
        std::mem::take(&mut self.sprint_ticks_remaining)
    }

    /// Returns `true` if world simulation should advance this tick (not frozen, or actively sprinting).
    pub fn runs_normally(&self) -> bool {
        !self.frozen || self.sprint_ticks_remaining > 0
    }

    /// Consumes one sprint tick if sprinting is active. Returns `true` if a sprint tick was consumed.
    pub fn consume_sprint_tick(&mut self) -> bool {
        if self.sprint_ticks_remaining > 0 {
            self.sprint_ticks_remaining -= 1;
            true
        } else {
            false
        }
    }

    /// Synchronizes `scheduler`'s tick duration with this manager's configured `tick_rate`.
    pub fn sync_scheduler(&self, scheduler: &mut TickScheduler) {
        scheduler.set_tick_duration(self.tick_duration());
    }
}

/// Outcome of advancing [`TickScheduler`] at the start of a tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TickStep {
    /// How far behind the scheduled deadline this tick started (`Duration::ZERO` when on time).
    pub behind: Duration,
    /// Number of ticks fast-forwarded (skipped) because lag exceeded `catchup_ticks`.
    pub skipped_ticks: u64,
}

/// Paper-style absolute-deadline tick scheduler with bounded catchup and time-budget queries.
///
/// Mirrors `MinecraftServer.runServer` / `haveTime`:
/// - Advances `next_deadline` by `tick_duration` each tick to preserve phase and 20 TPS.
/// - When lagging by `<= catchup_ticks * tick_duration`, allows immediate back-to-back catchup ticks.
/// - When lagging by `> catchup_ticks * tick_duration`, fast-forwards `next_deadline` to
///   `now + tick_duration` and emits a `Can't keep up!` warning.
/// - Exposes [`Self::have_time`] / [`Self::have_time_at`] so tick phases can defer non-critical work
///   when the current tick's time budget is exhausted.
#[derive(Debug, Clone)]
pub struct TickScheduler {
    tick_duration: Duration,
    catchup_ticks: u32,
    next_deadline: Instant,
    last_overload_log: Option<Instant>,
}

impl TickScheduler {
    /// Creates a scheduler starting at `now` with default 20 TPS (50ms) and 5-tick catchup.
    pub fn new(now: Instant) -> Self {
        Self::with_config(now, DEFAULT_TICK_DURATION, DEFAULT_CATCHUP_TICKS)
    }

    /// Creates a scheduler with custom tick duration and catchup limit.
    pub fn with_config(now: Instant, tick_duration: Duration, catchup_ticks: u32) -> Self {
        Self {
            tick_duration: tick_duration.max(Duration::from_nanos(1)),
            catchup_ticks,
            next_deadline: now,
            last_overload_log: None,
        }
    }

    /// Returns the absolute deadline for the next tick (also the end of the current tick's budget).
    pub fn next_deadline(&self) -> Instant {
        self.next_deadline
    }

    /// Returns the configured duration of a single tick.
    pub fn tick_duration(&self) -> Duration {
        self.tick_duration
    }

    /// Updates the tick duration (used by `TickRateManager` when tick rate changes).
    pub fn set_tick_duration(&mut self, tick_duration: Duration) {
        self.tick_duration = tick_duration.max(Duration::from_nanos(1));
    }

    /// Returns the maximum number of ticks allowed to catch up before skipping.
    pub fn catchup_ticks(&self) -> u32 {
        self.catchup_ticks
    }

    /// Resets the deadline to `now` (e.g. after waking from idle pause or finishing a sprint).
    pub fn reset_deadline(&mut self, now: Instant) {
        self.next_deadline = now;
    }

    /// Advances the scheduler at the start of a tick at wall-clock `now`.
    ///
    /// After this call, [`Self::next_deadline`] holds the target start time of the *next* tick,
    /// which is also the end of the current tick's time budget for [`Self::have_time`].
    pub fn begin_tick(&mut self, now: Instant) -> TickStep {
        let behind = now.saturating_duration_since(self.next_deadline);
        let max_catchup = self.tick_duration.saturating_mul(self.catchup_ticks);

        if behind > max_catchup {
            let tick_ns = self.tick_duration.as_nanos().max(1);
            let ticks_behind = (behind.as_nanos() / tick_ns) as u64;
            let skipped_ticks = ticks_behind.max(1);
            self.next_deadline = now + self.tick_duration;

            let should_log = self
                .last_overload_log
                .is_none_or(|prev| now.saturating_duration_since(prev) >= OVERLOAD_WARN_INTERVAL);
            if should_log {
                self.last_overload_log = Some(now);
                warn!(
                    behind_ms = behind.as_millis() as u64,
                    ticks_behind = skipped_ticks,
                    "Can't keep up! Is the server overloaded? Running {}ms or {} ticks behind",
                    behind.as_millis(),
                    skipped_ticks
                );
            }

            TickStep {
                behind,
                skipped_ticks,
            }
        } else {
            self.next_deadline += self.tick_duration;
            TickStep {
                behind,
                skipped_ticks: 0,
            }
        }
    }

    /// Returns `true` if the current tick still has remaining time budget before the next deadline.
    pub fn have_time(&self) -> bool {
        self.have_time_at(Instant::now())
    }

    /// Deterministic variant of [`Self::have_time`] evaluated at `now`.
    pub fn have_time_at(&self, now: Instant) -> bool {
        now < self.next_deadline
    }

    /// Returns the remaining time budget until the next tick deadline (`Duration::ZERO` if overdue).
    pub fn remaining_budget(&self) -> Duration {
        self.remaining_budget_at(Instant::now())
    }

    /// Deterministic variant of [`Self::remaining_budget`] evaluated at `now`.
    pub fn remaining_budget_at(&self, now: Instant) -> Duration {
        self.next_deadline.saturating_duration_since(now)
    }
}

/// Rolling window size for TPS / MSPT statistics (200 ticks = 10 seconds at 20 TPS).
const ROLLING_WINDOW: usize = 200;

#[derive(Debug)]
struct RollingSamples {
    started_at: Instant,
    durations_ns: [u64; ROLLING_WINDOW],
    timestamps: [Option<Instant>; ROLLING_WINDOW],
    cursor: usize,
    filled: usize,
}

impl Default for RollingSamples {
    fn default() -> Self {
        Self {
            started_at: Instant::now(),
            durations_ns: [0; ROLLING_WINDOW],
            timestamps: [None; ROLLING_WINDOW],
            cursor: 0,
            filled: 0,
        }
    }
}

/// Snapshot of server tick performance and process memory usage.
#[derive(Debug, Clone)]
pub struct PerfSnapshot {
    pub ticks: u64,
    pub uptime_secs: u64,
    pub tps: f64,
    pub last_mspt: f64,
    pub avg_mspt: f64,
    pub p95_mspt: f64,
    pub p99_mspt: f64,
    pub max_mspt: f64,
    pub rss_mib: Option<f64>,
}

/// Optional world/dimension runtime stats displayed alongside tick metrics in `/perf`.
#[derive(Debug, Clone, Copy)]
pub struct LevelPerfStats {
    pub players: usize,
    pub entities_total: usize,
    pub entities_active: usize,
    pub loaded_chunks: usize,
    pub scheduled_ticks: usize,
}

/// Atomic tick counter and rolling MSPT / TPS metrics.
#[derive(Debug, Default)]
pub struct TickMetrics {
    pub tick_count: AtomicU64,
    pub last_tick_nanos: AtomicU64,
    samples: Mutex<RollingSamples>,
}

impl TickMetrics {
    pub fn ticks(&self) -> u64 {
        self.tick_count.load(Ordering::Relaxed)
    }

    pub fn last_mspt(&self) -> f64 {
        self.last_tick_nanos.load(Ordering::Relaxed) as f64 / 1_000_000.0
    }

    /// Records one completed tick duration (in nanoseconds) and returns the new total tick count.
    pub fn record_tick(&self, elapsed_ns: u64) -> u64 {
        let tick = self.tick_count.fetch_add(1, Ordering::Relaxed) + 1;
        self.last_tick_nanos.store(elapsed_ns, Ordering::Relaxed);
        if let Ok(mut guard) = self.samples.lock() {
            let idx = guard.cursor;
            guard.durations_ns[idx] = elapsed_ns;
            guard.timestamps[idx] = Some(Instant::now());
            guard.cursor = (idx + 1) % ROLLING_WINDOW;
            if guard.filled < ROLLING_WINDOW {
                guard.filled += 1;
            }
        }
        tick
    }

    /// Computes a consistent performance snapshot (TPS, MSPT percentiles, uptime, and RSS memory).
    pub fn snapshot(&self) -> PerfSnapshot {
        let ticks = self.ticks();
        let last_mspt = self.last_mspt();
        let max_tps = f64::from(TICKS_PER_SECOND);

        let (uptime_secs, tps, avg_mspt, p95_mspt, p99_mspt, max_mspt) =
            if let Ok(guard) = self.samples.lock() {
                let uptime = guard.started_at.elapsed().as_secs();
                if guard.filled == 0 {
                    (uptime, max_tps, last_mspt, last_mspt, last_mspt, last_mspt)
                } else {
                    let mut sorted = guard.durations_ns[..guard.filled].to_vec();
                    sorted.sort_unstable();

                    let sum: u128 = sorted.iter().map(|&v| u128::from(v)).sum();
                    let avg = (sum as f64 / sorted.len() as f64) / 1_000_000.0;
                    let p95 = sorted[(sorted.len() * 95) / 100] as f64 / 1_000_000.0;
                    let p99 = sorted[(sorted.len() * 99) / 100] as f64 / 1_000_000.0;
                    let max = *sorted.last().unwrap_or(&0) as f64 / 1_000_000.0;

                    // Require at least one second of samples; a handful of ticks gives a
                    // jitter-dominated estimate (Paper likewise reports 20 at startup).
                    let measured_tps = if guard.filled > TICKS_PER_SECOND as usize {
                        let oldest_idx = if guard.filled < ROLLING_WINDOW {
                            0
                        } else {
                            guard.cursor
                        };
                        let newest_idx = (guard.cursor + ROLLING_WINDOW - 1) % ROLLING_WINDOW;
                        match (guard.timestamps[oldest_idx], guard.timestamps[newest_idx]) {
                            (Some(t0), Some(t1)) => {
                                let secs = t1.saturating_duration_since(t0).as_secs_f64();
                                if secs > 1e-6 {
                                    ((guard.filled - 1) as f64 / secs).min(max_tps)
                                } else {
                                    max_tps
                                }
                            }
                            _ => max_tps,
                        }
                    } else {
                        max_tps
                    };

                    (uptime, measured_tps, avg, p95, p99, max)
                }
            } else {
                (0, max_tps, last_mspt, last_mspt, last_mspt, last_mspt)
            };

        PerfSnapshot {
            ticks,
            uptime_secs,
            tps,
            last_mspt,
            avg_mspt,
            p95_mspt,
            p99_mspt,
            max_mspt,
            rss_mib: sample_process_rss_mib(),
        }
    }

    /// Formats a human-readable performance summary for `/perf` and the console.
    pub fn format_perf_report(&self, extra: Option<LevelPerfStats>) -> String {
        let s = self.snapshot();
        let mem = match s.rss_mib {
            Some(mib) => format!("{mib:.1} MiB"),
            None => "N/A".to_owned(),
        };
        let mut out = format!(
            "Perf | TPS: {:.1}/{} | MSPT avg={:.2}ms p95={:.2}ms p99={:.2}ms max={:.2}ms (last={:.2}ms) | RAM: {} | Uptime: {}s ({} ticks)",
            s.tps,
            TICKS_PER_SECOND,
            s.avg_mspt,
            s.p95_mspt,
            s.p99_mspt,
            s.max_mspt,
            s.last_mspt,
            mem,
            s.uptime_secs,
            s.ticks
        );
        if let Some(st) = extra {
            out.push_str(&format!(
                " | Players: {} | Entities: {}/{} active | Chunks: {} | SchedTicks: {}",
                st.players,
                st.entities_active,
                st.entities_total,
                st.loaded_chunks,
                st.scheduled_ticks
            ));
        }
        out
    }
}

/// Samples current process resident memory (RSS) in MiB without `unsafe` code.
fn sample_process_rss_mib() -> Option<f64> {
    // Linux fast path: `/proc/self/statm` field 1 is resident pages (typically 4 KiB).
    #[cfg(target_os = "linux")]
    if let Ok(statm) = std::fs::read_to_string("/proc/self/statm")
        && let Some(pages) = statm
            .split_whitespace()
            .nth(1)
            .and_then(|v| v.parse::<u64>().ok())
    {
        return Some((pages * 4096) as f64 / (1024.0 * 1024.0));
    }

    // macOS / BSD / Unix fallback: `ps -o rss= -p <pid>` reports KiB.
    #[cfg(unix)]
    {
        let pid = std::process::id().to_string();
        if let Ok(output) = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &pid])
            .output()
            && output.status.success()
            && let Ok(text) = std::str::from_utf8(&output.stdout)
            && let Ok(kib) = text.trim().parse::<u64>()
        {
            return Some(kib as f64 / 1024.0);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_metrics_computes_percentiles_and_formats_report() {
        let metrics = TickMetrics::default();
        for i in 1..=100_u64 {
            metrics.record_tick(i * 100_000); // 0.1ms .. 10.0ms
        }
        let snap = metrics.snapshot();
        assert_eq!(snap.ticks, 100);
        assert!((snap.last_mspt - 10.0).abs() < 1e-6);
        assert!((snap.avg_mspt - 5.05).abs() < 0.05);
        assert!(snap.p95_mspt >= 9.4 && snap.p95_mspt <= 10.0);
        assert!(snap.p99_mspt >= 9.8 && snap.p99_mspt <= 10.0);
        assert!((snap.max_mspt - 10.0).abs() < 1e-6);

        let report = metrics.format_perf_report(Some(LevelPerfStats {
            players: 3,
            entities_total: 40,
            entities_active: 12,
            loaded_chunks: 81,
            scheduled_ticks: 5,
        }));
        assert!(report.contains("Perf | TPS:"));
        assert!(report.contains("MSPT avg="));
        assert!(report.contains("Players: 3"));
        assert!(report.contains("Entities: 12/40 active"));
        assert!(report.contains("Chunks: 81"));
    }

    #[test]
    fn tick_scheduler_catches_up_within_limit_after_80ms_stall() {
        let t0 = Instant::now();
        let mut sched = TickScheduler::new(t0);

        // Tick 1 starts on time at t0 -> deadline advances to t0 + 50ms.
        let step1 = sched.begin_tick(t0);
        assert_eq!(step1.skipped_ticks, 0);
        assert_eq!(step1.behind, Duration::ZERO);
        assert!(sched.have_time_at(t0 + Duration::from_millis(10)));
        assert!(!sched.have_time_at(t0 + Duration::from_millis(50)));

        // Simulate an 80ms stall (tick 1 took 80ms, so tick 2 starts at t0 + 80ms, 30ms behind).
        let t_stall = t0 + Duration::from_millis(80);
        let step2 = sched.begin_tick(t_stall);
        assert_eq!(step2.skipped_ticks, 0);
        assert_eq!(step2.behind, Duration::from_millis(30));
        // Next deadline is t0 + 100ms, so at t0 + 80ms we have 20ms remaining -> back on phase!
        assert_eq!(sched.next_deadline(), t0 + Duration::from_millis(100));
        assert!(sched.have_time_at(t_stall + Duration::from_millis(5)));

        // Simulate a deeper 130ms stall (behind by 130ms, within 5-tick = 250ms catchup).
        let t_deep = t0 + Duration::from_millis(230);
        let step3 = sched.begin_tick(t_deep);
        assert_eq!(step3.skipped_ticks, 0);
        assert_eq!(step3.behind, Duration::from_millis(130));
        // Still behind during catchup -> have_time is false so optional work defers.
        assert!(!sched.have_time_at(t_deep));
        // Catchup tick 4 & 5 run immediately and restore phase by t0 + 250ms.
        let step4 = sched.begin_tick(t_deep + Duration::from_millis(1));
        assert_eq!(step4.skipped_ticks, 0);
        let step5 = sched.begin_tick(t_deep + Duration::from_millis(2));
        assert_eq!(step5.skipped_ticks, 0);
        assert_eq!(sched.next_deadline(), t0 + Duration::from_millis(250));
        assert!(sched.have_time_at(t_deep + Duration::from_millis(2)));
    }

    #[test]
    fn tick_scheduler_skips_when_exceeding_catchup_limit() {
        let t0 = Instant::now();
        let mut sched = TickScheduler::with_config(t0, Duration::from_millis(50), 5);

        // Exactly at limit (250ms behind): should still catch up, not skip.
        let step_at_limit = sched.begin_tick(t0 + Duration::from_millis(250));
        assert_eq!(step_at_limit.skipped_ticks, 0);
        assert_eq!(sched.next_deadline(), t0 + Duration::from_millis(50));

        // Exceeding limit (>250ms behind): should fast-forward to now + 50ms.
        let t_overload = t0 + Duration::from_millis(400); // 350ms behind t0+50ms
        let step_skip = sched.begin_tick(t_overload);
        assert_eq!(step_skip.skipped_ticks, 7);
        assert_eq!(step_skip.behind, Duration::from_millis(350));
        assert_eq!(
            sched.next_deadline(),
            t_overload + Duration::from_millis(50)
        );
        assert!(sched.have_time_at(t_overload + Duration::from_millis(10)));
    }

    #[test]
    fn tick_rate_manager_controls_rate_freeze_and_sprint() {
        let mut mgr = TickRateManager::new();
        assert!((mgr.tick_rate() - 20.0).abs() < 1e-6);
        assert_eq!(mgr.tick_duration(), Duration::from_millis(50));
        assert!(mgr.runs_normally());
        assert!(!mgr.is_sprinting());

        mgr.set_tick_rate(40.0);
        assert_eq!(mgr.tick_duration(), Duration::from_millis(25));
        let mut sched = TickScheduler::new(Instant::now());
        mgr.sync_scheduler(&mut sched);
        assert_eq!(sched.tick_duration(), Duration::from_millis(25));

        mgr.set_frozen(true);
        assert!(!mgr.runs_normally());

        // Sprinting overrides freeze while ticks remain.
        mgr.start_sprint(3);
        assert!(mgr.is_sprinting());
        assert!(mgr.runs_normally());
        assert!(mgr.consume_sprint_tick());
        assert!(mgr.consume_sprint_tick());
        assert!(mgr.consume_sprint_tick());
        assert!(!mgr.consume_sprint_tick());
        assert!(!mgr.is_sprinting());
        assert!(!mgr.runs_normally());
    }
}
