//! Paper `Hoglin`, `HoglinAi`, `HoglinBase`, `HoglinSpecificSensor`, and `Zoglin`.
use super::*;
use crate::entity::components::{HoglinState, ZoglinState};
use crate::protocol::entity_data::{DATA_MOB_FLAGS, EntityDataValue};
use crate::protocol::packets::{encode_entity_event, ids};
use crate::server::level::OutboundPacket;
use MemoryModuleType as Mem;

fn is_hoglin_repellent(state_id: u32) -> bool {
    GameRegistries::global()
        .block_name_static_from_state(state_id)
        .is_some_and(|n| TagRegistry::global().has_block_tag("minecraft:hoglin_repellents", n))
}

fn piglins_outnumber_hoglins(brain: &MobBrain, is_baby: bool) -> bool {
    if is_baby {
        return false;
    }
    let piglins = match brain.get_memory(Mem::VisibleAdultPiglinCount) {
        Some(MemoryValue::Int(n)) => *n,
        _ => 0,
    };
    let hoglins = match brain.get_memory(Mem::VisibleAdultHoglinCount) {
        Some(MemoryValue::Int(n)) => *n + 1,
        _ => 1,
    };
    piglins > hoglins
}

impl ServerLevel {
    pub(in crate::server::level) fn hoglin_is_converting(&self, id: EntityId) -> bool {
        let dim = self.entity_dimension(id);
        if dim == "minecraft:the_nether" {
            return false;
        }
        let no_ai = self
            .entities
            .get_comp::<MobCore>(id)
            .is_none_or(|c| c.no_ai);
        let immune = self
            .entities
            .get_comp::<HoglinState>(id)
            .is_none_or(|h| h.immune_to_zombification);
        !no_ai && !immune
    }

    pub(in crate::server::level) fn tick_hoglin_zombification(&mut self, id: EntityId) -> bool {
        let converting = self.hoglin_is_converting(id);
        let mut trigger = false;
        if let Some(mut h) = self.entities.get_comp_mut::<HoglinState>(id) {
            if converting {
                h.time_in_overworld += 1;
                if h.time_in_overworld > 300 {
                    trigger = true;
                }
            } else {
                h.time_in_overworld = 0;
            }
        }
        trigger
    }

    pub(in crate::server::level) fn convert_hoglin_to_zoglin(&mut self, id: EntityId) {
        let dim = self.entity_dimension(id);
        let Some((tf, vel, baby, persistent, aware)) = self
            .entities
            .query_one::<(
                &Transform,
                &crate::server::level::Velocity,
                Option<&Ageable>,
                &MobCore,
            )>(id)
            .get()
            .ok()
            .map(|(tf, vel, age, core)| {
                (
                    *tf,
                    *vel,
                    age.is_some_and(|a| a.is_baby),
                    core.persistence_required,
                    core.aware,
                )
            })
        else {
            return;
        };
        self.entities.despawn(id);
        self.untrack_and_notify_removed(&dim, &[id]);
        let new_id = self.insert_mob(&dim, crate::entity::ai::ZOGLIN, tf.position, |builder| {
            builder.add(tf);
            builder.add(vel);
            if let Some(age) = builder.get_mut::<&mut Ageable>() {
                age.is_baby = baby;
            }
            builder.add(Collider::for_mob(crate::entity::ai::ZOGLIN, baby));
            if let Some(core) = builder.get_mut::<&mut MobCore>() {
                core.persistence_required = persistent;
                core.aware = aware;
            }
        });
        self.apply_effect(new_id, "minecraft:nausea", 200, 0);
        self.creeper_sound(
            &dim,
            tf.position,
            "minecraft:entity.hoglin.converted_to_zombified",
            1.0,
        );
    }

    fn hoglin_much_further_than_current(
        &self,
        mob_id: EntityId,
        candidate_id: EntityId,
        margin: f64,
    ) -> bool {
        let Some(cur) = self.entities.get_comp::<MobBrain>(mob_id).and_then(|b| {
            match b.get_memory(Mem::AttackTarget) {
                Some(MemoryValue::Entity(t)) => Some(*t),
                _ => None,
            }
        }) else {
            return false;
        };
        let Some(mpos) = self.entity_position(mob_id) else {
            return false;
        };
        let Some(cpos) = self.entity_position(cur) else {
            return false;
        };
        let Some(npos) = self.entity_position(candidate_id) else {
            return false;
        };
        let cur_dist = mpos.distance_squared(cpos).sqrt();
        let new_dist = mpos.distance_squared(npos).sqrt();
        new_dist > cur_dist + margin
    }

