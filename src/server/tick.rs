//! Fixed-step 20 TPS server tick loop with MSPT tracking.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tokio::time::{MissedTickBehavior, interval};
use tracing::debug;

use crate::core::TICKS_PER_SECOND;

/// Atomic tick metrics shared across the server.
#[derive(Debug, Default)]
pub struct TickMetrics {
    pub tick_count: AtomicU64,
    pub last_tick_nanos: AtomicU64,
}

impl TickMetrics {
    pub fn ticks(&self) -> u64 {
        self.tick_count.load(Ordering::Relaxed)
    }

    pub fn last_mspt(&self) -> f64 {
        self.last_tick_nanos.load(Ordering::Relaxed) as f64 / 1_000_000.0
    }
}

/// Runs the fixed 20 TPS tick loop (`50ms/tick`) until `shutdown` signals `true`.
pub async fn run_tick_loop(metrics: Arc<TickMetrics>, mut shutdown: watch::Receiver<bool>) {
    let tick_duration = Duration::from_micros(1_000_000 / u64::from(TICKS_PER_SECOND));
    let mut ticker = interval(tick_duration);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let start = Instant::now();
                let tick = metrics.tick_count.fetch_add(1, Ordering::Relaxed) + 1;
                let elapsed_ns = start.elapsed().as_nanos() as u64;
                metrics.last_tick_nanos.store(elapsed_ns, Ordering::Relaxed);
                if tick.is_multiple_of(200) {
                    debug!(tick, mspt = metrics.last_mspt(), "server heartbeat");
                }
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
        }
    }
}
