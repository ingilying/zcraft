//! Arrow and thrown projectile spawning, physics, and hit resolution (Phase 5 Step 10).

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use uuid::Uuid;

use crate::core::{Aabb, BlockPos, GameRegistries, GameplayTables, Identifier, Vec3};
use crate::entity::physics::{body_fluid, first_block_contact};
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, EntityKind, LivingStats, ProjectileBundle,
    ProjectileData, ProjectileKind, Transform, Velocity, launch_velocity,
};
use crate::protocol::packets::ids;

use super::systems::projectile::{LivingTargets, Trace};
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
                    .query_one::<(
                        &EntityIdentity,
                        &Transform,
                        Option<&crate::entity::PlayerState>,
                    )>(id)
                    .get()
                    .ok()
                    .map(|(ident, tf, player)| {
                        (
                            ident.dimension.clone(),
                            Vec3::new(
                                tf.position.x,
                                tf.position.y + player.map_or(1.5, |p| p.eye_height() - 0.1),
                                tf.position.z,
                            ),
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
                transform: Transform::new(pos, yaw, pitch, false),
                velocity: Velocity(velocity),
                collider: kind.collider(),
                activation: ActivationState::default(),
                projectile: ProjectileData {
                    arrow: Default::default(),
                    kind,
                    shooter_id,
                    damage,
                    age: 0,
                    left_owner: false,
                    potion_name,
                    ender_eye: None,
                },
            },
        );
        self.track_spawned_entity(&dim, id);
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
                collider: kind.collider(),
                activation: ActivationState::default(),
                projectile: ProjectileData {
                    arrow: Default::default(),
                    kind,
                    shooter_id: Some(shooter_id),
                    damage: if kind == ProjectileKind::Arrow {
                        2.
                    } else {
                        4.
                    },
                    age: 0,
                    left_owner: false,
                    potion_name: None,
                    ender_eye: None,
                },
            },
        );
        self.track_spawned_entity(dim_id, id);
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
                collider: ProjectileKind::EnderEye.collider(),
                activation: ActivationState::default(),
                projectile: ProjectileData {
                    arrow: Default::default(),
                    kind: ProjectileKind::EnderEye,
                    shooter_id: Some(entity_id),
                    damage: 0.0,
                    age: 0,
                    left_owner: false,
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
        self.track_spawned_entity(&dim, id);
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
        self.untrack_and_notify_removed(&dim, &[id]);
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
        let mut removed: Vec<(String, EntityId)> = Vec::new();
        let mut chunk_cache =
            super::world_sim::OwnedDimChunkCache::new(&self.dimensions, &self.chunks);
        // Lazily built 16x16-chunk grid of living entities; avoids O(P * L) full scans when
        // hundreds of arrows are airborne while keeping exact `hecs` iteration tie-breaking.
        let mut living_grid = None;
        'projectiles: for id in ids {
            let Some((mut data, dim, old_pos, old_vel, body, collider)) = self
                .entities
                .query_one::<(
                    &EntityIdentity,
                    &Transform,
                    &Velocity,
                    &ProjectileData,
                    &Collider,
                )>(id)
                .get()
                .ok()
                .map(|(ident, tf, vel, data, col)| {
                    (
                        data.clone(),
                        ident.dimension.clone(),
                        tf.position,
                        vel.0,
                        col.bounding_box(tf.position),
                        *col,
                    )
                })
            else {
                continue;
            };
            if data.kind == ProjectileKind::EnderEye {
                self.tick_ender_eye(id);
                continue;
            }
            let cache = chunk_cache.for_dim(&dim);
            // Projectiles update their fluid interaction at the end of tick; the
            // first tick has not recorded water yet (`age == 0`).
            let water = data.age > 0 && body_fluid(body, |p| cache.get_block(p)).water();
            let (motion, new_vel) = data.kind.flight(old_vel, water);
            let point = |t: f64| {
                Vec3::new(
                    old_pos.x + t * motion.x,
                    old_pos.y + t * motion.y,
                    old_pos.z + t * motion.z,
                )
            };
            let new_pos = point(1.);
            let block_contact = first_block_contact(old_pos, new_pos, |p| cache.get_block(p));
            let block_hit = block_contact.map(|(t, _)| t);
            // Water inertia applies before the hit, air drag and gravity after it.
            let impact_speed =
                old_vel.length_squared().sqrt() * if water { f64::from(0.6_f32) } else { 1. };
            if data.arrow.burning && (water || body_fluid(body, |p| cache.get_block(p)).water()) {
                data.arrow.burning = false;
            }

            // Projectile.checkLeftOwner is sticky. Once outside the owner's
            // expanded path a returning projectile can hit its shooter.
            let excluded = data.shooter_id.filter(|&owner| {
                if data.left_owner {
                    return false;
                }
                let mut q = self
                    .entities
                    .query_one::<(&EntityIdentity, &Transform, &Collider)>(owner);
                let Ok((ident, tf, col)) = q.get() else {
                    return false;
                };
                let swept = Aabb::new(
                    body.min_x + motion.x.min(0.) - 1.,
                    body.min_y + motion.y.min(0.) - 1.,
                    body.min_z + motion.z.min(0.) - 1.,
                    body.max_x + motion.x.max(0.) + 1.,
                    body.max_y + motion.y.max(0.) + 1.,
                    body.max_z + motion.z.max(0.) + 1.,
                );
                ident.dimension == dim && swept.intersects(&col.bounding_box(tf.position))
            });
            let limit = block_hit.unwrap_or(1.);
            let trace = Trace::new(old_pos, point(limit), data.kind, data.age);
            let grid = living_grid.get_or_insert_with(|| LivingTargets::collect(&self.entities));
            // Re-query the clipped segment after each pierce. Already struck
            // entities are excluded for the entire lifetime of this arrow.
            loop {
                let hit = grid.closest_hit(
                    &self.entities,
                    excluded,
                    &data.arrow.pierced,
                    &dim,
                    &trace,
                    |p| cache.get_block(p),
                );
                let mut hit_entity = hit.map(|(target, _)| target);
                let mut best_t = hit.map_or(block_hit.unwrap_or(2.), |(_, t)| t * limit);
                let mut priority = hit
                    .and_then(|(target, t)| {
                        self.entities
                            .position(target)
                            .map(|pos| trace.priority(pos, t))
                    })
                    .unwrap_or(f64::INFINITY);
                // Also check End Crystals (2x2x2) and Ender Dragon (16x8x16) in `minecraft:the_end`.
                let mut hit_crystal = None;
                let mut hit_dragon = false;
                if dim == crate::world::DIM_THE_END && self.dragon_fight.active {
                    for c in &self.dragon_fight.crystals {
                        if !c.alive || data.kind == ProjectileKind::WindCharge {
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
                        if let Some(t) = trace.hit(cbox, |p| cache.get_block(p))
                            && trace.priority(c.pos, t) < priority
                        {
                            priority = trace.priority(c.pos, t);
                            best_t = t * limit;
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
                        if let Some(t) = trace.hit(dbox, |p| cache.get_block(p))
                            && trace.priority(dpos, t) < priority
                        {
                            hit_entity = None;
                            hit_crystal = None;
                            best_t = t * limit;
                            hit_dragon = true;
                        }
                    }
                }
                if let Some(cid) = hit_crystal {
                    removed.push((dim.clone(), id));
                    self.destroy_end_crystal(cid).await;
                    living_grid = None;
                    continue 'projectiles;
                }
                if hit_dragon {
                    removed.push((dim.clone(), id));
                    let speed = new_vel.x.hypot(new_vel.y).hypot(new_vel.z).max(0.5);
                    let dmg = if data.kind == ProjectileKind::Arrow {
                        data.arrow.damage(data.damage, impact_speed)
                    } else {
                        ((speed * f64::from(data.damage)).ceil() as f32).max(1.0)
                    };
                    self.damage_ender_dragon(data.shooter_id, dmg, true).await;
                    continue 'projectiles;
                }
                if let Some(target) = hit_entity
                    && data.kind == ProjectileKind::Arrow
                    && data.arrow.piercing > 0
                {
                    if data.arrow.pierced.len() > usize::from(data.arrow.piercing) {
                        removed.push((dim.clone(), id));
                        continue 'projectiles;
                    }
                    data.arrow.pierced.push(target);
                    let damage = data.arrow.damage(data.damage, impact_speed);
                    self.arrow_hit(id, &data, target, damage, Vec3::new(motion.x, 0., motion.z));
                    continue;
                }
                if best_t <= 1. {
                    removed.push((dim.clone(), id));
                    if matches!(
                        data.kind,
                        ProjectileKind::EnderPearl | ProjectileKind::LargeFireball
                    ) {
                        living_grid = None;
                    }
                    let mut position = point(best_t);
                    if data.kind == ProjectileKind::WindCharge
                        && hit_entity.is_none()
                        && let Some((_, normal)) = block_contact
                    {
                        position.x += normal.x * 0.25;
                        position.y += normal.y * 0.25;
                        position.z += normal.z * 0.25;
                    }
                    if data.kind == ProjectileKind::Arrow {
                        data.damage = data.arrow.damage(data.damage, impact_speed);
                    }
                    let knockback_dir = Vec3::new(motion.x, 0.0, motion.z);
                    self.projectile_impact(
                        id,
                        &data,
                        position,
                        dim.clone(),
                        hit_entity,
                        knockback_dir,
                    )
                    .await;
                    continue 'projectiles;
                }

                break;
            }
            let mut new_vel = new_vel;
            // Projectile.tick calls Entity.tick (baseTick/fluid interaction) after moving.
            super::systems::movement::apply_flow(
                collider.bounding_box(new_pos),
                &mut new_vel,
                dim == crate::world::DIM_THE_NETHER,
                true,
                |p| cache.get_block(p),
            );
            if let Some((tf, velocity, p)) =
                self.entities
                    .query_one_mut::<(&mut Transform, &mut Velocity, &mut ProjectileData)>(id)
            {
                velocity.0 = new_vel;
                if data.arrow.burning
                    && body_fluid(collider.bounding_box(new_pos), |p| cache.get_block(p)).water()
                {
                    data.arrow.burning = false;
                }
                p.arrow = data.arrow;
                p.left_owner = excluded.is_none();
                p.age += 1;
                if p.age > 400 {
                    removed.push((dim, id));
                } else {
                    let yaw = if new_vel.x == 0.0 && new_vel.z == 0.0 {
                        0.0
                    } else {
                        (new_vel.x).atan2(new_vel.z).to_degrees() as f32
                    };
                    tf.set_transform(new_pos, Some(yaw), Some(0.0), false);
                }
            }
        }
        if !removed.is_empty() {
            let mut removed_by_dim: HashMap<String, Vec<EntityId>> = HashMap::new();
            for (dim, id) in removed {
                self.entities.queue_despawn(id);
                removed_by_dim.entry(dim).or_default().push(id);
            }
            self.entities.flush_commands();
            for (dim, ids_to_remove) in removed_by_dim {
                self.untrack_and_notify_removed(&dim, &ids_to_remove);
            }
        }
    }

    fn arrow_hit(
        &mut self,
        id: EntityId,
        data: &ProjectileData,
        target: EntityId,
        damage: f32,
        direction: Vec3,
    ) {
        if !self.hurt_with_knockback_direction(
            target,
            data.shooter_id,
            crate::api::DamageKind::Arrow,
            damage,
            direction,
            id,
        ) {
            return;
        }
        if data.arrow.burning
            && let Some(living) = self.entities.living_mut(target)
        {
            living.fire_ticks = living.fire_ticks.max(100);
        }
        if let Some((effect_name, duration, amplifier)) = data.arrow.effect {
            self.apply_effect(target, effect_name, duration, amplifier);
        }
        let length = direction.x.hypot(direction.z);
        if data.arrow.punch > 0 && length > 1e-9 {
            let resistance = self
                .entities
                .get_comp::<crate::entity::MobCore>(target)
                .map_or(0., |m| f64::from(m.mob_kind.knockback_resistance()));
            let scale = 0.6 * f64::from(data.arrow.punch) * (1. - resistance).max(0.) / length;
            if scale > 0.
                && let Some(mut v) = self.entities.velocity(target)
            {
                v.x += direction.x * scale;
                v.z += direction.z * scale;
                v.y += 0.1;
                self.entities.set_velocity(target, v);
                let dim = self.entity_dimension(target).to_owned();
                self.broadcast_to_observers(
                    &dim,
                    target,
                    true,
                    OutboundPacket::new(
                        ids::PLAY_CB_SET_ENTITY_MOTION,
                        crate::protocol::packets::encode_set_entity_motion(target, v),
                    ),
                );
            }
        }
    }

    async fn projectile_impact(
        &mut self,
        projectile_id: EntityId,
        data: &crate::entity::ProjectileData,
        position: Vec3,
        dim: String,
        target: Option<EntityId>,
        knockback_dir: Vec3,
    ) {
        match data.kind {
            ProjectileKind::Arrow => {
                if let Some(target) = target {
                    self.arrow_hit(projectile_id, data, target, data.damage, knockback_dir);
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
                    self.hurt_with_knockback_direction(
                        target,
                        data.shooter_id,
                        crate::api::DamageKind::Trident,
                        data.damage.max(8.0),
                        knockback_dir,
                        projectile_id,
                    );
                }
            }
            ProjectileKind::WindCharge => {
                if let Some(target) = target {
                    self.hurt_with_knockback_direction(
                        target,
                        data.shooter_id,
                        crate::api::DamageKind::WindCharge,
                        1.,
                        knockback_dir,
                        projectile_id,
                    );
                }
                self.wind_burst(&dim, position).await;
            }
            ProjectileKind::FishingBobber | ProjectileKind::EnderEye => {}
            ProjectileKind::LlamaSpit => {
                if let Some(target) = target {
                    self.hurt(target, data.shooter_id, crate::api::DamageKind::Generic, 1.);
                }
            }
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
                    self.cancel_player_actions(shooter_id);
                    self.with_player_mut(shooter_id, |p| p.post_impulse_grace_ticks = 0);
                    let teleport_pos = Vec3::new(position.x, position.y, position.z);
                    self.handle_player_move(shooter_id, teleport_pos, None, None, true);
                    self.send_player_position(shooter_id, teleport_pos, yaw, pitch);
                    self.hurt(shooter_id, None, crate::api::DamageKind::Fall, 5.0);
                }
            }
            ProjectileKind::SplashPotion => {
                let is_water_potion = matches!(
                    data.potion_name.as_deref(),
                    Some(
                        "minecraft:water"
                            | "minecraft:mundane"
                            | "minecraft:thick"
                            | "minecraft:awkward"
                    )
                );
                let potion_effects: Vec<(String, i32, i32)> = if is_water_potion {
                    Vec::new()
                } else {
                    match data.potion_name.as_deref() {
                        Some("minecraft:strength") | Some("minecraft:long_strength") => {
                            vec![("minecraft:strength".to_owned(), 3600, 0)]
                        }
                        Some("minecraft:regeneration") | Some("minecraft:long_regeneration") => {
                            vec![("minecraft:regeneration".to_owned(), 900, 0)]
                        }
                        Some("minecraft:swiftness") | Some("minecraft:long_swiftness") => {
                            vec![("minecraft:speed".to_owned(), 3600, 0)]
                        }
                        Some("minecraft:slowness") | Some("minecraft:long_slowness") => {
                            vec![("minecraft:slowness".to_owned(), 1800, 0)]
                        }
                        Some("minecraft:weakness") | Some("minecraft:long_weakness") => {
                            vec![("minecraft:weakness".to_owned(), 1800, 0)]
                        }
                        Some("minecraft:slow_falling") => {
                            vec![("minecraft:slow_falling".to_owned(), 1800, 0)]
                        }
                        Some("minecraft:long_slow_falling") => {
                            vec![("minecraft:slow_falling".to_owned(), 4800, 0)]
                        }
                        Some("minecraft:poison") | Some("minecraft:long_poison") => {
                            vec![("minecraft:poison".to_owned(), 900, 0)]
                        }
                        Some("minecraft:water_breathing") => {
                            vec![("minecraft:water_breathing".to_owned(), 3600, 0)]
                        }
                        Some("minecraft:fire_resistance") => {
                            vec![("minecraft:fire_resistance".to_owned(), 3600, 0)]
                        }
                        Some("minecraft:healing" | "minecraft:harming") => Vec::new(),
                        _ => vec![("minecraft:regeneration".to_owned(), 200, 0)],
                    }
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
                    if self.mob_kind(target) == Some(crate::entity::MobKind::Enderman) {
                        // Paper `Enderman.hurtServer`: water splash potions hurt water-sensitive
                        // Endermen; all splash potions trigger repeatedlyTryToTeleport().
                        if is_water_potion {
                            self.hurt(target, None, crate::api::DamageKind::Magic, 1.0);
                        }
                        self.enderman_repeatedly_teleport(target);
                        continue;
                    }
                    if is_water_potion
                        && self.mob_kind(target).is_some_and(|k| {
                            matches!(
                                k.entity_type_name(),
                                "minecraft:blaze" | "minecraft:snow_golem" | "minecraft:strider"
                            )
                        })
                    {
                        self.hurt(target, data.shooter_id, crate::api::DamageKind::Magic, 1.0);
                    }
                    let undead = self.mob_kind(target).is_some_and(|k| {
                        crate::core::TagRegistry::global().has_entity_tag(
                            "minecraft:inverted_healing_and_harm",
                            k.entity_type_name(),
                        )
                    });
                    match data.potion_name.as_deref() {
                        Some("minecraft:healing") => {
                            if undead {
                                self.hurt(
                                    target,
                                    data.shooter_id,
                                    crate::api::DamageKind::Magic,
                                    4.0,
                                );
                            } else if let Some(living) = self.entities.living_mut(target) {
                                living.health = (living.health + 4.0).min(living.max_health);
                            }
                        }
                        Some("minecraft:harming") => {
                            if undead {
                                if let Some(living) = self.entities.living_mut(target) {
                                    living.health = (living.health + 6.0).min(living.max_health);
                                }
                            } else {
                                self.hurt(
                                    target,
                                    data.shooter_id,
                                    crate::api::DamageKind::Magic,
                                    6.0,
                                );
                            }
                        }
                        _ => {}
                    }
                    for (name, duration, amplifier) in &potion_effects {
                        self.apply_effect(target, name, *duration, *amplifier);
                    }
                }
            }
        }
    }
}
