//! Tick-local AI work limits with per-dimension fair round-robin admission and stale-request
//! dropping. Never reorders the ECS loop or executes a stale queued target across ticks.
use hecs::Entity;
use rustc_hash::FxHashMap;

use super::ServerLevel;

/// Counts for the last tick. A continuously waiting mob counts once per deferred tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AiWork {
    pub path_searches: usize,
    pub paths_deferred: usize,
    /// Queued path requests dropped because the mob's target changed, invalidated, or vanished.
    pub paths_dropped_stale: usize,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RequestKey {
    Stroll,
    Chase(crate::entity::EntityId),
    FollowParent(crate::entity::EntityId),
    Reach(crate::entity::EntityId),
    WalkBlock(crate::core::BlockPos),
    WalkEntity(crate::entity::EntityId),
    Tongue(crate::entity::EntityId),
}

struct Request {
    dim: String,
    key: RequestKey,
    rank: usize,
    renewed: bool,
    admitted: bool,
    waited: u32,
}

/// One request per mob per tick, keyed by generation-aware handles and target request keys.
/// Maintains per-dimension FIFO buckets interleaved in round-robin rank order so heavy AI load
/// in one dimension cannot starve mobs in another, and immediately drops stale reservations when
/// a mob's target changes or becomes invalid while queued.
#[derive(Default)]
pub(super) struct WorkQueue {
    dim_order: Vec<String>,
    dim_queues: FxHashMap<String, Vec<Entity>>,
    requests: FxHashMap<Entity, Request>,
    rr_cursor: usize,
    limit: usize,
    spare: usize,
    used: usize,
    dropped_stale: usize,
}

impl WorkQueue {
    pub fn begin(&mut self, limit: usize) {
        self.limit = limit;
        self.used = 0;
        self.dropped_stale = 0;
        self.spare = limit.saturating_sub(self.requests.len());
    }

    /// Cancels any pending queued request for `handle` (e.g. target died, invalidated, or dropped).
    pub fn cancel(&mut self, handle: Entity) {
        if let Some(req) = self.requests.remove(&handle) {
            if let Some(bucket) = self.dim_queues.get_mut(&req.dim) {
                bucket.retain(|&e| e != handle);
            }
            if !req.admitted {
                self.dropped_stale += 1;
            }
        }
    }

    /// Keep a waiting request across a reduced selector pass without admitting new work.
    pub fn renew(&mut self, handle: Entity, dim: &str, key: RequestKey) {
        if let Some(request) = self.requests.get_mut(&handle)
            && request.dim == dim
            && request.key == key
            && !request.admitted
        {
            request.renewed = true;
        }
    }

    /// Admits `handle` in `dim` for `request_key`, or queues it fairly under the per-tick limit.
    /// If `handle` already held a queued reservation for a different `request_key` or dimension,
    /// the stale reservation is dropped immediately and re-evaluated fresh.
    pub fn admit(&mut self, handle: Entity, dim: &str, request_key: RequestKey) -> bool {
        if !self.requests.is_empty()
            && let Some(request) = self.requests.get_mut(&handle)
        {
            if !request.admitted && request.key == request_key && request.dim == dim {
                if request.rank >= self.limit {
                    request.renewed = true;
                    return false;
                }
                request.admitted = true;
                self.used += 1;
                return true;
            }
            // Target or dimension changed while queued: drop the stale reservation immediately.
            let old_dim = request.dim.clone();
            let was_admitted = request.admitted;
            self.requests.remove(&handle);
            if let Some(bucket) = self.dim_queues.get_mut(&old_dim) {
                bucket.retain(|&e| e != handle);
            }
            if !was_admitted {
                self.dropped_stale += 1;
            }
        }

        if self.spare > 0 {
            self.spare -= 1;
            self.used += 1;
            true
        } else {
            let dim_key = dim.to_owned();
            if !self.dim_queues.contains_key(&dim_key) {
                self.dim_order.push(dim_key.clone());
            }
            self.dim_queues
                .entry(dim_key.clone())
                .or_default()
                .push(handle);
            self.requests.insert(
                handle,
                Request {
                    dim: dim_key,
                    key: request_key,
                    rank: usize::MAX,
                    renewed: true,
                    admitted: false,
                    waited: 0,
                },
            );
            false
        }
    }

