//! Tick-local AI work limits. Never reorder the ECS loop or carry a target across ticks.
use hecs::Entity;
use rustc_hash::FxHashMap;

use super::ServerLevel;

/// Counts for the last tick. A continuously waiting mob counts once per deferred tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AiWork {
    pub path_searches: usize,
    pub paths_deferred: usize,
    pub stroll_starts: usize,
    pub strolls_deferred: usize,
    /// Oldest pending requests, in consecutive simulation ticks including this tick.
    pub oldest_path_ticks: u32,
    pub oldest_stroll_ticks: u32,
}

impl ServerLevel {
    pub fn ai_work(&self) -> AiWork {
        self.ai_work
    }
}

#[derive(Default)]
struct Request {
    rank: usize,
    renewed: bool,
    waited: u32,
}

/// One request per mob per tick, keyed by generation-aware handles. Reserve the oldest
/// slots before traversal so neither ECS query order nor repeated failures can starve a mob.
#[derive(Default)]
pub(super) struct WorkQueue {
    order: Vec<Entity>,
    requests: FxHashMap<Entity, Request>,
    limit: usize,
    spare: usize,
    used: usize,
}

impl WorkQueue {
    pub fn begin(&mut self, limit: usize) {
        self.limit = limit;
        self.used = 0;
        self.spare = limit.saturating_sub(self.order.len());
    }

    pub fn admit(&mut self, handle: Entity) -> bool {
        if !self.order.is_empty()
            && let Some(request) = self.requests.get_mut(&handle)
        {
            if request.rank >= self.limit {
                request.renewed = true;
                return false;
            }
        } else if self.spare > 0 {
            self.spare -= 1;
        } else {
            self.requests.insert(
                handle,
                Request {
                    renewed: true,
                    ..Default::default()
                },
            );
            self.order.push(handle);
            return false;
        }
        self.used += 1;
        true
    }

    /// Only live requests made again this tick keep their place. An obsolete reservation
    /// expires here, costing at most one slot without executing stale AI.
    pub fn finish(&mut self) -> (usize, usize, u32) {
        let mut rank = 0;
        let mut oldest = 0;
        self.order.retain(|handle| {
            let request = self.requests.get_mut(handle).expect("queued AI request");
            if !std::mem::take(&mut request.renewed) {
                self.requests.remove(handle);
                return false;
            }
            request.rank = rank;
            rank += 1;
            request.waited = request.waited.saturating_add(1);
            oldest = oldest.max(request.waited);
            true
        });
        (self.used, self.order.len(), oldest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renewed_requests_keep_fifo_priority_across_query_order_changes() {
        let mut world = hecs::World::new();
        let mobs = std::array::from_fn::<_, 5, _>(|_| world.spawn(()));
        let mut queue = WorkQueue::default();
        for tick in 0..5 {
            queue.begin(1);
            for i in 0..5 {
                let idx = if tick == 0 { i } else { 4 - i };
                assert_eq!(queue.admit(mobs[idx]), idx == tick);
            }
            assert_eq!(queue.finish(), (1, 4, (tick as u32 + 1).min(4)));
        }
        queue.begin(usize::MAX);
        assert!(mobs.into_iter().all(|handle| queue.admit(handle)));
        assert_eq!(queue.finish(), (5, 0, 0));
    }

    #[test]
    fn cancelled_requests_expire_and_reused_ids_cannot_claim_reservations() {
        let mut world = hecs::World::new();
        let old = world.spawn(());
        let cancelled = world.spawn(());
        let mut queue = WorkQueue::default();
        queue.begin(0);
        assert!(!queue.admit(old));
        assert!(!queue.admit(cancelled));
        assert_eq!(queue.finish(), (0, 2, 1));
        world.despawn(old).unwrap();
        let replacement = world.spawn(());
        assert_eq!(old.id(), replacement.id());
        queue.begin(1);
        assert!(!queue.admit(replacement));
        assert_eq!(queue.finish(), (0, 1, 1));
        queue.begin(1);
        assert!(queue.admit(replacement));
        assert_eq!(queue.finish(), (1, 0, 0));
        assert!(queue.requests.is_empty());
    }
}
