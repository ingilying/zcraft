//! Server-side rigid-body physics for mobs: gravity, velocity integration, drag,
//! accurate block-shape AABB sweeping, step-up, fall distance and
//! water/air/climbing movement modes.
//!
//! AI goals only set [`MoveIntent::velocity`] (desired velocity in blocks/tick) and
//! optionally [`MoveIntent::jump`]; this pass turns that intent into real
//! velocity, resolves collisions against Paper block shapes and writes the resulting
//! transform back so clients never receive teleport-like jumps.

use crate::entity::physics::{
    Fluid, HORIZONTAL_DRAG, body_fluid, contact, fluid_cell, fluid_positions, ground_friction,
    track_fall,
};

use crate::core::{Aabb, BlockPos, GameRegistries, Vec3};
use crate::entity::physics::{
    CollisionContext, CollisionResult, LIVING_GRAVITY, VERTICAL_DRAG, offset_aabb,
};
use crate::entity::{Collider, EntityId, LivingStats, MobCore, MoveIntent, Transform, Velocity};
use crate::world::path_type::kind as path_type;
use crate::world::{BlockLightTable, BlockPathTypeTable};

use super::ServerLevel;
use super::mob_ai::{NavigationKind, can_open_wooden_door, navigation_kind};
use super::navigation::{flying_control_params, mob_max_up_step};
use super::world_sim::{OwnedChunkReadCache, OwnedDimChunkCache};

/// Vanilla jump impulse (`0.42` blocks/tick) that clears a one-block obstacle (`~1.252` peak).
const JUMP_VELOCITY: f64 = 0.42;

impl ServerLevel {
    /// Advances physical movement for every active mob. Returns landing fall damage events.
    pub(super) fn tick_mob_physics(&mut self) -> Vec<(EntityId, f32)> {
        let mut fall_damage = Vec::new();
        let mut expired = Vec::new();
        let mut climbing_changes = Vec::new();
        {
            let mut cache = OwnedDimChunkCache::new(&self.dimensions, &self.chunks);
            let grids = super::entity_push::PushGrid::collect(
                &self.entities,
                &mut cache,
                &mut self.collision_counts,
            );
            let mut rng = rand::thread_rng();
            for (dim, mut grid) in grids {
                let cache = cache.for_dim(&dim);
                for i in 0..grid.len() {
                    let Some((id, mob)) = grid.actor(i) else {
                        continue;
                    };
                    if mob {
                        let Some((
                            col,
                            tf,
                            velocity,
                            core,
                            intent,
                            living,
                            effects,
                            mount,
                            controls,
                            nav,
                            sulfur_state,
                            bat,
                            combat,
                            goat,
                        )) = self.entities.query_one_mut::<(
                            &Collider,
                            &mut Transform,
                            &mut Velocity,
                            &MobCore,
                            &MoveIntent,
                            &mut LivingStats,
                            Option<&mut super::effects::MobMotionEffects>,
                            Option<&crate::entity::MobMount>,
                            Option<&mut crate::entity::MobControls>,
                            Option<&mut crate::entity::MobNavigation>,
                            Option<&crate::entity::components::SulfurCubeState>,
                            Option<&crate::entity::components::BatState>,
                            Option<&crate::entity::MobCombatTarget>,
                            Option<&crate::entity::components::GoatState>,
                        )>(id)
                        else {
                            continue;
                        };
                        let effects = if let Some(effects) = effects {
                            effects.0.retain_mut(|effect| {
                                if !living.dead && effect.duration > 0 {
                                    let amp = effect.amplifier.clamp(0, 6);
                                    match crate::core::GameplayTables::global()
                                        .mob_effect_name(effect.effect_id)
                                    {
                                        Some("minecraft:poison")
                                            if living.health > 1.
                                                && effect.duration % (25 >> amp).max(1) == 0 =>
                                        {
                                            living.health = (living.health - 1.).max(1.)
                                        }
                                        Some("minecraft:regeneration")
                                            if effect.duration % (50 >> amp).max(1) == 0 =>
                                        {
                                            living.health =
                                                (living.health + 1.).min(living.max_health)
                                        }
                                        _ => {}
                                    }
                                }
                                if effect.duration < 0 || effect.tick() {
                                    return true;
                                }
                                expired.push((id, effect.effect_id));
                                false
                            });
                            effects.0.as_slice()
                        } else {
                            &[]
                        };

                        // LivingEntity.aiStep gates travel on effective AI. An unaware
                        // mob still travels; NoAI suppresses travel but not effects.
                        // EnderDragon runs its own flight phase physics without gravity.
                        let is_passenger = mount.is_some_and(|m| m.vehicle_id.is_some());
                        let old_pos = tf.position;
                        let air_hovers = controls.as_deref().is_none_or(|c| c.no_gravity)
                            || flying_control_params(core.mob_kind).is_some_and(|(_, h)| h);
                        if is_passenger {
                            velocity.0 = Vec3::ZERO;
                            living.fall_distance = 0.0;
                            if let Some(nav) = nav {
                                if core.mob_kind.is_spider() && nav.horizontal_collision {
                                    climbing_changes.push((dim.clone(), id, false));
                                }
                                nav.horizontal_collision = false;
                            }
                        } else if !core.no_ai
                            && core.mob_kind.entity_type_name() != "minecraft:ender_dragon"
                        {
                            let sulfur_body = sulfur_state.is_some_and(|s| s.has_body_item());
                            let horiz = step_mob_inner(
                                cache,
                                id,
                                *col,
                                tf,
                                velocity,
                                core.mob_kind,
                                *intent,
                                effects,
                                Some(living),
                                air_hovers,
                                &mut fall_damage,
                                sulfur_body,
                                combat.is_some_and(|c| c.target_entity.is_some()),
                                goat.is_some_and(|g| g.pose == super::brain_ai::POSE_LONG_JUMPING),
                            );
                            if let Some(sulfur) = sulfur_state
                                && sulfur.has_body_item()
                                && sulfur.floats_in_liquids
                            {
                                let post_fluid = crate::entity::physics::body_fluid(
                                    col.bounding_box(tf.position),
                                    |p| cache.get_block(p),
                                );
                                if let crate::entity::physics::Fluid::Water(depth)
                                | crate::entity::physics::Fluid::Lava(depth) = post_fluid
                                {
                                    let vibe = 0.2 * ((self.current_tick as f32) * 0.4).sin();
                                    let immersion = depth - col.height * 0.2 + f64::from(vibe);
                                    if immersion > 0.0 {
                                        velocity.0.y += immersion.min(1.0) * 0.04;
                                    }
                                }
                            }
                            if let Some(nav) = nav {
                                if core.mob_kind.is_spider() && nav.horizontal_collision != horiz {
                                    climbing_changes.push((dim.clone(), id, horiz));
                                }
                                nav.horizontal_collision = horiz;
                            }
                            if let Some(controls) = controls {
                                let old_body_yaw = controls.body_yaw;
                                let old_head_yaw = controls.head_yaw;
                                let moved_horiz_sq = (tf.position.x - old_pos.x).powi(2)
                                    + (tf.position.z - old_pos.z).powi(2);
                                let carrying_passenger =
                                    mount.is_some_and(|m| m.passenger_id.is_some());
                                controls.body_control.tick(
                                    moved_horiz_sq,
                                    carrying_passenger,
                                    tf.yaw,
                                    &mut controls.body_yaw,
                                    &mut controls.head_yaw,
                                    crate::entity::ai::LookControl::DEFAULT_MAX_HEAD_Y_ROT,
                                );
                                if (controls.body_yaw - old_body_yaw).abs() > 0.01
                                    || (controls.head_yaw - old_head_yaw).abs() > 0.01
                                {
                                    tf.dirty = true;
                                }
                            }
                        }
                        // Bat.tick applies this after travel, even with NoAI.
                        if let Some(bat) = bat {
                            living.fall_distance = 0.;
                            if bat.resting() {
                                velocity.0 = Vec3::ZERO;
                                tf.position.y = tf.position.y.floor() + 1. - col.height;
                                tf.dirty |= old_pos != tf.position;
                            } else {
                                velocity.0.y *= 0.6;
                            }
                        }
                        grid.moved(
                            i,
                            tf.position,
                            cache.is_loaded(tf.position.block_pos().chunk_pos())
                                && !contact::climbable(cache.get_block(tf.position.block_pos())),
                        );
                    }
                    if grid.push(i, &self.entities, rand::Rng::gen_ratio(&mut rng, 1, 4)) {
                        self.hurt(id, None, crate::api::DamageKind::Cramming, 6.);
                    }
                }
                grid.save_counts(&mut self.collision_counts);
            }
        }
        for (dim, id, climbing) in climbing_changes {
            use crate::protocol::entity_data::{
                DATA_SPIDER_FLAGS, EntityDataValue, encode_set_entity_data,
            };
            let entry = (DATA_SPIDER_FLAGS, EntityDataValue::Byte(u8::from(climbing)));
            if let Ok(body) = encode_set_entity_data(id, &[entry]) {
                self.broadcast_to_observers(
                    &dim,
                    id,
                    false,
                    super::OutboundPacket::new(
                        crate::protocol::packets::ids::PLAY_CB_SET_ENTITY_DATA,
                        body,
                    ),
                );
            }
        }
        for (id, effect) in expired {
            if let Some(name) = crate::core::GameplayTables::global().mob_effect_name(effect) {
                self.remove_effect(id, name);
            }
        }
        self.position_mounted_riders();
        fall_damage
    }

