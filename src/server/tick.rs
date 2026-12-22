//! Atomic tick metrics, rolling MSPT percentiles, and process memory sampling
//! shared between `ServerLevel`, `/perf`, and the interactive console.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::core::TICKS_PER_SECOND;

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
}