    fn hoglin_nearest_target(
        &self,
        mob_id: EntityId,
        existing: Option<EntityId>,
        candidate: EntityId,
    ) -> EntityId {
        let Some(existing) = existing else {
            return candidate;
        };
        let Some(mpos) = self.entity_position(mob_id) else {
            return candidate;
        };
        let Some(epos) = self.entity_position(existing) else {
            return candidate;
        };
        let Some(cpos) = self.entity_position(candidate) else {
            return existing;
        };
        if mpos.distance_squared(cpos) < mpos.distance_squared(epos) {
            candidate
        } else {
            existing
        }
    }

    fn hoglin_set_avoid_target(&mut self, id: EntityId, target_id: EntityId) {
        let mut rng = self
            .target_random
            .take()
            .unwrap_or_else(|| LegacyRandomSource::new(self.level_data.seed));
        let dur = 100 + i64::from(rng.next_u32_bounded(301));
        self.target_random = Some(rng);
        if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(id) {
            brain.erase_memory(Mem::AttackTarget);
            brain.erase_memory(Mem::WalkTarget);
            brain.set_memory_with_expiry(Mem::AvoidTarget, MemoryValue::Entity(target_id), dur);
        }
    }

    fn hoglin_retreat_from_nearest(&mut self, id: EntityId, new_avoid: EntityId) {
        let (cur_avoid, cur_attack) = self
            .entities
            .get_comp::<MobBrain>(id)
            .map(|b| {
                let av = match b.get_memory(Mem::AvoidTarget) {
                    Some(MemoryValue::Entity(e)) => Some(*e),
                    _ => None,
                };
                let at = match b.get_memory(Mem::AttackTarget) {
                    Some(MemoryValue::Entity(e)) => Some(*e),
                    _ => None,
                };
                (av, at)
            })
            .unwrap_or((None, None));
        let nearest = self.hoglin_nearest_target(id, cur_avoid, new_avoid);
        let nearest = self.hoglin_nearest_target(id, cur_attack, nearest);
        self.hoglin_set_avoid_target(id, nearest);
    }

    fn hoglin_set_attack_target(&mut self, id: EntityId, target_id: EntityId) {
        if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(id) {
            brain.erase_memory(Mem::CantReachWalkTargetSince);
            brain.erase_memory(Mem::BreedTarget);
            brain.set_memory_with_expiry(Mem::AttackTarget, MemoryValue::Entity(target_id), 200);
        }
    }

    fn hoglin_visible_adult_peers(&self, id: EntityId) -> Vec<EntityId> {
        let mut peers: Vec<EntityId> = self
            .entities
            .get_comp::<MobBrain>(id)
            .and_then(|b| match b.get_memory(Mem::NearestVisibleAdultHoglins) {
                Some(MemoryValue::EntityList(list)) => Some(list.clone()),
                _ => None,
            })
            .unwrap_or_default();
        if peers.is_empty()
            && let Some(pos) = self.entity_position(id)
        {
            let dim = self.entity_dimension(id);
            peers = self
                .entities
                .query::<(
                    &EntityIdentity,
                    &Transform,
                    &MobCore,
                    Option<&Ageable>,
                    &LivingStats,
                )>()
                .iter()
                .filter_map(|(ident, tf, core, age, living)| {
                    (ident.id != id
                        && ident.dimension == dim
                        && !living.dead
                        && core.mob_kind == crate::entity::ai::HOGLIN
                        && !age.is_some_and(|a| a.is_baby)
                        && tf.position.distance_squared(pos) <= 256.0)
                        .then_some(ident.id)
                })
                .collect();
        }
        peers
    }

    fn hoglin_broadcast_attack(&mut self, id: EntityId, target_id: EntityId) {
        let peers = self.hoglin_visible_adult_peers(id);
        for peer in peers {
            if self.mob_brain_has_memory(peer, Mem::Pacified) {
                continue;
            }
            let cur = self.entities.get_comp::<MobBrain>(peer).and_then(|b| {
                match b.get_memory(Mem::AttackTarget) {
                    Some(MemoryValue::Entity(e)) => Some(*e),
                    _ => None,
                }
            });
            let nearest = self.hoglin_nearest_target(peer, cur, target_id);
            self.hoglin_set_attack_target(peer, nearest);
        }
    }

