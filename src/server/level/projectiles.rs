//! Arrow and thrown projectile spawning, physics, and hit resolution (Phase 5 Step 10).

use std::sync::atomic::Ordering;

use crate::core::{Aabb, BlockPos, GameplayTables, Vec3};
use crate::entity::{
    Entity, EntityId, EntityKind, ProjectileKind, launch_velocity, segment_aabb_intersect,
};
use crate::protocol::packets::{
    encode_add_entity_full, encode_remove_entities, encode_set_entity_motion, ids,
};

use super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    /// Spawns a projectile from `shooter_id`'s eye position along their look direction.
    pub fn spawn_projectile(
        &mut self,
        shooter_id: Option<EntityId>,
        kind: ProjectileKind,
        speed: f64,
        damage: f32,
        potion_name: Option<String>,
    ) -> Option<EntityId> {
        let shooter = shooter_id.and_then(|id| self.entities.get(&id));
        let (dim, pos, yaw, pitch) = if let Some(e) = shooter {
            (
                e.dimension.clone(),
                Vec3::new(
                    e.transform.position.x,
                    e.transform.position.y + 1.5,
                    e.transform.position.z,
                ),
                e.transform.yaw,
                e.transform.pitch,
            )
        } else {
            ("minecraft:overworld".to_owned(), Vec3::ZERO, 0.0, 0.0)
        };
        let velocity = launch_velocity(yaw, pitch, speed);
        let id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
        let mut entity =
            Entity::new_projectile(id, kind, shooter_id, pos, velocity, damage, potion_name);
        entity.dimension = dim.clone();
        self.entities.insert(id, entity);
        let uuid = self.entities[&id].uuid;
        let type_id = self.entities[&id].entity_type_id as i32;
        self.broadcast(OutboundPacket::new(
            ids::PLAY_CB_ADD_ENTITY,
            encode_add_entity_full(
                id,
                uuid,
                type_id,
                pos,
                velocity,
                yaw,
                pitch,
                yaw,
                shooter_id.unwrap_or(0),
            ),
        ));
        self.broadcast(OutboundPacket::new(
            ids::PLAY_CB_SET_ENTITY_MOTION,
            encode_set_entity_motion(id, velocity),
        ));
        Some(id)
    }

    /// Spawns a projectile at an explicit `origin` with `velocity` in `dim_id` (used by Skeleton/Blaze AI).
    pub fn spawn_projectile_in(
        &mut self,
        dim_id: &str,
        shooter_id: EntityId,
        kind: ProjectileKind,
        origin: Vec3,
        velocity: Vec3,
    ) -> Option<EntityId> {
        let id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
        let mut entity =
            Entity::new_projectile(id, kind, Some(shooter_id), origin, velocity, 4.0, None);
        entity.dimension = dim_id.to_owned();
        let uuid = entity.uuid;
        let type_id = entity.entity_type_id as i32;
        self.entities.insert(id, entity);
        self.broadcast_in_dimension(
            dim_id,
            OutboundPacket::new(
                ids::PLAY_CB_ADD_ENTITY,
                encode_add_entity_full(
                    id, uuid, type_id, origin, velocity, 0.0, 0.0, 0.0, shooter_id,
                ),
            ),
        );
        self.broadcast_in_dimension(
            dim_id,
            OutboundPacket::new(
                ids::PLAY_CB_SET_ENTITY_MOTION,
                encode_set_entity_motion(id, velocity),
            ),
        );
        Some(id)
    }

    pub(super) fn launch_ender_eye(
        &mut self,
        entity_id: EntityId,
        origin: Vec3,
        target: BlockPos,
        item: crate::entity::ItemStack,
        survival_roll: u32,
    ) {
        let dim = self.entity_dimension(entity_id).to_owned();
        let id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
        let mut entity = Entity::new_projectile(
            id,
            ProjectileKind::EnderEye,
            Some(entity_id),
            origin,
            Vec3::ZERO,
            0.0,
            None,
        );
        entity.dimension = dim.clone();
        let target = Vec3::new(
            f64::from(target.x),
            f64::from(target.y),
            f64::from(target.z),
        );
        entity.projectile.as_mut().unwrap().ender_eye = Some(
            crate::entity::projectile::EnderEyeFlight::new(origin, target, survival_roll, item),
        );
        self.entities.insert(id, entity);
        self.play_ender_eye_sound(&dim, origin, "minecraft:entity.ender_eye.launch", 0.4);
    }

    fn play_ender_eye_sound(&self, dim: &str, position: Vec3, name: &str, pitch: f32) {
        if let Some(sound) = GameplayTables::global().sound_event_id(name) {
            self.broadcast_within_range_in_dimension(
                dim,
                position,
                -1,
                16.0 * 16.0,
                OutboundPacket::new(
                    ids::PLAY_CB_SOUND,
                    crate::protocol::packets::encode_sound(
                        sound,
                        6,
                        position,
                        1.0,
                        pitch,
                        self.current_tick as i64,
                    ),
                ),
            );
        }
    }

    fn tick_ender_eye(&mut self, id: EntityId) {
        let entity = self.entities.get_mut(&id).unwrap();
        let data = entity.projectile.as_mut().unwrap();
        let Some(flight) = data.ender_eye.as_ref() else {
            return;
        };
        let pos = entity.transform.position;
        let velocity = entity.velocity;
        let position = Vec3::new(pos.x + velocity.x, pos.y + velocity.y, pos.z + velocity.z);
        entity.velocity = flight.next_velocity(position, velocity);
        data.age += 1;
        if data.age <= 80 {
            entity.set_transform(position, None, None, false);
            return;
        }
        let dim = entity.dimension.clone();
        let drop = flight.survives.then(|| flight.item.clone());
        self.entities.remove(&id);
        self.play_ender_eye_sound(&dim, position, "minecraft:entity.ender_eye.death", 1.0);
        if let Some(stack) = drop {
            self.spawn_item_entity_in(&dim, stack, position, 10);
        } else {
            let pos = position.block_pos();
            self.broadcast_chunk_in_dimension(
                &dim,
                pos.chunk_pos(),
                OutboundPacket::new(
                    ids::PLAY_CB_LEVEL_EVENT,
                    crate::protocol::packets::encode_level_event(2003, pos, 0, false),
                ),
            );
        }
    }

    /// Advances all projectiles by one tick (parabolic integration + ray/AABB collision).
    pub async fn tick_projectiles(&mut self) {
        let ids: Vec<EntityId> = self
            .entities
            .values()
            .filter(|e| e.kind == EntityKind::Projectile)
            .map(|e| e.id)
            .collect();
        let mut removed = Vec::new();
        for id in ids {
            let Some(entity) = self.entities.get(&id) else {
                continue;
            };
            let Some(data) = entity.projectile.clone() else {
                continue;
            };
            if data.kind == ProjectileKind::EnderEye {
                self.tick_ender_eye(id);
                continue;
            }
            let dim = entity.dimension.clone();
            let old_pos = entity.transform.position;
            let old_vel = entity.velocity;
            let gravity = data.kind.gravity();
            let new_vel = Vec3::new(old_vel.x, old_vel.y - gravity, old_vel.z);
            let new_pos = Vec3::new(
                old_pos.x + new_vel.x,
                old_pos.y + new_vel.y,
                old_pos.z + new_vel.z,
            );

            // Block collision (synchronous lookup via loaded chunk cache).
            let block_pos = BlockPos::new(
                new_pos.x.floor() as i32,
                new_pos.y.floor() as i32,
                new_pos.z.floor() as i32,
            );
            let block_state = self.get_world_block_sync(&dim, block_pos);
            let hit_block = GameplayTables::global().block_destroy_speed(block_state) >= 0.0
                && block_state != 0
                && GameplayTables::global().block_destroy_speed(block_state) > 0.0;
            if hit_block {
                removed.push(id);
                self.projectile_impact(id, &data, new_pos, entity.dimension.clone(), None)
                    .await;
                continue;
            }

            // Entity collision (closest hit along the segment).
            let mut hit_entity = None;
            let mut best_t = 2.0f64;
            for other in self.entities.values() {
                if other.id == id
                    || other.dimension != dim
                    || other.living.is_none()
                    || data.shooter_id == Some(other.id)
                {
                    continue;
                }
                if let Some(t) = segment_aabb_intersect(old_pos, new_pos, other.bounding_box(), 0.3)
                    && t < best_t
                {
                    best_t = t;
                    hit_entity = Some(other.id);
                }
            }
            // Also check End Crystals (2x2x2) and Ender Dragon (16x8x16) in `minecraft:the_end`.
            let mut hit_crystal = None;
            let mut hit_dragon = false;
            if dim == crate::world::DIM_THE_END && self.dragon_fight.active {
                for c in &self.dragon_fight.crystals {
                    if !c.alive {
                        continue;
                    }
                    let cbox = Aabb::new(
                        c.pos.x - 1.0,
                        c.pos.y,
                        c.pos.z - 1.0,
                        c.pos.x + 1.0,
                        c.pos.y + 2.0,
                        c.pos.z + 1.0,
                    );
                    if let Some(t) = segment_aabb_intersect(old_pos, new_pos, cbox, 0.3)
                        && t < best_t
                    {
                        best_t = t;
                        hit_entity = None;
                        hit_crystal = Some(c.entity_id);
                        hit_dragon = false;
                    }
                }
                if self.dragon_fight.dragon_entity_id.is_some() {
                    let dpos = self.dragon_fight.pos;
                    let dbox = Aabb::new(
                        dpos.x - 8.0,
                        dpos.y - 2.0,
                        dpos.z - 8.0,
                        dpos.x + 8.0,
                        dpos.y + 6.0,
                        dpos.z + 8.0,
                    );
                    if let Some(t) = segment_aabb_intersect(old_pos, new_pos, dbox, 0.3)
                        && t < best_t
                    {
                        hit_entity = None;
                        hit_crystal = None;
                        hit_dragon = true;
                    }
                }
            }
            if let Some(cid) = hit_crystal {
                removed.push(id);
                self.destroy_end_crystal(cid).await;
                continue;
            }
            if hit_dragon {
                removed.push(id);
                let speed = new_vel.x.hypot(new_vel.y).hypot(new_vel.z).max(0.5);
                let dmg = ((speed * f64::from(data.damage)).ceil() as f32).max(1.0);
                self.damage_ender_dragon(data.shooter_id, dmg, true).await;
                continue;
            }
            if let Some(target) = hit_entity {
                removed.push(id);
                self.projectile_impact(id, &data, new_pos, dim.clone(), Some(target))
                    .await;
                continue;
            }

            if let Some(entity) = self.entities.get_mut(&id) {
                entity.velocity = new_vel;
                entity.transform.position = new_pos;
                if let Some(p) = entity.projectile.as_mut() {
                    p.age += 1;
                }
                if entity.projectile.as_ref().is_some_and(|p| p.age > 400) {
                    removed.push(id);
                }
            }
            if !removed.contains(&id) {
                let yaw = if new_vel.x == 0.0 && new_vel.z == 0.0 {
                    0.0
                } else {
                    (new_vel.x).atan2(new_vel.z).to_degrees() as f32
                };
                self.broadcast_chunk_in_dimension(
                    &dim,
                    block_pos.chunk_pos(),
                    OutboundPacket::new(
                        ids::PLAY_CB_ENTITY_POSITION_SYNC,
                        crate::protocol::packets::encode_entity_position_sync(
                            id, new_pos, yaw, 0.0, false,
                        ),
                    ),
                );
            }
        }
        if !removed.is_empty() {
            for id in &removed {
                self.entities.remove(id);
            }
            self.broadcast(OutboundPacket::new(
                ids::PLAY_CB_REMOVE_ENTITIES,
                encode_remove_entities(&removed),
            ));
        }
    }

    async fn projectile_impact(
        &mut self,
        _projectile_id: EntityId,
        data: &crate::entity::ProjectileData,
        position: Vec3,
        dim: String,
        target: Option<EntityId>,
    ) {
        match data.kind {
            ProjectileKind::Arrow => {
                if let Some(target) = target {
                    self.hurt(
                        target,
                        data.shooter_id,
                        crate::api::DamageKind::Melee,
                        data.damage.max(1.0),
                    );
                }
            }
            ProjectileKind::SmallFireball => {
                if let Some(target) = target {
                    if let Some(living) = self
                        .entities
                        .get_mut(&target)
                        .and_then(|e| e.living.as_mut())
                    {
                        living.fire_ticks = living.fire_ticks.max(100);
                    }
                    self.hurt(target, data.shooter_id, crate::api::DamageKind::InFire, 5.0);
                }
            }
            ProjectileKind::LargeFireball => {
                if let Some(target) = target {
                    self.hurt(
                        target,
                        data.shooter_id,
                        crate::api::DamageKind::Explosion,
                        6.0,
                    );
                }
                self.trigger_explosion(&dim, data.shooter_id, position, 1.0, true)
                    .await;
            }
            ProjectileKind::Trident => {
                if let Some(target) = target {
                    self.hurt(
                        target,
                        data.shooter_id,
                        crate::api::DamageKind::Melee,
                        data.damage.max(8.0),
                    );
                }
            }
            ProjectileKind::FishingBobber | ProjectileKind::EnderEye => {}
            ProjectileKind::Snowball | ProjectileKind::Egg => {
                if let Some(target) = target {
                    self.hurt(
                        target,
                        data.shooter_id,
                        crate::api::DamageKind::Generic,
                        0.0,
                    );
                }
            }
            ProjectileKind::EnderPearl => {
                if let Some(shooter_id) = data.shooter_id
                    && let Some((yaw, pitch)) = self
                        .entities
                        .get(&shooter_id)
                        .map(|s| (s.transform.yaw, s.transform.pitch))
                {
                    let teleport_pos = Vec3::new(position.x, position.y, position.z);
                    let tp_id = self.next_teleport_id();
                    let pkt = crate::protocol::packets::ClientboundPlayerPositionPacket {
                        teleport_id: tp_id,
                        position: teleport_pos,
                        delta_movement: Vec3::ZERO,
                        yaw,
                        pitch,
                        relative_flags: 0,
                    };
                    self.handle_player_move(shooter_id, teleport_pos, None, None, true);
                    self.send_to(
                        shooter_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_PLAYER_POSITION,
                            crate::protocol::packets::ClientboundPlayerPositionPacket::encode(&pkt),
                        ),
                    );
                    if let Some(shooter) = self.entities.get(&shooter_id) {
                        let _ = &shooter.dimension;
                    }
                    self.hurt(shooter_id, None, crate::api::DamageKind::Fall, 5.0);
                }
            }
            ProjectileKind::SplashPotion => {
                let potion_effects: Vec<(String, i32, i32)> = match data.potion_name.as_deref() {
                    Some("minecraft:strength") | Some("minecraft:long_strength") => {
                        vec![("minecraft:strength".to_owned(), 3600, 0)]
                    }
                    Some("minecraft:regeneration") | Some("minecraft:long_regeneration") => {
                        vec![("minecraft:regeneration".to_owned(), 900, 0)]
                    }
                    Some("minecraft:swiftness") | Some("minecraft:long_swiftness") => {
                        vec![("minecraft:speed".to_owned(), 3600, 0)]
                    }
                    Some("minecraft:poison") | Some("minecraft:long_poison") => {
                        vec![("minecraft:poison".to_owned(), 900, 0)]
                    }
                    _ => vec![("minecraft:regeneration".to_owned(), 200, 0)],
                };
                let nearby: Vec<EntityId> = self
                    .entities
                    .values()
                    .filter(|e| {
                        e.dimension == dim
                            && e.living.is_some()
                            && e.transform.position.distance_squared(position) <= 16.0
                    })
                    .map(|e| e.id)
                    .collect();
                for target in nearby {
                    for (name, duration, amplifier) in &potion_effects {
                        self.apply_effect(target, name, *duration, *amplifier);
                    }
                }
            }
        }
    }
}
