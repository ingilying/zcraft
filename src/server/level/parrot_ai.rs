//! Parrot flight, shoulder storage and ambient calls.
use super::{OutboundPacket, ServerLevel};
use crate::core::{BlockPos, GameRegistries, GameplayTables, Vec3};
use crate::entity::ai::MobGoal;
use crate::entity::components::ParrotState;
use crate::entity::nbt_codec::{uuid_from_int_array, uuid_to_int_array};
use crate::entity::{
    Collider, EntityId, EntityIdentity, EntityKind, GameMode, Leashable, LivingStats, MobCore,
    MobNavigation, PlayerData, PlayerState, Transform, Velocity,
};
use crate::nbt::NbtTag;
use crate::protocol::entity_data::{
    DATA_TAME_FLAGS, EntityDataValue as Value, encode_set_entity_data,
};
use crate::protocol::packets::{encode_sound, ids};
use crate::world::noise::LegacyRandomSource;
use std::sync::atomic::Ordering;

pub(super) const SHOULDERS: [&str; 2] = ["ShoulderEntityLeft", "ShoulderEntityRight"];
pub(super) fn shoulder_entry(p: &PlayerData, side: usize) -> (u8, Value) {
    let variant = p.shoulders[side]
        .as_ref()
        .map(|tag| tag.get_int("Variant").unwrap_or(0).clamp(0, 4));
    (19 + side as u8, Value::OptionalUnsignedInt(variant))
}
pub(super) fn bird_entries(bird: &ParrotState) -> [(u8, Value); 2] {
    [
        (DATA_TAME_FLAGS, Value::Byte(bird.flags)),
        (20, Value::VarInt(bird.variant)),
    ]
}
impl ServerLevel {
    pub(super) fn parrot_wander(
        &self,
        dim: &str,
        pos: Vec3,
        rng: &mut LegacyRandomSource,
    ) -> Option<BlockPos> {
        let origin = pos.block_pos();
        let tags = crate::core::TagRegistry::global();
        let empty = |p| self.get_world_block_sync(dim, p) == 0;
        if rng.next_f32() >= 0.001 {
            for z in -3..=3 {
                for y in -6..=6 {
                    for x in -3..=3 {
                        let p = origin.offset(x, y, z);
                        if p == origin {
                            continue;
                        }
                        let below = self.get_world_block_sync(dim, p.offset(0, -1, 0));
                        if below != 0
                            && GameRegistries::global()
                                .block_name_static_from_state(below)
                                .is_some_and(|name| {
                                    tags.has_tag("block", "minecraft:logs", name)
                                        || tags.has_tag("block", "minecraft:leaves", name)
                                })
                            && empty(p)
                            && empty(p.offset(0, 1, 0))
                        {
                            return Some(p);
                        }
                    }
                }
            }
        }
        (0..10)
            .map(|_| {
                origin.offset(
                    rng.next_u32_bounded(21) as i32 - 10,
                    rng.next_u32_bounded(15) as i32 - 7,
                    rng.next_u32_bounded(21) as i32 - 10,
                )
            })
            .find(|&p| {
                self.chunks_for_dimension(dim).is_loaded_sync(p.chunk_pos())
                    && empty(p)
                    && empty(p.offset(0, 1, 0))
            })
    }