    fn hoglin_broadcast_retreat(&mut self, id: EntityId, target_id: EntityId) {
        let peers = self.hoglin_visible_adult_peers(id);
        for peer in peers {
            self.hoglin_retreat_from_nearest(peer, target_id);
        }
    }

    pub(in crate::server::level) fn hoglin_was_hurt_by(
        &mut self,
        victim_id: EntityId,
        attacker_id: EntityId,
    ) {
        if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(victim_id) {
            brain.erase_memory(Mem::Pacified);
            brain.erase_memory(Mem::BreedTarget);
        }
        if self.mob_is_baby(victim_id) == Some(true) {
            self.hoglin_retreat_from_nearest(victim_id, attacker_id);
            return;
        }
        let attacker_kind = self.mob_kind(attacker_id);
        let avoiding = self
            .entities
            .get_comp::<MobBrain>(victim_id)
            .is_some_and(|b| b.is_active(Activity::Avoid));
        if (avoiding && attacker_kind == Some(MobKind::Piglin))
            || attacker_kind == Some(crate::entity::ai::HOGLIN)
            || self.hoglin_much_further_than_current(victim_id, attacker_id, 4.0)
            || !self.valid_mob_attack(victim_id, attacker_id)
        {
            return;
        }
        self.hoglin_set_attack_target(victim_id, attacker_id);
        self.hoglin_broadcast_attack(victim_id, attacker_id);
    }

    pub(in crate::server::level) fn zoglin_was_hurt_by(
        &mut self,
        victim_id: EntityId,
        attacker_id: EntityId,
    ) {
        if !self.valid_mob_attack(victim_id, attacker_id)
            || self.hoglin_much_further_than_current(victim_id, attacker_id, 4.0)
        {
            return;
        }
        if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(victim_id) {
            brain.erase_memory(Mem::CantReachWalkTargetSince);
            brain.set_memory_with_expiry(Mem::AttackTarget, MemoryValue::Entity(attacker_id), 200);
        }
    }

    /// Paper `HoglinBase.throwTarget` + `EntityEvent.START_ATTACKING` + `HoglinAi.onHitTarget`.
    pub(in crate::server::level) fn hoglin_post_melee_hit(
        &mut self,
        attacker_id: EntityId,
        target_id: EntityId,
    ) {
        let Some(kind) = self.mob_kind(attacker_id) else {
            return;
        };
        let dim = self.entity_dimension(attacker_id);
        let Some(apos) = self.entity_position(attacker_id) else {
            return;
        };
        self.broadcast_to_observers(
            &dim,
            attacker_id,
            false,
            OutboundPacket::new(
                ids::PLAY_CB_ENTITY_EVENT,
                encode_entity_event(attacker_id, 4),
            ),
        );
        let sound = if kind == crate::entity::ai::ZOGLIN {
            "minecraft:entity.zoglin.attack"
        } else {
            "minecraft:entity.hoglin.attack"
        };
        self.creeper_sound(&dim, apos, sound, 1.0);
        let is_baby = self.mob_is_baby(attacker_id).unwrap_or(false);
        if !is_baby {
            self.hoglin_throw_target(attacker_id, target_id);
            if kind == crate::entity::ai::HOGLIN {
                let outnumbered = self.mob_kind(target_id) == Some(MobKind::Piglin)
                    && self
                        .entities
                        .get_comp::<MobBrain>(attacker_id)
                        .is_some_and(|b| piglins_outnumber_hoglins(&b, false));
                if outnumbered {
                    self.hoglin_set_avoid_target(attacker_id, target_id);
                    self.hoglin_broadcast_retreat(attacker_id, target_id);
                } else {
                    self.hoglin_broadcast_attack(attacker_id, target_id);
                }
            }
        }
    }

