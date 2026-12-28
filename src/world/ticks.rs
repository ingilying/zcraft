//! Per-chunk priority-queue scheduled tick manager (`net.minecraft.world.ticks.LevelTicks`).

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};

use crate::core::{BlockPos, ChunkPos};

/// Vanilla per-queue maximum scheduled ticks executed in a single game tick (`LevelTicks.MAX_TICK_TICKS_PER_TICK`).
pub const MAX_SCHEDULED_TICKS_PER_TICK: usize = 65_536;

/// Classification of a scheduled block tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TickKind {
    /// Untyped legacy fluid tick; matches either liquid.
    Fluid,
    /// Water (including bubble columns and waterlogged sources).
    Water,
    /// Lava.
    Lava,
    Redstone,
    Block,
    /// Match the scheduled cauldron block type even if its level changes.
    CauldronDrip {
        was_water: bool,
    },
}

/// Vanilla tick priority (`net.minecraft.world.ticks.TickPriority`, lower value runs first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(i8)]
pub enum TickPriority {
    ExtremelyHigh = -3,
    VeryHigh = -2,
    High = -1,
    #[default]
    Normal = 0,
    Low = 1,
    VeryLow = 2,
    ExtremelyLow = 3,
}

/// A single scheduled block update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduledTick {
    pub trigger_tick: u64,
    pub priority: TickPriority,
    pub sub_tick_order: u64,
    pub pos: BlockPos,
    pub kind: TickKind,
}

impl Ord for ScheduledTick {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse ordering so `BinaryHeap` pops the earliest `trigger_tick`,
        // then lowest `priority`, then earliest insertion `sub_tick_order`.
        other
            .trigger_tick
            .cmp(&self.trigger_tick)
            .then_with(|| other.priority.cmp(&self.priority))
            .then_with(|| other.sub_tick_order.cmp(&self.sub_tick_order))
    }
}

impl PartialOrd for ScheduledTick {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Per-chunk deduplicated priority queue (`net.minecraft.world.ticks.LevelChunkTicks`).
#[derive(Debug, Default)]
pub struct ChunkTicks {
    heap: BinaryHeap<ScheduledTick>,
    scheduled: HashSet<(BlockPos, TickKind)>,
}

impl ChunkTicks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a scheduled tick if `(pos, kind)` is not already queued in this chunk.
    pub fn schedule(&mut self, tick: ScheduledTick) -> bool {
        if !self.scheduled.insert((tick.pos, tick.kind)) {
            return false;
        }
        self.heap.push(tick);
        true
    }

    pub fn peek(&self) -> Option<&ScheduledTick> {
        self.heap.peek()
    }

    pub fn pop(&mut self) -> Option<ScheduledTick> {
        let tick = self.heap.pop()?;
        self.scheduled.remove(&(tick.pos, tick.kind));
        Some(tick)
    }

    pub fn len(&self) -> usize {
        self.heap.len()
    }

    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    /// Consumes this container and returns all pending ticks in priority order (for chunk unload/save).
    pub fn into_sorted_ticks(mut self) -> Vec<ScheduledTick> {
        let mut out = Vec::with_capacity(self.heap.len());
        while let Some(tick) = self.heap.pop() {
            out.push(tick);
        }
        out
    }
}

/// Heap entry merging per-chunk queues in exact global `(trigger_tick, priority, sub_tick_order)` order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChunkFrontierEntry {
    head: ScheduledTick,
    chunk_pos: ChunkPos,
}

impl Ord for ChunkFrontierEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.head
            .cmp(&other.head)
            .then_with(|| other.chunk_pos.x.cmp(&self.chunk_pos.x))
            .then_with(|| other.chunk_pos.z.cmp(&self.chunk_pos.z))
    }
}

impl PartialOrd for ChunkFrontierEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Per-chunk deduplicated priority-queue scheduler for delayed block/redstone or fluid ticks.
#[derive(Debug, Default)]
pub struct LevelTicks {
    chunks: HashMap<ChunkPos, ChunkTicks>,
    next_order: u64,
    total_count: usize,
}