    pub(super) fn parrot_follow(&self, id: EntityId, dim: &str, pos: Vec3, running: bool) -> bool {
        if running {
            return self
                .entities
                .get_comp::<MobNavigation>(id)
                .is_some_and(|nav| !nav.is_done() || nav.delayed_recompute)
                && self
                    .entities
                    .get_comp::<ParrotState>(id)
                    .and_then(|b| b.following)
                    .and_then(|other| self.entity_position(other))
                    .is_some_and(|p| p.distance_squared(pos) > 9.);
        }
        let target = self
            .entities
            .query::<(&EntityIdentity, &Transform, &LivingStats, &Collider)>()
            .iter()
            .find_map(|(other, tf, health, c)| {
                if other.id == id
                    || other.kind != EntityKind::Mob
                    || other.dimension != dim
                    || health.dead
                    || self.entities.get_comp::<ParrotState>(other.id).is_some()
                {
                    return None;
                }
                let q = tf.position;
                ((q.x - pos.x).abs() < 7.25 + c.half_width
                    && (q.z - pos.z).abs() < 7.25 + c.half_width
                    && q.y < pos.y + 7.9
                    && q.y + c.height > pos.y - 7.)
                    .then_some(other.id)
            });
        if let Some(mut bird) = self.entities.get_comp_mut::<ParrotState>(id) {
            bird.following = target;
        }
        target.is_some()
    }
    pub(super) fn parrot_follow_destination(
        &self,
        id: EntityId,
        pos: Vec3,
    ) -> Option<(BlockPos, Vec3)> {
        if self
            .entities
            .get_comp::<Leashable>(id)?
            .leashed_to
            .is_some()
        {
            return None;
        }
        let target = self.entities.get_comp::<ParrotState>(id)?.following?;
        let q = self.entity_position(target)?;
        let d = q.distance_squared(pos);
        let goal = if d > 9. {
            q
        } else if d <= 3. {
            Vec3::new(2. * pos.x - q.x, pos.y, 2. * pos.z - q.z)
        } else {
            return None;
        };
        Some((goal.block_pos(), self.target_eye(target, q)))
    }
    fn shoulder_wet(&self, id: EntityId) -> bool {
        let Some(pos) = self.entity_position(id) else {
            return true;
        };
        let dim = self.entity_dimension(id);
        let state = self.get_world_block_sync(&dim, pos.block_pos());
        GameRegistries::global().block_name_static_from_state(state)
            == Some("minecraft:powder_snow")
            || self.entities.get_comp::<Collider>(id).is_some_and(|c| {
                crate::entity::physics::body_fluid(c.bounding_box(pos), |p| {
                    self.get_world_block_sync(&dim, p)
                })
                .water()
            })
    }
    pub(super) fn parrot_can_land(&self, id: EntityId) -> bool {
        self.entities
            .get_comp::<ParrotState>(id)
            .is_some_and(|b| b.ticks > 100)
            && self.tame_owner(id).is_some_and(|owner| {
                self.entities
                    .player(owner)
                    .is_some_and(|p| p.game_mode != GameMode::Spectator && !p.flying)
                    && !self.shoulder_wet(owner)
            })
    }
    fn sync_shoulders(&mut self, owner: EntityId) {
        if let Some(entries) =
            self.with_player(owner, |p| [shoulder_entry(p, 0), shoulder_entry(p, 1)])
        {
            self.broadcast_player_metadata(owner, &entries);
        }
    }
    fn land_parrot(&mut self, id: EntityId, owner: EntityId) {
        if self
            .entities
            .get_comp::<Leashable>(id)
            .is_some_and(|l| l.leashed_to.is_some())
            || !self.parrot_can_land(id)
            || self.mob_is_sitting(id) == Some(true)
        {
            return;
        }
        let Some(side) = self
            .with_player(owner, |p| {
                if p.riding_vehicle_id.is_some() {
                    None
                } else {
                    p.shoulders.iter().position(Option::is_none)
                }
            })
            .flatten()
        else {
            return;
        };
        let bounds = |id| {
            self.entity_transform(id).and_then(|tf| {
                self.entities
                    .get_comp::<Collider>(id)
                    .map(|c| (tf.on_ground, c.bounding_box(tf.position)))
            })
        };
        let (Some((true, a)), Some((_, b))) = (bounds(owner), bounds(id)) else {
            return;
        };
        if !a.intersects(&b) {
            return;
        }
        let Some(tag) = self.entity_to_nbt(id) else {
            return;
        };
        let dim = self.entity_dimension(id);
        self.untrack_and_notify_removed(&dim, &[id]);
        if self.entities.despawn(id)
            && let Some(p) = self.entities.player_mut(owner)
        {
            p.shoulders[side] = Some(Box::new(tag));
            p.shoulder_tick = self.current_tick;
            self.sync_shoulders(owner);
        }
    }
    pub(super) fn release_parrots(&mut self, owner: EntityId) {
        let Some(player) = self.entities.player(owner) else {
            return;
        };
        if self.current_tick.saturating_sub(player.shoulder_tick) <= 20
            || player.shoulders.iter().all(Option::is_none)
        {
            return;
        }
        drop(player);
        let (Some(uuid), Some(pos)) = (self.entity_uuid(owner), self.entity_position(owner)) else {
            return;
        };
        let dim = self.entity_dimension(owner);
        let mut changed = false;
        for side in 0..2 {
            let Some(mut tag) = self
                .with_player(owner, |p| p.shoulders[side].clone())
                .flatten()
            else {
                continue;
            };
            if tag.get_string("id") != Some("minecraft:parrot") {
                continue;
            }
            if let Some(NbtTag::IntArray(v)) = tag.get("UUID")
                && uuid_from_int_array(v).is_some_and(|u| self.entities.id_by_uuid(u).is_some())
            {
                continue;
            }
            tag.insert("Owner", NbtTag::IntArray(uuid_to_int_array(uuid)));
            tag.insert(
                "Pos",
                NbtTag::List(vec![
                    NbtTag::Double(pos.x),
                    NbtTag::Double(pos.y + 0.7),
                    NbtTag::Double(pos.z),
                ]),
            );
            let id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
            if self.spawn_entity_from_nbt(id, &tag) {
                self.set_entity_dimension(id, dim.clone());
                self.track_spawned_entity(&dim, id);
                self.with_player_mut(owner, |p| p.shoulders[side] = None);
                changed = true;
            }
        }
        if changed {
            self.sync_shoulders(owner);
        }
    }