    fn hoglin_throw_target(&mut self, attacker_id: EntityId, target_id: EntityId) {
        let Some(apos) = self.entity_position(attacker_id) else {
            return;
        };
        let Some(tpos) = self.entity_position(target_id) else {
            return;
        };
        let kb_res = self
            .mob_kind(target_id)
            .map_or(0.0, |k| f64::from(k.knockback_resistance()));
        let eff = 1.0 - kb_res;
        if eff <= 0.0 {
            return;
        }
        let mut rng = self
            .target_random
            .take()
            .unwrap_or_else(|| LegacyRandomSource::new(self.level_data.seed));
        let angle = (rng.next_u32_bounded(21) as f64) - 10.0;
        let horiz = eff * (f64::from(rng.next_f32()) * 0.5 + 0.2);
        let vert = eff * (f64::from(rng.next_f32()) * 0.5).max(0.15);
        self.target_random = Some(rng);
        let dx = tpos.x - apos.x;
        let dz = tpos.z - apos.z;
        let len = dx.hypot(dz);
        let (nx, nz) = if len > 1e-6 {
            (dx / len, dz / len)
        } else {
            (1.0, 0.0)
        };
        let (sin_a, cos_a) = angle.sin_cos();
        let px = (nx * cos_a + nz * sin_a) * horiz;
        let pz = (-nx * sin_a + nz * cos_a) * horiz;
        if let Some(vel) = self
            .entities
            .query_one_mut::<&mut crate::server::level::Velocity>(target_id)
        {
            vel.0.x += px;
            vel.0.y += vert;
            vel.0.z += pz;
        }
        if let Some(tf) = self.entities.query_one_mut::<&mut Transform>(target_id) {
            tf.on_ground = false;
            tf.dirty = true;
        }
    }

    pub(in crate::server::level) fn interact_hoglin(
        &mut self,
        player: EntityId,
        id: EntityId,
        hand: i32,
        held: Option<(usize, u32)>,
    ) -> bool {
        let Some((slot, item_id)) = held else {
            return false;
        };
        let is_food = GameRegistries::global()
            .items
            .get_key_by_id(item_id)
            .is_some_and(|n| {
                TagRegistry::global().has_item_tag("minecraft:hoglin_food", &n.to_string())
            });
        if !is_food {
            return false;
        }
        if !matches!(hand, 0 | 1) || !self.can_act(player) || !self.in_interaction_range(player, id)
        {
            return true;
        }
        let pacified = self.mob_brain_has_memory(id, Mem::Pacified);
        let mut consumed = false;
        if let Some((core, age)) = self
            .entities
            .query_one_mut::<(&mut MobCore, &mut Ageable)>(id)
        {
            if age.is_baby {
                if !age.age_locked && age.age_ticks < 0 {
                    age.age_ticks += age.age_ticks.saturating_neg() / 200 * 20;
                    age.is_baby = age.age_ticks < 0;
                    core.persistence_required = true;
                    consumed = true;
                }
            } else if !pacified && age.age_ticks == 0 && age.love_ticks == 0 {
                age.love_ticks = 600;
                core.persistence_required = true;
                consumed = true;
            }
        }
        if consumed {
            self.consume_held_item(player, slot);
        }
        true
    }
}