    /// Anchors mounted passengers (`Mob` or `Player` on a `Mob` mount, or `Mob` in a `Vehicle`)
    /// to their mount's updated transform (`Entity.positionRider`).
    fn position_mounted_riders(&mut self) {
        let mut attachments: Vec<(EntityId, Vec3)> = Vec::new();
        for (ident, mount) in self
            .entities
            .query::<(&crate::entity::EntityIdentity, &crate::entity::MobMount)>()
            .iter()
        {
            if let Some(vid) = mount.vehicle_id
                && self
                    .entities
                    .get_comp::<crate::entity::MobMount>(vid)
                    .is_none()
                && let Ok((v_tf, v_col)) = self
                    .entities
                    .query_one::<(&Transform, &Collider)>(vid)
                    .get()
            {
                attachments.push((
                    ident.id,
                    Vec3::new(
                        v_tf.position.x,
                        v_tf.position.y + v_col.height * 0.75,
                        v_tf.position.z,
                    ),
                ));
            }
            let passengers = mount.passenger_list();
            if !passengers.is_empty()
                && let Ok((v_tf, v_col, v_core)) = self
                    .entities
                    .query_one::<(&Transform, &Collider, Option<&MobCore>)>(ident.id)
                    .get()
            {
                let is_camel = v_core.is_some_and(|c| c.mob_kind.is_camel());
                let rad = f64::from(v_tf.yaw).to_radians();
                for (idx, pid) in passengers.iter().copied().enumerate() {
                    let (dx, dy, dz) = if is_camel {
                        let offset = if passengers.len() > 1 && idx > 0 {
                            -0.7
                        } else {
                            0.5
                        };
                        (
                            -rad.sin() * offset,
                            v_col.height - 0.375,
                            rad.cos() * offset,
                        )
                    } else {
                        (0.0, v_col.height * 0.75, 0.0)
                    };
                    attachments.push((
                        pid,
                        Vec3::new(
                            v_tf.position.x + dx,
                            v_tf.position.y + dy,
                            v_tf.position.z + dz,
                        ),
                    ));
                }
            }
        }
        for (passenger_id, rider_pos) in attachments {
            self.entities
                .set_transform(passenger_id, rider_pos, None, None, false);
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum PostMoveMode {
    Land { friction: f64 },
    Climb { friction: f64 },
    InWater { drag: f64 },
    Lava,
    Fish,
    FluidOrAir { drag: f64 },
}

// MoveIntent is a target velocity, not raw keyboard input. Preserve its
// steady-state speed on stone, then apply Paper's friction ratio on ice.
pub(in crate::server::level) fn input_scale(grounded: bool, friction: f32) -> f64 {
    if !grounded {
        return f64::from(0.02_f32);
    }
    let ratio = if friction > 0.6 {
        0.21600002 / (friction * friction * friction)
    } else {
        1.
    };
    f64::from((1. - 0.6 * 0.91) * ratio)
}

fn fluid_fall(y: f64, gravity: f64, falling: bool) -> f64 {
    if falling && (y - 0.005).abs() >= 0.003 && (y - gravity / 16.).abs() < 0.003 {
        -0.003
    } else {
        y - gravity / 16.
    }
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn step_mob(
    cache: &mut OwnedChunkReadCache,
    id: EntityId,
    collider: Collider,
    tf: &mut Transform,
    velocity: &mut Velocity,
    kind: crate::entity::MobKind,
    move_intent: MoveIntent,
    effects: &[crate::entity::ActiveEffect],
    living: Option<&mut LivingStats>,
    fall_damage: &mut Vec<(EntityId, f32)>,
) {
    step_mob_inner(
        cache,
        id,
        collider,
        tf,
        velocity,
        kind,
        move_intent,
        effects,
        living,
        true,
        fall_damage,
        false,
        false,
        false,
    );
}

#[allow(clippy::too_many_arguments)]
fn step_mob_inner(
    cache: &mut OwnedChunkReadCache,
    id: EntityId,
    collider: Collider,
    tf: &mut Transform,
    velocity: &mut Velocity,
    kind: crate::entity::MobKind,
    move_intent: MoveIntent,
    effects: &[crate::entity::ActiveEffect],
    mut living: Option<&mut LivingStats>,
    air_no_gravity: bool,
    fall_damage: &mut Vec<(EntityId, f32)>,
    no_step_up: bool,
    has_target: bool,
    goat_jumping: bool,
) -> bool {
    let (collider, move_intent) = if goat_jumping {
        (collider.goat_jump(), MoveIntent::default())
    } else {
        (collider, move_intent)
    };
    let old_pos = tf.position;
    let feet_bp = old_pos.block_pos();
    // Do not integrate gravity or move mobs in unloaded chunks (`get_block` returns air there).
    if !cache.is_loaded(feet_bp.chunk_pos()) {
        velocity.0 = Vec3::ZERO;
        return false;
    }

    // Bats and gliding parrots use LivingEntity.travelInAir before damping descent.
    let nav = if kind == crate::entity::MobKind::Bat
        || (kind == crate::entity::ai::PARROT && !air_no_gravity)
    {
        NavigationKind::Ground
    } else {
        navigation_kind(kind)
    };
    let mut intent = move_intent.velocity;
    if !intent.x.is_finite() {
        intent.x = 0.0;
    }
    if !intent.y.is_finite() {
        intent.y = 0.0;
    }
    if !intent.z.is_finite() {
        intent.z = 0.0;
    }

    // Villagers/piglins open wooden doors down the middle of the doorway; Paper's
    // per-state door shape is edge-aligned, so skip it for mobs that can open doors.
    let pass_open_wood_door = can_open_wooden_door(kind);
    let mut vel = velocity.0;
    // LivingEntity.aiStep zeroes small components independently for non-players,
    // before AI input is applied. A diagonal impulse may lose just one axis.
    for component in [&mut vel.x, &mut vel.y, &mut vel.z] {
        if !component.is_finite() || component.abs() < 0.003 {
            *component = 0.;
        }
    }

    let slow = !effects.is_empty() && crate::entity::has_effect(effects, "minecraft:slow_falling");
    let levitation = if effects.is_empty() {
        None
    } else {
        crate::entity::effect_amplifier(effects, "minecraft:levitation")
    };
    let gravity = |y: f64| {
        if slow && y <= 0. {
            0.01
        } else {
            LIVING_GRAVITY
        }
    };
    let fluid = body_fluid(collider.bounding_box(old_pos), |p| cache.get_block(p));
    // LivingEntity.travel uses ground acceleration when the rider can stand on lava.
    let fluid = if kind == crate::entity::ai::STRIDER
        && tf.on_ground
        && matches!(fluid, Fluid::Lava(_))
        && old_pos.y - old_pos.y.floor() >= 0.5
        && !super::strider_ai::lava(cache.get_block(feet_bp.offset(0, 1, 0)))
    {
        Fluid::Dry
    } else {
        fluid
    };
    let touching_wall = nav == NavigationKind::Climber && touches_wall(cache, feet_bp);

    // Follow Paper's `LivingEntity#aiStep` + `travel`: apply jump impulse and movement
    // acceleration BEFORE `Entity#move`, then apply gravity and friction/drag AFTER `move`
    // so jumps reach vanilla's ~1.252-block height and knockback moves at full initial speed.
    let land_parameters = |cache: &mut OwnedChunkReadCache| {
        let block = if tf.on_ground {
            ground_friction(
                cache.get_block(Vec3::new(old_pos.x, old_pos.y - 0.500001, old_pos.z).block_pos()),
            )
        } else {
            1.
        };
        // travelInAir multiplies the two float coefficients before widening.
        (
            f64::from(block as f32 * HORIZONTAL_DRAG as f32),
            input_scale(tf.on_ground, block as f32),
        )
    };
    let jump_threshold = if collider.height < 0.4 { 0. } else { 0.4 };
    let post_mode = match nav {
        NavigationKind::Amphibious if kind == crate::entity::ai::TURTLE && fluid.water() => {
            vel.x += intent.x * 0.098;
            vel.z += intent.z * 0.098;
            PostMoveMode::Fish
        }
        NavigationKind::Water | NavigationKind::Amphibious
            if (kind.is_nautilus() || kind == crate::entity::ai::AXOLOTL) && fluid.water() =>
        {
            vel.x += intent.x;
            vel.y += intent.y;
            vel.z += intent.z;
            PostMoveMode::FluidOrAir { drag: 0.9 }
        }
        NavigationKind::Ground | NavigationKind::Amphibious | NavigationKind::Climber => {
            if let Fluid::Lava(depth) | Fluid::Water(depth) = fluid {
                let shallow = depth <= jump_threshold;
                let jump_velocity = move_intent.jump_velocity.unwrap_or(JUMP_VELOCITY);
                if move_intent.jump {
                    if shallow && tf.on_ground {
                        vel.y = vel.y.max(jump_velocity);
                    } else if matches!(fluid, Fluid::Lava(_))
                        && let Some(lava_jump) = move_intent.lava_jump_velocity
                    {
                        vel.y = lava_jump;
                    } else {
                        vel.y += f64::from(0.04_f32);
                    }
                }
                // Paper `LivingEntity.travelInWater` calls `moveRelative(0.02F, unitInput)`
                // where input is normalized to unit length (not scaled by `MOVEMENT_SPEED`).
                let speed = f64::from(0.02_f32);
                if nav == NavigationKind::Amphibious {
                    let len3 =
                        (intent.x * intent.x + intent.y * intent.y + intent.z * intent.z).sqrt();
                    if len3 > 1.0e-6 {
                        vel.x += (intent.x / len3) * speed;
                        vel.y += (intent.y / len3) * speed;
                        vel.z += (intent.z / len3) * speed;
                    }
                } else {
                    let horiz_len = intent.x.hypot(intent.z);
                    if horiz_len > 1.0e-6 {
                        vel.x += (intent.x / horiz_len) * speed;
                        vel.z += (intent.z / horiz_len) * speed;
                    }
                }
                if fluid.water() {
                    let drag = if !effects.is_empty()
                        && crate::entity::has_effect(effects, "minecraft:dolphins_grace")
                    {
                        0.96_f32
                    } else {
                        0.8_f32
                    };
                    PostMoveMode::InWater {
                        drag: f64::from(drag),
                    }
                } else {
                    PostMoveMode::Lava
                }
            } else if nav == NavigationKind::Climber && touching_wall {
                let (friction, scale) = land_parameters(cache);
                vel.x += intent.x * scale;
                vel.z += intent.z * scale;
                // A leap can end against a wall with no movement input. Damping
                // its vertical speed to zero would leave the mob airborne forever.
                let limit = f64::from(0.15_f32);
                vel.x = vel.x.clamp(-limit, limit);
                vel.z = vel.z.clamp(-limit, limit);
                vel.y = vel.y.max(-limit);
                if intent.y > 0.01 {
                    vel.y = vel.y.max(0.2);
                }
                PostMoveMode::Climb { friction }
            } else {
                let (friction, scale) = land_parameters(cache);
                vel.x += intent.x * scale;
                vel.z += intent.z * scale;
                if tf.on_ground && vel.y == 0.0 && levitation.is_none() {
                    vel.y = -LIVING_GRAVITY * VERTICAL_DRAG;
                }
                if move_intent.jump && tf.on_ground {
                    let honey = contact::surface(old_pos, true, |p| cache.get_block(p))
                        == "minecraft:honey_block";
                    let jump_velocity = move_intent.jump_velocity.unwrap_or(JUMP_VELOCITY);
                    vel.y = vel.y.max(jump_velocity * if honey { 0.5 } else { 1. });
                }
                PostMoveMode::Land { friction }
            }
        }
        NavigationKind::Air if kind == crate::entity::ai::HAPPY_GHAST => {
            vel.x += intent.x;
            vel.y += intent.y;
            vel.z += intent.z;
            PostMoveMode::FluidOrAir { drag: 0.91 }
        }
        NavigationKind::Air if kind == crate::entity::MobKind::Ghast => {
            PostMoveMode::FluidOrAir { drag: 0.91 }
        }
        NavigationKind::Air => {
            if kind == crate::entity::MobKind::Blaze && !tf.on_ground && vel.y < 0. {
                vel.y *= 0.6;
            }
            let drag = 0.7;
            vel.x += intent.x * (1.0 - drag);
            vel.y += intent.y * (1.0 - drag);
            vel.z += intent.z * (1.0 - drag);
            if !air_no_gravity && intent.y.abs() < 1.0e-6 {
                vel.y -= gravity(vel.y) * 0.5;
            }
            PostMoveMode::FluidOrAir { drag }
        }
        NavigationKind::Water
            if matches!(
                kind,
                crate::entity::ai::SQUID | crate::entity::MobKind::GlowSquid
            ) =>
        {
            PostMoveMode::FluidOrAir { drag: 1. }
        }
        NavigationKind::Water if kind.is_guardian() && fluid.water() => {
            vel.x += intent.x * 0.098;
            vel.z += intent.z * 0.098;
            if has_target || intent.length_squared() > 0. {
                PostMoveMode::FluidOrAir { drag: 0.9 }
            } else {
                PostMoveMode::Fish
            }
        }
        NavigationKind::Water
            if (kind.is_guardian() || kind == crate::entity::ai::DOLPHIN) && !fluid.water() =>
        {
            let (friction, _) = land_parameters(cache);
            PostMoveMode::Land { friction }
        }
        NavigationKind::Water if kind == crate::entity::ai::DOLPHIN => {
            // SmoothSwimmingMoveControl writes unscaled forward/vertical input.
            // Dolphin.travelInWater normalizes it and applies speed * 0.02.
            let speed = intent.length_squared().sqrt();
            let scale = f64::from(0.02_f32) * (speed * f64::from(0.98_f32)).min(1.);
            vel.x += intent.x * scale;
            vel.y += intent.y * scale;
            vel.z += intent.z * scale;
            if has_target {
                PostMoveMode::FluidOrAir { drag: 0.9 }
            } else {
                PostMoveMode::Fish
            }
        }
        NavigationKind::Water if kind == crate::entity::ai::TADPOLE && fluid.water() => {
            let scale = 0.01 * 0.98_f64.min(1. / intent.length_squared().sqrt());
            vel.x += intent.x * scale;
            vel.y += intent.y * scale;
            vel.z += intent.z * scale;
            PostMoveMode::Fish
        }
        NavigationKind::Water if kind.is_abstract_fish() && fluid.water() => {
            // FishMoveControl applies lift directly. Only forward input goes
            // through LivingEntity.aiStep damping and moveRelative(0.01F).
            let scale =
                f64::from(0.01_f32) * f64::from(0.98_f32).min(1. / intent.x.hypot(intent.z));
            vel.x += intent.x * scale;
            vel.z += intent.z * scale;
            vel.y += intent.y;
            PostMoveMode::Fish
        }
        NavigationKind::Water => {
            let drag = 0.8;
            vel.x += intent.x * (1.0 - drag);
            vel.y += intent.y * (1.0 - drag);
            vel.z += intent.z * (1.0 - drag);
            PostMoveMode::FluidOrAir { drag }
        }
    };

    let aabb = collider.bounding_box(old_pos);
    let step = if no_step_up {
        0.
    } else if matches!(
        nav,
        NavigationKind::Ground | NavigationKind::Amphibious | NavigationKind::Climber
    ) && fluid == Fluid::Dry
    {
        mob_max_up_step(kind)
    } else {
        0.
    };
    let context = CollisionContext::mob(kind, living.as_ref().map_or(0., |l| l.fall_distance));
    let ladder = matches!(post_mode, PostMoveMode::Land { .. })
        && contact::climbable(cache.get_block(feet_bp));
    if ladder {
        let limit = f64::from(0.15_f32);
        vel.x = vel.x.clamp(-limit, limit);
        vel.z = vel.z.clamp(-limit, limit);
        vel.y = vel.y.max(-limit);
    }
    let delta = if let Some(stats) = living.as_deref_mut() {
        stats.stuck.take_motion(&mut vel)
    } else {
        vel
    };
    let res = resolve_shape_move(
        context,
        cache,
        aabb,
        delta,
        pass_open_wood_door,
        step,
        tf.on_ground,
    );
    let mut new_pos = Vec3::new(
        old_pos.x + res.delta.x,
        old_pos.y + res.delta.y,
        old_pos.z + res.delta.z,
    );
    let mut on_ground = res.on_ground;
    let mut floated = false;
    if kind == crate::entity::ai::STRIDER {
        let feet = new_pos.block_pos();
        let surface = f64::from(feet.y) + 0.5;
        if old_pos.y >= surface - 1e-6
            && new_pos.y <= surface
            && super::strider_ai::lava(cache.get_block(feet))
            && !super::strider_ai::lava(cache.get_block(feet.offset(0, 1, 0)))
        {
            new_pos.y = surface;
            on_ground = true;
            floated = true;
        }
    }

    // Refuse to cross into an unloaded chunk so active mobs near view borders cannot drop out.
    if !cache.is_loaded(new_pos.block_pos().chunk_pos()) {
        velocity.0 = Vec3::ZERO;
        return false;
    }

    let moved = Vec3::new(
        new_pos.x - old_pos.x,
        new_pos.y - old_pos.y,
        new_pos.z - old_pos.z,
    );

    // Landing / fall distance tracking (`LivingEntity#handleOnClimbable` & `#fall_damage_immune`).
    let climbing_now = nav == NavigationKind::Climber
        && (touching_wall || touches_wall(cache, new_pos.block_pos()));
    let new_fluid = if old_pos == new_pos {
        fluid
    } else {
        body_fluid(collider.bounding_box(new_pos), |p| cache.get_block(p))
    };
    let surface = contact::surface(new_pos, on_ground, |p| cache.get_block(p));
    let on_ladder = contact::climbable(cache.get_block(new_pos.block_pos()));
    if let Some(living) = living.as_deref_mut() {
        let reset = slow
            || levitation.is_some()
            || kind.is_fall_damage_immune()
            || ladder
            || on_ladder
            || climbing_now
            || (kind == crate::entity::ai::STRIDER && matches!(new_fluid, Fluid::Lava(_)))
            || new_fluid.water()
            || matches!(nav, NavigationKind::Air | NavigationKind::Water);
        let damage = track_fall(
            &mut living.fall_distance,
            moved.y,
            on_ground,
            reset,
            surface,
        );
        if damage > 0.
            && !context
                .landed_on_powder_snow(collider.bounding_box(new_pos), |p| cache.get_block(p))
        {
            fall_damage.push((id, damage));
        }
    }

    // Post-move velocity decay & gravity (`LivingEntity#travelInAir` / `travelInWater`).
    let mut remaining = vel;
    contact::restitution(res, &mut remaining, surface, true);
    velocity.0 = match post_mode {
        PostMoveMode::Land { friction } => {
            let post_vy = if on_ladder && (res.horizontal_collision || move_intent.jump) {
                0.2
            } else {
                remaining.y
            };
            let vertical = if let Some(amp) = levitation {
                post_vy + (0.05 * (f64::from(amp) + 1.) - post_vy) * 0.2
            } else {
                post_vy - gravity(remaining.y)
            };
            if goat_jumping {
                Vec3::new(remaining.x, vertical, remaining.z)
            } else {
                Vec3::new(
                    remaining.x * friction,
                    vertical
                        * f64::from(if kind == crate::entity::ai::PARROT {
                            0.91_f32
                        } else {
                            VERTICAL_DRAG as f32
                        }),
                    remaining.z * friction,
                )
            }
        }
        PostMoveMode::Climb { friction } => Vec3::new(
            remaining.x * friction,
            if res.horizontal_collision && intent.y >= -0.01 {
                0.2
            } else {
                (remaining.y - gravity(remaining.y)) * f64::from(VERTICAL_DRAG as f32)
            },
            remaining.z * friction,
        ),
        PostMoveMode::Lava => {
            // checkFallDamage refreshes non-water contact before travelInLava applies drag.
            let shallow = !matches!(new_fluid, Fluid::Lava(depth) if depth > jump_threshold);
            let g = gravity(vel.y);
            let vy = if shallow {
                fluid_fall(remaining.y * f64::from(0.8_f32), g, vel.y <= 0.)
            } else {
                remaining.y * 0.5
            };
            Vec3::new(remaining.x * 0.5, vy - g / 4., remaining.z * 0.5)
        }
        PostMoveMode::InWater { drag } => {
            let y = if res.horizontal_collision && on_ladder {
                0.2
            } else {
                remaining.y
            };
            Vec3::new(
                remaining.x * drag,
                fluid_fall(y * f64::from(0.8_f32), gravity(vel.y), vel.y <= 0.),
                remaining.z * drag,
            )
        }
        PostMoveMode::Fish => Vec3::new(
            remaining.x * 0.9,
            remaining.y * 0.9 - 0.005,
            remaining.z * 0.9,
        ),
        PostMoveMode::FluidOrAir { drag } => Vec3::new(
            remaining.x * drag,
            if res.vertical_collision {
                0.0
            } else {
                moved.y * drag
            },
            remaining.z * drag,
        ),
    };

    // jumpOutOfFluid tests the translated destination after drag in either liquid.
    if res.horizontal_collision
        && matches!(post_mode, PostMoveMode::InWater { .. } | PostMoveMode::Lava)
    {
        let v = velocity.0;
        let target = offset_aabb(
            collider.bounding_box(new_pos),
            v.x,
            v.y + f64::from(0.6_f32) - moved.y,
            v.z,
        );
        if !context.intersects_blocks(target, |p| cache.get_block(p))
            && !fluid_positions(target).any(|p| fluid_cell(cache.get_block(p)).is_some())
        {
            velocity.0.y = f64::from(0.3_f32);
        }
    }
    contact::step_on(surface, &mut velocity.0);
    let effects = contact::Sweep {
        from: old_pos,
        to: new_pos,
        requested: delta,
        collider,
        grounded: on_ground,
        body: if kind.is_spider() {
            contact::Body::Spider
        } else {
            contact::Body::Living
        },
    }
    .inside(&mut velocity.0, |p| cache.get_block(p));
    if let Some(living) = living {
        living.stuck = effects.stuck;
        if effects.sliding || living.stuck != crate::entity::physics::Stuck::Free {
            living.fall_distance = 0.;
        }
    }

    super::systems::movement::apply_bubble_column(
        collider.bounding_box(new_pos),
        &mut velocity.0,
        |p| cache.get_block(p),
    );

    if kind == crate::entity::ai::STRIDER && matches!(new_fluid, Fluid::Lava(_)) {
        if floated {
            velocity.0.y = 0.;
        } else if new_pos.y - new_pos.y.floor() < 0.5
            || super::strider_ai::lava(cache.get_block(new_pos.block_pos().offset(0, 1, 0)))
        {
            velocity.0.x *= 0.5;
            velocity.0.y *= 0.5;
            velocity.0.z *= 0.5;
            velocity.0.y += 0.05;
        }
    }
    if new_pos != old_pos || tf.on_ground != on_ground {
        tf.position = new_pos;
        tf.on_ground = on_ground;
        tf.dirty = true;
    }
    res.horizontal_collision
}

fn touches_wall(cache: &mut OwnedChunkReadCache, feet: BlockPos) -> bool {
    let light = BlockLightTable::global();
    [(1, 0), (-1, 0), (0, 1), (0, -1)]
        .into_iter()
        .any(|(dx, dz)| {
            let side = feet.offset(dx, 0, dz);
            light.has_collision(cache.get_block(side))
                || light.has_collision(cache.get_block(side.offset(0, 1, 0)))
        })
}

fn is_open_wooden_door(state: u32) -> bool {
    if BlockPathTypeTable::global().type_id(state) != path_type::DOOR_OPEN {
        return false;
    }
    let Some(name) = GameRegistries::global().block_name_from_state(state) else {
        return false;
    };
    name.ends_with("_door") && !name.starts_with("minecraft:iron_")
}

fn resolve_shape_move(
    context: CollisionContext,
    cache: &mut OwnedChunkReadCache,
    aabb: Aabb,
    delta: Vec3,
    pass_open_wood_door: bool,
    step: f64,
    grounded: bool,
) -> CollisionResult {
    context.resolve(aabb, delta, step, grounded, |pos| {
        let state = cache.get_block(pos);
        if pass_open_wood_door && is_open_wooden_door(state) {
            0
        } else {
            state
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::MobKind;
    use crate::world::{ChunkManager, SuperflatGenerator};
    use std::sync::Arc;

    #[tokio::test]
    async fn shore_jump_requires_clearance_above_the_fluid_in_both_liquids() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let handle = chunks
            .get_or_load_chunk(BlockPos::new(2, 80, 2).chunk_pos())
            .await
            .unwrap();
        let block = |name| GameRegistries::global().block_state_id(name).unwrap();
        let stone = block("minecraft:stone");
        for liquid in ["minecraft:water", "minecraft:lava"] {
            for (height, ceiling, hop) in
                [(80.65, 0, true), (80.65, stone, false), (80.2, 0, false)]
            {
                {
                    let mut chunk = handle.write().unwrap();
                    chunk.set_block(2, 80, 2, block(liquid));
                    chunk.set_block(3, 80, 2, stone);
                    chunk.set_block(2, 82, 2, ceiling);
                }
                let mut cache = OwnedChunkReadCache::new(chunks.clone());
                let mut tf = Transform::new(Vec3::new(2.5, height, 2.5), 0., 0., false);
                let mut v = Velocity(Vec3::new(0.5, 0., 0.));
                step_mob(
                    &mut cache,
                    1,
                    Collider::new(0.25, 1.),
                    &mut tf,
                    &mut v,
                    MobKind::Pig,
                    MoveIntent::default(),
                    &[],
                    None,
                    &mut vec![],
                );
                assert_eq!(tf.position.x, 2.75);
                assert_eq!(v.0.x, 0.);
                assert_eq!(
                    v.0.y == f64::from(0.3_f32),
                    hop,
                    "{liquid} {height} {ceiling} {v:?}"
                );
            }
        }
    }

    #[test]
    fn ground_input_scales_with_friction_and_air_control_is_independent() {
        let stone = input_scale(true, 0.6);
        assert!((stone - 0.454).abs() < 1e-6);
        assert!((input_scale(true, 0.98) / stone - (0.6_f64 / 0.98).powi(3)).abs() < 1e-6);
        assert_eq!(input_scale(true, 0.5), stone);
        assert_eq!(input_scale(false, 0.98), input_scale(false, 0.6));
        assert!((input_scale(false, 0.6) - 0.02).abs() < 1e-7);
    }

    #[tokio::test]
    async fn living_motion_matches_paper_for_one_hundred_ticks() {
        #[derive(serde::Deserialize)]
        struct Scene {
            ticks: usize,
            stands: Vec<Stand>,
        }
        #[derive(serde::Deserialize)]
        struct Stand {
            name: String,
            floor: String,
            pool: Option<String>,
            effect: Option<String>,
            start: [f64; 3],
            velocity: [f64; 3],
        }
        #[derive(serde::Deserialize)]
        struct Frame {
            tick: usize,
            name: String,
            position: [f64; 3],
            velocity: [f64; 3],
            grounded: bool,
        }
        let scene: Scene =
            serde_json::from_str(include_str!("../../../tests/fixtures/physics/living.json"))
                .unwrap();
        let frames: Vec<Frame> = serde_json::from_str(include_str!(
            "../../../tests/fixtures/physics/living_paper.json"
        ))
        .unwrap();
        assert_eq!(scene.ticks, 100);
        assert_eq!(frames.len(), scene.ticks * scene.stands.len());
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let vec = |[x, y, z]: [f64; 3]| Vec3::new(x, y, z);
        for stand in scene.stands {
            let start = vec(stand.start);
            let handle = chunks
                .get_or_load_chunk(start.block_pos().chunk_pos())
                .await
                .unwrap();
            let floor = GameRegistries::global()
                .block_state_id(&format!("minecraft:{}", stand.floor))
                .unwrap();
            let mut effects = Vec::new();
            if let Some(effect) = stand.effect {
                effects.push(
                    crate::entity::ActiveEffect::from_name(&format!("minecraft:{effect}"), 200, 0)
                        .unwrap(),
                );
            }
            {
                let mut chunk = handle.write().unwrap();
                let z = start.z as usize;
                let y = start.y.floor() as i32;
                for x in start.x as usize - 1..=14 {
                    chunk.set_block(x, y - 1, z, floor);
                    if let Some(pool) = &stand.pool {
                        let liquid = GameRegistries::global()
                            .block_state_id(&format!("minecraft:{pool}"))
                            .unwrap();
                        chunk.set_block(x, y, z - 1, floor);
                        chunk.set_block(x, y, z + 1, floor);
                        chunk.set_block(
                            x,
                            y,
                            z,
                            if x == start.x as usize - 1 || x == 14 {
                                floor
                            } else {
                                liquid
                            },
                        );
                    }
                }
            }
            let mut cache = OwnedChunkReadCache::new(chunks.clone());
            let mut tf = Transform::new(start, 0., 0., true);
            let mut velocity = Velocity(vec(stand.velocity));
            let mut stats = LivingStats::default();
            let mut damage = vec![];
            let mut trace = frames.iter().filter(|f| f.name == stand.name);
            for tick in 1..=scene.ticks {
                let frame = trace.next().unwrap();
                assert_eq!(frame.tick, tick);
                // Ground navigation with a stand-sized collider and no AI input.
                step_mob(
                    &mut cache,
                    1,
                    Collider::new(0.25, 1.975),
                    &mut tf,
                    &mut velocity,
                    MobKind::Pig,
                    MoveIntent::default(),
                    &effects,
                    Some(&mut stats),
                    &mut damage,
                );
                for (field, actual, expected) in [
                    ("position", tf.position, vec(frame.position)),
                    ("velocity", velocity.0, vec(frame.velocity)),
                ] {
                    assert!(
                        actual.distance_squared(expected) <= 1e-12,
                        "{} tick {tick} {field}: {actual:?} vs {expected:?}",
                        stand.name
                    );
                }
                assert_eq!(tf.on_ground, frame.grounded, "{} tick {tick}", stand.name);
                assert!(damage.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn jump_and_knockback_are_integrated_before_gravity_and_drag() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let start = Vec3::new(4.5, -48., 4.5);
        chunks
            .get_or_load_chunk(start.block_pos().chunk_pos())
            .await
            .unwrap();
        let mut cache = OwnedChunkReadCache::new(chunks);
        let mut tf = Transform::new(start, 0., 0., true);
        let mut velocity = Velocity(Vec3::ZERO);
        let mut peak = 0.0_f64;
        for tick in 0..16 {
            step_mob(
                &mut cache,
                1,
                Collider::for_mob(MobKind::Zombie, false),
                &mut tf,
                &mut velocity,
                MobKind::Zombie,
                MoveIntent {
                    jump: tick == 0,
                    velocity: Vec3::ZERO,
                    ..MoveIntent::default()
                },
                &[],
                None,
                &mut vec![],
            );
            if tick == 0 {
                assert!((tf.position.y - start.y - 0.42).abs() < 1e-6);
                assert!((velocity.0.y - 0.3332).abs() < 1e-6);
            }
            peak = peak.max(tf.position.y - start.y);
        }
        assert!((peak - 1.252).abs() < 0.001, "{peak}");
        assert!(tf.on_ground);
        velocity.0 = Vec3::new(0.4, 0.35, 0.);
        step_mob(
            &mut cache,
            1,
            Collider::for_mob(MobKind::Zombie, false),
            &mut tf,
            &mut velocity,
            MobKind::Zombie,
            MoveIntent::default(),
            &[],
            None,
            &mut vec![],
        );
        assert!((tf.position.x - start.x - 0.4).abs() < 1e-6);
        assert!((tf.position.y - start.y - 0.35).abs() < 1e-6);
    }

    #[tokio::test]
    async fn unloaded_chunks_freeze_motion_and_bad_horizontal_intent_preserves_falling() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let mut cache = OwnedChunkReadCache::new(chunks.clone());
        let start = Vec3::new(4.5, -38., 4.5);
        let mut tf = Transform::new(start, 0., 0., false);
        let mut v = Velocity(Vec3::new(0., -0.3, 0.));
        let kind = MobKind::Zombie;
        let intent = MoveIntent {
            velocity: Vec3::new(f64::NAN, 0., 0.),
            jump: false,
            ..MoveIntent::default()
        };
        step_mob(
            &mut cache,
            1,
            Collider::for_mob(kind, false),
            &mut tf,
            &mut v,
            kind,
            intent,
            &[],
            None,
            &mut vec![],
        );
        assert_eq!(tf.position, start);
        assert_eq!(chunks.loaded_chunk_count_sync(), 0);
        chunks
            .get_or_load_chunk(start.block_pos().chunk_pos())
            .await
            .unwrap();
        v.0.y = -0.3;
        step_mob(
            &mut cache,
            1,
            Collider::for_mob(kind, false),
            &mut tf,
            &mut v,
            kind,
            intent,
            &[],
            None,
            &mut vec![],
        );
        assert!(tf.position.y < start.y && v.0.y < -0.3 && tf.position.x.is_finite());
    }

    #[tokio::test]
    async fn living_contacts_follow_paper_ladder_and_slime_motion() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let start = Vec3::new(2.5, 111.2, 2.5);
        let handle = chunks
            .get_or_load_chunk(start.block_pos().chunk_pos())
            .await
            .unwrap();
        for (x, block) in [
            (2, "minecraft:slime_block"),
            (5, "minecraft:ladder"),
            (8, "minecraft:cobweb"),
        ] {
            handle.write().unwrap().set_block(
                x,
                110,
                2,
                GameRegistries::global().block_state_id(block).unwrap(),
            );
        }
        let mut cache = OwnedChunkReadCache::new(chunks);
        for (x, y, first, second) in [
            (2.5, 111.2, 111., 111.43878912),
            (5.5, 110.8, 110.65, 110.5),
            (8.5, 110.8, 110.3, 110.27158),
        ] {
            let mut tf = Transform::new(Vec3::new(x, y, 2.5), 0., 0., false);
            let mut v = Velocity(Vec3::new(0., -0.5, 0.));
            let mut living = LivingStats {
                fall_distance: 8.,
                ..Default::default()
            };
            let mut damage = vec![];
            for expected in [first, second] {
                step_mob(
                    &mut cache,
                    1,
                    Collider::new(0.25, 1.975),
                    &mut tf,
                    &mut v,
                    MobKind::Pig,
                    MoveIntent::default(),
                    &[],
                    Some(&mut living),
                    &mut damage,
                );
                assert!(
                    (tf.position.y - expected).abs() < 1e-6,
                    "{x} {:?} expected {expected}",
                    tf.position
                );
                assert_eq!(living.fall_distance, 0.);
                assert!(damage.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn snow_support_and_impact_match_the_first_tick_of_descent() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let start = Vec3::new(2.5, 91.2, 2.5);
        let handle = chunks
            .get_or_load_chunk(start.block_pos().chunk_pos())
            .await
            .unwrap();
        let snow = GameRegistries::global()
            .block_state_id("minecraft:powder_snow")
            .unwrap();
        handle.write().unwrap().set_block(2, 90, 2, snow);
        let mut cache = OwnedChunkReadCache::new(chunks);
        for (kind, fall, expected, grounded) in [
            (MobKind::Pig, 0., 90.8, false),
            (MobKind::Endermite, 0., 91., true),
            (MobKind::Pig, 8., 90.9, true),
            (MobKind::Endermite, 8., 90.9, true),
        ] {
            let mut tf = Transform::new(start, 0., 0., false);
            let mut living = LivingStats {
                fall_distance: fall,
                ..LivingStats::default()
            };
            let mut damage = vec![];
            step_mob(
                &mut cache,
                1,
                Collider::for_mob(kind, false),
                &mut tf,
                &mut Velocity(Vec3::new(0., -0.4, 0.)),
                kind,
                MoveIntent::default(),
                &[],
                Some(&mut living),
                &mut damage,
            );
            assert!(
                (tf.position.y - expected).abs() < 1e-6,
                "{kind:?} {fall} {:?}",
                tf.position
            );
            assert_eq!(tf.on_ground, grounded);
            assert!(damage.is_empty());
        }
    }

    #[tokio::test]
    async fn ai_intent_ice_start_stop_jump_and_climb() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let start = Vec3::new(4.5, 80.0, 4.5);
        let handle = chunks
            .get_or_load_chunk(start.block_pos().chunk_pos())
            .await
            .unwrap();
        let ice = GameRegistries::global()
            .block_state_id("minecraft:ice")
            .unwrap();
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        let ladder = GameRegistries::global()
            .block_state_id("minecraft:ladder")
            .unwrap();
        let mut cache = OwnedChunkReadCache::new(chunks);

        let run = |cache: &mut OwnedChunkReadCache,
                   floor: u32,
                   block: u32,
                   intent: MoveIntent,
                   ticks: usize| {
            handle.write().unwrap().set_block(4, 79, 4, floor);
            handle.write().unwrap().set_block(4, 80, 4, block);
            let mut tf = Transform::new(start, 0., 0., true);
            let mut velocity = Velocity(Vec3::ZERO);
            let mut out = Vec::new();
            for _ in 0..ticks {
                step_mob(
                    cache,
                    1,
                    Collider::for_mob(MobKind::Pig, false),
                    &mut tf,
                    &mut velocity,
                    MobKind::Pig,
                    intent,
                    &[],
                    None,
                    &mut vec![],
                );
                out.push((tf.position, velocity.0, tf.on_ground));
            }
            out
        };
        let drive = MoveIntent {
            velocity: Vec3::new(1., 0., 0.),
            jump: false,
            ..MoveIntent::default()
        };
        let ice_start = run(&mut cache, ice, 0, drive, 1);
        let stone_start = run(&mut cache, stone, 0, drive, 1);
        assert!(ice_start[0].1.x > 0. && ice_start[0].1.x < stone_start[0].1.x);
        let ice_10 = run(&mut cache, ice, 0, drive, 10);
        let stone_10 = run(&mut cache, stone, 0, drive, 10);
        let stop = |cache: &mut OwnedChunkReadCache, floor: u32, v: f64| {
            handle.write().unwrap().set_block(4, 79, 4, floor);
            handle.write().unwrap().set_block(4, 80, 4, 0);
            let mut tf = Transform::new(start, 0., 0., true);
            let mut velocity = Velocity(Vec3::new(v, 0., 0.));
            step_mob(
                cache,
                1,
                Collider::for_mob(MobKind::Pig, false),
                &mut tf,
                &mut velocity,
                MobKind::Pig,
                MoveIntent::default(),
                &[],
                None,
                &mut vec![],
            );
            velocity.0.x
        };
        let ice_stop = stop(&mut cache, ice, ice_start[0].1.x);
        let stone_stop = stop(&mut cache, stone, stone_start[0].1.x);
        assert!(ice_stop > 0. && ice_stop < ice_start[0].1.x);
        assert!(ice_stop / ice_start[0].1.x > stone_stop / stone_start[0].1.x);
        assert!(ice_10[9].1.x > stone_10[9].1.x);

        // A jump intent starts with the vanilla 0.42 impulse.
        let jump = run(
            &mut cache,
            ice,
            0,
            MoveIntent {
                velocity: Vec3::ZERO,
                jump: true,
                ..MoveIntent::default()
            },
            1,
        );
        assert!((jump[0].1.y - 0.3332).abs() < 1e-6);

        // Climbing a ladder caps descent at 0.15 blocks/tick.
        handle.write().unwrap().set_block(4, 79, 4, stone);
        handle.write().unwrap().set_block(4, 80, 4, ladder);
        let mut tf = Transform::new(start, 0., 0., false);
        let mut velocity = Velocity(Vec3::new(0., -0.5, 0.));
        step_mob(
            &mut cache,
            1,
            Collider::for_mob(MobKind::Pig, false),
            &mut tf,
            &mut velocity,
            MobKind::Pig,
            MoveIntent::default(),
            &[],
            None,
            &mut vec![],
        );
        assert!(velocity.0.y >= -0.15 - 1e-9, "{}", velocity.0.y);
    }

    #[tokio::test]
    async fn raised_fence_blocks_motion_and_climbing_resets_fall_distance() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let start = Vec3::new(4.5, -46.8, 4.5);
        let handle = chunks
            .get_or_load_chunk(start.block_pos().chunk_pos())
            .await
            .unwrap();
        let fence = GameRegistries::global()
            .block_state_id("minecraft:oak_fence")
            .unwrap();
        handle.write().unwrap().set_block(5, -48, 4, fence);
        let mut cache = OwnedChunkReadCache::new(chunks);
        let moved = resolve_shape_move(
            CollisionContext::default(),
            &mut cache,
            Collider::for_mob(MobKind::Zombie, false).bounding_box(start),
            Vec3::new(1., 0., 0.),
            false,
            0.,
            false,
        );
        assert!(moved.horizontal_collision);
        handle.write().unwrap().set_block(5, -47, 4, 1);
        let mut living = LivingStats {
            fall_distance: 8.,
            ..LivingStats::default()
        };
        let mut damage = vec![];
        step_mob(
            &mut cache,
            1,
            Collider::for_mob(MobKind::Spider, false),
            &mut Transform::new(start, 0., 0., false),
            &mut Velocity(Vec3::new(0., -0.2, 0.)),
            MobKind::Spider,
            MoveIntent::default(),
            &[],
            Some(&mut living),
            &mut damage,
        );
        assert_eq!(living.fall_distance, 0.);
        assert!(damage.is_empty());
    }
}