    fn parrot_call(&mut self, id: EntityId, shoulder: bool) {
        let Some(pos) = self.entity_position(id) else {
            return;
        };
        let dim = self.entity_dimension(id);
        let rng = self
            .target_random
            .get_or_insert_with(|| LegacyRandomSource::new(self.level_data.seed));
        let mut sound = None;
        if rng.next_u32_bounded(2) == 0 {
            let mut count = 0;
            for (ident, tf, core, health) in self
                .entities
                .query::<(&EntityIdentity, &Transform, &MobCore, &LivingStats)>()
                .iter()
            {
                let q = tf.position;
                if ident.dimension != dim
                    || health.dead
                    || (q.x - pos.x).abs() > 20.
                    || (q.y - pos.y).abs() > 20.
                    || (q.z - pos.z).abs() > 20.
                {
                    continue;
                }
                let key = format!(
                    "minecraft:entity.parrot.imitate.{}",
                    core.mob_kind
                        .entity_type_name()
                        .trim_start_matches("minecraft:")
                );
                if let Some(event) = GameplayTables::global().sound_event_id(&key) {
                    count += 1;
                    if rng.next_u32_bounded(count) == 0 {
                        sound = Some(event);
                    }
                }
            }
        }
        let volume = if sound.is_some() { 0.7 } else { 1. };
        if sound.is_none() && shoulder {
            sound = GameplayTables::global().sound_event_id("minecraft:entity.parrot.ambient");
        }
        if let Some(event) = sound {
            let pitch = 1. + (rng.next_f32() - rng.next_f32()) * 0.2;
            self.broadcast_within_range_in_dimension(
                &dim,
                pos,
                -1,
                256.,
                OutboundPacket::new(
                    ids::PLAY_CB_SOUND,
                    encode_sound(
                        event,
                        if shoulder { 7 } else { 6 },
                        pos,
                        volume,
                        pitch,
                        self.current_tick as i64,
                    ),
                ),
            );
        }
    }
    pub(super) fn tick_parrots(&mut self) {
        let mut calls = Vec::new();
        let mut landing = Vec::new();
        let mut updates = Vec::new();
        let rng = self
            .target_random
            .get_or_insert_with(|| LegacyRandomSource::new(self.level_data.seed));
        for (ident, bird, tf, vel, core, health, tame) in self.entities.query_mut::<(
            &EntityIdentity,
            &mut ParrotState,
            &Transform,
            &mut Velocity,
            &MobCore,
            &LivingStats,
            &crate::entity::Tameable,
        )>() {
            if health.dead {
                continue;
            }
            bird.ticks = bird.ticks.saturating_add(1);
            if !tf.on_ground && vel.0.y < 0. {
                vel.0.y *= 0.6;
            }
            if !bird.silent && rng.next_u32_bounded(400) == 0 {
                calls.push((ident.id, false));
            }
            if core.no_ai {
                continue;
            }
            let defs = crate::entity::ai::mob_goal_definitions(core.mob_kind);
            let flags = if tame.owner_uuid.is_some() { 4 } else { 0 }
                | u8::from(
                    core.goal_selector
                        .is_running_in(defs, MobGoal::SitWhenOrdered),
                );
            if flags != bird.flags {
                bird.flags = flags;
                updates.push((ident.id, ident.dimension.clone(), bird_entries(bird)));
            }
            if core
                .goal_selector
                .is_running_in(defs, MobGoal::LandOnShoulder)
            {
                landing.push(ident.id);
            }
        }
        let mut perched = Vec::new();
        for (ident, p, l) in self
            .entities
            .query::<(&EntityIdentity, &PlayerState, &LivingStats)>()
            .iter()
        {
            if p.shoulders.iter().all(Option::is_none) {
                continue;
            }
            for tag in p.shoulders.iter().flatten() {
                if tag.get_byte("Silent") != Some(1) && rng.next_u32_bounded(200) == 0 {
                    calls.push((ident.id, true));
                }
            }
            perched.push((
                ident.id,
                p.flying || p.sleeping_pos.is_some() || l.fall_distance > 0.5 || l.dead,
            ));
        }
        for (id, dim, data) in updates {
            if let Ok(body) = encode_set_entity_data(id, &data) {
                self.broadcast_to_observers(
                    &dim,
                    id,
                    false,
                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                );
            }
        }
        for (id, shoulder) in calls {
            self.parrot_call(id, shoulder);
        }
        for (id, release) in perched {
            if release || self.shoulder_wet(id) {
                self.release_parrots(id);
            }
        }
        for id in landing {
            if let Some(owner) = self.tame_owner(id) {
                self.land_parrot(id, owner);
            }
        }
    }
}
