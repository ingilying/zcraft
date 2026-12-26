//! Server-side rigid-body physics for mobs: gravity, velocity integration, drag,
//! accurate block-shape AABB sweeping (`Y -> X -> Z`), step-up, fall distance and
//! water/air/climbing movement modes.
//!
//! AI goals only set [`MoveIntent::velocity`] (desired velocity in blocks/tick) and
//! optionally [`MoveIntent::jump`]; this pass turns that intent into real
//! velocity, resolves collisions against Paper block shapes and writes the resulting
//! transform back so clients never receive teleport-like jumps.

use std::sync::OnceLock;

use crate::core::{Aabb, BlockPos, BlockStateTable, GameRegistries, Vec3};
use crate::entity::physics::{LIVING_GRAVITY, VERTICAL_DRAG, calculate_fall_damage};
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, EntityKind, LivingStats, MobCore,
    MoveIntent, Transform, Velocity,
};
use crate::world::path_type::kind as path_type;
use crate::world::{BlockCollisionTable, BlockLightTable, BlockPathTypeTable};

use super::ServerLevel;
use super::mob_ai::{NavigationKind, can_open_wooden_door, navigation_kind};
use super::world_sim::{OwnedChunkReadCache, OwnedDimChunkCache};

const EPS: f64 = 1e-7;
/// Vanilla `LivingEntity#getMaxUpStep` for mobs (blocks).
const STEP_HEIGHT: f64 = 0.6;
/// Vanilla jump impulse (`0.42` blocks/tick) that clears a one-block obstacle (`~1.252` peak).
const JUMP_VELOCITY: f64 = 0.42;

#[derive(Debug, Clone, Copy)]
struct MoveResult {
    delta: Vec3,
    on_ground: bool,
    horizontal_collision: bool,
    vertical_collision: bool,
}

impl ServerLevel {
    /// Advances physical movement for every active mob. Returns landing fall damage events.
    pub(super) fn tick_mob_physics(&mut self) -> Vec<(EntityId, f32)> {
        let mut fall_damage = Vec::new();
        {
            let mut cache = OwnedDimChunkCache::new(&self.dimensions, &self.chunks);
            for (ident, act, col, tf, velocity, core, intent, living) in self.entities.query_mut::<(
                &EntityIdentity,
                &ActivationState,
                &Collider,
                &mut Transform,
                &mut Velocity,
                &MobCore,
                &MoveIntent,
                Option<&mut LivingStats>,
            )>(
            ) {
                if ident.kind != EntityKind::Mob || !act.active {
                    continue;
                }
                if living.as_ref().is_some_and(|l| l.dead) {
                    continue;
                }
                let dim = ident.dimension.clone();
                step_mob(
                    cache.for_dim(&dim),
                    ident.id,
                    *col,
                    tf,
                    velocity,
                    core.mob_kind,
                    *intent,
                    living,
                    &mut fall_damage,
                );
            }
        }
        fall_damage
    }
}

#[derive(Debug, Clone, Copy)]
enum PostMoveMode {
    Land { friction: f64 },
    Climb { friction: f64 },
    InWater { drag: f64 },
    FluidOrAir { drag: f64 },
}

