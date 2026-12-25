//! Optional, per-level rolling profile. Sorting only happens on explicit snapshots.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::ServerLevel;

const WINDOW: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum TickPhase {
    Input,
    Pause,
    Clock,
    Partitions,
    ScheduledBlocks,
    ChunkStreaming,
    WorldSimulation,
    Cooldowns,
    Activation,
    Mining,
    Survival,
    Environment,
    Items,
    Experience,
    FluidPush,
    Vehicles,
    Villagers,
    MobAi,
    Pathfinding,
    Projectiles,
    FallingBlocks,
    Tnt,
    BlockEntities,
    Replication,
    // Nested measurements. Replication still includes all of these stages.
    ReplicationTransforms,
    ReplicationEncode,
    ReplicationBroadcast,
    ReplicationVisibility,
    ReplicationFlush,
    // Keep last. The fixed-size frame below uses this discriminant.
    Autosave,
}

#[derive(Debug, Clone)]
pub struct PhaseStats {
    pub phase: TickPhase,
    pub samples: usize,
    pub mean_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    /// Stage-specific work (actions, entities, path searches or dirty transforms).
    pub mean_work: f64,
}

#[derive(Clone, Copy, Default)]
struct Sample {
    elapsed: Duration,
    work: usize,
    phase: Option<TickPhase>,
}

type Frame = [Sample; TickPhase::Autosave as usize + 1];

struct Profile {
    details: bool,
    frames: VecDeque<Frame>,
    current: Frame,
    last: Instant,
}

#[derive(Default)]
pub(super) struct Profiler(Option<Box<Profile>>);

impl Profiler {
    pub fn begin(&mut self, now: Instant) {
        if let Some(p) = self.0.as_mut() {
            p.current.fill(Sample::default());
            p.last = now;
        }
    }

    #[inline]
    pub fn count(&mut self, phase: TickPhase, work: usize) {
        if let Some(p) = self.0.as_mut() {
            p.current[phase as usize].work += work;
        }
    }

    #[inline]
    pub fn start_detail(&self) -> Option<Instant> {
        self.0
            .as_ref()
            .filter(|p| p.details)
            .map(|_| Instant::now())
    }

    #[inline]
    pub fn detail(&mut self, phase: TickPhase, start: Option<Instant>, work: usize) {
        if let (Some(p), Some(start)) = (self.0.as_mut(), start) {
            let sample = &mut p.current[phase as usize];
            sample.phase = Some(phase);
            sample.elapsed += start.elapsed();
            sample.work += work;
        }
    }

    pub fn start_path(&self) -> Option<Instant> {
        self.0.as_ref().map(|_| Instant::now())
    }

    pub fn end_path(&mut self, start: Option<Instant>) {
        if let (Some(p), Some(start)) = (self.0.as_mut(), start) {
            let sample = &mut p.current[TickPhase::Pathfinding as usize];
            sample.elapsed += start.elapsed();
            sample.work += 1;
        }
    }

    pub fn mark(&mut self, phase: TickPhase) {
        let Some(p) = self.0.as_mut() else { return };
        let now = Instant::now();
        let mut elapsed = now.duration_since(p.last);
        p.last = now;
        if phase == TickPhase::MobAi {
            let paths = &mut p.current[TickPhase::Pathfinding as usize];
            paths.phase = Some(TickPhase::Pathfinding);
            elapsed = elapsed.saturating_sub(paths.elapsed);
        }
        let sample = &mut p.current[phase as usize];
        sample.phase = Some(phase);
        sample.elapsed += elapsed;
    }

    pub fn finish(&mut self) {
        if let Some(p) = self.0.as_mut() {
            if p.frames.len() == WINDOW {
                p.frames.pop_front();
            }
            p.frames.push_back(p.current);
        }
    }

    fn snapshot(&self) -> Vec<PhaseStats> {
        let Some(p) = &self.0 else { return Vec::new() };
        let mut result = Vec::new();
        for index in 0..p.current.len() {
            let mut times = Vec::new();
            let mut total = 0;
            let mut name = None;
            for frame in &p.frames {
                let sample = frame[index];
                if let Some(phase) = sample.phase {
                    name = Some(phase);
                    times.push(sample.elapsed.as_secs_f64() * 1000.0);
                    total += sample.work;
                }
            }
            let Some(phase) = name else { continue };
            times.sort_unstable_by(f64::total_cmp);
            let samples = times.len();
            let percentile = |p: usize| times[(p * samples).div_ceil(100) - 1];
            result.push(PhaseStats {
                phase,
                samples,
                mean_ms: times.iter().sum::<f64>() / samples as f64,
                p95_ms: percentile(95),
                p99_ms: percentile(99),
                mean_work: total as f64 / samples as f64,
            });
        }
        result
    }
}

impl ServerLevel {
    /// Start a fresh 256-tick window, or release all profiling storage.
    pub fn set_tick_profiling(&mut self, enabled: bool) {
        self.profile.0 = enabled.then(|| {
            Box::new(Profile {
                details: false,
                frames: VecDeque::with_capacity(WINDOW),
                current: Default::default(),
                last: Instant::now(),
            })
        });
    }

    /// Enable nested replication timers on an active profile. Per-entity timing adds overhead.
    pub fn set_replication_profiling(&mut self, enabled: bool) {
        if let Some(p) = self.profile.0.as_mut() {
            p.details = enabled;
        }
    }

    /// Only ticks on which a stage ran contribute to its statistics.
    pub fn tick_profile(&self) -> Vec<PhaseStats> {
        self.profile.snapshot()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_use_nearest_rank_and_ignore_skipped_stages() {
        let mut frames = VecDeque::new();
        for ms in 0..=100 {
            let mut frame = Frame::default();
            if ms != 0 {
                frame[TickPhase::Items as usize] = Sample {
                    elapsed: Duration::from_millis(ms),
                    phase: Some(TickPhase::Items),
                    work: ms as usize,
                };
            }
            frames.push_back(frame);
        }
        let profile = Profiler(Some(Box::new(Profile {
            details: false,
            current: Frame::default(),
            frames,
            last: Instant::now(),
        })));
        let result = profile.snapshot();
        assert_eq!(result.len(), 1);
        let items = &result[0];
        assert_eq!(items.samples, 100);
        assert_eq!(items.mean_work, 50.5);
        assert!((items.mean_ms - 50.5).abs() < 1e-8);
        assert_eq!(items.p95_ms, 95.);
        assert_eq!(items.p99_ms, 99.);
    }
}