impl BrainTickContext<'_> {
    pub(super) fn sense_hoglin_specific(&mut self, brain: &mut MobBrain) {
        let origin = self.mob_pos().block_pos();
        let mut best_repellent: Option<(i32, BlockPos)> = None;
        for dx in -8..=8 {
            for dz in -8..=8 {
                for dy in -4..=4 {
                    let bp = origin.offset(dx, dy, dz);
                    if self.cache.is_loaded(bp.chunk_pos())
                        && is_hoglin_repellent(self.cache.get_block(bp))
                    {
                        let d = dx.abs() + dy.abs() + dz.abs();
                        if best_repellent.is_none_or(|(bd, _)| d < bd) {
                            best_repellent = Some((d, bp));
                        }
                    }
                }
            }
        }
        if let Some((_, bp)) = best_repellent {
            brain.set_memory(Mem::NearestRepellent, MemoryValue::BlockPos(bp));
        } else {
            brain.erase_memory(Mem::NearestRepellent);
        }
        let visible: Vec<EntityId> = match brain.get_memory(Mem::NearestVisibleLivingEntities) {
            Some(MemoryValue::EntityList(ids)) => ids.clone(),
            _ => Vec::new(),
        };
        let mut adult_piglin: Option<EntityId> = None;
        let mut adult_piglin_count = 0i32;
        let mut adult_hoglins = Vec::new();
        for id in visible {
            if self.level.mob_is_baby(id) == Some(true) {
                continue;
            }
            match self.level.mob_kind(id) {
                Some(MobKind::Piglin) => {
                    adult_piglin_count += 1;
                    if adult_piglin.is_none() {
                        adult_piglin = Some(id);
                    }
                }
                Some(crate::entity::ai::HOGLIN) => {
                    adult_hoglins.push(id);
                }
                _ => {}
            }
        }
        if let Some(p) = adult_piglin {
            brain.set_memory(Mem::NearestVisibleAdultPiglin, MemoryValue::Entity(p));
        } else {
            brain.erase_memory(Mem::NearestVisibleAdultPiglin);
        }
        let hoglin_count = adult_hoglins.len() as i32;
        brain.set_memory(
            Mem::NearestVisibleAdultHoglins,
            MemoryValue::EntityList(adult_hoglins),
        );
        brain.set_memory(
            Mem::VisibleAdultPiglinCount,
            MemoryValue::Int(adult_piglin_count),
        );
        brain.set_memory(Mem::VisibleAdultHoglinCount, MemoryValue::Int(hoglin_count));
    }

    fn hoglin_walk_away_from(
        &self,
        brain: &mut MobBrain,
        away_from: Vec3,
        desired: f64,
        speed: f32,
    ) {
        let pos = self.mob_pos();
        if pos.distance_squared(away_from) >= desired * desired {
            return;
        }
        let dx = pos.x - away_from.x;
        let dz = pos.z - away_from.z;
        let len = dx.hypot(dz);
        let (nx, nz) = if len > 1e-6 {
            (dx / len, dz / len)
        } else {
            (1.0, 0.0)
        };
        let dest = Vec3::new(pos.x + nx * desired, pos.y, pos.z + nz * desired).block_pos();
        brain.set_memory(
            Mem::WalkTarget,
            MemoryValue::WalkTarget(BrainWalkTarget {
                target: BrainPositionTarget::Block(dest),
                speed_modifier: speed,
                close_enough_dist: 1,
            }),
        );
    }

    fn hoglin_step_melee(
        &mut self,
        brain: &mut MobBrain,
        target_id: EntityId,
        rng: &mut LegacyRandomSource,
        zoglin: bool,
    ) {
        let Some(tpos) = self.level.entity_position(target_id) else {
            return;
        };
        let pos = self.mob_pos();
        let d2 = pos.distance_squared(tpos);
        brain.set_memory(
            Mem::LookTarget,
            MemoryValue::LookTarget(BrainPositionTarget::Entity {
                id: target_id,
                track_eye: true,
            }),
        );
        let reach = (self.collider.half_width * 2.0 + 0.85).powi(2).max(5.5);
        let is_baby = self.level.mob_is_baby(self.mob_id).unwrap_or(false);
        let cd_reset = if is_baby { 15u8 } else { 40u8 };
        if d2 <= reach {
            brain.erase_memory(Mem::WalkTarget);
            self.stop_navigation();
            let can_hit = if zoglin {
                self.level
                    .entities
                    .get_comp_mut::<ZoglinState>(self.mob_id)
                    .is_some_and(|mut z| {
                        if z.attack_cooldown > 0 {
                            z.attack_cooldown -= 1;
                            false
                        } else {
                            z.attack_cooldown = cd_reset;
                            true
                        }
                    })
            } else {
                self.level
                    .entities
                    .get_comp_mut::<HoglinState>(self.mob_id)
                    .is_some_and(|mut h| {
                        if h.attack_cooldown > 0 {
                            h.attack_cooldown -= 1;
                            false
                        } else {
                            h.attack_cooldown = cd_reset;
                            true
                        }
                    })
            };
            if can_hit {
                let dmg = if is_baby {
                    0.5
                } else {
                    3.0 + rng.next_u32_bounded(6) as f32
                };
                self.melee_attacks.push((self.mob_id, target_id, dmg));
            }
        } else {
            brain.set_memory(
                Mem::WalkTarget,
                MemoryValue::WalkTarget(BrainWalkTarget {
                    target: BrainPositionTarget::Entity {
                        id: target_id,
                        track_eye: false,
                    },
                    speed_modifier: 1.0,
                    close_enough_dist: 0,
                }),
            );
            if zoglin {
                if let Some(mut z) = self.level.entities.get_comp_mut::<ZoglinState>(self.mob_id) {
                    z.attack_cooldown = z.attack_cooldown.saturating_sub(1);
                }
            } else if let Some(mut h) = self.level.entities.get_comp_mut::<HoglinState>(self.mob_id)
            {
                h.attack_cooldown = h.attack_cooldown.saturating_sub(1);
            }
        }
    }

    pub(super) fn update_hoglin(&mut self, brain: &mut MobBrain, rng: &mut LegacyRandomSource) {
        let id = self.mob_id;
        let is_baby = self.level.mob_is_baby(id).unwrap_or(false);
        let prev_act = brain.active_non_core_activity().unwrap_or(Activity::Idle);
        let prev_target = match brain.get_memory(Mem::AttackTarget) {
            Some(MemoryValue::Entity(tid)) => Some(*tid),
            _ => None,
        };
        // BecomePassiveIfMemoryPresent(NEAREST_REPELLENT, 200)
        if brain.has_memory_value(Mem::NearestRepellent) {
            brain.erase_memory(Mem::AttackTarget);
            brain.set_memory_with_expiry(Mem::Pacified, MemoryValue::Bool(true), 200);
        }
        // Erase AttackTarget if breeding or invalid
        if brain.has_memory_value(Mem::BreedTarget) {
            brain.erase_memory(Mem::AttackTarget);
        } else if let Some(tid) = prev_target
            && !self.level.valid_mob_attack(id, tid)
        {
            brain.erase_memory(Mem::AttackTarget);
        }
        // StartAttacking in Idle when not pacified & not breeding
        if !brain.has_memory_value(Mem::AttackTarget)
            && !brain.has_memory_value(Mem::Pacified)
            && !brain.has_memory_value(Mem::BreedTarget)
            && let Some(MemoryValue::Entity(pid)) = brain
                .get_memory(Mem::NearestVisibleAttackablePlayer)
                .cloned()
            && self.level.valid_mob_attack(id, pid)
        {
            brain.set_memory(Mem::AttackTarget, MemoryValue::Entity(pid));
        }
        // Avoid: wantsToStopFleeing
        if !is_baby
            && brain.has_memory_value(Mem::AvoidTarget)
            && !piglins_outnumber_hoglins(brain, false)
        {
            brain.erase_memory(Mem::AvoidTarget);
        }
        let desired_target = match brain.get_memory(Mem::AttackTarget) {
            Some(MemoryValue::Entity(tid)) => Some(*tid),
            _ => None,
        };
        self.set_combat_target_mirror(desired_target);
        brain.set_active_activity_to_first_valid(&[
            Activity::Fight,
            Activity::Avoid,
            Activity::Idle,
        ]);
        let act = brain.active_non_core_activity().unwrap_or(Activity::Idle);
        if (prev_act != act && matches!(act, Activity::Fight | Activity::Avoid))
            || prev_target != desired_target
        {
            brain.erase_memory(Mem::WalkTarget);
            brain.erase_memory(Mem::Path);
            self.stop_navigation();
        }
        match act {
            Activity::Fight => {
                if let Some(tid) = desired_target {
                    self.hoglin_step_melee(brain, tid, rng, false);
                }
            }
            Activity::Avoid => {
                if let Some(MemoryValue::Entity(aid)) = brain.get_memory(Mem::AvoidTarget).cloned()
                    && let Some(apos) = self.level.entity_position(aid)
                {
                    self.hoglin_walk_away_from(brain, apos, 15.0, 1.3);
                }
            }
            Activity::Idle => {
                if let Some(MemoryValue::BlockPos(rep)) =
                    brain.get_memory(Mem::NearestRepellent).cloned()
                {
                    let rpos = Vec3::new(rep.x as f64 + 0.5, rep.y as f64, rep.z as f64 + 0.5);
                    self.hoglin_walk_away_from(brain, rpos, 8.0, 1.0);
                } else if !is_baby
                    && !brain.has_memory_value(Mem::WalkTarget)
                    && let Some(MemoryValue::Entity(pid)) =
                        brain.get_memory(Mem::NearestVisibleAdultPiglin).cloned()
                    && let Some(ppos) = self.level.entity_position(pid)
                {
                    self.hoglin_walk_away_from(brain, ppos, 8.0, 0.4);
                } else if is_baby
                    && !brain.has_memory_value(Mem::WalkTarget)
                    && let Some(MemoryValue::Entity(adult)) =
                        brain.get_memory(Mem::NearestVisibleAdult).cloned()
                    && let Some(apos) = self.level.entity_position(adult)
                {
                    let d2 = self.mob_pos().distance_squared(apos);
                    if (25.0..=256.0).contains(&d2) {
                        brain.set_memory(
                            Mem::WalkTarget,
                            MemoryValue::WalkTarget(BrainWalkTarget {
                                target: BrainPositionTarget::Entity {
                                    id: adult,
                                    track_eye: false,
                                },
                                speed_modifier: 0.6,
                                close_enough_dist: 4,
                            }),
                        );
                    }
                }
            }
            _ => {}
        }
        // Sync aggressive & immune metadata (index 18)
        let aggressive = desired_target.is_some();
        if let Some(mut core) = self.level.entities.get_comp_mut::<MobCore>(id)
            && core.aggressive != aggressive
        {
            core.aggressive = aggressive;
            let flags = core.synced_flags();
            self.metadata_broadcasts.push((
                self.dim_id.clone(),
                id,
                vec![(DATA_MOB_FLAGS, EntityDataValue::Byte(flags))],
            ));
        }
        if let Some(mut h) = self.level.entities.get_comp_mut::<HoglinState>(id)
            && h.immune_to_zombification != h.synced_immune
        {
            h.synced_immune = h.immune_to_zombification;
            self.metadata_broadcasts.push((
                self.dim_id.clone(),
                id,
                vec![(18, EntityDataValue::Boolean(h.immune_to_zombification))],
            ));
        }
    }

    pub(super) fn update_zoglin(&mut self, brain: &mut MobBrain, rng: &mut LegacyRandomSource) {
        let id = self.mob_id;
        let prev_act = brain.active_non_core_activity().unwrap_or(Activity::Idle);
        let prev_target = match brain.get_memory(Mem::AttackTarget) {
            Some(MemoryValue::Entity(tid)) => Some(*tid),
            _ => None,
        };
        if let Some(tid) = prev_target
            && !self.level.valid_mob_attack(id, tid)
        {
            brain.erase_memory(Mem::AttackTarget);
        }
        if !brain.has_memory_value(Mem::AttackTarget)
            && let Some(MemoryValue::EntityList(visible)) =
                brain.get_memory(Mem::NearestVisibleLivingEntities).cloned()
        {
            let found = visible.into_iter().find(|&tid| {
                !matches!(
                    self.level.mob_kind(tid),
                    Some(crate::entity::ai::ZOGLIN | MobKind::Creeper)
                ) && self.level.valid_mob_attack(id, tid)
            });
            if let Some(tid) = found {
                brain.set_memory(Mem::AttackTarget, MemoryValue::Entity(tid));
            }
        }
        let desired_target = match brain.get_memory(Mem::AttackTarget) {
            Some(MemoryValue::Entity(tid)) => Some(*tid),
            _ => None,
        };
        self.set_combat_target_mirror(desired_target);
        brain.set_active_activity_to_first_valid(&[Activity::Fight, Activity::Idle]);
        let act = brain.active_non_core_activity().unwrap_or(Activity::Idle);
        if (prev_act != act && act == Activity::Fight) || prev_target != desired_target {
            brain.erase_memory(Mem::WalkTarget);
            brain.erase_memory(Mem::Path);
            self.stop_navigation();
        }
        if act == Activity::Fight
            && let Some(tid) = desired_target
        {
            self.hoglin_step_melee(brain, tid, rng, true);
        }
        let aggressive = desired_target.is_some();
        if let Some(mut core) = self.level.entities.get_comp_mut::<MobCore>(id)
            && core.aggressive != aggressive
        {
            core.aggressive = aggressive;
            let flags = core.synced_flags();
            self.metadata_broadcasts.push((
                self.dim_id.clone(),
                id,
                vec![(DATA_MOB_FLAGS, EntityDataValue::Byte(flags))],
            ));
        }
    }
}