    /// Retains only live renewed requests, drops obsolete/unrenewed reservations as stale, and
    /// assigns fair cross-dimension round-robin ranks for the next tick.
    /// Returns `(used, deferred, oldest_waited_ticks, dropped_stale)`.
    pub fn finish(&mut self) -> (usize, usize, u32, usize) {
        if self.dim_order.is_empty() {
            return (self.used, 0, 0, self.dropped_stale);
        }

        let mut oldest = 0u32;
        let mut dropped = self.dropped_stale;
        let requests = &mut self.requests;
        for bucket in self.dim_queues.values_mut() {
            bucket.retain(|handle| {
                let Some(request) = requests.get_mut(handle) else {
                    return false;
                };
                if request.admitted {
                    requests.remove(handle);
                    return false;
                }
                if !std::mem::take(&mut request.renewed) {
                    requests.remove(handle);
                    dropped += 1;
                    return false;
                }
                request.waited = request.waited.saturating_add(1);
                oldest = oldest.max(request.waited);
                true
            });
        }

        self.dim_order.retain(|dim| {
            let keep = self.dim_queues.get(dim).is_some_and(|q| !q.is_empty());
            if !keep {
                self.dim_queues.remove(dim);
            }
            keep
        });

        let num_dims = self.dim_order.len();
        if num_dims == 0 {
            self.rr_cursor = 0;
            return (self.used, 0, 0, dropped);
        }

        if self.used > 0 {
            self.rr_cursor = (self.rr_cursor + 1) % num_dims;
        } else {
            self.rr_cursor %= num_dims;
        }

        // Interleave ranks across active dimensions round-robin so no dimension starves another.
        let mut rank = 0usize;
        let mut depth = 0usize;
        loop {
            let mut any_at_depth = false;
            for offset in 0..num_dims {
                let dim = &self.dim_order[(self.rr_cursor + offset) % num_dims];
                if let Some(&handle) = self.dim_queues.get(dim).and_then(|q| q.get(depth)) {
                    if let Some(req) = self.requests.get_mut(&handle) {
                        req.rank = rank;
                        rank += 1;
                    }
                    any_at_depth = true;
                }
            }
            if !any_at_depth {
                break;
            }
            depth += 1;
        }

        (self.used, self.requests.len(), oldest, dropped)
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
                assert_eq!(
                    queue.admit(mobs[idx], "minecraft:overworld", RequestKey::Chase(1)),
                    idx == tick
                );
            }
            assert_eq!(queue.finish(), (1, 4, (tick as u32 + 1).min(4), 0));
        }
        queue.begin(usize::MAX);
        assert!(mobs.into_iter().all(|handle| queue.admit(
            handle,
            "minecraft:overworld",
            RequestKey::Chase(1)
        )));
        assert_eq!(queue.finish(), (5, 0, 0, 0));
    }

    #[test]
    fn cancelled_requests_expire_and_reused_ids_cannot_claim_reservations() {
        let mut world = hecs::World::new();
        let old = world.spawn(());
        let cancelled = world.spawn(());
        let mut queue = WorkQueue::default();
        queue.begin(0);
        assert!(!queue.admit(old, "minecraft:overworld", RequestKey::Chase(1)));
        assert!(!queue.admit(cancelled, "minecraft:overworld", RequestKey::Chase(1)));
        assert_eq!(queue.finish(), (0, 2, 1, 0));
        world.despawn(old).unwrap();
        let replacement = world.spawn(());
        assert_eq!(old.id(), replacement.id());
        queue.begin(1);
        assert!(!queue.admit(replacement, "minecraft:overworld", RequestKey::Chase(1)));
        assert_eq!(queue.finish(), (0, 1, 1, 2));
        queue.begin(1);
        assert!(queue.admit(replacement, "minecraft:overworld", RequestKey::Chase(1)));
        assert_eq!(queue.finish(), (1, 0, 0, 0));
        assert!(queue.requests.is_empty());
    }

    #[test]
    fn target_key_change_drops_stale_request_and_resets_wait() {
        let mut world = hecs::World::new();
        let a = world.spawn(());
        let b = world.spawn(());
        let mut queue = WorkQueue::default();

        // Both queued on tick 0 for target 10.
        queue.begin(0);
        assert!(!queue.admit(a, "minecraft:overworld", RequestKey::Chase(10)));
        assert!(!queue.admit(b, "minecraft:overworld", RequestKey::Chase(10)));
        assert_eq!(queue.finish(), (0, 2, 1, 0));

        // Tick 1: `a` switches target from 10 -> 20 while queued; stale request dropped immediately.
        // `b` keeps waiting for target 10 and is promoted cleanly on tick 2.
        queue.begin(1);
        assert!(!queue.admit(a, "minecraft:overworld", RequestKey::Chase(20)));
        assert!(!queue.admit(b, "minecraft:overworld", RequestKey::Chase(10)));
        assert_eq!(queue.finish(), (0, 2, 2, 1));

        // Tick 2: `b` (older, rank 0) is admitted first; `a` (fresh key=20) waits at rank 1.
        queue.begin(1);
        assert!(queue.admit(b, "minecraft:overworld", RequestKey::Chase(10)));
        assert!(!queue.admit(a, "minecraft:overworld", RequestKey::Chase(20)));
        assert_eq!(queue.finish(), (1, 1, 2, 0));

        // Explicit cancel drops `a` as stale without executing it.
        queue.begin(1);
        queue.cancel(a);
        assert_eq!(queue.finish(), (0, 0, 0, 1));
        assert!(queue.requests.is_empty());
    }

    #[test]
    fn round_robin_across_dimensions_prevents_cross_dimension_starvation() {
        let mut world = hecs::World::new();
        let overworld: Vec<_> = (0..30).map(|_| world.spawn(())).collect();
        let nether = world.spawn(());
        let end = world.spawn(());
        let mut queue = WorkQueue::default();

        // Queue 30 Overworld mobs before 1 Nether and 1 End mob under an exhausted budget.
        queue.begin(0);
        for &m in &overworld {
            assert!(!queue.admit(m, "minecraft:overworld", RequestKey::Chase(1)));
        }
        assert!(!queue.admit(nether, "minecraft:the_nether", RequestKey::Chase(2)));
        assert!(!queue.admit(end, "minecraft:the_end", RequestKey::Chase(3)));
        assert_eq!(queue.finish(), (0, 32, 1, 0));

        // With limit=2, Tick 1 must admit 1 Overworld + 1 Nether (not 2 Overworld!),
        // and Tick 2 must admit End immediately — zero cross-dimension starvation.
        queue.begin(2);
        let ow_admitted_t1 = overworld
            .iter()
            .filter(|&&m| queue.admit(m, "minecraft:overworld", RequestKey::Chase(1)))
            .count();
        let nether_admitted_t1 = queue.admit(nether, "minecraft:the_nether", RequestKey::Chase(2));
        let end_admitted_t1 = queue.admit(end, "minecraft:the_end", RequestKey::Chase(3));
        assert_eq!(ow_admitted_t1, 1);
        assert!(
            nether_admitted_t1,
            "Nether must not starve behind 30 Overworld mobs"
        );
        assert!(!end_admitted_t1);
        assert_eq!(queue.finish().0, 2);

        queue.begin(2);
        for &m in &overworld[1..] {
            let _ = queue.admit(m, "minecraft:overworld", RequestKey::Chase(1));
        }
        assert!(
            queue.admit(end, "minecraft:the_end", RequestKey::Chase(3)),
            "End must be admitted on tick 2 without waiting behind 29 remaining Overworld mobs"
        );
        assert_eq!(queue.finish().0, 2);
    }
}
