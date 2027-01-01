//! Equine AI. Defer spawning and removal until the current perception pass ends.
use super::*;

#[derive(Default)]
pub(super) struct EquineEvents {
    expired_mounts: Vec<EntityId>,
    traps: Vec<(EntityId, String, Vec3)>,
    spits: Vec<(String, EntityId, Vec3, Vec3)>,
}
impl ServerLevel {
    // A caravan can grow only at its free tail and must terminate at a lead.
    pub(super) fn caravan_head(
        &self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        running: bool,
    ) -> Option<EntityId> {
        let leashed = |id| {
            self.entities
                .get_comp::<Leashable>(id)
                .is_some_and(|l| l.leashed_to.is_some())
        };
        if leashed(id) {
            return None;
        }
        let linked = |id| {
            self.entities
                .get_comp::<EquineState>(id)
                .and_then(|h| h.caravan)
        };
        let anchored = |mut other| {
            for _ in 0..8 {
                if other == id || self.entity_dimension(other) != dim {
                    return false;
                }
                if leashed(other) {
                    return true;
                }
                let Some(next) = linked(other) else {
                    return false;
                };
                other = next;
            }
            false
        };
        if running {
            let h = self.entities.get_comp::<EquineState>(id)?;
            return h
                .caravan
                .filter(|&head| h.caravan_ticks < 40 && anchored(head));
        }
        let mut best = None;
        let mut best_key = (true, f64::MAX);
        for (ident, tf, h, l, _) in self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &EquineState,
                &LivingStats,
                &crate::entity::components::LlamaStrength,
            )>()
            .iter()
        {
            let p = tf.position;
            if l.dead
                || ident.id == id
                || ident.dimension != dim
                || (pos.y - p.y).abs() > 4.
                || (pos.x - p.x).abs() > 9.
                || (pos.z - p.z).abs() > 9.
                || (h.caravan.is_none() && !leashed(ident.id))
            {
                continue;
            }
            let key = (h.caravan.is_none(), p.distance_squared(pos));
            if key < best_key
                && anchored(ident.id)
                && !self
                    .entities
                    .query::<&EquineState>()
                    .iter()
                    .any(|s| s.caravan == Some(ident.id))
            {
                best_key = key;
                best = Some(ident.id);
            }
        }
        if best_key.1 < 4. {
            return None;
        }
        self.entities.get_comp_mut::<EquineState>(id)?.caravan = best;
        best
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn equine_step(
        &mut self,
        mob_id: EntityId,
        dim_id: &str,
        mob_pos: Vec3,
        full_ai: bool,
        target_random: &mut LegacyRandomSource,
        events: &mut EquineEvents,
        metadata_broadcasts: &mut Vec<MetadataBroadcast>,
    ) {
        let Some(mob_kind) = self.mob_kind(mob_id) else {
            return;
        };
        let trapped = self.mob_is_goal_running(mob_id, MobGoal::SkeletonTrap);
        let wild = full_ai && self.mob_is_goal_running(mob_id, MobGoal::RunWild);
        let rider = self
            .entities
            .get_comp::<MobMount>(mob_id)
            .and_then(|m| m.passenger_id);
        let mut result = None;
        if let Some(mut h) = self.entities.get_comp_mut::<EquineState>(mob_id) {
            h.standing = h.standing.saturating_sub(1);
            if !h.tamed
                && let Some(delay) = &mut h.despawn_delay
                && rider.is_none_or(|p| self.entities.player(p).is_none())
                && !self
                    .entities
                    .get_comp::<Ageable>(mob_id)
                    .is_some_and(|a| a.age_locked)
                && !self
                    .entities
                    .get_comp::<MobCore>(mob_id)
                    .is_some_and(|c| c.persistence_required)
                && self
                    .entities
                    .get_comp::<Leashable>(mob_id)
                    .and_then(|l| l.leashed_to)
                    .is_none_or(|p| {
                        self.mob_kind(p)
                            .is_some_and(|m| m.entity_type_name() == "minecraft:wandering_trader")
                    })
            {
                *delay = delay.saturating_sub(1);
                if *delay <= 0 {
                    events.expired_mounts.push(mob_id);
                }
            }
            if h.trap {
                if !self
                    .entities
                    .get_comp::<MobCore>(mob_id)
                    .is_some_and(|c| c.persistence_required)
                {
                    if h.trap_time >= 18000 && !trapped {
                        events.expired_mounts.push(mob_id);
                    }
                    h.trap_time = h.trap_time.saturating_add(1);
                }
                if trapped {
                    h.trap = false;
                    h.tamed = true;
                    events.traps.push((mob_id, dim_id.to_owned(), mob_pos));
                }
            }
            if wild
                && !h.tamed
                && let Some(pid) = rider
                && target_random.next_u32_bounded(25) == 0
            {
                let tame = self.entities.player(pid).is_some()
                    && (target_random.next_u32_bounded(if mob_kind.is_llama() { 30 } else { 100 })
                        as i32)
                        < h.temper;
                if tame {
                    h.owner = self.entity_uuid(pid);
                    h.tamed = true;
                } else {
                    h.temper = (h.temper + 5).min(if mob_kind.is_llama() { 30 } else { 100 });
                    h.standing = 20;
                }
                result = Some((pid, tame));
            }
            let flags = h.flags();
            if flags != h.last_flags {
                h.last_flags = flags;
                metadata_broadcasts.push((
                    dim_id.to_owned(),
                    mob_id,
                    vec![(18, EntityDataValue::Byte(flags))],
                ));
            }
        }
        if let Some((pid, tame)) = result {
            if !tame {
                self.dismount_entity(pid);
            }
            self.broadcast_to_observers(
                dim_id,
                mob_id,
                false,
                OutboundPacket::new(
                    ids::PLAY_CB_ENTITY_EVENT,
                    crate::protocol::packets::encode_entity_event(mob_id, if tame { 7 } else { 6 }),
                ),
            );
        }
    }
    pub(super) fn llama_step(
        &self,
        mob_id: EntityId,
        dim_id: &str,
        mob_pos: Vec3,
        nearest: Option<(EntityId, Vec3)>,
        events: &mut EquineEvents,
        cache: &mut OwnedChunkReadCache,
    ) -> Option<(BlockPos, f64)> {
        let caravan = self.mob_is_goal_running(mob_id, MobGoal::Caravan);
        let spitting = self.mob_is_goal_running(mob_id, MobGoal::LlamaSpit);
        let head = caravan
            .then(|| {
                self.entities
                    .get_comp::<EquineState>(mob_id)
                    .and_then(|h| h.caravan)
            })
            .flatten();
        let mut destination = None;
        if let Some(mut h) = self.entities.get_comp_mut::<EquineState>(mob_id) {
            if !caravan {
                h.caravan = None;
                h.caravan_ticks = 0;
            }
            if let Some(p) = head.and_then(|id| self.entities.transform(id).map(|tf| tf.position)) {
                let d = p.distance_squared(mob_pos).sqrt();
                if d > 26. {
                    h.caravan_ticks = h.caravan_ticks.saturating_add(1);
                } else {
                    h.caravan_ticks = 0;
                }
                if d > 2. {
                    destination = Some((
                        Vec3::new(
                            p.x + (mob_pos.x - p.x) * 2. / d,
                            p.y,
                            p.z + (mob_pos.z - p.z) * 2. / d,
                        )
                        .block_pos(),
                        if d > 26. { 3.0 } else { 2.1 },
                    ));
                }
            }
            if spitting && let Some((target, p)) = nearest {
                let dist = mob_pos.distance_squared(p).sqrt();
                let origin = Vec3::new(mob_pos.x, mob_pos.y + 1.3, mob_pos.z);
                let aim = self.target_eye(target, p);
                let visible =
                    BlockCollisionTable::global().clear_ray(origin, aim, |p| cache.get_block(p));
                if dist > 10. || !visible {
                    destination = Some((p.block_pos(), 1.25));
                }
                if h.spit_ticks == 0 {
                    h.spit_ticks = 40;
                }
                h.spit_ticks -= 1;
                if h.spit_ticks == 0 && visible && dist <= 10. {
                    let v = Vec3::new(
                        p.x - origin.x,
                        p.y + self
                            .entities
                            .get_comp::<Collider>(target)
                            .map_or(0.3, |c| c.height / 3.)
                            - origin.y
                            + dist * 0.2,
                        p.z - origin.z,
                    );
                    let speed = 1.5 / v.length_squared().sqrt().max(0.001);
                    events.spits.push((
                        dim_id.to_owned(),
                        mob_id,
                        origin,
                        Vec3::new(v.x * speed, v.y * speed, v.z * speed),
                    ));
                    if let Some(mut c) = self.entities.get_comp_mut::<MobCombatTarget>(mob_id)
                        && c.hurt_target_mob == Some(target)
                    {
                        c.target_entity = None;
                        c.hurt_target_mob = None;
                        c.target_selector = Default::default();
                    }
                }
            } else {
                h.spit_ticks = 0;
            }
        }
        destination
    }
    pub(super) fn apply_equine_events(&mut self, events: EquineEvents) {
        let EquineEvents {
            expired_mounts,
            traps,
            spits,
        } = events;
        for (dim, id, origin, velocity) in spits {
            self.spawn_projectile_in(
                &dim,
                id,
                crate::entity::ProjectileKind::LlamaSpit,
                origin,
                velocity,
            );
        }
        for id in expired_mounts {
            self.remove_entity(id);
        }
        for (first, dim, pos) in traps {
            for i in 0..4 {
                let horse = if i == 0 {
                    Some(first)
                } else {
                    self.spawn_mob_in(&dim, crate::entity::ai::SKELETON_HORSE, pos)
                };
                if let Some(horse) = horse {
                    if let Some(h) = self.entities.query_one_mut::<&mut EquineState>(horse) {
                        h.tamed = true;
                    }
                    if let Some(age) = self.entities.query_one_mut::<&mut Ageable>(horse) {
                        age.age_ticks = 0;
                        age.is_baby = false;
                    }
                    if let Some(rider) = self.spawn_mob_in(&dim, MobKind::Skeleton, pos) {
                        self.mount_entity(rider, horse);
                    }
                }
            }
        }
    }
}
