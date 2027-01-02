use super::*;
use crate::entity::ItemStack;
use crate::entity::components::{ArmadilloState as State, ArmadilloTimers, Leashable, MobMount};
use MemoryModuleType::DangerDetectedRecently as Danger;

impl ServerLevel {
    pub(in crate::server::level) fn armadillo_curled(&self, id: EntityId) -> bool {
        self.entities
            .get_comp::<State>(id)
            .is_some_and(|s| *s != State::Idle)
    }

    pub(in crate::server::level) fn drop_armadillo_scute(&mut self, dim: &str, pos: Vec3) {
        if let Some(stack) = ItemStack::from_name("minecraft:armadillo_scute", 1) {
            self.spawn_item_entity_in(dim, stack, pos, 10);
        }
    }

    pub(in crate::server::level) fn armadillo_hurt(
        &mut self,
        id: EntityId,
        living: bool,
        environmental: bool,
    ) {
        if self
            .entities
            .get_comp::<MobCore>(id)
            .is_none_or(|m| m.no_ai)
        {
            return;
        }
        let can_roll = {
            let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(id) else {
                return;
            };
            if living {
                brain.set_memory_with_expiry(Danger, MemoryValue::Bool(true), 80);
            } else if environmental {
                brain.erase_memory(Danger);
                brain.set_memory(MemoryModuleType::IsPanicking, MemoryValue::Bool(true));
            } else {
                return;
            }
            !brain.has_memory_value(MemoryModuleType::IsPanicking)
        };
        if !can_roll {
            self.change_roll(id, State::Idle);
            return;
        }
        if !self.armadillo_curled(id)
            && let Some(tf) = self.entities.get_comp::<Transform>(id)
            && let Some(col) = self.entities.get_comp::<Collider>(id)
        {
            let dim = self.entity_dimension(id);
            let dry = matches!(
                crate::entity::physics::body_fluid(col.bounding_box(tf.position), |p| self
                    .get_world_block_sync(&dim, p)),
                crate::entity::physics::Fluid::Dry
            );
            if dry && self.armadillo_free(id) {
                self.change_roll(id, State::Rolling);
            }
        }
    }

    fn armadillo_free(&self, id: EntityId) -> bool {
        self.entities
            .get_comp::<Leashable>(id)
            .is_none_or(|l| l.leashed_to.is_none())
            && self
                .entities
                .get_comp::<MobMount>(id)
                .is_none_or(|m| m.passenger_id.is_none() && m.vehicle_id.is_none())
    }

    fn change_roll(&self, id: EntityId, next: State) {
        if let Some(mut state) = self.entities.get_comp_mut::<State>(id) {
            if *state == next {
                return;
            }
            *state = next;
        }
        if let Some(mut timers) = self.entities.get_comp_mut::<ArmadilloTimers>(id) {
            timers.state_ticks = 0;
        }
        if next == State::Rolling
            && let Some(mut a) = self.entities.get_comp_mut::<Ageable>(id)
        {
            a.love_ticks = 0;
        }
        self.marine_sync(id, (17, EntityDataValue::ArmadilloState(next as i32)));
    }
}

impl BrainTickContext<'_> {
    pub(super) fn sense_danger(&self, brain: &mut MobBrain) {
        let Some(MemoryValue::EntityList(ids)) =
            brain.get_memory(MemoryModuleType::NearestLivingEntities)
        else {
            return;
        };
        let mut area = self.collider.bounding_box(self.mob_pos());
        area.min_x -= 7.;
        area.max_x += 7.;
        area.min_z -= 7.;
        area.max_z += 7.;
        area.min_y -= 2.;
        area.max_y += 2.;
        let ents = &self.level.entities;
        let attacker = ents
            .get_comp::<MobCombatTarget>(self.mob_id)
            .and_then(|c| (c.hurt_by_ticks > 0).then_some(c.hurt_by_target).flatten());
        if ids.iter().any(|&id| {
            let Some(tf) = ents.get_comp::<Transform>(id) else {
                return false;
            };
            if !ents
                .get_comp::<Collider>(id)
                .is_some_and(|c| area.intersects(&c.bounding_box(tf.position)))
                || !ents.living(id).is_some_and(|l| !l.dead)
            {
                return false;
            }
            Some(id) == attacker
                || ents.get_comp::<PlayerState>(id).is_some_and(|p| {
                    p.game_mode != GameMode::Spectator
                        && (p.sprinting || p.riding_vehicle_id.is_some())
                })
                || self.level.mob_kind(id).is_some_and(|kind| {
                    TagRegistry::global()
                        .has_entity_tag("minecraft:undead", kind.entity_type_name())
                })
        }) {
            brain.set_memory_with_expiry(Danger, MemoryValue::Bool(true), 80);
        }
    }

    pub(super) fn update_armadillo(&mut self, brain: &mut MobBrain, rng: &mut LegacyRandomSource) {
        let id = self.mob_id;
        let ground = self.mob_on_ground();
        let pos = self.mob_pos();
        let dry = matches!(
            crate::entity::physics::body_fluid(self.collider.bounding_box(pos), |p| self
                .cache
                .get_block(p)),
            crate::entity::physics::Fluid::Dry
        );
        let ents = &self.level.entities;
        if brain.has_memory_value(MemoryModuleType::IsPanicking)
            || !dry
            || !self.level.armadillo_free(id)
        {
            brain.erase_memory(Danger);
        }
        let ttl = brain
            .time_until_expiry(Danger)
            .filter(|_| brain.has_memory_value(Danger))
            .unwrap_or_default();
        let Some(state) = ents.get_comp::<State>(id).map(|s| *s) else {
            return;
        };
        let adult = self.level.mob_is_baby(id) == Some(false);
        let Some(mut t) = ents.get_comp_mut::<ArmadilloTimers>(id) else {
            return;
        };
        t.state_ticks = t.state_ticks.saturating_add(1);
        t.scute = t.scute.saturating_sub(1);
        let shed = adult && t.scute <= 0;
        if shed {
            t.scute = 6000 + rng.next_u32_bounded(6000) as i32;
        }
        let next = match state {
            _ if ttl <= 0 => State::Idle,
            State::Idle if ground => State::Rolling,
            State::Rolling if t.state_ticks > 10 => State::Scared,
            State::Scared if ttl < 30 => State::Unrolling,
            State::Unrolling if ttl > 30 => State::Scared,
            _ => state,
        };
        t.peek = t.peek.saturating_sub(1);
        let peek = state == State::Scared && t.peek == 0 && ground && ttl > 75;
        if next == State::Rolling || peek {
            t.peek = 150 + rng.next_u32_bounded(301) as u16;
        }
        drop(t);
        if shed {
            self.level.drop_armadillo_scute(&self.dim_id, pos);
        }
        if peek {
            self.level.marine_event(id, 64);
        }
        if next != State::Idle {
            brain.erase_memory(MemoryModuleType::WalkTarget);
            brain.erase_memory(MemoryModuleType::BreedTarget);
            self.stop_navigation();
        }
        self.level.change_roll(id, next);
        brain.set_active_activity_to_first_valid(&[Activity::Panic, Activity::Idle]);
    }
}