#[allow(clippy::too_many_arguments)]
fn step_mob(
    cache: &mut OwnedChunkReadCache,
    id: EntityId,
    collider: Collider,
    tf: &mut Transform,
    velocity: &mut Velocity,
    kind: crate::entity::MobKind,
    move_intent: MoveIntent,
    living: Option<&mut LivingStats>,
    fall_damage: &mut Vec<(EntityId, f32)>,
) {
    let old_pos = tf.position;
    let feet_bp = old_pos.block_pos();
    // Do not integrate gravity or move mobs in unloaded chunks (`get_block` returns air there).
    if !cache.is_loaded(feet_bp.chunk_pos()) {
        velocity.0 = Vec3::ZERO;
        return;
    }

    let nav = navigation_kind(kind);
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
    if !vel.x.is_finite() {
        vel.x = 0.0;
    }
    if !vel.y.is_finite() {
        vel.y = 0.0;
    }
    if !vel.z.is_finite() {
        vel.z = 0.0;
    }

    let feet_state = cache.get_block(feet_bp);
    let in_water = is_water(feet_state);
    let touching_wall = nav == NavigationKind::Climber && touches_wall(cache, feet_bp);

    // Follow Paper's `LivingEntity#aiStep` + `travel`: apply jump impulse and movement
    // acceleration BEFORE `Entity#move`, then apply gravity and friction/drag AFTER `move`
    // so jumps reach vanilla's ~1.252-block height and knockback moves at full initial speed.
    let post_mode = match nav {
        NavigationKind::Ground | NavigationKind::Amphibious | NavigationKind::Climber => {
            if in_water {
                let drag = 0.8;
                vel.x += intent.x * (1.0 - drag);
                vel.z += intent.z * (1.0 - drag);
                if nav == NavigationKind::Amphibious {
                    if intent.y != 0.0 {
                        vel.y += intent.y * (1.0 - drag);
                    } else {
                        vel.y -= LIVING_GRAVITY / 16.0;
                    }
                } else if move_intent.jump
                    || intent.y > 0.0
                    || is_water(cache.get_block(feet_bp.offset(0, 1, 0)))
                {
                    vel.y += 0.035;
                } else {
                    vel.y -= LIVING_GRAVITY / 16.0;
                }
                PostMoveMode::InWater { drag }
            } else if nav == NavigationKind::Climber && touching_wall {
                let friction = if tf.on_ground { 0.546 } else { 0.91 };
                vel.x += intent.x * (1.0 - friction);
                vel.z += intent.z * (1.0 - friction);
                vel.y = vel.y * 0.6 + intent.y * 0.4;
                PostMoveMode::Climb { friction }
            } else {
                let friction = if tf.on_ground { 0.546 } else { 0.91 };
                vel.x += intent.x * (1.0 - friction);
                vel.z += intent.z * (1.0 - friction);
                if tf.on_ground && vel.y == 0.0 {
                    vel.y = -LIVING_GRAVITY * VERTICAL_DRAG;
                }
                if move_intent.jump && tf.on_ground {
                    vel.y = vel.y.max(JUMP_VELOCITY);
                }
                PostMoveMode::Land { friction }
            }
        }
        NavigationKind::Air => {
            let drag = 0.7;
            vel.x += intent.x * (1.0 - drag);
            vel.y += intent.y * (1.0 - drag);
            vel.z += intent.z * (1.0 - drag);
            PostMoveMode::FluidOrAir { drag }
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
    let res = resolve_shape_move(cache, aabb, vel, pass_open_wood_door);
    let mut new_pos = Vec3::new(
        old_pos.x + res.delta.x,
        old_pos.y + res.delta.y,
        old_pos.z + res.delta.z,
    );
    let mut on_ground = res.on_ground;

    // Walk up slabs/stairs without teleporting. Full blocks require the AI jump intent.
    let can_step = matches!(nav, NavigationKind::Ground | NavigationKind::Amphibious)
        && !in_water
        && tf.on_ground
        && res.horizontal_collision;
    if can_step
        && let Some(stepped) = try_step_up(
            cache,
            collider,
            old_pos,
            Vec3::new(vel.x, 0.0, vel.z),
            STEP_HEIGHT,
            pass_open_wood_door,
        )
    {
        new_pos = stepped;
        on_ground = true;
    }

    // Refuse to cross into an unloaded chunk so active mobs near view borders cannot drop out.
    if !cache.is_loaded(new_pos.block_pos().chunk_pos()) {
        velocity.0 = Vec3::ZERO;
        return;
    }

    let moved = Vec3::new(
        new_pos.x - old_pos.x,
        new_pos.y - old_pos.y,
        new_pos.z - old_pos.z,
    );

    // Landing / fall distance tracking (`LivingEntity#handleOnClimbable` & `#fall_damage_immune`).
    let climbing_now = nav == NavigationKind::Climber
        && (touching_wall || touches_wall(cache, new_pos.block_pos()));
    let new_in_water = is_water(cache.get_block(new_pos.block_pos()));
    if let Some(living) = living {
        if kind.is_fall_damage_immune()
            || climbing_now
            || new_in_water
            || nav == NavigationKind::Air
            || nav == NavigationKind::Water
        {
            living.fall_distance = 0.0;
        } else if on_ground {
            if moved.y < 0.0 {
                living.fall_distance += -moved.y;
            }
            if living.fall_distance > 0.0 {
                let damage = calculate_fall_damage(living.fall_distance);
                if damage > 0.0 {
                    fall_damage.push((id, damage));
                }
                living.fall_distance = 0.0;
            }
        } else if moved.y < 0.0 {
            living.fall_distance += -moved.y;
        } else if moved.y > 0.0 {
            living.fall_distance = 0.0;
        }
    }

    // Post-move velocity decay & gravity (`LivingEntity#travelInAir` / `travelInWater`).
    velocity.0 = match post_mode {
        PostMoveMode::Land { friction } => {
            let post_vy = if on_ground || res.vertical_collision {
                0.0
            } else {
                moved.y
            };
            Vec3::new(
                moved.x * friction,
                (post_vy - LIVING_GRAVITY) * VERTICAL_DRAG,
                moved.z * friction,
            )
        }
        PostMoveMode::Climb { friction } => Vec3::new(
            moved.x * friction,
            if on_ground { 0.0 } else { moved.y },
            moved.z * friction,
        ),
        PostMoveMode::InWater { drag } => {
            let mut vy = if res.vertical_collision {
                0.0
            } else {
                moved.y * drag
            };
            // `LivingEntity#jumpOutOfFluid`: hop onto shore when colliding horizontally.
            if res.horizontal_collision
                && !resolve_shape_move(
                    cache,
                    offset_aabb(collider.bounding_box(new_pos), 0.0, STEP_HEIGHT, 0.0),
                    Vec3::new(vel.x, 0.0, vel.z),
                    pass_open_wood_door,
                )
                .horizontal_collision
            {
                vy = 0.3;
            }
            Vec3::new(moved.x * drag, vy, moved.z * drag)
        }
        PostMoveMode::FluidOrAir { drag } => Vec3::new(
            moved.x * drag,
            if res.vertical_collision {
                0.0
            } else {
                moved.y * drag
            },
            moved.z * drag,
        ),
    };

    if new_pos != old_pos || tf.on_ground != on_ground {
        tf.position = new_pos;
        tf.on_ground = on_ground;
        tf.dirty = true;
    }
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

pub(super) fn is_water(state: u32) -> bool {
    static WATER_STATES: OnceLock<Vec<bool>> = OnceLock::new();
    let table = WATER_STATES.get_or_init(|| {
        let regs = GameRegistries::global();
        let props = BlockStateTable::global();
        let mut flags = vec![false; regs.total_block_states() as usize];
        for name in [
            "minecraft:water",
            "minecraft:bubble_column",
            "minecraft:kelp",
            "minecraft:kelp_plant",
            "minecraft:seagrass",
            "minecraft:tall_seagrass",
        ] {
            if let Some((start, count, _)) = regs.block_state_range(name) {
                flags[start as usize..(start + count) as usize].fill(true);
            }
        }
        for (id, flag) in flags.iter_mut().enumerate() {
            if !*flag && props.has_property(id as u32, "waterlogged", "true") {
                *flag = true;
            }
        }
        flags
    });
    table.get(state as usize).copied().unwrap_or(false)
}

fn expand_aabb(a: Aabb, dx: f64, dy: f64, dz: f64) -> Aabb {
    Aabb {
        min_x: if dx < 0.0 { a.min_x + dx } else { a.min_x },
        min_y: if dy < 0.0 { a.min_y + dy } else { a.min_y },
        min_z: if dz < 0.0 { a.min_z + dz } else { a.min_z },
        max_x: if dx > 0.0 { a.max_x + dx } else { a.max_x },
        max_y: if dy > 0.0 { a.max_y + dy } else { a.max_y },
        max_z: if dz > 0.0 { a.max_z + dz } else { a.max_z },
    }
}

fn offset_aabb(a: Aabb, dx: f64, dy: f64, dz: f64) -> Aabb {
    Aabb {
        min_x: a.min_x + dx,
        min_y: a.min_y + dy,
        min_z: a.min_z + dz,
        max_x: a.max_x + dx,
        max_y: a.max_y + dy,
        max_z: a.max_z + dz,
    }
}

fn overlapping_blocks(a: Aabb) -> impl Iterator<Item = BlockPos> {
    let min_x = (a.min_x - EPS).floor() as i32;
    let max_x = (a.max_x + EPS).floor() as i32;
    // Include `min_y - 1` so 1.5-block-tall collision shapes (fences, walls, fence gates)
    // below the swept AABB are always tested, matching Paper's `BlockCollisions`.
    let min_y = (a.min_y - EPS).floor() as i32 - 1;
    let max_y = (a.max_y + EPS).floor() as i32;
    let min_z = (a.min_z - EPS).floor() as i32;
    let max_z = (a.max_z + EPS).floor() as i32;
    (min_y..=max_y).flat_map(move |y| {
        (min_z..=max_z).flat_map(move |z| (min_x..=max_x).map(move |x| BlockPos::new(x, y, z)))
    })
}

fn overlaps_xz(a: Aabb, b: &Aabb) -> bool {
    a.max_x > b.min_x + EPS
        && a.min_x < b.max_x - EPS
        && a.max_z > b.min_z + EPS
        && a.min_z < b.max_z - EPS
}

fn overlaps_yz(a: Aabb, b: &Aabb) -> bool {
    a.max_y > b.min_y + EPS
        && a.min_y < b.max_y - EPS
        && a.max_z > b.min_z + EPS
        && a.min_z < b.max_z - EPS
}

fn overlaps_xy(a: Aabb, b: &Aabb) -> bool {
    a.max_x > b.min_x + EPS
        && a.min_x < b.max_x - EPS
        && a.max_y > b.min_y + EPS
        && a.min_y < b.max_y - EPS
}

fn world_box(shape: [f64; 6], block: BlockPos) -> Aabb {
    Aabb::new(
        f64::from(block.x) + shape[0],
        f64::from(block.y) + shape[1],
        f64::from(block.z) + shape[2],
        f64::from(block.x) + shape[3],
        f64::from(block.y) + shape[4],
        f64::from(block.z) + shape[5],
    )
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

/// Sweeps `delta` against every Paper collision box (`Y`, then `X`, then `Z`), matching
/// vanilla `Entity.collide` ordering while supporting slabs, stairs, fences and other
/// non-full-cube shapes.
fn resolve_shape_move(
    cache: &mut OwnedChunkReadCache,
    aabb: Aabb,
    delta: Vec3,
    pass_open_wood_door: bool,
) -> MoveResult {
    let table = BlockCollisionTable::global();
    let mut cur = aabb;
    let mut dx = delta.x;
    let mut dy = delta.y;
    let mut dz = delta.z;

    if dy != 0.0 {
        let swept = expand_aabb(cur, 0.0, dy, 0.0);
        for pos in overlapping_blocks(swept) {
            let state = cache.get_block(pos);
            if pass_open_wood_door && is_open_wooden_door(state) {
                continue;
            }
            for shape in table.boxes(state) {
                let bb = world_box(*shape, pos);
                if overlaps_xz(cur, &bb) {
                    if dy > 0.0 && cur.max_y <= bb.min_y + EPS {
                        dy = dy.min(bb.min_y - cur.max_y);
                    } else if dy < 0.0 && cur.min_y >= bb.max_y - EPS {
                        dy = dy.max(bb.max_y - cur.min_y);
                    }
                }
            }
        }
        cur = offset_aabb(cur, 0.0, dy, 0.0);
    }

    if dx != 0.0 {
        let swept = expand_aabb(cur, dx, 0.0, 0.0);
        for pos in overlapping_blocks(swept) {
            let state = cache.get_block(pos);
            if pass_open_wood_door && is_open_wooden_door(state) {
                continue;
            }
            for shape in table.boxes(state) {
                let bb = world_box(*shape, pos);
                if overlaps_yz(cur, &bb) {
                    if dx > 0.0 && cur.max_x <= bb.min_x + EPS {
                        dx = dx.min(bb.min_x - cur.max_x);
                    } else if dx < 0.0 && cur.min_x >= bb.max_x - EPS {
                        dx = dx.max(bb.max_x - cur.min_x);
                    }
                }
            }
        }
        cur = offset_aabb(cur, dx, 0.0, 0.0);
    }

    if dz != 0.0 {
        let swept = expand_aabb(cur, 0.0, 0.0, dz);
        for pos in overlapping_blocks(swept) {
            let state = cache.get_block(pos);
            if pass_open_wood_door && is_open_wooden_door(state) {
                continue;
            }
            for shape in table.boxes(state) {
                let bb = world_box(*shape, pos);
                if overlaps_xy(cur, &bb) {
                    if dz > 0.0 && cur.max_z <= bb.min_z + EPS {
                        dz = dz.min(bb.min_z - cur.max_z);
                    } else if dz < 0.0 && cur.min_z >= bb.max_z - EPS {
                        dz = dz.max(bb.max_z - cur.min_z);
                    }
                }
            }
        }
    }

    let vertical_collision = (dy - delta.y).abs() > 1e-9;
    let horizontal_collision = (dx - delta.x).abs() > 1e-9 || (dz - delta.z).abs() > 1e-9;
    MoveResult {
        delta: Vec3::new(dx, dy, dz),
        on_ground: vertical_collision && delta.y < 0.0,
        horizontal_collision,
        vertical_collision,
    }
}

fn try_step_up(
    cache: &mut OwnedChunkReadCache,
    collider: Collider,
    pos: Vec3,
    horizontal_delta: Vec3,
    step: f64,
    pass_open_wood_door: bool,
) -> Option<Vec3> {
    if horizontal_delta.x == 0.0 && horizontal_delta.z == 0.0 {
        return None;
    }
    let base = collider.bounding_box(pos);
    let up = resolve_shape_move(cache, base, Vec3::new(0.0, step, 0.0), pass_open_wood_door);
    if up.delta.y < step - 1e-6 {
        return None;
    }
    let raised_aabb = offset_aabb(base, 0.0, up.delta.y, 0.0);
    let moved = resolve_shape_move(
        cache,
        raised_aabb,
        Vec3::new(horizontal_delta.x, 0.0, horizontal_delta.z),
        pass_open_wood_door,
    );
    if moved.horizontal_collision {
        return None;
    }
    let horiz_aabb = offset_aabb(raised_aabb, moved.delta.x, 0.0, moved.delta.z);
    let down = resolve_shape_move(
        cache,
        horiz_aabb,
        Vec3::new(0.0, -up.delta.y, 0.0),
        pass_open_wood_door,
    );
    let new_y = pos.y + up.delta.y + down.delta.y;
    if new_y <= pos.y + 1e-6 || new_y > pos.y + step + 1e-6 {
        return None;
    }
    Some(Vec3::new(
        pos.x + moved.delta.x,
        new_y,
        pos.z + moved.delta.z,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::MobKind;
    use crate::world::{ChunkManager, SuperflatGenerator};
    use std::sync::Arc;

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
                },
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
        };
        step_mob(
            &mut cache,
            1,
            Collider::for_mob(kind, false),
            &mut tf,
            &mut v,
            kind,
            intent,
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
            None,
            &mut vec![],
        );
        assert!(tf.position.y < start.y && v.0.y < -0.3 && tf.position.x.is_finite());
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
            &mut cache,
            Collider::for_mob(MobKind::Zombie, false).bounding_box(start),
            Vec3::new(1., 0., 0.),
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
            Some(&mut living),
            &mut damage,
        );
        assert_eq!(living.fall_distance, 0.);
        assert!(damage.is_empty());
    }
}
