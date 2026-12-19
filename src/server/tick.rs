//! Atomic tick metrics shared between `ServerLevel` and server commands.

use std::sync::atomic::{AtomicU64, Ordering};

/// Atomic tick counter and last tick duration (MSPT) metrics.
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
