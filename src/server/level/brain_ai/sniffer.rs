use super::*;
use crate::entity::brain::GlobalPos;
use crate::entity::components::{Leashable, MobMount, SnifferPhase as Phase, SnifferState};
use MemoryModuleType as Mem;

impl BrainTickContext<'_> {
    fn diggable(&mut self, brain: &MobBrain, p: BlockPos) -> bool {
        self.cache.is_loaded(p.chunk_pos())
            && GameRegistries::global()
                .block_name_static_from_state(self.cache.get_block(p))
                .is_some_and(|name| {
                    TagRegistry::global().has_block_tag("minecraft:sniffer_diggable_block", name)
                })
            && !matches!(brain.get_memory(Mem::SnifferExploredPositions),Some(MemoryValue::GlobalPosList(list)) if list.iter().any(|g|g.dimension==self.dim_id&&g.pos==p))
    }

    fn sniff_destination(
        &mut self,
        brain: &MobBrain,
        rng: &mut LegacyRandomSource,
    ) -> Option<BlockPos> {
        for radius in [10, 12, 14, 16, 18] {
            let Some(p) =
                self.find_random_stroll_block(rng, false, self.mob_pos().block_pos(), radius)
            else {
                continue;
            };
            if self.diggable(brain, p.offset(0, -1, 0))
                && self
                    .compute_path_to(p, RequestKey::WalkBlock(p))
                    .ok()?
                    .is_some_and(|path| path.reached)
            {
                return Some(p);
            }
        }
        None
    }

    pub(super) fn update_sniffer(&mut self, brain: &mut MobBrain, rng: &mut LegacyRandomSource) {
        let id = self.mob_id;
        let Some(mut s) = self.level.entities.get_comp::<SnifferState>(id).map(|s| *s) else {
            return;
        };
        let previous = s.phase;
        s.elapsed = s.elapsed.saturating_add(1);
        let pos = self.mob_pos();
        let feet = pos.block_pos().offset(0, -1, 0);
        let yaw = self
            .level
            .entities
            .get_comp::<Transform>(id)
            .map_or(0., |t| f64::from(t.yaw).to_radians());
        let head = Vec3::new(
            pos.x - yaw.sin() * 2.25,
            pos.y + 0.2,
            pos.z + yaw.cos() * 2.25,
        );
        let blocked = brain.has_memory_value(Mem::IsPanicking)
            || brain.has_memory_value(Mem::TemptingPlayer)
            || brain.has_memory_value(Mem::BreedTarget)
            || self.is_in_water()
            || self
                .level
                .entities
                .get_comp::<Ageable>(id)
                .is_some_and(|a| a.is_baby || a.love_ticks > 0)
            || self
                .level
                .entities
                .get_comp::<MobMount>(id)
                .is_some_and(|m| m.vehicle_id.is_some())
            || self
                .level
                .entities
                .get_comp::<Leashable>(id)
                .is_some_and(|l| l.leashed_to.is_some());
        let due = s.elapsed >= s.duration;
        let mut next = previous;
        if blocked
            || (previous == Phase::Digging
                && (!self.mob_on_ground()
                    || !self.diggable(brain, head.block_pos().offset(0, -1, 0))))
        {
            if previous == Phase::Searching {
                brain.erase_memory(Mem::WalkTarget);
                self.stop_navigation();
            }
            for key in [
                Mem::SnifferDigging,
                Mem::SnifferSniffingTarget,
                Mem::SnifferHappy,
            ] {
                brain.erase_memory(key);
            }
            next = Phase::Idle;
        } else {
            match previous {
                Phase::Idle if brain.has_memory_value(Mem::SnifferDigging) => {
                    if !brain.has_memory_value(Mem::SniffCooldown)
                        && self.mob_on_ground()
                        && self.diggable(brain, head.block_pos().offset(0, -1, 0))
                    {
                        next = Phase::Digging;
                    } else {
                        brain.erase_memory(Mem::SnifferDigging);
                    }
                }
                Phase::Idle
                    if due
                        && self.mob_on_ground()
                        && !brain.has_memory_value(Mem::SniffCooldown) =>
                {
                    next = if rng.next_u32_bounded(4) == 0 {
                        Phase::Scenting
                    } else {
                        Phase::Sniffing
                    };
                }
                Phase::Sniffing if due => {
                    if let Some(p) = self.sniff_destination(brain, rng) {
                        brain.set_memory(Mem::SnifferSniffingTarget, MemoryValue::BlockPos(p));
                        brain.set_memory(
                            Mem::WalkTarget,
                            MemoryValue::WalkTarget(BrainWalkTarget {
                                target: BrainPositionTarget::Block(p),
                                speed_modifier: 1.25,
                                close_enough_dist: 0,
                            }),
                        );
                        next = Phase::Searching;
                    } else {
                        next = Phase::Idle;
                    }
                }
                Phase::Searching => {
                    let reached = matches!(brain.get_memory(Mem::SnifferSniffingTarget),Some(MemoryValue::BlockPos(p)) if *p==pos.block_pos());
                    if due || reached || !brain.has_memory_value(Mem::WalkTarget) {
                        brain.erase_memory(Mem::SnifferSniffingTarget);
                        brain.erase_memory(Mem::WalkTarget);
                        self.stop_navigation();
                        // Searching.stop checks the ground under the snout, even
                        // when navigation terminated short of the requested block.
                        next = if self.mob_on_ground()
                            && self.diggable(brain, head.block_pos().offset(0, -1, 0))
                        {
                            Phase::Digging
                        } else {
                            Phase::Idle
                        };
                    }
                }
                Phase::Digging => {
                    if s.elapsed == 120 {
                        let name = if rng.next_u32_bounded(2) == 0 {
                            "minecraft:pitcher_pod"
                        } else {
                            "minecraft:torchflower_seeds"
                        };
                        if let Some(item) = crate::entity::ItemStack::from_name(name, 1) {
                            self.level
                                .spawn_item_entity_in(&self.dim_id, item, head, 10);
                        }
                    }
                    if due {
                        brain.set_memory_with_expiry(Mem::SniffCooldown, MemoryValue::Unit, 9600);
                        next = Phase::Rising;
                    }
                }
                Phase::Rising if due => {
                    let mut list = match brain.get_memory(Mem::SnifferExploredPositions) {
                        Some(MemoryValue::GlobalPosList(l)) => l.clone(),
                        _ => Vec::new(),
                    };
                    list.truncate(20);
                    list.insert(0, GlobalPos::new(&self.dim_id, feet));
                    brain.set_memory(
                        Mem::SnifferExploredPositions,
                        MemoryValue::GlobalPosList(list),
                    );
                    brain.erase_memory(Mem::SnifferDigging);
                    brain.set_memory(Mem::SnifferHappy, MemoryValue::Bool(true));
                    next = Phase::Happy;
                }
                Phase::Happy | Phase::Scenting if due => {
                    brain.erase_memory(Mem::SnifferHappy);
                    next = Phase::Idle;
                }
                _ => {}
            }
        }
        if matches!(next, Phase::Digging | Phase::Sniffing | Phase::Rising) {
            brain.erase_memory(Mem::WalkTarget);
            self.stop_navigation();
        }
        if next != previous {
            s.phase = next;
            s.elapsed = 0;
            s.duration = match next {
                Phase::Sniffing | Phase::Scenting => 40 + rng.next_u32_bounded(41) as u16,
                Phase::Happy => 40 + rng.next_u32_bounded(61) as u16,
                Phase::Searching => 600,
                Phase::Digging => 160 + rng.next_u32_bounded(21) as u16,
                Phase::Rising => 40,
                Phase::Idle => 30 + rng.next_u32_bounded(31) as u16,
            };
            if next == Phase::Digging {
                brain.set_memory(Mem::SnifferDigging, MemoryValue::Bool(true));
                s.drop_tick = (self.level.current_tick as i32).wrapping_add(120);
                self.level.marine_event(id, 63);
            } else {
                s.drop_tick = 0;
            }
            if (previous == Phase::Digging || next == Phase::Digging)
                && let Some(mut col) = self.level.entities.get_comp_mut::<Collider>(id)
            {
                col.height =
                    self.mob_kind.dimensions().1 - if next == Phase::Digging { 0.4 } else { 0. };
            }
            self.metadata_broadcasts.push((
                self.dim_id.clone(),
                id,
                vec![
                    (17, EntityDataValue::SnifferState(next as i32)),
                    (18, EntityDataValue::VarInt(s.drop_tick)),
                ],
            ));
        }
        brain.set_active_activity_to_first_valid(&[Activity::Dig, Activity::Sniff, Activity::Idle]);
        if let Some(mut slot) = self.level.entities.get_comp_mut::<SnifferState>(id) {
            *slot = s;
        }
    }
}
