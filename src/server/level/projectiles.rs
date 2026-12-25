//! Arrow and thrown projectile spawning, physics, and hit resolution (Phase 5 Step 10).

use std::sync::atomic::Ordering;

use uuid::Uuid;

use crate::core::{Aabb, BlockPos, GameRegistries, GameplayTables, Identifier, Vec3};
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, EntityKind, LivingStats, ProjectileBundle,
    ProjectileData, ProjectileKind, Transform, Velocity, launch_velocity, segment_aabb_intersect,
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
        let (dim, pos, yaw, pitch) = if let Some((dim, pos, yaw, pitch)) =
            shooter_id.and_then(|id| {
                self.entities
                    .query_one::<(&EntityIdentity, &Transform)>(id)
                    .get()
                    .ok()
                    .map(|(ident, tf)| {
                        (
                            ident.dimension.clone(),
                            Vec3::new(tf.position.x, tf.position.y + 1.5, tf.position.z),
                            tf.yaw,
                            tf.pitch,
                        )
                    })
            }) {
            (dim, pos, yaw, pitch)
        } else {
            ("minecraft:overworld".to_owned(), Vec3::ZERO, 0.0, 0.0)
        };
        let velocity = launch_velocity(yaw, pitch, speed);
        let id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
        let uuid = Uuid::new_v4();
        let entity_type_id = Identifier::parse(kind.entity_type_name())
            .ok()
            .and_then(|ident| GameRegistries::global().entity_types.id_of(&ident))
            .unwrap_or(0);
        let type_id = entity_type_id as i32;
        self.entities.spawn_bundle(
            id,
            uuid,
            ProjectileBundle {
                identity: EntityIdentity {
                    id,
                    uuid,
                    entity_type_id,
                    kind: EntityKind::Projectile,
                    dimension: dim,
                },
                transform: Transform::new(pos, yaw, pitch, false),
                velocity: Velocity(velocity),
                collider: Collider::new(0.25, 0.5),
                activation: ActivationState::default(),
                projectile: ProjectileData {
                    kind,
                    shooter_id,
                    damage,
                    age: 0,
                    potion_name,
                    ender_eye: None,
                },
            },
        );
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
        let uuid = Uuid::new_v4();
        let entity_type_id = Identifier::parse(kind.entity_type_name())
            .ok()
            .and_then(|ident| GameRegistries::global().entity_types.id_of(&ident))
            .unwrap_or(0);
        let type_id = entity_type_id as i32;
        self.entities.spawn_bundle(
            id,
            uuid,
            ProjectileBundle {
                identity: EntityIdentity {
                    id,
                    uuid,
                    entity_type_id,
                    kind: EntityKind::Projectile,
                    dimension: dim_id.to_owned(),
                },
                transform: Transform::new(origin, 0.0, 0.0, false),
                velocity: Velocity(velocity),
                collider: Collider::new(0.25, 0.5),
                activation: ActivationState::default(),
                projectile: ProjectileData {
                    kind,
                    shooter_id: Some(shooter_id),
                    damage: 4.0,
                    age: 0,
                    potion_name: None,
                    ender_eye: None,
                },
            },
        );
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
        let uuid = Uuid::new_v4();
        let entity_type_id = Identifier::parse(ProjectileKind::EnderEye.entity_type_name())
            .ok()
            .and_then(|ident| GameRegistries::global().entity_types.id_of(&ident))
            .unwrap_or(0);
        let target = Vec3::new(
            f64::from(target.x),
            f64::from(target.y),
            f64::from(target.z),
        );
        self.entities.spawn_bundle(
            id,
            uuid,
            ProjectileBundle {
                identity: EntityIdentity {
                    id,
                    uuid,
                    entity_type_id,
                    kind: EntityKind::Projectile,
                    dimension: dim.clone(),
                },
                transform: Transform::new(origin, 0.0, 0.0, false),
                velocity: Velocity::ZERO,
                collider: Collider::new(0.25, 0.5),
                activation: ActivationState::default(),
                projectile: ProjectileData {
                    kind: ProjectileKind::EnderEye,
                    shooter_id: Some(entity_id),
                    damage: 0.0,
                    age: 0,
                    potion_name: None,
                    ender_eye: Some(crate::entity::projectile::EnderEyeFlight::new(
                        origin,
                        target,
                        survival_roll,
                        item,
                    )),
                },
            },
        );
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
        let (dim, position, drop) = {
            let Some((ident, tf, vel, data)) = self.entities.query_one_mut::<(
                &EntityIdentity,
                &mut Transform,
                &mut Velocity,
                &mut ProjectileData,
            )>(id) else {
                return;
            };
            let Some(flight) = data.ender_eye.as_ref() else {
                return;
            };
            let pos = tf.position;
            let velocity = vel.0;
            let position = Vec3::new(pos.x + velocity.x, pos.y + velocity.y, pos.z + velocity.z);
            vel.0 = flight.next_velocity(position, velocity);
            data.age += 1;
            if data.age <= 80 {
                tf.set_transform(position, None, None, false);
                return;
            }
            (
                ident.dimension.clone(),
                position,
                flight.survives.then(|| flight.item.clone()),
            )
        };
        self.entities.despawn(id);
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
            .query::<hecs::With<&EntityIdentity, &ProjectileData>>()
            .iter()
            .map(|ident| ident.id)
            .collect();
        self.profile
            .count(crate::server::level::TickPhase::Projectiles, ids.len());
        if ids.is_empty() {
            return;
        }
        let mut removed = Vec::new();
        let mut chunk_cache =
            super::world_sim::OwnedDimChunkCache::new(&self.dimensions, &self.chunks);
        // Lazily built 16x16-chunk grid of living entities; avoids O(P * L) full scans when
        // hundreds of arrows are airborne while keeping exact `hecs` iteration tie-breaking.
        type LivingSpatialGrid = std::collections::HashMap<(i32, i32), Vec<(usize, hecs::Entity)>>;
        let mut living_grid: Option<LivingSpatialGrid> = None;
        let gameplay_tables = GameplayTables::global();
        for id in ids {
            let Some((data, dim, old_pos, old_vel)) = self
                .entities
                .query_one::<(&EntityIdentity, &Transform, &Velocity, &ProjectileData)>(id)
                .get()
                .ok()
                .map(|(ident, tf, vel, data)| {
                    (data.clone(), ident.dimension.clone(), tf.position, vel.0)
                })
            else {
                continue;
            };
            if data.kind == ProjectileKind::EnderEye {
                self.tick_ender_eye(id);
                continue;
            }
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
            let block_state = chunk_cache.for_dim(&dim).get_block(block_pos);
            let hit_block =
                block_state != 0 && gameplay_tables.block_destroy_speed(block_state) > 0.0;
            if hit_block {
                removed.push(id);
                if matches!(
                    data.kind,
                    ProjectileKind::EnderPearl | ProjectileKind::LargeFireball
                ) {
                    living_grid = None;
                }
                self.projectile_impact(id, &data, new_pos, dim.clone(), None)
                    .await;
                continue;
            }

            // Entity collision (closest hit along the segment).
            let grid = living_grid.get_or_insert_with(|| {
                let mut buckets: std::collections::HashMap<(i32, i32), Vec<(usize, hecs::Entity)>> =
                    std::collections::HashMap::new();
                for (seq, (handle, tf, col)) in self
                    .entities
                    .query::<hecs::With<(hecs::Entity, &Transform, &Collider), &LivingStats>>()
                    .iter()
                    .enumerate()
                {
                    let bounds = col.bounding_box(tf.position);
                    let min_cx = (bounds.min_x.floor() as i32) >> 4;
                    let max_cx = (bounds.max_x.floor() as i32) >> 4;
                    let min_cz = (bounds.min_z.floor() as i32) >> 4;
                    let max_cz = (bounds.max_z.floor() as i32) >> 4;
                    for cx in min_cx..=max_cx {
                        for cz in min_cz..=max_cz {
                            buckets.entry((cx, cz)).or_default().push((seq, handle));
                        }
                    }
                }
                buckets
            });

            let mut hit_entity = None;
            let mut best_t = 2.0f64;
            let mut best_seq = usize::MAX;
            let min_x = old_pos.x.min(new_pos.x);
            let max_x = old_pos.x.max(new_pos.x);
            let min_z = old_pos.z.min(new_pos.z);
            let max_z = old_pos.z.max(new_pos.z);
            let q_min_cx = ((min_x - 0.3).floor() as i32) >> 4;
            let q_max_cx = ((max_x + 0.3).floor() as i32) >> 4;
            let q_min_cz = ((min_z - 0.3).floor() as i32) >> 4;
            let q_max_cz = ((max_z + 0.3).floor() as i32) >> 4;
            for cx in q_min_cx..=q_max_cx {
                for cz in q_min_cz..=q_max_cz {
                    let Some(bucket) = grid.get(&(cx, cz)) else {
                        continue;
                    };
                    for &(seq, handle) in bucket {
                        let mut q = self
                            .entities
                            .query_handle::<(&EntityIdentity, &Transform, &Collider)>(handle);
                        let Ok((other_ident, other_tf, other_col)) = q.get() else {
                            continue;
                        };
                        let bounds = other_col.bounding_box(other_tf.position);
                        if bounds.max_x + 0.3 < min_x
                            || bounds.min_x - 0.3 > max_x
                            || bounds.max_z + 0.3 < min_z
                            || bounds.min_z - 0.3 > max_z
                            || other_ident.id == id
                            || other_ident.dimension != dim
                            || data.shooter_id == Some(other_ident.id)
                        {
                            continue;
                        }
                        if let Some(t) = segment_aabb_intersect(old_pos, new_pos, bounds, 0.3)
                            && (t < best_t || (t == best_t && seq < best_seq))
                        {
                            best_t = t;
                            best_seq = seq;
                            hit_entity = Some(other_ident.id);
                        }
                    }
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
                if matches!(
                    data.kind,
                    ProjectileKind::EnderPearl | ProjectileKind::LargeFireball
                ) {
                    living_grid = None;
                }
                self.projectile_impact(id, &data, new_pos, dim.clone(), Some(target))
                    .await;
                continue;
            }

            let mut expired = false;
            if let Some((tf, velocity, p)) =
                self.entities
                    .query_one_mut::<(&mut Transform, &mut Velocity, &mut ProjectileData)>(id)
            {
                velocity.0 = new_vel;
                tf.position = new_pos;
                p.age += 1;
                if p.age > 400 {
                    removed.push(id);
                    expired = true;
                }
            }
            if !expired {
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
            for &id in &removed {
                self.entities.queue_despawn(id);
            }
            self.entities.flush_commands();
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
                    if let Some(living) = self.entities.living_mut(target) {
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
                        .transform(shooter_id)
                        .map(|tf| (tf.yaw, tf.pitch))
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
                    .query::<hecs::With<(&EntityIdentity, &Transform), &LivingStats>>()
                    .iter()
                    .filter(|(ident, tf)| {
                        ident.dimension == dim && tf.position.distance_squared(position) <= 16.0
                    })
                    .map(|(ident, _)| ident.id)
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
