//! Priority-queue scheduled block tick manager (`net.minecraft.world.ticks.LevelTicks`).

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashSet};

use crate::core::BlockPos;

/// Classification of a scheduled block tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TickKind {
    Fluid,
    Redstone,
    Block,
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

/// Deduplicated priority-queue scheduler for delayed block/fluid/redstone ticks.
#[derive(Debug, Default)]
pub struct LevelTicks {
    heap: BinaryHeap<ScheduledTick>,
    scheduled: HashSet<(BlockPos, TickKind)>,
    next_order: u64,
}

impl LevelTicks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Schedules a tick at `current_tick + delay`. Duplicate `(pos, kind)` entries are ignored.
    pub fn schedule(
        &mut self,
        pos: BlockPos,
        kind: TickKind,
        current_tick: u64,
        delay: u64,
        priority: TickPriority,
    ) -> bool {
        if !self.scheduled.insert((pos, kind)) {
            return false;
        }
        let order = self.next_order;
        self.next_order += 1;
        self.heap.push(ScheduledTick {
            trigger_tick: current_tick.saturating_add(delay),
            priority,
            sub_tick_order: order,
            pos,
            kind,
        });
        true
    }

    /// Pops all ticks due at or before `current_tick` (up to `max_ticks` per tick) in priority order.
    pub fn drain_due(&mut self, current_tick: u64, max_ticks: usize) -> Vec<ScheduledTick> {
        let mut due = Vec::new();
        while due.len() < max_ticks {
            let Some(&top) = self.heap.peek() else {
                break;
            };
            if top.trigger_tick > current_tick {
                break;
            }
            let tick = self.heap.pop().unwrap();
            self.scheduled.remove(&(tick.pos, tick.kind));
            due.push(tick);
        }
        due
    }

    pub fn len(&self) -> usize {
        self.heap.len()
    }

    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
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
}