impl LevelTicks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Schedules a tick at `current_tick + delay` inside its owning chunk container.
    /// Duplicate `(pos, kind)` entries are ignored.
    pub fn schedule(
        &mut self,
        pos: BlockPos,
        kind: TickKind,
        current_tick: u64,
        delay: u64,
        priority: TickPriority,
    ) -> bool {
        let chunk_pos = pos.chunk_pos();
        let order = self.next_order;
        let tick = ScheduledTick {
            trigger_tick: current_tick.saturating_add(delay),
            priority,
            sub_tick_order: order,
            pos,
            kind,
        };
        let inserted = self.chunks.entry(chunk_pos).or_default().schedule(tick);
        if inserted {
            self.next_order += 1;
            self.total_count += 1;
        }
        inserted
    }

    /// Pops all ticks due at or before `current_tick` (up to `max_ticks` per tick) from chunks
    /// where `chunk_is_ticking(chunk_pos)` returns `true`, preserving global priority order.
    ///
    /// Ticks in non-ticking chunks remain untouched in their chunk containers.
    pub fn drain_due_if<F>(
        &mut self,
        current_tick: u64,
        max_ticks: usize,
        mut chunk_is_ticking: F,
    ) -> Vec<ScheduledTick>
    where
        F: FnMut(ChunkPos) -> bool,
    {
        if max_ticks == 0 || self.total_count == 0 {
            return Vec::new();
        }

        let mut frontier: BinaryHeap<ChunkFrontierEntry> = BinaryHeap::new();
        for (&chunk_pos, container) in &self.chunks {
            if let Some(&head) = container.peek()
                && head.trigger_tick <= current_tick
                && chunk_is_ticking(chunk_pos)
            {
                frontier.push(ChunkFrontierEntry { head, chunk_pos });
            }
        }

        let mut due = Vec::new();
        let mut emptied_chunks = Vec::new();
        while due.len() < max_ticks {
            let Some(entry) = frontier.pop() else {
                break;
            };
            let Some(container) = self.chunks.get_mut(&entry.chunk_pos) else {
                continue;
            };
            if let Some(tick) = container.pop() {
                self.total_count -= 1;
                due.push(tick);
                if let Some(&next_head) = container.peek() {
                    if next_head.trigger_tick <= current_tick {
                        frontier.push(ChunkFrontierEntry {
                            head: next_head,
                            chunk_pos: entry.chunk_pos,
                        });
                    }
                } else {
                    emptied_chunks.push(entry.chunk_pos);
                }
            }
        }

        for cpos in emptied_chunks {
            if self.chunks.get(&cpos).is_some_and(ChunkTicks::is_empty) {
                self.chunks.remove(&cpos);
            }
        }

        due
    }

    /// Convenience wrapper draining due ticks across all chunks unconditionally.
    pub fn drain_due(&mut self, current_tick: u64, max_ticks: usize) -> Vec<ScheduledTick> {
        self.drain_due_if(current_tick, max_ticks, |_| true)
    }

    /// Removes and returns all pending ticks belonging to `chunk_pos` (e.g. on chunk unload).
    pub fn remove_chunk(&mut self, chunk_pos: ChunkPos) -> Vec<ScheduledTick> {
        let Some(container) = self.chunks.remove(&chunk_pos) else {
            return Vec::new();
        };
        self.total_count = self.total_count.saturating_sub(container.len());
        container.into_sorted_ticks()
    }

    /// Returns the number of queued ticks in `chunk_pos`.
    pub fn chunk_len(&self, chunk_pos: ChunkPos) -> usize {
        self.chunks.get(&chunk_pos).map_or(0, ChunkTicks::len)
    }

    pub fn len(&self) -> usize {
        self.total_count
    }

    pub fn is_empty(&self) -> bool {
        self.total_count == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules_in_trigger_and_priority_order_with_dedup() {
        let mut ticks = LevelTicks::new();
        let a = BlockPos::new(1, 0, 0);
        let b = BlockPos::new(2, 0, 0);
        let c = BlockPos::new(3, 0, 0);

        assert!(ticks.schedule(a, TickKind::Fluid, 10, 5, TickPriority::Normal));
        // Duplicate (a, Fluid) is ignored
        assert!(!ticks.schedule(a, TickKind::Fluid, 10, 1, TickPriority::High));
        // Same trigger tick (15) but higher priority
        assert!(ticks.schedule(b, TickKind::Redstone, 10, 5, TickPriority::High));
        // Earlier trigger tick (12)
        assert!(ticks.schedule(c, TickKind::Block, 10, 2, TickPriority::Low));

        assert!(ticks.drain_due(11, 100).is_empty());

        let t12 = ticks.drain_due(12, 100);
        assert_eq!(t12.len(), 1);
        assert_eq!(t12[0].pos, c);

        let t15 = ticks.drain_due(15, 100);
        assert_eq!(t15.len(), 2);
        assert_eq!(t15[0].pos, b); // High priority before Normal
        assert_eq!(t15[1].pos, a);
        assert!(ticks.is_empty());
    }

    #[test]
    fn skips_non_ticking_chunks_and_cleans_up_on_remove_chunk() {
        let mut ticks = LevelTicks::new();
        let in_loaded = BlockPos::new(2, 64, 2); // chunk (0, 0)
        let in_unloaded = BlockPos::new(40, 64, 40); // chunk (2, 2)
        let loaded_chunk = in_loaded.chunk_pos();
        let unloaded_chunk = in_unloaded.chunk_pos();

        assert!(ticks.schedule(in_loaded, TickKind::Redstone, 0, 1, TickPriority::Normal));
        assert!(ticks.schedule(in_unloaded, TickKind::Redstone, 0, 1, TickPriority::High));
        assert_eq!(ticks.len(), 2);

        // Only chunk (0, 0) is ticking; chunk (2, 2) must not be executed.
        let due = ticks.drain_due_if(1, MAX_SCHEDULED_TICKS_PER_TICK, |c| c == loaded_chunk);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].pos, in_loaded);
        assert_eq!(ticks.len(), 1);
        assert_eq!(ticks.chunk_len(unloaded_chunk), 1);

        // Unloading chunk (2, 2) exports and removes its pending ticks.
        let exported = ticks.remove_chunk(unloaded_chunk);
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].pos, in_unloaded);
        assert!(ticks.is_empty());
    }

    #[test]
    fn preserves_global_priority_across_multiple_chunks() {
        let mut ticks = LevelTicks::new();
        let p_c0 = BlockPos::new(1, 64, 1); // chunk (0, 0)
        let p_c1 = BlockPos::new(20, 64, 1); // chunk (1, 0)
        let p_c2 = BlockPos::new(40, 64, 1); // chunk (2, 0)

        ticks.schedule(p_c0, TickKind::Block, 0, 5, TickPriority::Low);
        ticks.schedule(p_c1, TickKind::Block, 0, 5, TickPriority::High);
        ticks.schedule(p_c2, TickKind::Block, 0, 5, TickPriority::Normal);

        let due = ticks.drain_due(5, 2);
        assert_eq!(due.len(), 2);
        assert_eq!(due[0].pos, p_c1); // High
        assert_eq!(due[1].pos, p_c2); // Normal
        assert_eq!(ticks.len(), 1);
    }
}
