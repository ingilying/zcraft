//! Multi-dimension mob spawning, 3D A* pathfinding, modular `GoalSelector` AI,
//! Creeper explosions, Skeleton ranged arrows, Enderman teleport, Piglin gold neutrality,
//! and undead daylight burning for `ServerLevel`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use uuid::Uuid;

use crate::api::DamageKind;
use crate::core::{BlockPos, BlockStateTable, ChunkPos, GameRegistries, GameplayTables, Vec3};
use crate::entity::ai::{
    AvoidSpecies, DoorVisit, GOAL_JUMP, GOAL_LOOK, GOAL_MOVE, GOAL_TARGET, GoalDefinition,
    LookControl, MAX_REGISTERED_GOALS, MobControls, MobGoal, MobSensing, PARROT, PaperPath,
    TargetClass, TargetGoal, active_mob_goal_definitions, degrees_difference, goals_for_mob,
    mob_goal_definitions, reduced_tick_delay, rotate_towards, target_goal_interval,
    target_goal_unseen_ticks, wrap_degrees,
};
use crate::entity::components::{
    CubeMobState, CubeSize, DrownedState, EndermanState, EndermiteState, PhantomAttackPhase,
    PhantomState, Retaliation, SilverfishState, SulfurCubeState, WitchState, mob_has_tameable,
};
use crate::entity::physics::{Fluid, body_fluid};
use crate::entity::{
    ActivationState, Ageable, Collider, CreeperState, EntityId, EntityIdentity, EntityKind,
    GameMode, GuardianState, HandEquipment, ItemStack, Leashable, LivingStats, MobCombatTarget,
    MobCore, MobKind, MobMount, MobNavigation, MoveIntent, PlayerState, ProjectileData,
    ProjectileKind, SkeletonRangedState, Tameable, Transform, VehicleData, VehicleKind, Velocity,
    build_mob_entity, mob_uses_brain,
};
use crate::entity::{
    ai::{BEE, DOLPHIN, FOX, SQUID, STRIDER, TURTLE},
    components::{BeeState, EquineState, FoxState, StriderState},
};
use crate::protocol::entity_data::{
    DATA_CREEPER_SWELL_DIR, DATA_ENDERMAN_CARRY_STATE, DATA_ENDERMAN_CREEPY,
    DATA_ENDERMAN_STARED_AT, DATA_GUARDIAN_ATTACK_TARGET, DATA_MOB_FLAGS, DATA_SHARED_FLAGS,
    EntityDataValue, FLAG_ON_FIRE, encode_set_entity_data, encode_set_equipment,
};
use crate::protocol::packets::{
    encode_explode, encode_level_particles, encode_section_blocks_update, ids,
};
use crate::world::noise::LegacyRandomSource;
use crate::world::path_type::kind as path_type;
use crate::world::{BlockCollisionTable, BlockPathTypeTable, DIM_OVERWORLD, effective_sky_light};

use super::ai_budget::RequestKey;
use super::brain_ai::BrainSideEffects;
use super::navigation::{
    NavEvalScratch, PathEvalConfig, can_update_path, create_mob_path, flying_control_params,
    get_floor_level_static, has_wall_adjacent, max_mob_fall_distance, mob_avoids_sun,
    mob_max_up_step, should_advance_waypoint, smooth_swim_params,
};
pub(super) use super::navigation::{NavigationKind, can_open_wooden_door, navigation_kind};
use super::systems::mob_ai::{Perception, player_wearing_gold_armor_data};
use super::world_sim::{OwnedChunkReadCache, OwnedDimChunkCache};
use super::{OutboundPacket, ServerLevel};

type RangedShot = (String, EntityId, Vec3, Vec3, ProjectileKind, Option<String>);

fn retaliation_target(
    pending: Option<Retaliation>,
    attacker: Option<EntityId>,
    universal_anger: bool,
    is_player: impl FnOnce(EntityId) -> bool,
) -> Option<EntityId> {
    pending
        .and(attacker)
        .filter(|&id| !(universal_anger && is_player(id)))
}

fn consume_started_retaliation(
    combat: &mut MobCombatTarget,
    definitions: &[GoalDefinition<TargetGoal>],
    started: &[u8],
    attacker: Option<EntityId>,
) -> Option<EntityId> {
    if definitions
        .iter()
        .any(|d| d.goal == TargetGoal::HurtBy && started.contains(&d.slot))
        && combat.pending_retaliation.take() == Some(Retaliation::Direct)
    {
        return attacker;
    }
    None
}

/// Paper `TargetGoal.canContinueToUse()` falls back to `this.targetMob`, which only
/// `HurtByTargetGoal.start()` populates and `TargetGoal.stop()` clears.
fn hurt_target_fallback(
    combat: &MobCombatTarget,
    definitions: &[GoalDefinition<TargetGoal>],
) -> Option<EntityId> {
    definitions
        .iter()
        .any(|d| d.goal == TargetGoal::HurtBy && combat.target_selector.is_slot_running(d.slot))
        .then_some(combat.hurt_target_mob)
        .flatten()
}

fn sync_hurt_target_mob(
    combat: &mut MobCombatTarget,
    definitions: &[GoalDefinition<TargetGoal>],
    started: &[u8],
    stopped: &[u8],
    target: Option<EntityId>,
) {
    let Some(slot) = definitions
        .iter()
        .find(|d| d.goal == TargetGoal::HurtBy)
        .map(|d| d.slot)
    else {
        return;
    };
    if started.contains(&slot) {
        combat.hurt_target_mob = target;
    } else if stopped.contains(&slot) {
        combat.hurt_target_mob = None;
    }
}

fn within_follow_range(origin: Vec3, target: Vec3, range: f64) -> bool {
    target.distance_squared(origin) <= range * range
}

/// Paper `HurtByTargetGoal.alertOthers`:
/// `AABB.unitCubeFromLowerCorner(mob.position()).inflate(followDistance, 10.0, followDistance)`.
fn hurt_by_alert_box(pos: Vec3, follow_range: f64) -> crate::core::Aabb {
    crate::core::Aabb {
        min_x: pos.x - follow_range,
        min_y: pos.y - 10.0,
        min_z: pos.z - follow_range,
        max_x: pos.x + 1.0 + follow_range,
        max_y: pos.y + 11.0,
        max_z: pos.z + 1.0 + follow_range,
    }
}

/// TargetGoal.canContinueToUse counts selector passes, including those from Mob.inactiveTick.
fn retains_target_in_sight_memory(
    combat: &mut MobCombatTarget,
    kind: MobKind,
    visible: impl FnOnce() -> bool,
) -> bool {
    let Some(active) = TargetGoal::registrations(kind).iter().find(|d| {
        d.goal != TargetGoal::ResetUniversalAnger && combat.target_selector.is_slot_running(d.slot)
    }) else {
        return true;
    };
    if matches!(
        kind,
        MobKind::Phantom | MobKind::Cat | crate::entity::ai::OCELOT
    ) || (kind == MobKind::Wolf
        && matches!(
            active.goal,
            TargetGoal::Nearest(
                TargetClass::WolfPrey | TargetClass::BabyTurtle | TargetClass::AbstractSkeleton
            )
        ))
        || !active.goal.tracks_sight()
    {
        return true;
    }
    if visible() {
        combat.unseen_checks = 0;
    } else {
        combat.unseen_checks = combat.unseen_checks.saturating_add(1);
    }
    u32::from(combat.unseen_checks)
        <= reduced_tick_delay(target_goal_unseen_ticks(kind, active.goal))
}

/// Paper rolls only in canUse. The selector already skips retained goals, so a
/// goal stopped during cleanup must roll again even on the same selector pass.
fn can_scan_target(
    kind: MobKind,
    goal: TargetGoal,
    random: &mut LegacyRandomSource,
    phantom_delay: &mut Option<u8>,
) -> bool {
    // PhantomAttackPlayerTargetGoal extends Goal directly. The counter advances
    // only when canUse runs, even if the previous scan found no player.
    if kind == MobKind::Phantom {
        let remaining = phantom_delay.get_or_insert(reduced_tick_delay(20) as u8);
        if *remaining > 0 {
            *remaining -= 1;
            return false;
        }
        *remaining = reduced_tick_delay(60) as u8;
        return true;
    }
    if !(kind == FOX && goal == TargetGoal::OwnerHurtBy)
        && !matches!(
            goal,
            TargetGoal::Nearest(_) | TargetGoal::PolarBearAttackPlayers
        )
    {
        return true;
    }
    let interval = reduced_tick_delay(target_goal_interval(kind, goal));
    interval == 0 || random.next_u32_bounded(interval) == 0
}

/// Stack-backed view over a mob's active action-goal registrations, borrowing the shared
/// static table whenever no registrations have been dynamically removed.
struct ActiveGoalDefs<'a> {
    borrowed: &'a [GoalDefinition<MobGoal>],
    filtered: [GoalDefinition<MobGoal>; MAX_REGISTERED_GOALS],
    filtered_len: usize,
}

impl<'a> ActiveGoalDefs<'a> {
    fn for_mob(kind: MobKind, holds_bow: bool, removed_slots: u32) -> Self {
        let base = active_mob_goal_definitions(kind, holds_bow);
        let placeholder = GoalDefinition::new(0, MobGoal::RandomStroll, 0, 0, true);
        if removed_slots == 0 {
            return Self {
                borrowed: base,
                filtered: [placeholder; MAX_REGISTERED_GOALS],
                filtered_len: 0,
            };
        }
        let mut filtered = [placeholder; MAX_REGISTERED_GOALS];
        let mut len = 0;
        for &def in base {
            if removed_slots & (1u32 << def.slot) == 0 && len < MAX_REGISTERED_GOALS {
                filtered[len] = def;
                len += 1;
            }
        }
        Self {
            borrowed: &[],
            filtered,
            filtered_len: len,
        }
    }

    fn as_slice(&self) -> &[GoalDefinition<MobGoal>] {
        if !self.borrowed.is_empty() {
            self.borrowed
        } else {
            &self.filtered[..self.filtered_len]
        }
    }
}

fn mob_can_float(kind: MobKind, fluid: Fluid, eye_height: f64) -> bool {
    if kind == FOX
        && let Fluid::Water(depth) = fluid
    {
        return depth > 0.25;
    }
    float_can_use(fluid, eye_height)
}
fn float_can_use(fluid: Fluid, eye_height: f64) -> bool {
    match fluid {
        Fluid::Water(depth) => depth > if eye_height < 0.4 { 0.0 } else { 0.4 },
        Fluid::Lava(_) => true,
        Fluid::Dry => false,
    }
}

fn tick_float(controls: &mut MobControls, rng: &mut LegacyRandomSource) {
    if rng.next_f32() < 0.8 {
        controls.jump_control.jump();
    }
}

// ClimbOnTopOfPowderSnowGoal tests both the current and preceding contact.
fn endermite_can_climb(
    cache: &mut OwnedChunkReadCache,
    pos: Vec3,
    collider: Collider,
    previous: &mut bool,
) -> bool {
    let is_snow = |state| {
        GameRegistries::global().block_name_static_from_state(state)
            == Some("minecraft:powder_snow")
    };
    let bb = collider.bounding_box(pos);
    let mut inside = false;
    for x in bb.min_x.floor() as i32..=(bb.max_x - 1e-7).floor() as i32 {
        for y in bb.min_y.floor() as i32..=(bb.max_y - 1e-7).floor() as i32 {
            for z in bb.min_z.floor() as i32..=(bb.max_z - 1e-7).floor() as i32 {
                inside |= is_snow(cache.get_block(BlockPos::new(x, y, z)));
            }
        }
    }
    let was_inside = std::mem::replace(previous, inside);
    if !was_inside && !inside {
        return false;
    }
    let above = cache.get_block(pos.block_pos().offset(0, 1, 0));
    is_snow(above) || BlockCollisionTable::global().boxes(above).is_empty()
}

pub(super) fn is_infested_block_name(name: &str) -> bool {
    matches!(
        name,
        "minecraft:infested_stone"
            | "minecraft:infested_cobblestone"
            | "minecraft:infested_stone_bricks"
            | "minecraft:infested_mossy_stone_bricks"
            | "minecraft:infested_cracked_stone_bricks"
            | "minecraft:infested_chiseled_stone_bricks"
            | "minecraft:infested_deepslate"
    )
}

fn infested_state_by_host(state: u32) -> Option<u32> {
    let regs = GameRegistries::global();
    let name = regs.block_name_static_from_state(state)?;
    let infested_name = match name {
        "minecraft:stone" => "minecraft:infested_stone",
        "minecraft:cobblestone" => "minecraft:infested_cobblestone",
        "minecraft:stone_bricks" => "minecraft:infested_stone_bricks",
        "minecraft:mossy_stone_bricks" => "minecraft:infested_mossy_stone_bricks",
        "minecraft:cracked_stone_bricks" => "minecraft:infested_cracked_stone_bricks",
        "minecraft:chiseled_stone_bricks" => "minecraft:infested_chiseled_stone_bricks",
        "minecraft:deepslate" => "minecraft:infested_deepslate",
        _ => return None,
    };
    let mut out = regs.block_state_id(infested_name)?;
    if name == "minecraft:deepslate" {
        let table = crate::core::BlockStateTable::global();
        if let Some(axis) = table.get_property(state, "axis") {
            out = table.with_property(out, "axis", axis);
        }
    }
    Some(out)
}

fn host_state_by_infested(state: u32) -> Option<u32> {
    let regs = GameRegistries::global();
    let name = regs.block_name_static_from_state(state)?;
    let host_name = match name {
        "minecraft:infested_stone" => "minecraft:stone",
        "minecraft:infested_cobblestone" => "minecraft:cobblestone",
        "minecraft:infested_stone_bricks" => "minecraft:stone_bricks",
        "minecraft:infested_mossy_stone_bricks" => "minecraft:mossy_stone_bricks",
        "minecraft:infested_cracked_stone_bricks" => "minecraft:cracked_stone_bricks",
        "minecraft:infested_chiseled_stone_bricks" => "minecraft:chiseled_stone_bricks",
        "minecraft:infested_deepslate" => "minecraft:deepslate",
        _ => return None,
    };
    let mut out = regs.block_state_id(host_name)?;
    if name == "minecraft:infested_deepslate" {
        let table = crate::core::BlockStateTable::global();
        if let Some(axis) = table.get_property(state, "axis") {
            out = table.with_property(out, "axis", axis);
        }
    }
    Some(out)
}

fn leap_velocity(pos: Vec3, target: Vec3, old: Vec3) -> Vec3 {
    let mut dx = target.x - pos.x;
    let mut dz = target.z - pos.z;
    let length_sq = dx * dx + dz * dz;
    if length_sq > 1e-7 {
        let length = length_sq.sqrt();
        dx = dx / length * 0.4 + old.x * 0.2;
        dz = dz / length * 0.4 + old.z * 0.2;
    }
    Vec3::new(dx, f64::from(0.4_f32), dz)
}

struct ActionGoalInputs<'a> {
    puffer_threat: bool,
    zombie: super::zombie_ai::ZombieInputs,
    eye: Vec3,
    mob_id: EntityId,
    kind: MobKind,
    dim: &'a str,
    pos: Vec3,
    perception: &'a Perception,
    has_target: bool,
    in_liquid: bool,
    on_ground: bool,
    holds_bow: bool,
    holds_trident: bool,
    in_water: bool,
    drowned_bright: bool,
    drowned_ok_target: bool,
    sea_level: i32,
    enderman_frozen: bool,
    enderman_carried: Option<u32>,
    is_sitting: bool,
    owner_distance: Option<f64>,
    can_float: bool,
    can_climb_snow: bool,
    spider_in_light: bool,
    can_swell: bool,
    avoid_ocelot: Option<(EntityId, Vec3)>,
    avoid_cat: Option<(EntityId, Vec3)>,
    avoid_armadillo: Option<(EntityId, Vec3)>,
    avoid_wolf: Option<(EntityId, Vec3)>,
    bright: bool,
    on_fire: bool,
    can_see_sky: bool,
}

#[derive(Default)]
struct ActionGoalState {
    school_path: Option<BlockPos>,
    stroll: Option<BlockPos>,
    shelter: Option<BlockPos>,
    restrict_sun: bool,
    eat_start: bool,
    eat_now: bool,
    parent: Option<EntityId>,
    floating: bool,
    climbing_snow: bool,
    silverfish_wake: bool,
    silverfish_merge: Option<BlockPos>,
    drowned_water: Option<BlockPos>,
    drowned_beach: Option<BlockPos>,
    drowned_swim_up: bool,
    enderman_freeze: bool,
    enderman_leave_block: bool,
    enderman_take_block: bool,
    phantom_bite: Option<(EntityId, f32)>,
    dropped_target: bool,
    creeper_swell: bool,
    escape: Option<(EntityId, BlockPos, bool)>,
    combat_goal: Option<MobGoal>,
    panic_start: Option<BlockPos>,
    idle_goal: Option<MobGoal>,
    idle_target: Option<(EntityId, Vec3)>,
    door_stop: Option<BlockPos>,
    egg_start: bool,
    raid_target: Option<BlockPos>,
    raid_effect: Option<(String, BlockPos, u32)>,
}

fn try_stroll(rng: &mut LegacyRandomSource, no_action: u32) -> bool {
    no_action < 100 && rng.next_u32_bounded(reduced_tick_delay(120)) == 0
}

fn try_look(rng: &mut LegacyRandomSource) -> bool {
    rng.next_f32() < 0.02
}

fn watch_duration(rng: &mut LegacyRandomSource) -> i8 {
    reduced_tick_delay(40 + rng.next_u32_bounded(40)) as i8
}

fn turn_duration(rng: &mut LegacyRandomSource) -> (f64, i8) {
    (
        // BitRandomSource.nextDouble in the patched JAR uses l2f, fmul, f2d.
        f64::from(rng.next_f64() as f32) * std::f64::consts::TAU,
        20 + rng.next_u32_bounded(20) as i8,
    )
}

const EAT_GRASS_EVENT: u8 = 10;
fn try_graze(random: &mut LegacyRandomSource, baby: bool) -> bool {
    random.next_u32_bounded(reduced_tick_delay(if baby { 50 } else { 1000 })) == 0
}

fn grazing_duration() -> u8 {
    reduced_tick_delay(40) as u8
}

fn grazing_check_due(ticks: &mut u8) -> bool {
    *ticks = ticks.saturating_sub(1);
    u32::from(*ticks) == reduced_tick_delay(4)
}

fn swell_can_use(direction: i32, live_distance: Option<f64>) -> bool {
    direction > 0 || live_distance.is_some_and(|d| d < 9.)
}

fn swell_in_reach(
    distance_squared: f64,
    alive: bool,
    eligible: bool,
    visible: impl FnOnce() -> bool,
) -> bool {
    alive && eligible && distance_squared <= 49. && visible()
}

fn panic_speed(kind: MobKind) -> f64 {
    match kind {
        k if k.is_abstract_fish() => 1.25,
        TURTLE => 1.2,
        k if k.is_equine() => 1.2,
        FOX => 2.2,
        STRIDER => 1.65,
        MobKind::Cat | MobKind::Wolf => 1.5,
        MobKind::Cow | crate::entity::ai::MOOSHROOM => 2.,
        MobKind::Sheep | MobKind::Pig | PARROT => 1.25,
        crate::entity::ai::RABBIT => 2.2,
        crate::entity::ai::POLAR_BEAR => 2.0,
        _ => 1.4,
    }
}

fn panic_recent(last: Option<u64>, now: u64) -> bool {
    last.is_some_and(|tick| now.saturating_sub(tick) <= 40)
}

// BlockPos.withinBoxByManhattanDistance(pos, 5, 1, 5) visits positive Z first.
fn panic_water(origin: BlockPos, water: impl FnMut(BlockPos) -> bool) -> Option<BlockPos> {
    panic_water_range(origin, 5, water)
}
pub(super) fn panic_water_range(
    origin: BlockPos,
    radius: i32,
    mut water: impl FnMut(BlockPos) -> bool,
) -> Option<BlockPos> {
    for depth in 0i32..=2 * radius + 1 {
        let x = depth.min(radius);
        for dx in -x..=x {
            let left = depth - dx.abs();
            let y = left.min(1);
            for dy in -y..=y {
                let z = left - dy.abs();
                if z > radius {
                    continue;
                }
                let p = origin.offset(dx, dy, z);
                if water(p) {
                    return Some(p);
                }
                if z != 0 {
                    let p = origin.offset(dx, dy, -z);
                    if water(p) {
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

fn tempt_speed(kind: MobKind) -> f64 {
    match kind {
        k if k.is_equine() => 1.25,
        STRIDER => 1.4,
        MobKind::Cat | crate::entity::ai::OCELOT => 0.6,
        MobKind::Pig => 1.2,
        MobKind::Cow | crate::entity::ai::MOOSHROOM => 1.25,
        MobKind::Sheep | TURTLE => 1.1,
        _ => 1.,
    }
}

fn tempt_approaches(distance_squared: f64) -> bool {
    distance_squared >= 2.5 * 2.5
}

fn tempt_cooldown() -> u8 {
    reduced_tick_delay(100) as u8
}

fn available_mate(alive: bool, in_love: bool, panicking: bool) -> bool {
    alive && in_love && !panicking
}

fn breeding_tick(checks: &mut u8, distance_squared: f64) -> bool {
    *checks = checks.saturating_add(1);
    u32::from(*checks) >= reduced_tick_delay(60) && distance_squared < 9.
}

fn watch_continues(remaining: i8, alive: bool, distance_squared: f64, range: f64) -> bool {
    remaining > 0 && alive && distance_squared <= range * range
}

fn turn_continues(remaining: i8) -> bool {
    remaining >= 0
}

fn phantom_select_next(phantom: &mut PhantomState, mob_block: BlockPos) {
    if phantom.anchor.is_none() {
        phantom.anchor = Some(mob_block);
    }
    phantom.circle_angle = (phantom.circle_angle
        + phantom.circle_clockwise * 15.0_f32.to_radians())
        % std::f32::consts::TAU;
    let anchor = phantom.anchor.unwrap_or(mob_block);
    let x = f64::from(anchor.x) + f64::from(phantom.circle_distance * phantom.circle_angle.cos());
    let y = f64::from(anchor.y) - 4.0 + f64::from(phantom.circle_height);
    let z = f64::from(anchor.z) + f64::from(phantom.circle_distance * phantom.circle_angle.sin());
    phantom.move_target = Vec3::new(x, y, z);
}

fn phantom_anchor_above_target(
    anchor: Option<BlockPos>,
    target_pos: Vec3,
    sea_level: i32,
    rng: &mut LegacyRandomSource,
) -> Option<BlockPos> {
    anchor?;
    let bp = target_pos.block_pos();
    let mut y = bp.y + 20 + rng.next_u32_bounded(20) as i32;
    if y < sea_level {
        y = sea_level + 1;
    }
    Some(BlockPos::new(bp.x, y, bp.z))
}

fn approach_f32(mut current: f32, target: f32, step: f32) -> f32 {
    if current < target {
        current += step;
        if current > target {
            current = target;
        }
    } else {
        current -= step;
        if current < target {
            current = target;
        }
    }
    current
}

fn phantom_move_control(
    phantom: &mut PhantomState,
    mob_pos: Vec3,
    horizontal_collision: bool,
    yaw: &mut f32,
    pitch: &mut f32,
    body_yaw: &mut f32,
    head_yaw: &mut f32,
) -> Vec3 {
    if horizontal_collision {
        let mut next = *yaw + 180.0;
        if next >= 180.0 {
            next -= 360.0;
        }
        if next < -180.0 {
            next += 360.0;
        }
        *yaw = next;
        phantom.move_speed = 0.1;
    }
    let mut tdx = phantom.move_target.x - mob_pos.x;
    let tdy = phantom.move_target.y - mob_pos.y;
    let mut tdz = phantom.move_target.z - mob_pos.z;
    let sd_orig = (tdx * tdx + tdz * tdz).sqrt();
    if sd_orig.abs() > 1e-5 {
        let scale = 1.0 - (tdy * 0.7).abs() / sd_orig;
        tdx *= scale;
        tdz *= scale;
        let sd = (tdx * tdx + tdz * tdz).sqrt();
        let sd2 = (tdx * tdx + tdy * tdy + tdz * tdz).sqrt();
        let prev = *yaw;
        let angle = (tdz.atan2(tdx) as f32).to_degrees();
        let a = wrap_degrees(*yaw + 90.0);
        let b = wrap_degrees(angle);
        let next_yaw = rotate_towards(a, b, 4.0) - 90.0;
        *yaw = next_yaw;
        *body_yaw = next_yaw;
        *head_yaw = next_yaw;
        if degrees_difference(prev, next_yaw).abs() < 3.0 {
            let target = 1.8;
            phantom.move_speed = approach_f32(
                phantom.move_speed,
                target,
                0.005 * (1.8 / phantom.move_speed.max(1e-4)),
            );
        } else {
            phantom.move_speed = approach_f32(phantom.move_speed, 0.2, 0.025);
        }
        let x_rot = -((-tdy).atan2(sd).to_degrees() as f32);
        *pitch = x_rot;
        let move_angle = (*yaw + 90.0).to_radians();
        let denom = if sd2 > 1e-9 { sd2 } else { 1.0 };
        let speed = f64::from(phantom.move_speed) * 0.669;
        let txd = speed * f64::from(move_angle.cos()) * (tdx / denom).abs();
        let tzd = speed * f64::from(move_angle.sin()) * (tdz / denom).abs();
        let tyd = speed * f64::from(x_rot.to_radians().sin()) * (tdy / denom).abs();
        return Vec3::new(txd, tyd, tzd);
    }
    Vec3::ZERO
}

fn turn_target(eye: Vec3, angle: f64) -> Vec3 {
    let (z, x) = angle.sin_cos();
    Vec3::new(eye.x + x, eye.y, eye.z + z)
}

fn can_continue_parent(age: i32, alive: bool, distance_squared: f64) -> bool {
    age < 0 && alive && (9.0..=256.0).contains(&distance_squared)
}

fn parent_speed(kind: MobKind) -> f64 {
    match kind {
        MobKind::Cow | crate::entity::ai::MOOSHROOM => 1.25,
        k if k.is_equine() => 1.,
        FOX | crate::entity::ai::POLAR_BEAR => 1.25,
        _ => 1.1,
    }
}

fn parent_path_due(delay: &mut u8) -> bool {
    *delay = delay.saturating_sub(1);
    if *delay != 0 {
        return false;
    }
    *delay = reduced_tick_delay(10) as u8;
    true
}

pub(super) type MetadataBroadcast = (String, EntityId, Vec<(u8, EntityDataValue)>);

/// Explosive blast resistance check: bedrock, obsidian, and end_portal_frame are blast-proof.
fn is_blast_resistant(state_id: u32) -> bool {
    let Some(name) = GameRegistries::global().block_name_from_state(state_id) else {
        return false;
    };
    matches!(
        name.as_str(),
        "minecraft:bedrock"
            | "minecraft:obsidian"
            | "minecraft:crying_obsidian"
            | "minecraft:end_portal_frame"
            | "minecraft:end_portal"
            | "minecraft:barrier"
            | "minecraft:water"
            | "minecraft:lava"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathBlock {
    Ordinary,
    Hazard,
    Burning,
    Water,
    Honey,
}

/// Dense lookup avoids allocating block names for every edge of every search.
fn path_block(state: u32) -> PathBlock {
    use PathBlock::*;
    static BLOCKS: std::sync::OnceLock<Vec<PathBlock>> = std::sync::OnceLock::new();
    let blocks = BLOCKS.get_or_init(|| {
        let regs = GameRegistries::global();
        let mut blocks = vec![Ordinary; regs.total_block_states() as usize];
        for (name, kind) in [
            ("minecraft:lava", Hazard),
            ("minecraft:cactus", Hazard),
            ("minecraft:sweet_berry_bush", Hazard),
            ("minecraft:fire", Burning),
            ("minecraft:soul_fire", Burning),
            ("minecraft:magma_block", Burning),
            ("minecraft:water", Water),
            ("minecraft:honey_block", Honey),
        ] {
            if let Some((start, count, _)) = regs.block_state_range(name) {
                blocks[start as usize..(start + count) as usize].fill(kind);
            }
        }
        blocks
    });
    blocks.get(state as usize).copied().unwrap_or(Ordinary)
}

fn is_hazard_block(state: u32) -> bool {
    path_block(state) == PathBlock::Hazard
}

#[derive(Clone, Copy)]
struct NavigationBody {
    kind: MobKind,
    collider: Collider,
}

pub(super) fn navigation_node(pos: Vec3, nav: NavigationKind) -> BlockPos {
    let mut node = pos.block_pos();
    if matches!(
        nav,
        NavigationKind::Ground | NavigationKind::Amphibious | NavigationKind::Climber
    ) {
        node.y = pos.y.ceil() as i32;
    }
    node
}

/// A grounded waypoint can be directly above or below the mob. Only normalize
/// horizontal motion when there is distance left to travel on that plane.
#[cfg(test)]
fn waypoint_intent(
    delta: Vec3,
    speed: f64,
    ground: bool,
    water_landing: bool,
) -> Option<MoveIntent> {
    let horizontal = delta.x.hypot(delta.z);
    let distance = if ground {
        horizontal
    } else {
        horizontal.hypot(delta.y)
    };
    if distance <= (speed * 0.5).max(0.2) && (!ground || delta.y.abs() <= 0.5) {
        return None;
    }
    let mut intent = MoveIntent {
        velocity: Vec3::ZERO,
        jump: ground && delta.y > 0.4,
        ..MoveIntent::default()
    };
    if distance > 1e-7 && !(ground && water_landing && delta.y < 0.0) {
        let scale = speed / distance;
        intent.velocity = Vec3::new(
            delta.x * scale,
            if ground { 0.0 } else { delta.y * scale },
            delta.z * scale,
        );
    }
    Some(intent)
}

fn mob_node_center_cached(
    cache: &mut OwnedChunkReadCache,
    body_spec: NavigationBody,
    pos: BlockPos,
) -> Vec3 {
    let mut x = f64::from(pos.x) + 0.5;
    let mut z = f64::from(pos.z) + 0.5;
    if navigation_kind(body_spec.kind) == NavigationKind::Climber {
        let radius = body_spec.collider.half_width;
        let inset = (radius - 0.5 + 0.001).max(0.0);
        let light = crate::world::BlockLightTable::global();
        if light.has_collision(cache.get_block(pos.offset(1, 0, 0))) {
            x -= inset;
        }
        if light.has_collision(cache.get_block(pos.offset(-1, 0, 0))) {
            x += inset;
        }
        if light.has_collision(cache.get_block(pos.offset(0, 0, 1))) {
            z -= inset;
        }
        if light.has_collision(cache.get_block(pos.offset(0, 0, -1))) {
            z += inset;
        }
    }
    Vec3::new(x, f64::from(pos.y), z)
}

fn mob_body_clear_at_cached(
    cache: &mut OwnedChunkReadCache,
    body_spec: NavigationBody,
    center: Vec3,
) -> bool {
    let body = body_spec.collider.bounding_box(center);
    let shapes = BlockCollisionTable::global();
    for x in body.min_x.floor() as i32..=(body.max_x - 0.001).floor() as i32 {
        for z in body.min_z.floor() as i32..=(body.max_z - 0.001).floor() as i32 {
            if !cache.is_loaded(BlockPos::new(x, center.y.floor() as i32, z).chunk_pos()) {
                return false;
            }
            for y in body.min_y.floor() as i32 - 1..=(body.max_y - 0.001).floor() as i32 {
                let block = BlockPos::new(x, y, z);
                let state = cache.get_block(block);
                if shapes.intersects(state, block, &body)
                    || (y >= body.min_y.floor() as i32 && is_hazard_block(state))
                {
                    return false;
                }
            }
        }
    }
    true
}

/// Height of the highest supporting surface directly below this ground node.
fn mob_node_y_cached(
    cache: &mut OwnedChunkReadCache,
    body_spec: NavigationBody,
    pos: BlockPos,
) -> Option<f64> {
    let nav = navigation_kind(body_spec.kind);
    if body_spec.kind == STRIDER {
        for cell in [pos, pos.offset(0, -1, 0)] {
            if super::strider_ai::lava(cache.get_block(cell)) {
                return Some(f64::from(cell.y) + 0.5);
            }
        }
    }
    if nav == NavigationKind::Climber {
        let light = crate::world::BlockLightTable::global();
        if [(1, 0), (-1, 0), (0, 1), (0, -1)]
            .into_iter()
            .any(|(dx, dz)| light.has_collision(cache.get_block(pos.offset(dx, 0, dz))))
        {
            return Some(f64::from(pos.y));
        }
    }
    if nav != NavigationKind::Ground
        && nav != NavigationKind::Climber
        && !(nav == NavigationKind::Amphibious
            && path_block(cache.get_block(pos)) != PathBlock::Water)
    {
        return Some(f64::from(pos.y));
    }
    let half_width = body_spec.collider.half_width;
    let x = f64::from(pos.x) + 0.5;
    let z = f64::from(pos.z) + 0.5;
    let mut support: Option<f64> = None;
    let blocks = BlockCollisionTable::global();
    let max_step = mob_max_up_step(body_spec.kind);
    for bx in (x - half_width).floor() as i32..=(x + half_width).floor() as i32 {
        for bz in (z - half_width).floor() as i32..=(z + half_width).floor() as i32 {
            let below = BlockPos::new(bx, pos.y - 1, bz);
            let state = cache.get_block(below);
            if !is_hazard_block(state) {
                for shape in blocks.boxes(state) {
                    let top = f64::from(below.y) + shape[4];
                    if top > f64::from(pos.y) + 0.001
                        || f64::from(bx) + shape[3] <= x - half_width
                        || f64::from(bx) + shape[0] >= x + half_width
                        || f64::from(bz) + shape[5] <= z - half_width
                        || f64::from(bz) + shape[2] >= z + half_width
                    {
                        continue;
                    }
                    support = Some(support.map_or(top, |old| old.max(top)));
                }
            }
            let at = BlockPos::new(bx, pos.y, bz);
            let at_state = cache.get_block(at);
            if at_state != 0 && !is_hazard_block(at_state) {
                for shape in blocks.boxes(at_state) {
                    if shape[4] > max_step
                        || f64::from(bx) + shape[3] <= x - half_width
                        || f64::from(bx) + shape[0] >= x + half_width
                        || f64::from(bz) + shape[5] <= z - half_width
                        || f64::from(bz) + shape[2] >= z + half_width
                    {
                        continue;
                    }
                    let top = f64::from(at.y) + shape[4];
                    support = Some(support.map_or(top, |old| old.max(top)));
                }
            }
        }
    }
    support
}

/// Checks the mob's actual bounding box against every intersecting Paper collision shape,
/// returning `Some(feet_state)` when passable so callers avoid re-reading `pos`.
fn mob_can_occupy_feet_cached(
    cache: &mut OwnedChunkReadCache,
    body_spec: NavigationBody,
    pos: BlockPos,
) -> Option<u32> {
    mob_can_occupy_feet_with_doors(cache, body_spec, pos, can_open_wooden_door(body_spec.kind))
}

fn mob_can_occupy_feet_with_doors(
    cache: &mut OwnedChunkReadCache,
    body_spec: NavigationBody,
    pos: BlockPos,
    allow_wood_doors: bool,
) -> Option<u32> {
    let feet = cache.get_block(pos);
    let nav = match navigation_kind(body_spec.kind) {
        NavigationKind::Amphibious if path_block(feet) == PathBlock::Water => NavigationKind::Water,
        NavigationKind::Amphibious => NavigationKind::Ground,
        other => other,
    };
    let feet_y = mob_node_y_cached(cache, body_spec, pos)?;
    let path_types = BlockPathTypeTable::global();
    if matches!(nav, NavigationKind::Ground | NavigationKind::Climber) {
        let pt = path_types.type_id(feet);
        if matches!(
            pt,
            path_type::BLOCKED
                | path_type::FENCE
                | path_type::POWDER_SNOW
                | path_type::DAMAGING
                | path_type::DOOR_IRON_CLOSED
                | path_type::LEAVES
        ) || (pt == path_type::LAVA && body_spec.kind != STRIDER)
            || (pt == path_type::DOOR_WOOD_CLOSED && !allow_wood_doors)
        {
            return None;
        }
    }
    let center = if nav == NavigationKind::Climber {
        mob_node_center_cached(cache, body_spec, pos)
    } else {
        PaperPath::entity_pos_at_node(body_spec.collider.half_width * 2.0, pos)
    };
    let body = body_spec
        .collider
        .bounding_box(Vec3::new(center.x, feet_y, center.z));
    let shapes = BlockCollisionTable::global();
    let min_x = body.min_x.floor() as i32;
    let max_x = (body.max_x - 0.001).floor() as i32;
    let min_z = body.min_z.floor() as i32;
    let max_z = (body.max_z - 0.001).floor() as i32;
    let min_y = body.min_y.floor() as i32;
    let max_y = (body.max_y - 0.001).floor() as i32;
    for x in min_x..=max_x {
        for z in min_z..=max_z {
            if !cache.is_loaded(BlockPos::new(x, pos.y, z).chunk_pos()) {
                return None;
            }
            for y in min_y - 1..=max_y {
                let block = BlockPos::new(x, y, z);
                let state = if block == pos {
                    feet
                } else {
                    cache.get_block(block)
                };
                let passable_door = allow_wood_doors
                    && matches!(
                        path_types.type_id(state),
                        path_type::DOOR_WOOD_CLOSED | path_type::DOOR_OPEN
                    );
                if (!passable_door && shapes.intersects(state, block, &body))
                    || (y >= body.min_y.floor() as i32
                        && !(body_spec.kind == STRIDER
                            && matches!(
                                path_types.type_id(state),
                                path_type::LAVA | path_type::FIRE
                            ))
                        && is_hazard_block(state))
                {
                    return None;
                }
                if nav == NavigationKind::Water
                    && y == pos.y
                    && path_block(state) != PathBlock::Water
                {
                    return None;
                }
            }
        }
    }
    Some(feet)
}

pub(super) fn mob_has_line_of_sight_cached(
    cache: &mut OwnedChunkReadCache,
    from: Vec3,
    to: Vec3,
) -> bool {
    from.distance_squared(to) <= 128.0 * 128.0
        && BlockCollisionTable::global().clear_ray(from, to, |block| cache.get_block(block))
}

// Retain capacity across ticks. Each search clears all terrain and path data.
#[derive(Default)]
pub(super) struct NavigationScratch {
    pub(super) nav_eval: NavEvalScratch,
    sensing: MobSensing,
}

impl ServerLevel {
    pub(super) fn target_eye(&self, id: EntityId, mut pos: Vec3) -> Vec3 {
        if let Ok((player, core, collider)) = self
            .entities
            .query_one::<(Option<&PlayerState>, Option<&MobCore>, &Collider)>(id)
            .get()
        {
            pos.y += if let Some(player) = player {
                player.eye_height()
            } else if let Some(core) = core {
                core.mob_kind.eye_height() * (collider.height / core.mob_kind.dimensions().1)
            } else {
                collider.height * 0.85
            };
        }
        pos
    }

    async fn set_mob_door_open(&mut self, dim: &str, lower: BlockPos, open: bool) {
        let state = self.get_world_block_sync(dim, lower);
        let Some(name) = GameRegistries::global().block_name_from_state(state) else {
            return;
        };
        for door_pos in [lower, lower.offset(0, 1, 0)] {
            let old = self.get_world_block_sync(dim, door_pos);
            if GameRegistries::global()
                .block_name_from_state(old)
                .as_deref()
                != Some(name.as_str())
            {
                continue;
            }
            let mut properties = BlockStateTable::global().properties(old);
            if let Some((_, value)) = properties.iter_mut().find(|(key, _)| key == "open") {
                *value = open.to_string();
            }
            if let Some(new_state) = BlockStateTable::global().state_id(&name, &properties) {
                self.set_world_block_in(dim, door_pos, new_state).await;
            }
        }
    }

    async fn open_mob_door(&mut self, dim: &str, kind: MobKind, pos: BlockPos) -> Option<BlockPos> {
        if !can_open_wooden_door(kind) {
            return None;
        }
        let state = self.get_world_block_sync(dim, pos);
        let path_type = BlockPathTypeTable::global().type_id(state);
        if !matches!(
            path_type,
            path_type::DOOR_WOOD_CLOSED | path_type::DOOR_OPEN
        ) {
            return None;
        }
        let props = BlockStateTable::global().properties(state);
        let lower = if props.iter().any(|(k, v)| k == "half" && v == "upper") {
            pos.offset(0, -1, 0)
        } else {
            pos
        };
        if path_type == path_type::DOOR_WOOD_CLOSED {
            self.set_mob_door_open(dim, lower, true).await;
        }
        Some(lower)
    }

    async fn close_passed_mob_doors(
        &mut self,
        dim: &str,
        mob_id: EntityId,
        kind: MobKind,
        pos: Vec3,
    ) {
        let visits = self
            .entities
            .get_comp::<MobNavigation>(mob_id)
            .map(|n| n.opened_doors.clone())
            .unwrap_or_default();
        for visit in visits {
            let center = Vec3::new(
                f64::from(visit.pos.x) + 0.5,
                pos.y,
                f64::from(visit.pos.z) + 0.5,
            );
            let from_x = center.x - visit.approach.x;
            let from_z = center.z - visit.approach.z;
            let now_x = center.x - pos.x;
            let now_z = center.z - pos.z;
            let passed = from_x * now_x + from_z * now_z < 0.0 && now_x.hypot(now_z) > 1.0;
            let too_far = now_x.hypot(now_z) > 3.0;
            if !passed && !too_far {
                continue;
            }
            let other_coming = self
                .entities
                .query::<(&EntityIdentity, &Transform, &MobCore, &MobNavigation)>()
                .iter()
                .any(|(other_ident, other_tf, other_core, other_nav)| {
                    other_ident.id != mob_id
                        && other_ident.dimension == dim
                        && other_core.mob_kind == kind
                        && other_tf.position.distance_squared(center) <= 4.0
                        && (other_nav.path.get(other_nav.path_index) == Some(&visit.pos)
                            || other_nav.path.get(other_nav.path_index.saturating_sub(1))
                                == Some(&visit.pos))
                });
            if passed && !other_coming {
                let state = self.get_world_block_sync(dim, visit.pos);
                if BlockPathTypeTable::global().type_id(state) == path_type::DOOR_OPEN {
                    self.set_mob_door_open(dim, visit.pos, false).await;
                }
            }
            if let Some(nav) = self.entities.query_one_mut::<&mut MobNavigation>(mob_id) {
                nav.opened_doors.retain(|door| door.pos != visit.pos);
            }
        }
    }
    /// Spawns a mob in `DIM_OVERWORLD` and broadcasts `AddEntity` to players in that dimension.
    pub fn spawn_mob(&mut self, mob_kind: MobKind, position: Vec3) -> Option<EntityId> {
        self.spawn_mob_in(DIM_OVERWORLD, mob_kind, position)
    }

    /// Spawns a mob in `dim_id` and registers it in `SpatialEntityTracker` for observer delivery.
    ///
    /// Models Paper `EntityType.create`: no `Mob.finalizeSpawn`, so no spawn follow-range bonus.
    pub fn spawn_mob_in(
        &mut self,
        dim_id: &str,
        mob_kind: MobKind,
        position: Vec3,
    ) -> Option<EntityId> {
        self.spawn_mob_initialized(dim_id, mob_kind, position, |_| {})
    }

    /// Spawns a mob with Paper `EntityType.spawn` / `Mob.finalizeSpawn` semantics,
    /// adding its permanent `minecraft:random_spawn_bonus` follow-range modifier and
    /// rolling `AbstractCubeMob.setSpawnSize` for Slime/MagmaCube.
    pub fn spawn_mob_finalized_in(
        &mut self,
        dim_id: &str,
        mob_kind: MobKind,
        position: Vec3,
    ) -> Option<EntityId> {
        let hard = self.level_data.difficulty == 3;
        let effective_difficulty = self.effective_difficulty();
        let special_multiplier = if effective_difficulty < 2.0 {
            0.0
        } else if effective_difficulty > 4.0 {
            1.0
        } else {
            (effective_difficulty - 2.0) / 2.0
        };
        self.spawn_mob_initialized(dim_id, mob_kind, position, |builder| {
            let uuid = builder.get::<&EntityIdentity>().map(|ident| ident.uuid);
            if let Some(uuid) = uuid
                && let Some(core) = builder.get_mut::<&mut MobCore>()
            {
                core.apply_random_spawn_bonus(uuid);
                if let Some(z) = builder.get_mut::<&mut crate::entity::components::ZombieGoals>() {
                    z.can_break_doors = hard && uuid.as_u128().is_multiple_of(10);
                }
            }
            if mob_kind == MobKind::Phantom {
                if let Some(phantom) =
                    builder.get_mut::<&mut crate::entity::components::PhantomState>()
                {
                    let bp = position.block_pos();
                    phantom.anchor = Some(BlockPos::new(bp.x, bp.y + 5, bp.z));
                    phantom.size = 0;
                }
            }
            if mob_kind.is_sulfur_cube() {
                let size = 2u8;
                if let Some(cube) = builder.get_mut::<&mut CubeSize>() {
                    cube.0 = size;
                }
                let base = Collider::for_mob(mob_kind, false);
                if let Some(col) = builder.get_mut::<&mut Collider>() {
                    col.half_width = base.half_width * f64::from(size);
                    col.height = base.height * f64::from(size);
                }
                if let Some(living) = builder.get_mut::<&mut LivingStats>() {
                    living.max_health = mob_kind.cube_max_health(size);
                    living.health = living.max_health;
                }
            } else if mob_kind.is_cube_mob() {
                let seed = uuid.map_or(0, |u| u.as_u128() as i64)
                    ^ position.x.to_bits() as i64
                    ^ (position.z.to_bits() as i64).rotate_left(17);
                let mut rng = LegacyRandomSource::new(seed);
                let mut size_scale = rng.next_u32_bounded(3) as i32;
                if size_scale < 2 && rng.next_f32() < 0.5 * special_multiplier {
                    size_scale += 1;
                }
                let size = (1u8 << size_scale).min(127);
                let scale = f64::from(size);
                let base = Collider::for_mob(mob_kind, false);
                if let Some(cube) = builder.get_mut::<&mut CubeSize>() {
                    cube.0 = size;
                }
                if let Some(col) = builder.get_mut::<&mut Collider>() {
                    col.half_width = base.half_width * scale;
                    col.height = base.height * scale;
                }
                if let Some(living) = builder.get_mut::<&mut LivingStats>() {
                    living.max_health = mob_kind.cube_max_health(size);
                    living.health = living.max_health;
                }
            }
        })
    }

    pub(super) fn spawn_mob_initialized(
        &mut self,
        dim_id: &str,
        mob_kind: MobKind,
        position: Vec3,
        initialize: impl FnOnce(&mut hecs::EntityBuilder),
    ) -> Option<EntityId> {
        if !self.can_spawn_at(dim_id, position) {
            return None;
        }
        Some(self.insert_mob(dim_id, mob_kind, position, initialize))
    }

    // New spawns check the cap first. A conversion or boss fight already owns its slot.
    pub(super) fn insert_mob(
        &mut self,
        dim_id: &str,
        mob_kind: MobKind,
        position: Vec3,
        initialize: impl FnOnce(&mut hecs::EntityBuilder),
    ) -> EntityId {
        let span = if mob_kind.entity_type_name() == "minecraft:ender_dragon" {
            9
        } else {
            1
        };
        let id = self.next_entity_id.fetch_add(span, Ordering::Relaxed);
        let uuid = Uuid::new_v4();
        let frog_variant = (mob_kind.entity_type_name() == "minecraft:frog")
            .then(|| self.frog_variant(dim_id, position.block_pos()));
        self.entities.with_spawn_builder(id, uuid, |builder| {
            build_mob_entity(builder, id, uuid, dim_id.to_owned(), mob_kind, position);
            if let Some(variant) = frog_variant
                && let Some(fish) = builder.get_mut::<&mut crate::entity::aquatic::AquaticMob>()
            {
                fish.variant = variant;
            }
            initialize(builder);
        });
        self.track_spawned_entity(dim_id, id);
        id
    }

    /// Reassess active bow, spear and melee goals when a mob changes its main hand.
    pub fn set_mob_main_hand(&mut self, id: EntityId, stack: ItemStack) -> bool {
        let Some((dim, needs_insert, unchanged)) = self
            .entities
            .query_one_mut::<(
                &EntityIdentity,
                &MobCore,
                &mut MobNavigation,
                Option<&mut HandEquipment>,
                Option<&mut SkeletonRangedState>,
            )>(id)
            .map(|(ident, _, nav, hand, ranged)| {
                if let Some(hand) = hand {
                    if hand.main_hand == stack {
                        return (ident.dimension.clone(), false, true);
                    }
                    hand.main_hand = stack.clone();
                    if let Some(r) = ranged {
                        r.reset_bow();
                    }
                    nav.repath_cooldown = 0;
                    (ident.dimension.clone(), false, false)
                } else {
                    if let Some(r) = ranged {
                        r.reset_bow();
                    }
                    nav.repath_cooldown = 0;
                    (ident.dimension.clone(), true, false)
                }
            })
        else {
            return false;
        };
        if unchanged {
            return true;
        }
        if let Some((core, nav, intent, controls, ranged)) = self.entities.query_one_mut::<(
            &mut MobCore,
            &mut MobNavigation,
            &mut MoveIntent,
            Option<&mut MobControls>,
            Option<&mut SkeletonRangedState>,
        )>(id)
            && (core.mob_kind.is_abstract_skeleton()
                || core.mob_kind.is_zombie_family()
                || core.mob_kind == MobKind::Illusioner)
        {
            // reassessWeaponGoal removes the old registration immediately, stopping it once
            // and clearing residual navigation/controller/ranged input.
            let defs = mob_goal_definitions(core.mob_kind);
            let mut stopped = false;
            core.goal_selector.remove_matching(
                defs,
                |d| {
                    matches!(
                        d.goal,
                        MobGoal::MeleeChase
                            | MobGoal::RangedBow
                            | MobGoal::SpearUse
                            | MobGoal::DrownedTridentAttack
                    )
                },
                |_| stopped = true,
            );
            if stopped {
                nav.stop();
                *intent = MoveIntent::default();
                if let Some(controls) = controls {
                    controls.reset_inputs();
                }
                core.aggressive = false;
                core.attack_goal_ticks = 0;
                if let Some(r) = ranged {
                    r.reset_bow();
                }
            }
        }
        if let Some(z) = self
            .entities
            .query_one_mut::<&mut crate::entity::components::ZombieGoals>(id)
        {
            z.spear = Default::default();
        }
        if needs_insert {
            self.entities.insert_one(
                id,
                HandEquipment {
                    main_hand: stack.clone(),
                    off_hand: ItemStack::empty(),
                },
            );
        }
        self.broadcast_to_observers(
            &dim,
            id,
            false,
            OutboundPacket::new(
                ids::PLAY_CB_SET_EQUIPMENT,
                encode_set_equipment(id, &[(0, stack)]),
            ),
        );
        true
    }

    fn player_holds_tempt_item(&self, player_id: EntityId, kind: MobKind, goal: MobGoal) -> bool {
        self.with_player(player_id, |player| {
            let regs = GameRegistries::global();
            [
                player.inventory.held_item(),
                player.inventory.get(crate::entity::OFFHAND_SLOT),
            ]
            .into_iter()
            .any(|held| {
                !held.is_empty()
                    && regs.items.get_key_by_id(held.item_id).is_some_and(|name| {
                        if goal == MobGoal::Beg
                            && name.namespace() == "minecraft"
                            && name.path() == "bone"
                        {
                            true
                        } else if goal == MobGoal::TemptStick {
                            name.namespace() == "minecraft" && name.path() == "carrot_on_a_stick"
                        } else {
                            (kind == STRIDER
                                && name.namespace() == "minecraft"
                                && name.path() == "warped_fungus_on_a_stick")
                                || (kind == BEE
                                    && crate::core::TagRegistry::global()
                                        .has_item_tag("minecraft:bee_food", &name.to_string()))
                                || kind.tempt_item_names().contains(&name.to_string().as_str())
                        }
                    })
            })
        })
        .unwrap_or(false)
    }

    fn fox_alerted(&self, dim: &str, pos: Vec3, trusted: &[Option<Uuid>; 2]) -> bool {
        self.entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &LivingStats,
                Option<&PlayerState>,
                Option<&Tameable>,
                Option<&FoxState>,
            )>()
            .iter()
            .any(|(ident, tf, living, player, tame, fox)| {
                if fox.is_some()
                    || living.dead
                    || ident.dimension != dim
                    || (tf.position.y - pos.y).abs() > 6.7
                    || pos.distance_squared(tf.position) > 144.
                {
                    return false;
                }
                if let Some(p) = player {
                    return !matches!(p.game_mode, GameMode::Creative | GameMode::Spectator)
                        && !p.sneaking
                        && p.sleeping_pos.is_none()
                        && !trusted.contains(&Some(ident.uuid));
                }
                if let Some(tame) = tame {
                    return tame.owner_uuid.is_none();
                }
                ident.kind == EntityKind::Mob && !trusted.contains(&Some(ident.uuid))
            })
    }
    fn breeding_partner(
        &self,
        id: EntityId,
        kind: MobKind,
        dim: &str,
        pos: Vec3,
    ) -> Option<(EntityId, Vec3)> {
        let age = self.entities.get_comp::<Ageable>(id)?;
        use crate::entity::ai::{DONKEY, HORSE, MULE, SKELETON_HORSE, ZOMBIE_HORSE};
        let compatible = |other: MobKind| {
            kind == other
                || (kind.is_llama() && other.is_llama())
                || matches!((kind, other), (HORSE, DONKEY) | (DONKEY, HORSE))
        };
        let ready = |id| {
            !kind.is_equine()
                || (self
                    .entities
                    .get_comp::<EquineState>(id)
                    .is_some_and(|h| h.tamed)
                    && self
                        .entities
                        .get_comp::<LivingStats>(id)
                        .is_some_and(|l| l.health >= l.max_health)
                    && self
                        .entities
                        .get_comp::<MobMount>(id)
                        .is_none_or(|m| m.passenger_id.is_none() && m.vehicle_id.is_none()))
        };
        if matches!(kind, MULE | ZOMBIE_HORSE | SKELETON_HORSE) || !ready(id) {
            return None;
        }
        if mob_has_tameable(kind) && self.mob_owner_uuid(id).flatten().is_none() {
            return None;
        }
        if age.love_ticks == 0 || age.is_baby || age.age_ticks != 0 {
            return None;
        }
        let valid =
            |ident: &EntityIdentity, other: &Ageable, living: &LivingStats, core: &MobCore| {
                ident.id != id
                    && ready(ident.id)
                    && (!mob_has_tameable(kind)
                        || (self.mob_owner_uuid(ident.id).flatten().is_some()
                            && self.mob_is_sitting(ident.id) != Some(true)))
                    && ident.dimension == dim
                    && !other.is_baby
                    && other.age_ticks == 0
                    && available_mate(
                        !living.dead,
                        other.love_ticks > 0,
                        core.goal_selector
                            .is_running_in(mob_goal_definitions(core.mob_kind), MobGoal::Panic),
                    )
            };
        // A running BreedGoal keeps its original mate even if another gets closer.
        if let Some(partner) = age.breed_partner {
            let mut query = self.entities.query_one::<(
                &EntityIdentity,
                &Transform,
                &Ageable,
                &LivingStats,
                &MobCore,
            )>(partner);
            let (ident, tf, other, living, core) = query.get().ok()?;
            return (compatible(core.mob_kind) && valid(ident, other, living, core))
                .then_some((partner, tf.position));
        }
        self.entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Ageable,
                &LivingStats,
                &MobCore,
            )>()
            .iter()
            .filter(|(ident, tf, other, living, core)| {
                compatible(core.mob_kind)
                    && valid(ident, other, living, core)
                    && pos.distance_squared(tf.position) <= 64.0
            })
            .map(|(ident, tf, _, _, _)| (ident.id, tf.position))
            .min_by(|a, b| {
                pos.distance_squared(a.1)
                    .total_cmp(&pos.distance_squared(b.1))
                    .then(a.0.cmp(&b.0))
            })
    }

    /// Dynamically removes all registrations of `goal` on `id` (`GoalSelector.removeGoal`),
    /// stopping any running registration once and clearing residual navigation/movement state.
    pub(super) fn remove_mob_goal_internal(&mut self, id: EntityId, goal: MobGoal) -> bool {
        let Some((dim, kind)) = self
            .entities
            .query_one::<(&EntityIdentity, &MobCore)>(id)
            .get()
            .ok()
            .map(|(ident, core)| (ident.dimension.clone(), core.mob_kind))
        else {
            return false;
        };
        let defs = mob_goal_definitions(kind);
        let mut mask = 0u32;
        for def in defs {
            if def.goal == goal {
                mask |= 1u32 << def.slot;
            }
        }
        if mask == 0 {
            return false;
        }
        if goal == MobGoal::FollowFlockLeader {
            self.leave_school(id);
        }
        let mut meta_updates: Vec<(u8, EntityDataValue)> = Vec::new();
        if let Some((core, nav, intent, controls, age, ranged, creeper)) =
            self.entities.query_one_mut::<(
                &mut MobCore,
                &mut MobNavigation,
                &mut MoveIntent,
                Option<&mut MobControls>,
                Option<&mut Ageable>,
                Option<&mut SkeletonRangedState>,
                Option<&mut CreeperState>,
            )>(id)
        {
            nav.removed_goal_slots |= mask;
            let mut stopped_any = false;
            let mut stopped_breed = false;
            let mut stopped_ranged = false;
            let mut stopped_swell = false;
            let mut stopped_combat = false;
            let mut tempt_stopped = [false; 2];
            core.goal_selector.remove_matching(
                defs,
                |d| d.goal == goal,
                |d| {
                    stopped_any = true;
                    if let Some(slot) = d.goal.tempt_slot() {
                        tempt_stopped[slot] = true;
                    }
                    match d.goal {
                        MobGoal::Breed => stopped_breed = true,
                        MobGoal::RangedBow => {
                            stopped_ranged = true;
                            stopped_combat = true;
                        }
                        MobGoal::MeleeChase | MobGoal::SpearUse => stopped_combat = true,
                        MobGoal::CreeperSwell => stopped_swell = true,
                        _ => {}
                    }
                },
            );
            if stopped_any
                && matches!(
                    goal,
                    MobGoal::LookAtGuardian
                        | MobGoal::LookAtStrider
                        | MobGoal::Beg
                        | MobGoal::LookAtPlayer
                        | MobGoal::RandomLookAround
                )
            {
                // RandomLookAround locks MOVE but never issues a path.
                if let Some(mut look) = self
                    .entities
                    .get_comp_mut::<crate::entity::components::IdleLook>(id)
                {
                    look.look_player = None;
                    look.look_ticks = 0;
                }
            } else if stopped_any && matches!(goal, MobGoal::RestrictSun | MobGoal::BreakDoor) {
                // These goals do not own movement.
            } else if stopped_any && matches!(goal, MobGoal::Float | MobGoal::ClimbPowderSnow) {
                intent.jump = false;
                if let Some(controls) = controls {
                    controls.jump_control.clear();
                }
            } else if stopped_any && goal == MobGoal::FollowParent {
                if let Some(age) = age {
                    age.follow_parent = None;
                }
                if nav.path_speed_modifier.is_some() {
                    nav.stop();
                    if let Some(controls) = controls {
                        controls.move_control.set_wait();
                    }
                }
            } else if stopped_any {
                nav.stop();
                *intent = MoveIntent::default();
                if let Some(controls) = controls {
                    controls.reset_inputs();
                }
                if let Some(age) = age {
                    for (slot, stopped) in tempt_stopped.into_iter().enumerate() {
                        if stopped {
                            age.tempt_cooldowns[slot] = tempt_cooldown();
                        }
                    }
                    if stopped_breed {
                        age.breed_checks = 0;
                        age.breed_partner = None;
                    }
                }
                if stopped_ranged && let Some(r) = ranged {
                    r.reset_bow();
                }
                if stopped_swell && let Some(c) = creeper {
                    c.swell_target = None;
                    if c.swell_dir != -1 {
                        c.swell_dir = -1;
                        meta_updates.push((DATA_CREEPER_SWELL_DIR, EntityDataValue::VarInt(-1)));
                    }
                }
                if stopped_combat {
                    core.attack_goal_ticks = 0;
                    if core.aggressive {
                        core.aggressive = false;
                        meta_updates
                            .push((DATA_MOB_FLAGS, EntityDataValue::Byte(core.synced_flags())));
                    }
                }
            }
        }
        if goal == MobGoal::FoxSleep
            && let Some(fox) = self.entities.query_one_mut::<&mut FoxState>(id)
        {
            fox.flags &= !32;
            fox.last_flags = fox.flags;
            fox.sleep_delay = None;
            meta_updates.push((19, EntityDataValue::Byte(fox.flags)));
        }
        if goal == MobGoal::EatBlock
            && let Some(sheep) = self
                .entities
                .query_one_mut::<&mut crate::entity::SheepState>(id)
        {
            sheep.eat_ticks = 0;
        }
        if let Some(z) = self
            .entities
            .query_one_mut::<&mut crate::entity::components::ZombieGoals>(id)
        {
            match goal {
                MobGoal::BreakDoor => {
                    z.door_ticks = 0;
                    z.door_has_door = false;
                    z.door_swing_ticks = 0;
                    if let Some(p) = z.door.take() {
                        self.broadcast_destruction(&dim, p, id, 255);
                    }
                }
                MobGoal::SpearUse => {
                    z.spear = Default::default();
                }
                MobGoal::MoveThroughVillage => z.home = None,
                MobGoal::AttackTurtleEgg => {
                    z.egg = None;
                    z.egg_try_ticks = 0;
                    z.egg_reached = false;
                    z.egg_ticks = 0;
                    if let Some(mut living) = self.entities.get_comp_mut::<LivingStats>(id) {
                        living.fall_distance = 1.0;
                    }
                }
                _ => {}
            }
        }
        if !meta_updates.is_empty()
            && let Ok(body) = encode_set_entity_data(id, &meta_updates)
        {
            self.broadcast_to_observers(
                &dim,
                id,
                false,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
            );
        }
        true
    }

    fn select_parent(&self, inputs: &ActionGoalInputs<'_>) -> Option<EntityId> {
        let age = self.entities.get_comp::<Ageable>(inputs.mob_id)?;
        if age.age_ticks >= 0 {
            return None;
        }
        if let Some((id, _)) = age.follow_parent {
            let mut q = self
                .entities
                .query_one::<(&EntityIdentity, &Transform, &LivingStats)>(id);
            if let Ok((ident, tf, health)) = q.get()
                && ident.dimension == inputs.dim
                && can_continue_parent(
                    age.age_ticks,
                    !health.dead,
                    tf.position.distance_squared(inputs.pos),
                )
            {
                return Some(id);
            }
        }
        inputs.perception.nearest_parent(
            &self.entities,
            inputs.kind,
            inputs.dim,
            inputs.pos,
            *self.entities.get_comp::<Collider>(inputs.mob_id)?,
        )
    }

    fn turtle_on_land(&self, id: EntityId, dim: &str, pos: Vec3) -> bool {
        self.entities.get_comp::<Collider>(id).is_some_and(|c| {
            !body_fluid(c.bounding_box(pos), |p| self.get_world_block_sync(dim, p)).water()
        })
    }

    fn mob_vehicle_box(&self, mob_id: EntityId) -> Option<crate::core::Aabb> {
        for (ident, mount, tf, collider) in self
            .entities
            .query::<(&EntityIdentity, &MobMount, &Transform, &Collider)>()
            .iter()
        {
            if mount.passenger_id == Some(mob_id) && ident.id != mob_id {
                return Some(collider.bounding_box(tf.position));
            }
        }
        None
    }

    fn spider_in_light(&self, dim: &str, eye: Vec3, cache: &mut OwnedChunkReadCache) -> bool {
        let pos = eye.block_pos();
        let sky = cache
            .get_sky_light(pos)
            .saturating_sub(self.sky_darken_for(dim));
        let ambient = self
            .dimensions
            .get(dim)
            .map_or(0., |d| d.dimension_type.ambient_light);
        light_level_magic_value(sky.max(cache.block_light(pos)), ambient) >= 0.5
    }

    fn has_sun_protection(&self, id: EntityId) -> bool {
        self.entities
            .get_comp::<crate::entity::components::HeadEquipment>(id)
            .is_some_and(|h| !h.0.is_empty())
    }

    fn has_fixed_time(&self, dim: &str) -> bool {
        self.dimensions.get(dim).map_or(dim != DIM_OVERWORLD, |d| {
            d.dimension_type.default_clock.is_none()
        })
    }

    fn sky_darken_for(&self, dim: &str) -> u8 {
        if self.has_fixed_time(dim) {
            0
        } else {
            overworld_sky_darken(
                self.day_time,
                self.level_data.raining,
                self.level_data.thundering,
            )
        }
    }

    pub(super) fn is_bright_outside(&self, dim: &str) -> bool {
        !self.has_fixed_time(dim) && self.sky_darken_for(dim) < 4
    }

    fn monsters_burn_in(&self, dim: &str) -> bool {
        !self.has_fixed_time(dim) && monsters_burn_at(self.day_time)
    }

    // Pufferfish.TARGETING_CONDITIONS ignores walls and invisibility.
    fn puffer_threats(
        &self,
        id: EntityId,
        dim: &str,
        bb: crate::core::Aabb,
    ) -> Vec<(EntityId, crate::core::Aabb, bool)> {
        let area = crate::core::Aabb::new(
            bb.min_x - 2.,
            bb.min_y - 2.,
            bb.min_z - 2.,
            bb.max_x + 2.,
            bb.max_y + 2.,
            bb.max_z + 2.,
        );
        let mut nearby = Vec::new();
        for (ident, tf, col, living, player, mob) in self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                &LivingStats,
                Option<&PlayerState>,
                Option<&MobCore>,
            )>()
            .iter()
        {
            if ident.id == id
                || ident.dimension != dim
                || living.dead
                || player.is_some_and(|p| {
                    matches!(p.game_mode, GameMode::Creative | GameMode::Spectator)
                })
            {
                continue;
            }
            let target = col.bounding_box(tf.position);
            if area.intersects(&target)
                && !mob.is_some_and(|m| {
                    crate::core::TagRegistry::global().has_entity_tag(
                        "minecraft:not_scary_for_pufferfish",
                        m.mob_kind.entity_type_name(),
                    )
                })
            {
                nearby.push((ident.id, target, player.is_some()));
            }
        }
        nearby
    }

    fn active_block_goal(&self, id: EntityId) -> Option<BlockPos> {
        self.entities.get_comp::<MobNavigation>(id).and_then(|nav| {
            nav.target_pos
                .filter(|_| !nav.is_done() || nav.delayed_recompute)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn tick_block_path(
        &mut self,
        handle: hecs::Entity,
        goal: BlockPos,
        dim: &str,
        cache: &mut OwnedChunkReadCache,
        scratch: &mut NavEvalScratch,
        full: bool,
        reach: i32,
    ) {
        let key = RequestKey::WalkBlock(goal);
        if !full {
            scratch.path_queue.renew(handle, dim, key);
            return;
        }
        let Some((nav, core, tf, collider, zombie)) = self.entities.query_handle_mut::<(
            &mut MobNavigation,
            &MobCore,
            &Transform,
            &Collider,
            Option<&crate::entity::components::ZombieGoals>,
        )>(handle) else {
            return;
        };
        if nav.target_pos == Some(goal) && !nav.delayed_recompute && !nav.is_done() {
            return;
        }
        if !scratch.path_queue.admit(handle, dim, key) {
            nav.stop();
            nav.target_pos = Some(goal);
            nav.delayed_recompute = true;
            return;
        }
        let water = body_fluid(collider.bounding_box(tf.position), |p| cache.get_block(p)).water();
        let mut cfg = PathEvalConfig::new(
            core.mob_kind,
            *collider,
            tf.position,
            tf.on_ground,
            water,
            core.follow_range,
            3,
            self.dimensions.get(dim).map_or(63, |d| d.sea_level),
            core.goal_selector
                .is_running_in(mob_goal_definitions(core.mob_kind), MobGoal::RestrictSun),
            reach,
        );
        cfg.can_open_doors |= zombie.is_some_and(|z| z.can_break_doors)
            && Self::door_goal_enabled(core.mob_kind, nav);
        let start = self.profile.start_path();
        let path = create_mob_path(cache, cfg, goal, scratch);
        self.profile.end_path(start);
        nav.stop();
        if let Some(path) = path {
            for node in path.nodes.iter().skip(1) {
                nav.path.push(node.pos);
                nav.path_types.push(node.path_type);
            }
            nav.target_pos = Some(path.target);
            nav.path_reached = path.reached;
            nav.last_recompute_tick = self.current_tick;
        }
    }

    fn tick_follow_parent(
        &mut self,
        handle: hecs::Entity,
        parent: EntityId,
        dim: &str,
        cache: &mut OwnedChunkReadCache,
        scratch: &mut NavEvalScratch,
    ) {
        let Some(goal) = self.entities.position(parent).map(|p| p.block_pos()) else {
            return;
        };
        let Some((age, nav, core, tf, collider)) = self.entities.query_handle_mut::<(
            &mut Ageable,
            &mut MobNavigation,
            &MobCore,
            &Transform,
            &Collider,
        )>(handle) else {
            return;
        };
        let Some((_, delay)) = &mut age.follow_parent else {
            return;
        };
        if !parent_path_due(delay) {
            return;
        }
        nav.direct_move = None;
        if nav.target_pos == Some(goal) && !nav.is_done() {
            return;
        }
        if !scratch
            .path_queue
            .admit(handle, dim, RequestKey::FollowParent(parent))
        {
            *delay = 0;
            return;
        }
        let water = body_fluid(collider.bounding_box(tf.position), |p| cache.get_block(p)).water();
        let cfg = PathEvalConfig::new(
            core.mob_kind,
            *collider,
            tf.position,
            tf.on_ground,
            water,
            core.follow_range,
            3,
            self.dimensions.get(dim).map_or(63, |d| d.sea_level),
            false,
            1,
        );
        let start = self.profile.start_path();
        let path = create_mob_path(cache, cfg, goal, scratch);
        self.profile.end_path(start);
        nav.stop();
        if let Some(path) = path {
            for node in path.nodes.iter().skip(1) {
                nav.path.push(node.pos);
                nav.path_types.push(node.path_type);
            }
            nav.target_pos = Some(path.target);
            nav.path_reached = path.reached;
            nav.last_recompute_tick = self.current_tick;
            nav.path_speed_modifier = Some(parent_speed(core.mob_kind) as f32);
        }
    }

    /// Evaluates the mob's complete registered action-goal table in registration order,
    /// handling priority preemption, per-slot cooldowns, and unified stop cleanup.
    fn update_mob_action_goals(
        &self,
        inputs: &ActionGoalInputs<'_>,
        full_ai: bool,
        random: &mut LegacyRandomSource,
        nav_eval: &mut NavEvalScratch,
    ) -> ActionGoalState {
        use std::cell::Cell;
        let id = inputs.mob_id;
        let kind = inputs.kind;
        let removed_slots = self
            .entities
            .get_comp::<MobNavigation>(id)
            .map_or(0, |nav| nav.removed_goal_slots);
        let active_defs = ActiveGoalDefs::for_mob(kind, inputs.holds_bow, removed_slots);
        let definitions = active_defs.as_slice();
        if definitions.is_empty() {
            return ActionGoalState::default();
        }
        if kind == crate::entity::ai::RABBIT
            && let Some(mut rabbit) = self
                .entities
                .get_comp_mut::<crate::entity::components::RabbitState>(id)
            && rabbit.more_carrot_ticks > 0
        {
            rabbit.more_carrot_ticks =
                (rabbit.more_carrot_ticks - random.next_u32_bounded(3) as i32).max(0);
        }
        if kind == crate::entity::ai::POLAR_BEAR
            && let Some(mut bear) = self
                .entities
                .get_comp_mut::<crate::entity::components::PolarBearState>(id)
            && bear.warning_sound_ticks > 0
        {
            bear.warning_sound_ticks -= 1;
        }
        let leader = if full_ai
            && definitions
                .iter()
                .any(|d| d.goal == MobGoal::FollowFlockLeader)
        {
            self.update_school(inputs, random)
        } else {
            None
        };
        let rabbit_evil = kind == crate::entity::ai::RABBIT
            && self
                .entities
                .get_comp::<crate::entity::components::RabbitState>(id)
                .is_some_and(|rabbit| rabbit.variant == 99);
        let parent = if full_ai && definitions.iter().any(|d| d.goal == MobGoal::FollowParent) {
            self.select_parent(inputs)
        } else {
            None
        };
        let pet = mob_has_tameable(kind) && self.mob_owner_uuid(id).flatten().is_some();
        let has_breed = definitions.iter().any(|d| d.goal == MobGoal::Breed);
        let partner = (full_ai && has_breed && !inputs.has_target)
            .then(|| self.breeding_partner(id, kind, inputs.dim, inputs.pos))
            .flatten();
        let rng = std::cell::RefCell::new(random);
        let nav_scratch = std::cell::RefCell::new(nav_eval);
        let range: f64 = if kind == FOX {
            24.
        } else if kind.is_feline() || kind == crate::entity::ai::RABBIT {
            10.
        } else if kind.is_hostile() || matches!(kind, MobKind::Wolf | PARROT | STRIDER) {
            8.
        } else {
            6.
        };
        let eye = inputs.eye;
        let mut idle = self
            .entities
            .get_comp_mut::<crate::entity::components::IdleLook>(id);
        let farm_or_hostile = idle.is_some();
        let mut empty = crate::entity::components::IdleLook::default();
        let look = idle.as_deref_mut().unwrap_or(&mut empty);
        let mut state = ActionGoalState::default();
        let Some(mut core) = self.entities.get_comp_mut::<MobCore>(id) else {
            return ActionGoalState::default();
        };
        let mut age = self.entities.get_comp_mut::<Ageable>(id);
        let previous_parent = age.as_ref().and_then(|a| a.follow_parent).map(|(id, _)| id);
        let cooldown = age
            .as_ref()
            .map_or([0; 2], |age| age.tempt_cooldowns)
            .map(Cell::new);
        let checks = age.as_ref().map_or(0, |age| age.breed_checks);
        let targets = [Cell::new(None), Cell::new(None)];
        let sulfur_items = Cell::new(None);

        if full_ai {
            let disengaged = Cell::new(false);
            let leap_target = Cell::new(None);
            let sf_merge = Cell::new(None);
            let sf_stroll = Cell::new(None);
            let drowned_water = Cell::new(None);
            let drowned_beach = Cell::new(None);
            let watching = Cell::new(look.look_player);
            let remaining = look.look_ticks;
            let stroll = Cell::new(None);
            let shelter = Cell::new(None);
            let escape = Cell::new(None);
            let panic_start = Cell::new(None);
            let break_door = Cell::new(None);
            let turtle_egg = Cell::new(None);
            let village_plan: std::cell::RefCell<Option<(BlockPos, PaperPath)>> =
                std::cell::RefCell::new(None);
            let no_action = core.no_action_ticks;
            let follow_range = core.follow_range;
            let baby = age.as_ref().is_some_and(|a| a.is_baby);
            let evaluate = |def: &GoalDefinition<MobGoal>, running: bool| {
                let goal = def.goal;
                let range = if goal == MobGoal::LookAtGuardian {
                    12.
                } else {
                    range
                };
                if let Some(slot) = goal.tempt_slot() {
                    if (inputs.has_target && !kind.is_feline()) || pet {
                        return false;
                    }
                    if cooldown[slot].get() > 0 {
                        cooldown[slot].set(cooldown[slot].get() - 1);
                        return false;
                    }
                    if running
                        && kind.is_feline()
                        && let Some(mut cat) = self
                            .entities
                            .get_comp_mut::<crate::entity::components::FelineState>(id)
                        && !cat.trusting
                        && !cat
                            .lure
                            .is_some_and(|(p, _)| cat.selected_player == Some(p))
                        && let Some((player, last)) = &mut cat.lure
                    {
                        let Some(now) = self.entity_transform(*player) else {
                            return false;
                        };
                        if inputs.pos.distance_squared(now.position) < 36. {
                            if last.position.distance_squared(now.position) > 0.1_f64.powi(2)
                                || (now.yaw - last.yaw).abs() > 5.
                                || (now.pitch - last.pitch).abs() > 5.
                            {
                                return false;
                            }
                        } else {
                            last.position = now.position;
                        }
                        last.yaw = now.yaw;
                        last.pitch = now.pitch;
                    }
                    let range = if kind == crate::entity::ai::HAPPY_GHAST {
                        16.0
                    } else if goal == MobGoal::SulfurCubeTempt {
                        8.0
                    } else {
                        10.0
                    };
                    let target = inputs.perception.players.get(inputs.dim).and_then(|grid| {
                        grid.nearest_matching(kind, inputs.pos, inputs.pos, range, |player, _| {
                            if kind == crate::entity::ai::HAPPY_GHAST {
                                self.player_holds_happy_ghast_tempt(player, id, baby)
                            } else if goal == MobGoal::SulfurCubeTempt {
                                self.player_holds_sulfur_tempt(player, kind, baby)
                            } else {
                                self.player_holds_tempt_item(player, kind, goal)
                            }
                        })
                    });
                    if kind.is_feline()
                        && let Some(mut cat) = self
                            .entities
                            .get_comp_mut::<crate::entity::components::FelineState>(id)
                        && let Some((pid, _)) = target
                        && (!running || cat.lure.is_none_or(|(old, _)| old != pid))
                    {
                        cat.lure = self.entity_transform(pid).map(|tf| (pid, tf));
                    }
                    if kind == MobKind::Cat
                        && let Some((pid, _)) = target
                        && let Some(mut cat) = self
                            .entities
                            .get_comp_mut::<crate::entity::components::FelineState>(id)
                    {
                        if cat.selected_player.is_none()
                            && rng.borrow_mut().next_u32_bounded(300) == 0
                        {
                            cat.selected_player = Some(pid);
                        } else if rng.borrow_mut().next_u32_bounded(250) == 0 {
                            cat.selected_player = None;
                        }
                    }
                    targets[slot].set(target);
                    return target.is_some();
                }
                match goal {
                    MobGoal::SulfurCubeSearchForItems => {
                        if inputs.has_target || baby {
                            sulfur_items.set(None);
                            return false;
                        }
                        let Some(sulfur) = self.entities.get_comp::<SulfurCubeState>(id) else {
                            sulfur_items.set(None);
                            return false;
                        };
                        if sulfur.pickup_timer > 0 || sulfur.has_body_item() {
                            sulfur_items.set(None);
                            return false;
                        }
                        let collider = self
                            .entities
                            .get_comp::<Collider>(id)
                            .map(|c| *c)
                            .unwrap_or_else(|| Collider::for_mob(kind, baby));
                        let found = self.nearest_sulfur_item(id, inputs.dim, inputs.pos, collider);
                        sulfur_items.set(found);
                        found.is_some()
                    }
                    MobGoal::LookAtGuardian
                    | MobGoal::LookAtStrider
                    | MobGoal::Beg
                    | MobGoal::LookAtPlayer
                        if running =>
                    {
                        if kind == crate::entity::ai::PANDADATA && !self.panda_can_perform(id) {
                            return false;
                        }
                        watching.get().is_some_and(|pid| {
                            if goal == MobGoal::Beg
                                && !self.player_holds_tempt_item(pid, kind, goal)
                            {
                                return false;
                            }
                            let mut q = self
                                .entities
                                .query_one::<(&EntityIdentity, &LivingStats, &Transform)>(pid);
                            q.get().is_ok_and(|(ident, health, tf)| {
                                ident.dimension == inputs.dim
                                    && watch_continues(
                                        remaining,
                                        !health.dead,
                                        tf.position.distance_squared(inputs.pos),
                                        range,
                                    )
                            })
                        })
                    }
                    MobGoal::LookAtGuardian
                    | MobGoal::LookAtStrider
                    | MobGoal::Beg
                    | MobGoal::LookAtPlayer => {
                        if goal == MobGoal::LookAtPlayer
                            && kind == crate::entity::ai::PANDADATA
                            && !self.panda_can_perform(id)
                        {
                            return false;
                        }
                        if goal == MobGoal::LookAtGuardian {
                            if rng.borrow_mut().next_f32() >= 0.01 {
                                return false;
                            }
                            let other=self.entities.query::<(&EntityIdentity,&LivingStats,&Transform,&GuardianState)>().iter().filter_map(|(e,l,t,_)|{
 let dist=t.position.distance_squared(inputs.pos);
 if e.id==id || l.dead || e.dimension!=inputs.dim || dist>=144. {return None;}
 let p=Vec3::new(t.position.x,t.position.y+self.entities.get_comp::<Collider>(e.id)?.height*0.5,t.position.z);
 BlockCollisionTable::global().clear_ray(eye,p,|b|self.get_world_block_sync(inputs.dim,b)).then_some((e.id,dist))
 }).min_by(|a,b|a.1.total_cmp(&b.1));
                            watching.set(other.map(|p| p.0));
                            return other.is_some();
                        }
                        if goal != MobGoal::Beg && !try_look(&mut rng.borrow_mut()) {
                            return false;
                        }
                        if goal == MobGoal::LookAtStrider {
                            let target = self
                                .entities
                                .query::<(
                                    &EntityIdentity,
                                    &LivingStats,
                                    &Transform,
                                    &Collider,
                                    &StriderState,
                                )>()
                                .iter()
                                .filter_map(|(other, stats, tf, col, _)| {
                                    let d = tf.position.distance_squared(inputs.pos);
                                    if other.id == id
                                        || other.dimension != inputs.dim
                                        || stats.dead
                                        || d >= range * range
                                    {
                                        return None;
                                    }
                                    let center = super::strider_ai::eye(tf.position, col);
                                    BlockCollisionTable::global()
                                        .clear_ray(eye, center, |b| {
                                            self.get_world_block_sync(inputs.dim, b)
                                        })
                                        .then_some((other.id, d))
                                })
                                .min_by(|a, b| a.1.total_cmp(&b.1));
                            watching.set(target.map(|p| p.0));
                            return target.is_some();
                        }
                        let rider = self
                            .entities
                            .get_comp::<MobMount>(id)
                            .and_then(|m| m.passenger_id);
                        let player = inputs.perception.players.get(inputs.dim).and_then(|grid| {
                            grid.nearest_matching(kind, inputs.pos, eye, range, |pid, p| {
                                Some(pid) != rider
                                    && BlockCollisionTable::global().clear_ray(
                                        eye,
                                        self.target_eye(pid, p),
                                        |b| self.get_world_block_sync(inputs.dim, b),
                                    )
                            })
                        });
                        let player = player.filter(|(pid, _)| {
                            goal != MobGoal::Beg || self.player_holds_tempt_item(*pid, kind, goal)
                        });
                        watching.set(player.map(|(id, _)| id));
                        player.is_some()
                    }
                    MobGoal::RandomLookAround => {
                        if running {
                            turn_continues(remaining)
                        } else {
                            try_look(&mut rng.borrow_mut())
                        }
                    }
                    MobGoal::EatBlock => {
                        if running {
                            self.entities
                                .get_comp::<crate::entity::SheepState>(id)
                                .is_some_and(|s| s.eat_ticks > 0)
                        } else {
                            try_graze(&mut rng.borrow_mut(), baby)
                                && self
                                    .sheep_food(inputs.dim, inputs.pos.block_pos())
                                    .is_some()
                        }
                    }
                    MobGoal::BreakDoor => {
                        if running {
                            self.can_continue_break_door(id, inputs.dim, inputs.pos)
                        } else {
                            let found = self.can_use_break_door(id, inputs.dim, inputs.pos);
                            break_door.set(found);
                            found.is_some()
                        }
                    }
                    MobGoal::SpearUse => {
                        inputs.has_target
                            && inputs.zombie.spear.is_some()
                            && (!running || !inputs.zombie.spear_done)
                    }
                    MobGoal::MoveThroughVillage => {
                        let collider = self
                            .entities
                            .get_comp::<Collider>(id)
                            .map(|c| *c)
                            .unwrap_or_else(|| Collider::for_mob(kind, baby));
                        if running {
                            self.can_continue_move_through_village(
                                id,
                                inputs.pos,
                                collider.half_width * 2.0,
                            )
                        } else {
                            let on_ground = self
                                .entities
                                .get_comp::<Transform>(id)
                                .is_some_and(|tf| tf.on_ground);
                            let plan = self.can_use_move_through_village(
                                id,
                                kind,
                                inputs.dim,
                                inputs.pos,
                                collider,
                                on_ground,
                                follow_range,
                                &mut rng.borrow_mut(),
                                *nav_scratch.borrow_mut(),
                            );
                            let ok = plan.is_some();
                            *village_plan.borrow_mut() = plan;
                            ok
                        }
                    }
                    MobGoal::AttackTurtleEgg => {
                        if running {
                            self.can_continue_turtle_egg(id, inputs.dim)
                        } else {
                            let found = self.can_use_turtle_egg(
                                id,
                                inputs.dim,
                                inputs.pos,
                                &mut rng.borrow_mut(),
                            );
                            turtle_egg.set(found);
                            found.is_some()
                        }
                    }
                    MobGoal::RestrictSun => {
                        inputs.bright && navigation_kind(kind) == NavigationKind::Ground
                    }
                    MobGoal::FleeSun => {
                        if running {
                            return look.shelter.is_some() && self.active_block_goal(id).is_some();
                        }
                        if inputs.has_target
                            || !(inputs.bright || (kind == FOX && self.level_data.thundering))
                            || (kind != FOX && !inputs.on_fire)
                            || !inputs.can_see_sky
                        {
                            return false;
                        }
                        let mut cache =
                            OwnedChunkReadCache::new(self.chunks_for_dimension(inputs.dim));
                        let ambient_light = self
                            .dimensions
                            .get(inputs.dim)
                            .map_or(0.0, |d| d.dimension_type.ambient_light);
                        let goal = find_shade(
                            &mut cache,
                            GroundQuery {
                                kind,
                                pos: inputs.pos,
                                day_time: self.day_time,
                                ambient_light,
                            },
                            self.sky_darken_for(inputs.dim),
                            &mut rng.borrow_mut(),
                        );
                        shelter.set(goal);
                        goal.is_some()
                    }
                    MobGoal::AvoidEntity(species) => {
                        if kind == FOX
                            && self
                                .entities
                                .get_comp::<FoxState>(id)
                                .is_some_and(|f| f.flags & 128 != 0)
                        {
                            return false;
                        }
                        if species == AvoidSpecies::Llama && pet {
                            return false;
                        }
                        if species == AvoidSpecies::Monster
                            && !matches!(
                                kind,
                                crate::entity::ai::RABBIT | crate::entity::ai::PANDADATA
                            )
                        {
                            return false;
                        }
                        if kind == crate::entity::ai::RABBIT && rabbit_evil {
                            return false;
                        }
                        if kind == crate::entity::ai::PANDADATA
                            && (!self
                                .entities
                                .get_comp::<crate::entity::components::PandaState>(id)
                                .is_some_and(|p| p.is_worried())
                                || !self.panda_can_perform(id))
                        {
                            return false;
                        }
                        if species == AvoidSpecies::Player
                            && (pet
                                || self
                                    .entities
                                    .get_comp::<crate::entity::components::FelineState>(id)
                                    .is_some_and(|cat| cat.trusting))
                        {
                            return false;
                        }
                        // AvoidEntityGoal checks visibility only on acquisition. Once
                        // started, the path owns MOVE until navigation is finished.
                        if running {
                            return look.escape.is_some() && self.active_block_goal(id).is_some();
                        }
                        let line_of_sight = |pid: EntityId, p: Vec3| {
                            if kind == FOX {
                                if species == AvoidSpecies::Player
                                    && self.entities.player(pid).is_some_and(|player| {
                                        player.sneaking
                                            || self.entities.get_comp::<FoxState>(id).is_some_and(
                                                |f| {
                                                    self.entity_uuid(pid).is_some_and(|uuid| {
                                                        f.trusted.contains(&Some(uuid))
                                                    })
                                                },
                                            )
                                    })
                                {
                                    return false;
                                }
                                if species == AvoidSpecies::Wolf
                                    && self.mob_owner_uuid(pid).flatten().is_some()
                                {
                                    return false;
                                }
                            }
                            BlockCollisionTable::global().clear_ray(
                                eye,
                                self.target_eye(pid, p),
                                |b| self.get_world_block_sync(inputs.dim, b),
                            )
                        };
                        let Some((target, threat)) = (match species {
                            AvoidSpecies::Player | AvoidSpecies::Llama | AvoidSpecies::Monster => {
                                inputs.perception.nearest_threat(
                                    species,
                                    &self.entities,
                                    inputs.dim,
                                    Collider::for_mob(kind, baby).bounding_box(inputs.pos),
                                    inputs.pos,
                                    if species == AvoidSpecies::Llama {
                                        24.
                                    } else if species == AvoidSpecies::Monster {
                                        4.
                                    } else if kind.is_abstract_fish()
                                        || matches!(
                                            kind,
                                            crate::entity::ai::RABBIT
                                                | crate::entity::ai::PANDADATA
                                        )
                                    {
                                        8.
                                    } else {
                                        16.
                                    },
                                    line_of_sight,
                                )
                            }
                            AvoidSpecies::Ocelot => inputs.avoid_ocelot,
                            AvoidSpecies::Cat => inputs.avoid_cat,
                            AvoidSpecies::Armadillo => inputs.avoid_armadillo,
                            AvoidSpecies::PolarBear | AvoidSpecies::Wolf
                                if kind == FOX || kind == crate::entity::ai::RABBIT =>
                            {
                                inputs.perception.nearest_threat(
                                    species,
                                    &self.entities,
                                    inputs.dim,
                                    Collider::for_mob(kind, baby).bounding_box(inputs.pos),
                                    inputs.pos,
                                    if kind == FOX { 8. } else { 10. },
                                    line_of_sight,
                                )
                            }
                            AvoidSpecies::PolarBear => None,
                            AvoidSpecies::Wolf => inputs.avoid_wolf,
                        }) else {
                            return false;
                        };
                        let mut cache =
                            OwnedChunkReadCache::new(self.chunks_for_dimension(inputs.dim));
                        let ambient_light = self
                            .dimensions
                            .get(inputs.dim)
                            .map_or(0.0, |d| d.dimension_type.ambient_light);
                        if kind.is_abstract_fish() {
                            let goal = swim_destination(
                                &mut cache,
                                inputs.pos,
                                &mut rng.borrow_mut(),
                                16,
                                7,
                                Some(threat),
                            );
                            escape.set(goal.map(|p| (target, p)));
                            return goal.is_some();
                        }
                        let Some(goal) = escape_ground(
                            &mut cache,
                            GroundQuery {
                                kind,
                                pos: inputs.pos,
                                day_time: self.day_time,
                                ambient_light,
                            },
                            threat,
                            &mut rng.borrow_mut(),
                            (0., 16.),
                            false,
                        ) else {
                            return false;
                        };
                        if species == AvoidSpecies::Llama
                            && (self
                                .entities
                                .get_comp::<crate::entity::components::LlamaStrength>(target)
                                .is_none_or(|strength| {
                                    u32::from(strength.0) < rng.borrow_mut().next_u32_bounded(5)
                                }))
                        {
                            return false;
                        }
                        escape.set(Some((target, goal)));
                        true
                    }
                    MobGoal::LeapAtTarget => {
                        let grounded = self
                            .entities
                            .get_comp::<Transform>(id)
                            .is_some_and(|t| t.on_ground);
                        if running {
                            return !grounded;
                        }
                        if !grounded || disengaged.get() {
                            return false;
                        }
                        let Some(target) = self
                            .mob_target(id)
                            .flatten()
                            .and_then(|t| self.entities.position(t))
                        else {
                            return false;
                        };
                        if !(4.0..=16.0).contains(&inputs.pos.distance_squared(target))
                            || rng.borrow_mut().next_u32_bounded(reduced_tick_delay(5)) != 0
                        {
                            return false;
                        }
                        leap_target.set(Some(target));
                        true
                    }
                    MobGoal::CubeMobAttack => {
                        let target_ok = self
                            .entities
                            .get_comp::<MobCombatTarget>(id)
                            .and_then(|c| c.target_entity)
                            .is_some_and(|tid| {
                                self.entities
                                    .get_comp::<LivingStats>(tid)
                                    .is_some_and(|l| !l.dead)
                                    && self.mob_can_attack(kind, tid)
                            });
                        let can_wander = self
                            .entities
                            .get_comp::<CubeMobState>(id)
                            .is_none_or(|s| s.can_wander);
                        if !target_ok || !can_wander {
                            return false;
                        }
                        if running {
                            self.entities
                                .get_comp_mut::<CubeMobState>(id)
                                .is_some_and(|mut s| {
                                    s.grow_tired_timer -= 1;
                                    s.grow_tired_timer > 0
                                })
                        } else {
                            true
                        }
                    }
                    MobGoal::CubeMobFloat => {
                        self.entities
                            .get_comp::<CubeMobState>(id)
                            .is_none_or(|s| s.can_wander)
                            && inputs.in_liquid
                    }
                    MobGoal::CubeMobRandomDirection => {
                        let can_wander = self
                            .entities
                            .get_comp::<CubeMobState>(id)
                            .is_none_or(|s| s.can_wander);
                        let no_target = self
                            .entities
                            .get_comp::<MobCombatTarget>(id)
                            .is_none_or(|c| c.target_entity.is_none());
                        no_target && can_wander && (inputs.on_ground || inputs.in_liquid)
                    }
                    MobGoal::CubeMobKeepOnJumping => {
                        let can_wander = self
                            .entities
                            .get_comp::<CubeMobState>(id)
                            .is_none_or(|s| s.can_wander);
                        let is_passenger = self
                            .entities
                            .get_comp::<MobMount>(id)
                            .is_some_and(|m| m.vehicle_id.is_some());
                        !is_passenger && can_wander
                    }
                    MobGoal::Float => {
                        inputs.can_float
                            && (kind != crate::entity::ai::HAPPY_GHAST
                                || !self.happy_ghast_stays_still(id))
                    }
                    MobGoal::ClimbPowderSnow => inputs.can_climb_snow,
                    MobGoal::SilverfishWakeUpFriends => self
                        .entities
                        .get_comp::<SilverfishState>(id)
                        .is_some_and(|s| s.wake_friends_ticks > 0),
                    MobGoal::SilverfishMergeWithStone => {
                        if running {
                            return self.entities.get_comp::<SilverfishState>(id).is_some_and(
                                |s| {
                                    s.merge_pos.is_none()
                                        && s.stroll.is_some()
                                        && (!s.admitted
                                            || self
                                                .entities
                                                .get_comp::<MobNavigation>(id)
                                                .is_some_and(|nav| {
                                                    !nav.is_done() || nav.delayed_recompute
                                                }))
                                },
                            );
                        }
                        if inputs.has_target
                            || self
                                .entities
                                .get_comp::<MobNavigation>(id)
                                .is_some_and(|nav| !nav.is_done())
                        {
                            return false;
                        }
                        let mut cache =
                            OwnedChunkReadCache::new(self.chunks_for_dimension(inputs.dim));
                        if self.level_data.mob_griefing
                            && rng.borrow_mut().next_u32_bounded(reduced_tick_delay(10)) == 0
                        {
                            // Paper `Direction.getRandom(random)` over `Direction.values()`.
                            const DIRS: [(i32, i32, i32); 6] = [
                                (0, -1, 0),
                                (0, 1, 0),
                                (0, 0, -1),
                                (0, 0, 1),
                                (-1, 0, 0),
                                (1, 0, 0),
                            ];
                            let (dx, dy, dz) = DIRS[rng.borrow_mut().next_u32_bounded(6) as usize];
                            let pos = Vec3::new(inputs.pos.x, inputs.pos.y + 0.5, inputs.pos.z)
                                .block_pos()
                                .offset(dx, dy, dz);
                            if cache.is_loaded(pos.chunk_pos())
                                && infested_state_by_host(cache.get_block(pos)).is_some()
                            {
                                sf_merge.set(Some(pos));
                                sf_stroll.set(None);
                                return true;
                            }
                        }
                        if no_action >= 100
                            || rng.borrow_mut().next_u32_bounded(reduced_tick_delay(10)) != 0
                        {
                            return false;
                        }
                        let ambient_light = self
                            .dimensions
                            .get(inputs.dim)
                            .map_or(0.0, |d| d.dimension_type.ambient_light);
                        let goal = random_ground(
                            &mut cache,
                            GroundQuery {
                                kind,
                                pos: inputs.pos,
                                day_time: self.day_time,
                                ambient_light,
                            },
                            &mut rng.borrow_mut(),
                            10,
                            7,
                            false,
                        );
                        sf_merge.set(None);
                        sf_stroll.set(goal);
                        goal.is_some()
                    }
                    MobGoal::DrownedGoToWater => {
                        if running {
                            return self.entities.get_comp::<DrownedState>(id).is_some_and(|d| {
                                d.water_target.is_some()
                                    && (!d.water_admitted
                                        || self.entities.get_comp::<MobNavigation>(id).is_some_and(
                                            |nav| !nav.is_done() || nav.delayed_recompute,
                                        ))
                            });
                        }
                        if !inputs.drowned_bright || inputs.in_water {
                            return false;
                        }
                        let mut cache =
                            OwnedChunkReadCache::new(self.chunks_for_dimension(inputs.dim));
                        let base = inputs.pos.block_pos();
                        let mut found = None;
                        for _ in 0..10 {
                            let dx = rng.borrow_mut().next_u32_bounded(20) as i32 - 10;
                            let dy = 2 - rng.borrow_mut().next_u32_bounded(8) as i32;
                            let dz = rng.borrow_mut().next_u32_bounded(20) as i32 - 10;
                            let p = base.offset(dx, dy, dz);
                            if cache.is_loaded(p.chunk_pos())
                                && crate::entity::physics::is_water(cache.get_block(p))
                            {
                                found = Some(p);
                                break;
                            }
                        }
                        drowned_water.set(found);
                        found.is_some()
                    }
                    MobGoal::DrownedTridentAttack => {
                        if running {
                            inputs.holds_trident
                                && !inputs.is_sitting
                                && (inputs.has_target
                                    || self
                                        .entities
                                        .get_comp::<MobNavigation>(id)
                                        .is_some_and(|nav| !nav.is_done()))
                        } else {
                            inputs.has_target && inputs.holds_trident && !inputs.is_sitting
                        }
                    }
                    MobGoal::DrownedGoToBeach => {
                        let mut cache =
                            OwnedChunkReadCache::new(self.chunks_for_dimension(inputs.dim));
                        if running {
                            return self.entities.get_comp::<DrownedState>(id).is_some_and(|d| {
                                d.beach_try_ticks <= 1200
                                    && d.beach_target
                                        .is_some_and(|p| is_valid_drowned_beach(&mut cache, p))
                            });
                        }
                        if inputs.drowned_bright
                            || !inputs.in_water
                            || inputs.pos.y < f64::from(inputs.sea_level - 3)
                        {
                            return false;
                        }
                        if let Some(mut d) = self.entities.get_comp_mut::<DrownedState>(id)
                            && d.beach_cooldown > 0
                        {
                            d.beach_cooldown -= 1;
                            return false;
                        }
                        let found = find_drowned_beach(&mut cache, inputs.pos.block_pos());
                        if let Some(mut d) = self.entities.get_comp_mut::<DrownedState>(id) {
                            d.beach_cooldown = if found.is_some() {
                                reduced_tick_delay(20) as u16
                            } else {
                                reduced_tick_delay(200 + rng.borrow_mut().next_u32_bounded(200))
                                    as u16
                            };
                        }
                        drowned_beach.set(found);
                        found.is_some()
                    }
                    MobGoal::DrownedSwimUp => {
                        let base_ok = !inputs.drowned_bright
                            && inputs.in_water
                            && inputs.pos.y < f64::from(inputs.sea_level - 2);
                        if running {
                            base_ok
                                && self
                                    .entities
                                    .get_comp::<DrownedState>(id)
                                    .is_some_and(|d| !d.swim_up_stuck)
                        } else {
                            base_ok
                        }
                    }
                    MobGoal::EndermanFreezeWhenLookedAt => inputs.enderman_frozen,
                    MobGoal::EndermanLeaveBlock => {
                        inputs.enderman_carried.is_some()
                            && self.level_data.mob_griefing
                            && rng.borrow_mut().next_u32_bounded(reduced_tick_delay(2000)) == 0
                    }
                    MobGoal::EndermanTakeBlock => {
                        inputs.enderman_carried.is_none()
                            && self.level_data.mob_griefing
                            && rng.borrow_mut().next_u32_bounded(reduced_tick_delay(20)) == 0
                    }
                    MobGoal::FollowParent => {
                        parent.is_some() && (!running || previous_parent == parent)
                    }
                    MobGoal::CreeperSwell => inputs.can_swell,
                    MobGoal::MeleeChase if kind == BEE => {
                        inputs.has_target
                            && self
                                .entities
                                .get_comp::<BeeState>(id)
                                .is_some_and(|b| !b.stung)
                    }
                    MobGoal::MeleeChase if uses_melee_attack_goal(kind) => {
                        if kind == crate::entity::ai::RABBIT && !rabbit_evil {
                            return false;
                        }
                        if kind == crate::entity::ai::PANDADATA && !self.panda_can_perform(id) {
                            return false;
                        }
                        if running {
                            if !inputs.has_target
                                || inputs.is_sitting
                                || (kind == MobKind::Drowned && !inputs.drowned_ok_target)
                            {
                                return false;
                            }
                            if kind == MobKind::Wolf {
                                return true;
                            }
                            if kind.is_spider() {
                                if inputs.spider_in_light
                                    && rng.borrow_mut().next_u32_bounded(100) == 0
                                {
                                    disengaged.set(true);
                                    return false;
                                }
                                // SpiderAttackGoal follows its target even after finishing a path.
                                return true;
                            }
                            let path_initialized = self
                                .entities
                                .get_comp::<MobCombatTarget>(id)
                                .is_some_and(|c| c.melee.path_initialized);
                            if !path_initialized {
                                return true;
                            }
                            return self
                                .entities
                                .get_comp::<MobNavigation>(id)
                                .is_some_and(|nav| !nav.is_done() || nav.delayed_recompute);
                        }
                        if kind == MobKind::Drowned && !inputs.drowned_ok_target {
                            return false;
                        }
                        if let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(id)
                        {
                            if !melee_can_use_cooldown_ready(
                                self.current_tick,
                                combat.melee.last_can_use_check,
                            ) {
                                return false;
                            }
                            combat.melee.last_can_use_check = Some(self.current_tick);
                        }
                        inputs.has_target
                            && !inputs.is_sitting
                            && !disengaged.get()
                            && !(kind.is_spider()
                                && self
                                    .entities
                                    .get_comp::<MobMount>(id)
                                    .is_some_and(|m| m.passenger_id.is_some()))
                    }
                    MobGoal::MeleeChase => {
                        inputs.has_target
                            && !inputs.is_sitting
                            && !(kind == crate::entity::ai::RABBIT && !rabbit_evil)
                            && !(kind == crate::entity::ai::PANDADATA
                                && !self.panda_can_perform(id))
                    }
                    MobGoal::RangedBow => {
                        let holds = !(kind.is_abstract_skeleton() || kind == MobKind::Illusioner)
                            || inputs.holds_bow;
                        if running {
                            holds
                                && !inputs.is_sitting
                                && (inputs.has_target
                                    || self
                                        .entities
                                        .get_comp::<MobNavigation>(id)
                                        .is_some_and(|nav| !nav.is_done()))
                        } else {
                            inputs.has_target && !inputs.is_sitting && holds
                        }
                    }
                    MobGoal::RandomStand => {
                        if running {
                            return false;
                        }
                        let Some(mut h) = self.entities.get_comp_mut::<EquineState>(id) else {
                            return false;
                        };
                        h.next_stand += 1;
                        if h.next_stand > 0
                            && rng.borrow_mut().next_u32_bounded(1000) < h.next_stand as u32
                        {
                            h.next_stand = -120;
                            if h.standing == 0
                                && inputs.on_ground
                                && rng.borrow_mut().next_u32_bounded(10) == 0
                            {
                                h.standing = 20;
                                return true;
                            }
                        }
                        false
                    }
                    MobGoal::SkeletonTrap => {
                        self.entities
                            .get_comp::<EquineState>(id)
                            .is_some_and(|h| h.trap)
                            && inputs
                                .perception
                                .players
                                .get(inputs.dim)
                                .is_some_and(|grid| {
                                    grid.nearest_attackable_player(
                                        kind,
                                        inputs.pos,
                                        inputs.pos,
                                        10.,
                                        |_, _, _| true,
                                    )
                                    .is_some()
                                })
                    }
                    MobGoal::Caravan => self
                        .caravan_head(id, inputs.dim, inputs.pos, running)
                        .is_some(),
                    MobGoal::LlamaSpit => inputs.has_target,
                    MobGoal::TraderPanic | MobGoal::Panic | MobGoal::RunWild => {
                        let wild = goal == MobGoal::RunWild;
                        if wild
                            && (!self
                                .entities
                                .get_comp::<MobMount>(id)
                                .is_some_and(|m| m.passenger_id.is_some())
                                || self
                                    .entities
                                    .get_comp::<EquineState>(id)
                                    .is_none_or(|h| h.tamed))
                        {
                            return false;
                        }
                        if running {
                            return self.active_block_goal(id).is_some();
                        }
                        if kind.is_abstract_fish() {
                            if !self
                                .entities
                                .get_comp::<crate::entity::aquatic::AquaticMob>(id)
                                .is_some_and(|fish| {
                                    panic_recent(fish.panic_damage_tick, self.current_tick)
                                })
                            {
                                return false;
                            }
                            let mut cache =
                                OwnedChunkReadCache::new(self.chunks_for_dimension(inputs.dim));
                            let goal = swim_destination(
                                &mut cache,
                                inputs.pos,
                                &mut rng.borrow_mut(),
                                5,
                                4,
                                None,
                            );
                            panic_start.set(goal);
                            return goal.is_some();
                        }
                        if !wild
                            && !age.as_ref().is_some_and(|age| {
                                age.panic_ticks > 0
                                    || panic_recent(age.panic_damage_tick, self.current_tick)
                            })
                        {
                            return false;
                        }
                        let mut cache =
                            OwnedChunkReadCache::new(self.chunks_for_dimension(inputs.dim));
                        let origin = inputs.pos.block_pos();
                        let water = if kind == TURTLE {
                            panic_water_range(origin, 7, |p| {
                                cache.is_loaded(p.chunk_pos())
                                    && crate::entity::physics::is_water(cache.get_block(p))
                            })
                        } else if self
                            .entities
                            .get_comp::<LivingStats>(id)
                            .is_some_and(|s| s.fire_ticks > 0)
                            && BlockCollisionTable::global()
                                .boxes(cache.get_block(origin))
                                .is_empty()
                        {
                            panic_water(origin, |p| {
                                cache.is_loaded(p.chunk_pos())
                                    && crate::entity::physics::is_water(cache.get_block(p))
                            })
                        } else {
                            None
                        };
                        let ambient_light = self
                            .dimensions
                            .get(inputs.dim)
                            .map_or(0.0, |d| d.dimension_type.ambient_light);
                        let goal = water.or_else(|| {
                            random_ground(
                                &mut cache,
                                GroundQuery {
                                    kind,
                                    pos: inputs.pos,
                                    day_time: self.day_time,
                                    ambient_light,
                                },
                                &mut rng.borrow_mut(),
                                5,
                                4,
                                false,
                            )
                        });
                        panic_start.set(goal);
                        goal.is_some()
                    }
                    MobGoal::Breed => {
                        if kind == crate::entity::ai::PANDADATA && partner.is_some() {
                            let unhappy = self
                                .entities
                                .get_comp::<crate::entity::components::PandaState>(id)
                                .is_none_or(|p| p.unhappy_counter > 0);
                            if unhappy {
                                return false;
                            }
                            if !self.panda_bamboo_nearby(inputs.dim, inputs.pos.block_pos()) {
                                let now = self.current_tick;
                                if let Some(mut panda) =
                                    self.entities
                                        .get_comp_mut::<crate::entity::components::PandaState>(id)
                                    && panda.unhappy_cooldown <= now
                                {
                                    panda.unhappy_counter = 32;
                                    panda.unhappy_cooldown = now + 600;
                                }
                                return false;
                            }
                        }
                        !inputs.has_target && partner.is_some() && (!running || checks < 60)
                    }
                    MobGoal::PandaSit => {
                        if kind != crate::entity::ai::PANDADATA {
                            return false;
                        }
                        let Some(panda) = self
                            .entities
                            .get_comp::<crate::entity::components::PandaState>(id)
                        else {
                            return false;
                        };
                        if running {
                            return panda.is_sitting() || panda.is_eating();
                        }
                        !baby
                            && !inputs.in_water
                            && self.panda_can_perform(id)
                            && panda.unhappy_counter <= 0
                            && self
                                .entities
                                .get_comp::<HandEquipment>(id)
                                .is_some_and(|h| !h.main_hand.is_empty())
                    }
                    MobGoal::PandaLieOnBack => {
                        if kind != crate::entity::ai::PANDADATA {
                            return false;
                        }
                        if running {
                            return self
                                .entities
                                .get_comp::<crate::entity::components::PandaState>(id)
                                .is_some_and(|p| p.is_on_back());
                        }
                        self.entities
                            .get_comp::<crate::entity::components::PandaState>(id)
                            .is_some_and(|p| p.is_lazy())
                            && self.panda_can_perform(id)
                            && rng.borrow_mut().next_u32_bounded(reduced_tick_delay(400)) == 1
                    }
                    MobGoal::PandaSneeze => {
                        if kind != crate::entity::ai::PANDADATA || running {
                            return false;
                        }
                        let Some(panda) = self
                            .entities
                            .get_comp::<crate::entity::components::PandaState>(id)
                        else {
                            return false;
                        };
                        baby && self.panda_can_perform(id)
                            && ((panda.is_weak()
                                && rng.borrow_mut().next_u32_bounded(reduced_tick_delay(500)) == 1)
                                || rng.borrow_mut().next_u32_bounded(reduced_tick_delay(6000)) == 1)
                    }
                    MobGoal::PandaRoll => {
                        if kind != crate::entity::ai::PANDADATA || running {
                            return false;
                        }
                        let Some(panda) = self
                            .entities
                            .get_comp::<crate::entity::components::PandaState>(id)
                        else {
                            return false;
                        };
                        (baby || panda.is_playful())
                            && inputs.on_ground
                            && self.panda_can_perform(id)
                            && (rng.borrow_mut().next_u32_bounded(reduced_tick_delay(60)) == 1
                                || rng.borrow_mut().next_u32_bounded(reduced_tick_delay(500)) == 1)
                    }
                    MobGoal::SitWhenOrdered => {
                        if running {
                            return inputs.is_sitting;
                        }
                        if !pet || !inputs.on_ground || inputs.in_water {
                            return false;
                        }
                        self.tame_owner(id).is_none_or(|owner| {
                            inputs.is_sitting
                                && !(inputs.owner_distance.is_some_and(|d| d < 144.)
                                    && self.mob_hurt_by_target(owner).flatten().is_some())
                        })
                    }
                    MobGoal::LandOnShoulder => {
                        pet && !inputs.is_sitting && self.parrot_can_land(id)
                    }
                    MobGoal::FollowMob => {
                        !inputs.is_sitting
                            && self.parrot_follow(id, inputs.dim, inputs.pos, running)
                    }
                    MobGoal::CatRelaxOnOwner => {
                        pet && !inputs.is_sitting
                            && self.cat_bed_goal(id, inputs.dim, inputs.pos, running)
                    }
                    MobGoal::CatLieOnBlock | MobGoal::CatSitOnBlock => {
                        pet && !inputs.is_sitting
                            && self.cat_block_goal(
                                id,
                                inputs.dim,
                                inputs.pos,
                                goal,
                                running,
                                &mut rng.borrow_mut(),
                            )
                    }
                    MobGoal::FollowOwner => {
                        !inputs.has_target
                            && !inputs.is_sitting
                            && self.pet_can_follow(id)
                            && inputs.owner_distance.is_some_and(|d| {
                                if running {
                                    d > match kind {
                                        MobKind::Cat => 25.,
                                        PARROT => 1.,
                                        _ => 4.,
                                    }
                                } else {
                                    d >= if kind == PARROT { 25. } else { 100.0 }
                                }
                            })
                    }
                    MobGoal::SquidRandom => true,
                    MobGoal::SquidFlee => {
                        inputs.in_water && self.squid_attacker(id, inputs.pos).is_some()
                    }
                    MobGoal::BreathAir
                    | MobGoal::FindWater
                    | MobGoal::DolphinTreasure
                    | MobGoal::SwimWithPlayer
                    | MobGoal::DolphinJump
                    | MobGoal::DolphinItem
                    | MobGoal::DolphinPlay
                    | MobGoal::FollowBoat
                    | MobGoal::FollowNautilus
                    | MobGoal::AvoidGuardian => {
                        self.dolphin_can_use(inputs, goal, running, &mut rng.borrow_mut())
                    }
                    MobGoal::PufferfishPuff => inputs.puffer_threat,
                    MobGoal::FollowFlockLeader => leader.is_some(),
                    MobGoal::TurtleWater
                    | MobGoal::TurtleLayEgg
                    | MobGoal::TurtleHome
                    | MobGoal::TurtleTravel => self.turtle_goal(
                        inputs,
                        goal,
                        running,
                        baby,
                        age.as_ref().is_some_and(|a| a.love_ticks > 0),
                        &mut rng.borrow_mut(),
                    ),
                    MobGoal::BlazeAttack | MobGoal::GhastShoot | MobGoal::GuardianBeam => {
                        inputs.has_target
                    }
                    MobGoal::GhastLook => true,
                    MobGoal::GhastFloat => {
                        if kind == crate::entity::ai::HAPPY_GHAST {
                            !running
                                && !self.happy_ghast_stays_still(id)
                                && self
                                    .entities
                                    .get_comp::<crate::entity::components::HappyGhastState>(id)
                                    .is_some_and(|g| {
                                        g.destination.is_none_or(|p| {
                                            !(1.0..=3600.0)
                                                .contains(&p.distance_squared(inputs.pos))
                                        })
                                    })
                        } else {
                            !running
                                && self
                                    .entities
                                    .get_comp::<crate::entity::components::FireballState>(id)
                                    .is_some_and(|s| {
                                        s.destination.is_none_or(|p| {
                                            !(1.0..=3600.0)
                                                .contains(&p.distance_squared(inputs.pos))
                                        })
                                    })
                        }
                    }
                    MobGoal::GuardianHome => {
                        if running {
                            return look.stroll.is_some()
                                && (!look.admitted || self.active_block_goal(id).is_some());
                        }
                        let Some((home, radius)) = self
                            .entities
                            .get_comp::<GuardianState>(id)
                            .and_then(|g| g.home)
                            .map(|p| (p, 16))
                            .or_else(|| {
                                self.entities
                                    .get_comp::<crate::entity::components::FireballState>(id)
                                    .and_then(|f| f.home)
                            })
                        else {
                            return false;
                        };
                        let center = Vec3::new(
                            home.x as f64 + 0.5,
                            home.y as f64 + 0.5,
                            home.z as f64 + 0.5,
                        );
                        if inputs.pos.distance_squared(center) < f64::from(radius).powi(2) {
                            return false;
                        }
                        stroll.set(Some(home));
                        true
                    }
                    MobGoal::RandomStroll if kind.is_guardian() => {
                        if running {
                            return look.stroll.is_some()
                                && (!look.admitted || self.active_block_goal(id).is_some());
                        }
                        let Some(mut g) = self.entities.get_comp_mut::<GuardianState>(id) else {
                            return false;
                        };
                        if !g.force_stroll
                            && (no_action >= 100
                                || rng.borrow_mut().next_u32_bounded(reduced_tick_delay(
                                    if kind == MobKind::Guardian { 80 } else { 400 },
                                )) != 0)
                        {
                            return false;
                        }
                        let mut cache =
                            OwnedChunkReadCache::new(self.chunks_for_dimension(inputs.dim));
                        let dest = swim_destination(
                            &mut cache,
                            inputs.pos,
                            &mut rng.borrow_mut(),
                            10,
                            7,
                            None,
                        );
                        if dest.is_some() {
                            g.force_stroll = false;
                        }
                        stroll.set(dest);
                        dest.is_some()
                    }
                    MobGoal::FishSwim => {
                        if !running && leader.is_some() {
                            return false;
                        }
                        if running {
                            return look.stroll.is_some()
                                && (!look.admitted || self.active_block_goal(id).is_some());
                        }
                        if no_action >= 100
                            || rng.borrow_mut().next_u32_bounded(reduced_tick_delay(
                                if kind == DOLPHIN { 10 } else { 40 },
                            )) != 0
                        {
                            return false;
                        }
                        let mut cache =
                            OwnedChunkReadCache::new(self.chunks_for_dimension(inputs.dim));
                        let goal = swim_destination(
                            &mut cache,
                            inputs.pos,
                            &mut rng.borrow_mut(),
                            10,
                            7,
                            None,
                        );
                        stroll.set(goal);
                        goal.is_some()
                    }
                    MobGoal::RandomStroll if farm_or_hostile => {
                        // Controlling passengers already disable MOVE in
                        // refresh_mob_control_flags. A passive rider may stay aboard.
                        if inputs.is_sitting {
                            return false;
                        }
                        if running {
                            return look.stroll.is_some()
                                && (!look.admitted
                                    || self.entities.get_comp::<MobNavigation>(id).is_some_and(
                                        |nav| !nav.is_done() || nav.delayed_recompute,
                                    ));
                        }
                        if kind == TURTLE {
                            if inputs.in_water
                                || no_action >= 100
                                || self
                                    .entities
                                    .get_comp::<crate::entity::aquatic::TurtleState>(id)
                                    .is_some_and(|t| t.egg || t.home_ticks > 0)
                                || rng.borrow_mut().next_u32_bounded(50) != 0
                            {
                                return false;
                            }
                        } else if kind == STRIDER {
                            if no_action >= 100
                                || rng.borrow_mut().next_u32_bounded(reduced_tick_delay(60)) != 0
                            {
                                return false;
                            }
                        } else if !try_stroll(&mut rng.borrow_mut(), no_action) {
                            return false;
                        }
                        let Some(collider) = self.entities.get_comp::<Collider>(id) else {
                            return false;
                        };
                        let mut cache =
                            OwnedChunkReadCache::new(self.chunks_for_dimension(inputs.dim));
                        let body = NavigationBody {
                            kind,
                            collider: *collider,
                        };
                        let water = body_fluid(body.collider.bounding_box(inputs.pos), |p| {
                            cache.get_block(p)
                        })
                        .water();
                        let ambient_light = self
                            .dimensions
                            .get(inputs.dim)
                            .map_or(0.0, |d| d.dimension_type.ambient_light);
                        let goal = if kind == PARROT {
                            self.parrot_wander(inputs.dim, inputs.pos, &mut rng.borrow_mut())
                        } else if matches!(kind, MobKind::Drowned | STRIDER) {
                            random_ground(
                                &mut cache,
                                GroundQuery {
                                    kind,
                                    pos: inputs.pos,
                                    day_time: self.day_time,
                                    ambient_light,
                                },
                                &mut rng.borrow_mut(),
                                10,
                                7,
                                false,
                            )
                        } else {
                            stroll_ground(
                                &mut cache,
                                GroundQuery {
                                    kind,
                                    pos: inputs.pos,
                                    day_time: self.day_time,
                                    ambient_light,
                                },
                                &mut rng.borrow_mut(),
                                water,
                            )
                        };
                        stroll.set(goal);
                        goal.is_some()
                    }
                    MobGoal::PhantomAttackStrategy => inputs.has_target,
                    MobGoal::PhantomSweepAttack => {
                        let mut phantom = self
                            .entities
                            .get_comp::<PhantomState>(id)
                            .map(|p| *p)
                            .unwrap_or_default();
                        if !inputs.has_target || phantom.attack_phase != PhantomAttackPhase::Swoop {
                            return false;
                        }
                        if running {
                            let collider = self
                                .entities
                                .get_comp::<Collider>(id)
                                .map(|c| *c)
                                .unwrap_or_else(|| Collider::for_mob(kind, false));
                            if phantom.sweep_cat_search_tick < self.current_tick {
                                phantom.sweep_cat_search_tick = self.current_tick + 20;
                                phantom.sweep_scared =
                                    self.phantom_cat_near(inputs.dim, inputs.pos, collider);
                            }
                            if let Some(mut current) =
                                self.entities.get_comp_mut::<PhantomState>(id)
                            {
                                current.sweep_cat_search_tick = phantom.sweep_cat_search_tick;
                                current.sweep_scared = phantom.sweep_scared;
                                if phantom.sweep_scared {
                                    current.attack_phase = PhantomAttackPhase::Circle;
                                }
                            }
                            if phantom.sweep_scared {
                                return false;
                            }
                        }
                        true
                    }
                    MobGoal::PhantomCircleAroundAnchor => {
                        !inputs.has_target
                            || self
                                .entities
                                .get_comp::<PhantomState>(id)
                                .is_some_and(|p| p.attack_phase == PhantomAttackPhase::Circle)
                    }
                    MobGoal::EnterHive
                    | MobGoal::LocateHive
                    | MobGoal::ValidateHive
                    | MobGoal::ValidateFlower
                    | MobGoal::Pollinate
                    | MobGoal::GoToHive
                    | MobGoal::GoToFlower
                    | MobGoal::GrowCrop
                    | MobGoal::BeeWander => {
                        self.bee_can_use(inputs, goal, running, &mut rng.borrow_mut())
                    }
                    MobGoal::Faceplant
                    | MobGoal::StalkPrey
                    | MobGoal::FoxPounce
                    | MobGoal::FoxVillage
                    | MobGoal::FoxBerries
                    | MobGoal::FoxItems
                    | MobGoal::Perch => {
                        self.fox_can_use(inputs, goal, running, &mut rng.borrow_mut())
                    }
                    MobGoal::FoxSleep => {
                        let Some(mut fox) = self.entities.get_comp_mut::<FoxState>(id) else {
                            return false;
                        };
                        // Only restore a saved sleeping pose once. A stopped goal can be
                        // reconsidered before the selector runs the stop callback.
                        let restoring = fox.sleep_delay.is_none() && fox.flags & 32 != 0;
                        if inputs.in_liquid || inputs.has_target || self.level_data.thundering {
                            return false;
                        }
                        let snow = fox.in_powder_snow;
                        let delay = fox.sleep_delay.get_or_insert_with(|| {
                            rng.borrow_mut().next_u32_bounded(reduced_tick_delay(140))
                        });
                        if *delay > 0 {
                            *delay -= 1;
                            return !running && restoring;
                        }
                        if !running && restoring {
                            return true;
                        }
                        if !inputs.bright || snow {
                            return false;
                        }
                        let mut cache =
                            OwnedChunkReadCache::new(self.chunks_for_dimension(inputs.dim));
                        let trusted = fox.trusted;
                        drop(fox);
                        let mut top = inputs.pos;
                        top.y += Collider::for_mob(kind, baby).height;
                        let cell = top.block_pos();
                        let light = cache
                            .get_sky_light(cell)
                            .saturating_sub(self.sky_darken_for(inputs.dim))
                            .max(cache.block_light(cell));
                        let ambient = self
                            .dimensions
                            .get(inputs.dim)
                            .map_or(0., |d| d.dimension_type.ambient_light);
                        !super::navigation::can_see_sky(&mut cache, cell)
                            && walk_target_value(
                                FOX,
                                cache.get_block(cell.offset(0, -1, 0)),
                                light,
                                ambient,
                            ) >= 0.
                            && !self.fox_alerted(inputs.dim, inputs.pos, &trusted)
                    }
                    MobGoal::GoToLava => {
                        let Some(mut state) = self.entities.get_comp_mut::<StriderState>(id) else {
                            return false;
                        };
                        let bounds = Collider::for_mob(kind, baby).bounding_box(inputs.pos);
                        if matches!(
                            body_fluid(bounds, |p| self.get_world_block_sync(inputs.dim, p)),
                            Fluid::Lava(_)
                        ) {
                            return false;
                        }
                        if !running && state.search_delay > 0 {
                            state.search_delay -= 1;
                            return false;
                        }
                        let valid = |p: BlockPos| {
                            BlockPathTypeTable::global()
                                .type_id(self.get_world_block_sync(inputs.dim, p))
                                == path_type::LAVA
                                && !crate::world::BlockLightTable::global().has_collision(
                                    self.get_world_block_sync(inputs.dim, p.offset(0, 1, 0)),
                                )
                        };
                        if running {
                            return state.target.is_some_and(valid);
                        }
                        state.search_delay =
                            reduced_tick_delay(200 + rng.borrow_mut().next_u32_bounded(200));
                        state.travel_ticks = 0;
                        state.target = super::zombie_ai::move_to_block_find_nearest(
                            inputs.pos.block_pos(),
                            8,
                            2,
                            0,
                            valid,
                        );
                        state.target.is_some()
                    }
                    MobGoal::RaidGarden => {
                        if kind != crate::entity::ai::RABBIT {
                            return false;
                        }
                        if running {
                            return self
                                .entities
                                .get_comp::<crate::entity::components::RabbitState>(id)
                                .is_some_and(|r| {
                                    r.can_raid
                                        && r.raid_block.is_some()
                                        && r.raid_try_ticks >= -r.raid_max_stay_ticks
                                        && r.raid_try_ticks <= 1200
                                        && self.rabbit_raid_block_valid(
                                            inputs.dim,
                                            r.raid_block.unwrap(),
                                        )
                                });
                        }
                        let Some(mut r) = self
                            .entities
                            .get_comp_mut::<crate::entity::components::RabbitState>(id)
                        else {
                            return false;
                        };
                        if r.raid_next_start_tick > 0 {
                            r.raid_next_start_tick -= 1;
                            return false;
                        }
                        if !self.level_data.mob_griefing {
                            return false;
                        }
                        r.can_raid = false;
                        r.wants_to_raid = r.more_carrot_ticks <= 0;
                        let wants = r.wants_to_raid;
                        r.raid_next_start_tick =
                            super::zombie_ai::remove_block_miss_delay(&mut rng.borrow_mut());
                        if wants
                            && let Some(found) =
                                self.find_rabbit_raid_block(inputs.dim, inputs.pos.block_pos())
                        {
                            r.can_raid = true;
                            r.raid_block = Some(found);
                        }
                        r.can_raid
                    }
                    MobGoal::RandomStroll => {
                        !inputs.is_sitting
                            && (!running || kind != MobKind::Witch || !inputs.has_target)
                    }
                    MobGoal::EndermanAnger | MobGoal::NetherMob => false,
                    MobGoal::TemptStick | MobGoal::TemptFood | MobGoal::SulfurCubeTempt => {
                        unreachable!()
                    }
                }
            };
            let all_defs = mob_goal_definitions(kind);
            let mut stopped_breed = false;
            let mut started_breed = false;
            let mut stopped_ranged = false;
            let mut started_melee = false;
            let mut stopped_melee = false;
            let changes = core.goal_selector.update_traced(
                definitions,
                |d| evaluate(d, false),
                |d| evaluate(d, true),
                |slot, started| {
                    let Some(goal) = all_defs.iter().find(|d| d.slot == slot).map(|d| d.goal)
                    else {
                        return;
                    };
                    if !started {
                        if let Some(tempt_slot) = goal.tempt_slot() {
                            cooldown[tempt_slot].set(tempt_cooldown());
                        }
                        match goal {
                            MobGoal::Breed => stopped_breed = true,
                            MobGoal::RangedBow => stopped_ranged = true,
                            MobGoal::MeleeChase => stopped_melee = true,
                            _ => {}
                        }
                    } else if goal == MobGoal::Breed {
                        started_breed = true;
                    } else if goal == MobGoal::MeleeChase {
                        started_melee = true;
                    }
                },
            );
            if disengaged.get() {
                // Paper `SpiderAttackGoal.canContinueToUse()` calls `mob.setTarget(null)` only:
                // `SpiderTargetGoal` (`targetMob == null`) stops on the next target-selector tick,
                // while `HurtByTargetGoal` restores its latched `targetMob` if still valid.
                state.dropped_target = true;
                if let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(id) {
                    combat.target_entity = None;
                }
            }
            if started_melee && uses_melee_attack_goal(kind) {
                core.attack_cooldown = 0;
                core.attack_goal_ticks = 0;
                if let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(id) {
                    combat.melee.repath_ticks = 0;
                    combat.melee.path_initialized = false;
                }
            }
            if stopped_melee && uses_melee_attack_goal(kind) {
                core.attack_goal_ticks = 0;
                if let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(id) {
                    combat.melee.path_initialized = false;
                }
            }
            if changes.stopped.iter().any(|slot| {
                definitions
                    .iter()
                    .any(|d| d.slot == *slot && matches!(d.goal, MobGoal::AvoidEntity(_)))
            }) {
                look.escape = None;
            }
            let mut rng_guard = rng.borrow_mut();
            let rng = &mut **rng_guard;
            for d in definitions {
                let started = changes.started.contains(&d.slot);
                if !started && !changes.stopped.contains(&d.slot) {
                    continue;
                }
                if started
                    && kind == FOX
                    && matches!(
                        d.goal,
                        MobGoal::Float
                            | MobGoal::Breed
                            | MobGoal::FollowParent
                            | MobGoal::Panic
                            | MobGoal::AvoidEntity(_)
                    )
                {
                    if let Some(mut fox) = self.entities.get_comp_mut::<FoxState>(id) {
                        fox.flags = 0;
                    }
                    if d.goal == MobGoal::Breed
                        && let Some((other, _)) = partner
                        && let Some(mut fox) = self.entities.get_comp_mut::<FoxState>(other)
                    {
                        fox.flags = 0;
                    }
                }
                match d.goal {
                    MobGoal::SwimWithPlayer | MobGoal::DolphinJump => {
                        if let Some(mut dolphin) = self
                            .entities
                            .get_comp_mut::<crate::entity::aquatic::DolphinState>(id)
                        {
                            if d.goal == MobGoal::DolphinJump {
                                dolphin.launch = started;
                            } else {
                                dolphin.grant_grace = started;
                            }
                        }
                    }
                    MobGoal::FoxSleep => {
                        if let Some(mut fox) = self.entities.get_comp_mut::<FoxState>(id) {
                            fox.flags = if started { 32 } else { 0 };
                            if !started {
                                fox.sleep_delay = None;
                            }
                        }
                        if started
                            && let Some(mut nav) = self.entities.get_comp_mut::<MobNavigation>(id)
                        {
                            nav.stop();
                        }
                    }
                    MobGoal::GoToLava if !started => {
                        if let Some(mut s) = self.entities.get_comp_mut::<StriderState>(id) {
                            s.target = None;
                        }
                        if let Some(mut nav) = self.entities.get_comp_mut::<MobNavigation>(id) {
                            nav.stop();
                        }
                    }
                    MobGoal::RaidGarden if !started => {
                        if let Some(mut r) = self
                            .entities
                            .get_comp_mut::<crate::entity::components::RabbitState>(id)
                        {
                            r.raid_block = None;
                            r.raid_reached = false;
                        }
                    }
                    MobGoal::CubeMobAttack => {
                        if started {
                            if let Some(mut cube) = self.entities.get_comp_mut::<CubeMobState>(id) {
                                cube.grow_tired_timer = reduced_tick_delay(300) as i32;
                            }
                        } else if changes.stopped.contains(&d.slot) {
                            if let Some(mut cube) = self.entities.get_comp_mut::<CubeMobState>(id) {
                                cube.grow_tired_timer = 0;
                            }
                            if let Some(mut combat) =
                                self.entities.get_comp_mut::<MobCombatTarget>(id)
                            {
                                combat.target_entity = None;
                            }
                            state.dropped_target = true;
                        }
                    }
                    MobGoal::LeapAtTarget if started => {
                        if let Some(target) = leap_target.get()
                            && let Some(mut velocity) = self.entities.get_comp_mut::<Velocity>(id)
                        {
                            velocity.0 = leap_velocity(inputs.pos, target, velocity.0);
                            if kind.is_feline() {
                                velocity.0.y = f64::from(0.3_f32);
                            }
                        }
                    }
                    MobGoal::BreakDoor => {
                        if let Some(mut z) = self
                            .entities
                            .get_comp_mut::<crate::entity::components::ZombieGoals>(id)
                        {
                            if started {
                                z.door = break_door.get();
                                z.door_has_door = z.door.is_some();
                                z.door_ticks = 0;
                                z.door_swing_ticks = 0;
                            } else {
                                state.door_stop = z.door.take();
                                z.door_has_door = false;
                                z.door_ticks = 0;
                                z.door_swing_ticks = 0;
                            }
                        }
                    }
                    MobGoal::AttackTurtleEgg => {
                        if let Some(mut z) = self
                            .entities
                            .get_comp_mut::<crate::entity::components::ZombieGoals>(id)
                        {
                            if started {
                                z.egg = turtle_egg.get();
                                z.egg_try_ticks = 0;
                                z.egg_max_stay_ticks =
                                    super::zombie_ai::move_to_block_max_stay(rng);
                                z.egg_reached = false;
                                z.egg_ticks = 0;
                                state.egg_start = z.egg.is_some();
                            } else {
                                z.egg = None;
                                z.egg_try_ticks = 0;
                                z.egg_reached = false;
                                z.egg_ticks = 0;
                                if let Some(mut living) =
                                    self.entities.get_comp_mut::<LivingStats>(id)
                                {
                                    living.fall_distance = 1.0;
                                }
                            }
                        }
                    }
                    MobGoal::MoveThroughVillage => {
                        if started {
                            if let Some((poi_pos, paper_path)) = village_plan.borrow_mut().take() {
                                if let Some(mut z) =
                                    self.entities
                                        .get_comp_mut::<crate::entity::components::ZombieGoals>(id)
                                {
                                    z.home = Some(poi_pos);
                                }
                                if let Some(mut nav) =
                                    self.entities.get_comp_mut::<MobNavigation>(id)
                                {
                                    nav.stop();
                                    let skip_first = usize::from(
                                        paper_path.nodes.len() > 1
                                            || paper_path
                                                .nodes
                                                .first()
                                                .is_some_and(|n| n.pos == inputs.pos.block_pos()),
                                    );
                                    for node in paper_path.nodes.iter().skip(skip_first) {
                                        nav.path.push(node.pos);
                                        nav.path_types.push(node.path_type);
                                    }
                                    nav.target_pos = Some(paper_path.target);
                                    nav.path_reached = paper_path.reached;
                                    nav.last_recompute_tick = self.current_tick;
                                }
                            }
                        } else {
                            self.stop_move_through_village(id, inputs.pos);
                        }
                    }
                    MobGoal::SpearUse => {
                        if let Some(mut z) = self
                            .entities
                            .get_comp_mut::<crate::entity::components::ZombieGoals>(id)
                        {
                            z.spear = Default::default();
                        }
                    }
                    MobGoal::CreeperSwell => {
                        if let Some(mut creeper) = self.entities.get_comp_mut::<CreeperState>(id) {
                            creeper.swell_target = if started {
                                self.mob_target(id).flatten()
                            } else {
                                None
                            };
                        }
                    }
                    MobGoal::PandaSit => {
                        if let Some(mut p) = self
                            .entities
                            .get_comp_mut::<crate::entity::components::PandaState>(id)
                        {
                            p.set_flag(crate::entity::components::PANDA_FLAG_SIT, started);
                            if !started {
                                p.eat_counter = 0;
                            }
                        }
                        if !started
                            && let Some(mut hand) = self.entities.get_comp_mut::<HandEquipment>(id)
                        {
                            hand.main_hand = ItemStack::empty();
                        }
                    }
                    MobGoal::PandaLieOnBack => {
                        if let Some(mut p) = self
                            .entities
                            .get_comp_mut::<crate::entity::components::PandaState>(id)
                        {
                            p.set_flag(crate::entity::components::PANDA_FLAG_ON_BACK, started);
                        }
                    }
                    MobGoal::PandaSneeze if started => {
                        if let Some(mut p) = self
                            .entities
                            .get_comp_mut::<crate::entity::components::PandaState>(id)
                        {
                            p.set_flag(crate::entity::components::PANDA_FLAG_SNEEZE, true);
                            p.sneeze_counter = 0;
                        }
                    }
                    MobGoal::PandaRoll if started => {
                        if let Some(mut p) = self
                            .entities
                            .get_comp_mut::<crate::entity::components::PandaState>(id)
                        {
                            p.set_flag(crate::entity::components::PANDA_FLAG_ROLL, true);
                            p.roll_counter = 0;
                        }
                    }
                    MobGoal::TraderPanic | MobGoal::RunWild | MobGoal::Panic if started => {
                        state.panic_start = panic_start.get()
                    }
                    MobGoal::FleeSun => {
                        look.shelter = if started { shelter.get() } else { None };
                    }
                    MobGoal::AvoidEntity(_) if started => {
                        look.escape = escape.get().map(|(target, goal)| (target, goal, false));
                    }
                    MobGoal::GuardianHome | MobGoal::FishSwim | MobGoal::RandomStroll
                        if farm_or_hostile =>
                    {
                        look.stroll = if started { stroll.get() } else { None };
                        look.admitted = false;
                    }
                    MobGoal::SilverfishMergeWithStone => {
                        if let Some(mut sf) = self.entities.get_comp_mut::<SilverfishState>(id) {
                            if started {
                                sf.merge_pos = sf_merge.get();
                                sf.stroll = sf_stroll.get();
                                sf.admitted = false;
                                state.silverfish_merge = sf.merge_pos;
                            } else {
                                sf.merge_pos = None;
                                sf.stroll = None;
                                sf.admitted = false;
                            }
                        }
                    }
                    MobGoal::DrownedGoToWater => {
                        if let Some(mut d) = self.entities.get_comp_mut::<DrownedState>(id) {
                            if started {
                                d.water_target = drowned_water.get();
                                d.water_admitted = false;
                            } else {
                                d.water_target = None;
                                d.water_admitted = false;
                            }
                        }
                    }
                    MobGoal::DrownedTridentAttack => {
                        if let Some(mut d) = self.entities.get_comp_mut::<DrownedState>(id) {
                            d.trident_attack_time = -1;
                            d.trident_see_time = 0;
                        }
                    }
                    MobGoal::DrownedGoToBeach => {
                        if let Some(mut d) = self.entities.get_comp_mut::<DrownedState>(id) {
                            if started {
                                d.searching_for_land = false;
                                d.beach_target = drowned_beach.get();
                                d.beach_try_ticks = 0;
                            } else {
                                d.beach_target = None;
                                d.beach_try_ticks = 0;
                            }
                        }
                    }
                    MobGoal::DrownedSwimUp => {
                        if let Some(mut d) = self.entities.get_comp_mut::<DrownedState>(id) {
                            d.searching_for_land = started;
                            if started {
                                d.swim_up_stuck = false;
                            }
                        }
                    }
                    MobGoal::LookAtGuardian
                    | MobGoal::LookAtStrider
                    | MobGoal::Beg
                    | MobGoal::LookAtPlayer
                        if started =>
                    {
                        look.look_player = watching.get();
                        look.look_ticks = watch_duration(rng);
                    }
                    MobGoal::LookAtGuardian
                    | MobGoal::LookAtStrider
                    | MobGoal::Beg
                    | MobGoal::LookAtPlayer => look.look_player = None,
                    MobGoal::RandomLookAround if started => {
                        (look.look_angle, look.look_ticks) = turn_duration(rng);
                    }
                    MobGoal::EatBlock => {
                        if let Some(mut sheep) =
                            self.entities.get_comp_mut::<crate::entity::SheepState>(id)
                        {
                            sheep.eat_ticks = if started { grazing_duration() } else { 0 };
                            state.eat_start = started;
                        }
                    }
                    MobGoal::PhantomAttackStrategy => {
                        let target_pos = self
                            .mob_target(id)
                            .flatten()
                            .and_then(|tid| self.entities.position(tid));
                        if let Some(mut phantom) = self.entities.get_comp_mut::<PhantomState>(id) {
                            if started {
                                phantom.attack_phase = PhantomAttackPhase::Circle;
                                phantom.next_sweep_tick = reduced_tick_delay(10) as i32;
                                if let Some(tpos) = target_pos {
                                    phantom.anchor = phantom_anchor_above_target(
                                        phantom.anchor,
                                        tpos,
                                        inputs.sea_level,
                                        rng,
                                    );
                                }
                            } else if let Some(anchor) = phantom.anchor {
                                let y = self
                                    .phantom_motion_blocking_y(inputs.dim, anchor.x, anchor.z)
                                    + 10
                                    + rng.next_u32_bounded(20) as i32;
                                phantom.anchor = Some(BlockPos::new(anchor.x, y, anchor.z));
                            }
                        }
                    }
                    MobGoal::PhantomSweepAttack => {
                        if started {
                            if let Some(mut phantom) =
                                self.entities.get_comp_mut::<PhantomState>(id)
                            {
                                phantom.sweep_scared = false;
                                phantom.sweep_cat_search_tick = 0;
                            }
                        } else {
                            if let Some(mut phantom) =
                                self.entities.get_comp_mut::<PhantomState>(id)
                            {
                                phantom.attack_phase = PhantomAttackPhase::Circle;
                                phantom.sweep_scared = false;
                            }
                            if let Some(mut combat) =
                                self.entities.get_comp_mut::<MobCombatTarget>(id)
                            {
                                combat.target_entity = None;
                            }
                            state.dropped_target = true;
                        }
                    }
                    MobGoal::PhantomCircleAroundAnchor if started => {
                        if let Some(mut phantom) = self.entities.get_comp_mut::<PhantomState>(id) {
                            phantom.circle_distance = 5.0 + rng.next_f32() * 10.0;
                            phantom.circle_height = -4.0 + rng.next_f32() * 9.0;
                            phantom.circle_clockwise = if rng.next(1) != 0 { 1.0 } else { -1.0 };
                            phantom_select_next(&mut phantom, inputs.pos.block_pos());
                        }
                    }
                    _ => {}
                }
            }
            if state.eat_start
                || changes.stopped.iter().any(|&slot| {
                    all_defs.iter().any(|d| {
                        d.slot == slot
                            && (d.flags & GOAL_MOVE != 0 || d.goal == MobGoal::CatRelaxOnOwner)
                            && d.goal != MobGoal::RandomLookAround
                    })
                })
            {
                if let Some(mut nav) = self.entities.get_comp_mut::<MobNavigation>(id) {
                    nav.stop();
                }
                if let Some(mut controls) = self.entities.get_comp_mut::<MobControls>(id) {
                    controls.move_control.set_wait();
                }
            }
            if stopped_ranged
                && let Some(mut ranged) = self.entities.get_comp_mut::<SkeletonRangedState>(id)
            {
                ranged.reset_bow();
            }
            if let Some(age) = age.as_mut() {
                if previous_parent != parent {
                    age.follow_parent = parent.map(|id| (id, 0));
                    if let Some(mut nav) = self.entities.get_comp_mut::<MobNavigation>(id)
                        && (nav.path_speed_modifier.is_some()
                            || (parent.is_some() && nav.direct_move.is_none()))
                    {
                        nav.stop();
                        if let Some(mut controls) = self.entities.get_comp_mut::<MobControls>(id) {
                            controls.move_control.set_wait();
                        }
                    }
                }
                age.tempt_cooldowns = cooldown.map(Cell::into_inner);
                if stopped_breed {
                    age.breed_checks = 0;
                    age.breed_partner = None;
                }
                if started_breed {
                    age.breed_partner = partner.map(|(id, _)| id);
                }
            }
        }

        state.stroll = look.stroll;
        for def in definitions {
            if !core.goal_selector.is_slot_running(def.slot) {
                continue;
            }
            match def.goal {
                MobGoal::FollowFlockLeader if full_ai => {
                    if let Some(target) = leader
                        && let Some(mut school) = self
                            .entities
                            .get_comp_mut::<crate::entity::aquatic::FishSchool>(id)
                    {
                        school.repath = school.repath.saturating_sub(1);
                        if school.repath == 0 {
                            state.school_path = Some(target.block_pos());
                            school.repath = reduced_tick_delay(10) as u8;
                        }
                    }
                }
                MobGoal::RestrictSun => state.restrict_sun = true,
                MobGoal::FleeSun => {
                    state.idle_goal = Some(def.goal);
                    state.shelter = look.shelter;
                }
                MobGoal::LookAtGuardian
                | MobGoal::LookAtStrider
                | MobGoal::Beg
                | MobGoal::LookAtPlayer
                | MobGoal::RandomLookAround
                    if core.goal_selector.should_tick(def, full_ai) =>
                {
                    let target = if matches!(
                        def.goal,
                        MobGoal::LookAtGuardian
                            | MobGoal::LookAtStrider
                            | MobGoal::Beg
                            | MobGoal::LookAtPlayer
                    ) {
                        look.look_player.and_then(|pid| {
                            let p = self.entities.position(pid)?;
                            if def.goal == MobGoal::LookAtGuardian {
                                Some(Vec3::new(
                                    p.x,
                                    p.y + self.entities.get_comp::<Collider>(pid)?.height * 0.5,
                                    p.z,
                                ))
                            } else if def.goal == MobGoal::LookAtStrider {
                                // MobCore is already borrowed by the goal selector for this archetype.
                                let col = self.entities.get_comp::<Collider>(pid)?;
                                Some(super::strider_ai::eye(p, &col))
                            } else {
                                Some(self.target_eye(pid, p))
                            }
                        })
                    } else {
                        Some(turn_target(eye, look.look_angle))
                    };
                    if let Some(pos) = target
                        && let Some(mut controls) = self.entities.get_comp_mut::<MobControls>(id)
                    {
                        controls.look_control.set_look_at_default(pos);
                        look.look_ticks -= 1;
                    }
                }
                MobGoal::EatBlock if full_ai => {
                    if let Some(mut sheep) =
                        self.entities.get_comp_mut::<crate::entity::SheepState>(id)
                    {
                        state.eat_now = grazing_check_due(&mut sheep.eat_ticks);
                    }
                }
                MobGoal::FollowParent => {
                    state.parent = age.as_ref().and_then(|a| a.follow_parent).map(|(id, _)| id)
                }
                MobGoal::RaidGarden if core.goal_selector.should_tick(def, full_ai) => {
                    let mut consume = None;
                    let mut consumed_crop = None;
                    if let Some(mut r) = self
                        .entities
                        .get_comp_mut::<crate::entity::components::RabbitState>(id)
                        && let Some(support) = r.raid_block
                    {
                        if r.raid_max_stay_ticks == 0 {
                            r.raid_try_ticks = 0;
                            r.raid_max_stay_ticks =
                                super::zombie_ai::move_to_block_max_stay(&mut rng.borrow_mut());
                        }
                        let crop = support.offset(0, 1, 0);
                        consumed_crop = Some(crop);
                        let center = Vec3::new(
                            f64::from(support.x) + 0.5,
                            f64::from(support.y) + 1.0,
                            f64::from(support.z) + 0.5,
                        );
                        if inputs.pos.distance_squared(center) > 1.0 {
                            r.raid_reached = false;
                            r.raid_try_ticks += 1;
                        } else {
                            r.raid_reached = true;
                            r.raid_try_ticks -= 1;
                            if r.can_raid {
                                consume = self.rabbit_consume_carrot(inputs.dim, crop);
                                if consume.is_some() {
                                    r.more_carrot_ticks = 40;
                                    r.can_raid = false;
                                    r.raid_next_start_tick = 10;
                                }
                            }
                        }
                        state.raid_target = Some(crop);
                        state.idle_goal = Some(MobGoal::RaidGarden);
                    }
                    if let (Some(new_state), Some(crop)) = (consume, consumed_crop) {
                        state.raid_effect = Some((inputs.dim.to_owned(), crop, new_state));
                    }
                }
                MobGoal::ClimbPowderSnow if core.goal_selector.should_tick(def, full_ai) => {
                    state.climbing_snow = true
                }
                MobGoal::SilverfishWakeUpFriends
                    if core.goal_selector.should_tick(def, full_ai) =>
                {
                    if let Some(mut sf) = self.entities.get_comp_mut::<SilverfishState>(id)
                        && sf.wake_friends_ticks > 0
                    {
                        sf.wake_friends_ticks -= 1;
                        if sf.wake_friends_ticks == 0 {
                            state.silverfish_wake = true;
                        }
                    }
                }
                MobGoal::SilverfishMergeWithStone if state.idle_goal.is_none() => {
                    if let Some(sf) = self.entities.get_comp::<SilverfishState>(id)
                        && sf.merge_pos.is_none()
                        && sf.stroll.is_some()
                    {
                        state.idle_goal = Some(def.goal);
                        state.stroll = sf.stroll;
                    }
                }
                MobGoal::DrownedGoToWater if state.idle_goal.is_none() => {
                    if let Some(d) = self.entities.get_comp::<DrownedState>(id)
                        && d.water_target.is_some()
                    {
                        state.idle_goal = Some(def.goal);
                        state.drowned_water = d.water_target;
                    }
                }
                MobGoal::DrownedGoToBeach if state.idle_goal.is_none() => {
                    if let Some(mut d) = self.entities.get_comp_mut::<DrownedState>(id)
                        && d.beach_target.is_some()
                    {
                        if core.goal_selector.should_tick(def, full_ai) {
                            d.beach_try_ticks = d.beach_try_ticks.saturating_add(1);
                        }
                        state.idle_goal = Some(def.goal);
                        state.drowned_beach = d.beach_target;
                    }
                }
                MobGoal::DrownedSwimUp if core.goal_selector.should_tick(def, full_ai) => {
                    state.drowned_swim_up = true;
                }
                MobGoal::EndermanFreezeWhenLookedAt => {
                    state.enderman_freeze = true;
                }
                MobGoal::EndermanLeaveBlock if core.goal_selector.should_tick(def, full_ai) => {
                    state.enderman_leave_block = true;
                }
                MobGoal::EndermanTakeBlock if core.goal_selector.should_tick(def, full_ai) => {
                    state.enderman_take_block = true;
                }
                MobGoal::CubeMobAttack if core.goal_selector.should_tick(def, full_ai) => {
                    let tid = self
                        .entities
                        .get_comp::<MobCombatTarget>(id)
                        .and_then(|c| c.target_entity);
                    if let Some(tid) = tid
                        && let Some(tpos) = self.entities.position(tid)
                    {
                        let target_eye = self.target_eye(tid, tpos);
                        let size = self.entities.get_comp::<CubeSize>(id).map_or(1, |s| s.0);
                        let aggressive = !core.no_ai
                            && (kind.entity_type_name() == "minecraft:magma_cube" || size > 1);
                        if let Some(mut tf) = self.entities.get_comp_mut::<Transform>(id) {
                            let xd = tpos.x - tf.position.x;
                            let zd = tpos.z - tf.position.z;
                            let yd = target_eye.y - eye.y;
                            let sd = xd.hypot(zd);
                            let y_rot_d = (zd.atan2(xd).to_degrees() as f32) - 90.0;
                            let x_rot_d = -(yd.atan2(sd).to_degrees() as f32);
                            let yaw = crate::entity::ai::rotate_towards(tf.yaw, y_rot_d, 10.0);
                            let pitch = crate::entity::ai::rotate_towards(tf.pitch, x_rot_d, 10.0);
                            if (yaw - tf.yaw).abs() > 0.001 || (pitch - tf.pitch).abs() > 0.001 {
                                tf.dirty = true;
                            }
                            tf.yaw = yaw;
                            tf.pitch = pitch;
                            if let Some(mut cube) = self.entities.get_comp_mut::<CubeMobState>(id) {
                                cube.move_y_rot = yaw;
                                cube.move_aggressive = aggressive;
                            }
                        }
                    }
                }
                MobGoal::CubeMobFloat if core.goal_selector.should_tick(def, full_ai) => {
                    if rng.borrow_mut().next_f32() < 0.8
                        && let Some(mut controls) = self.entities.get_comp_mut::<MobControls>(id)
                    {
                        controls.jump_control.jump();
                    }
                    if let Some(mut cube) = self.entities.get_comp_mut::<CubeMobState>(id) {
                        cube.move_speed_modifier = 1.2;
                        cube.move_operation = true;
                    }
                }
                MobGoal::CubeMobRandomDirection if core.goal_selector.should_tick(def, full_ai) => {
                    let mut r = rng.borrow_mut();
                    if let Some(mut cube) = self.entities.get_comp_mut::<CubeMobState>(id) {
                        cube.next_randomize_time -= 1;
                        if cube.next_randomize_time <= 0 {
                            cube.next_randomize_time =
                                reduced_tick_delay(40 + r.next_u32_bounded(60)) as i32;
                            cube.chosen_degrees = r.next_u32_bounded(360) as f32;
                        }
                        cube.move_y_rot = cube.chosen_degrees;
                        cube.move_aggressive = false;
                    }
                }
                MobGoal::CubeMobKeepOnJumping if core.goal_selector.should_tick(def, full_ai) => {
                    if let Some(mut cube) = self.entities.get_comp_mut::<CubeMobState>(id) {
                        cube.move_speed_modifier = 1.0;
                        cube.move_operation = true;
                    }
                }
                MobGoal::PhantomAttackStrategy if core.goal_selector.should_tick(def, full_ai) => {
                    let target_pos = self
                        .mob_target(id)
                        .flatten()
                        .and_then(|tid| self.entities.position(tid));
                    if let Some(mut phantom) =
                        self.entities.get_comp::<PhantomState>(id).map(|p| *p)
                    {
                        if phantom.attack_phase == PhantomAttackPhase::Circle {
                            phantom.next_sweep_tick -= 1;
                            if phantom.next_sweep_tick <= 0 {
                                phantom.attack_phase = PhantomAttackPhase::Swoop;
                                if let Some(tpos) = target_pos {
                                    phantom.anchor = phantom_anchor_above_target(
                                        phantom.anchor,
                                        tpos,
                                        inputs.sea_level,
                                        &mut rng.borrow_mut(),
                                    );
                                }
                                let ticks = (8 + rng.borrow_mut().next_u32_bounded(4)) * 20;
                                phantom.next_sweep_tick = reduced_tick_delay(ticks) as i32;
                            }
                        }
                        if let Some(mut current) = self.entities.get_comp_mut::<PhantomState>(id) {
                            *current = phantom;
                        }
                    }
                }
                MobGoal::PhantomSweepAttack if core.goal_selector.should_tick(def, full_ai) => {
                    let mut phantom = self
                        .entities
                        .get_comp::<PhantomState>(id)
                        .map(|p| *p)
                        .unwrap_or_default();
                    if let Some(tid) = self
                        .entities
                        .get_comp::<MobCombatTarget>(id)
                        .and_then(|c| c.target_entity)
                        && let (Some(tpos), Some(tcol), Some(pcol)) = (
                            self.entities.position(tid),
                            self.entities.get_comp::<Collider>(tid).map(|c| *c),
                            self.entities.get_comp::<Collider>(id).map(|c| *c),
                        )
                    {
                        phantom.move_target = Vec3::new(tpos.x, tpos.y + tcol.height * 0.5, tpos.z);
                        let pb = pcol.bounding_box(inputs.pos);
                        let tb = tcol.bounding_box(tpos);
                        let inflate = 0.2;
                        let intersects = pb.min_x - inflate < tb.max_x
                            && pb.max_x + inflate > tb.min_x
                            && pb.min_y - inflate < tb.max_y
                            && pb.max_y + inflate > tb.min_y
                            && pb.min_z - inflate < tb.max_z
                            && pb.max_z + inflate > tb.min_z;
                        let horizontal_collision = self
                            .entities
                            .get_comp::<MobNavigation>(id)
                            .is_some_and(|n| n.horizontal_collision);
                        let hurt_recently = self
                            .entities
                            .get_comp::<LivingStats>(id)
                            .is_some_and(|l| l.invulnerable_ticks > 0);
                        if intersects {
                            state.phantom_bite = Some((tid, 6.0 + f32::from(phantom.size)));
                            phantom.attack_phase = PhantomAttackPhase::Circle;
                        } else if horizontal_collision || hurt_recently {
                            phantom.attack_phase = PhantomAttackPhase::Circle;
                        }
                    }
                    if let Some(mut current) = self.entities.get_comp_mut::<PhantomState>(id) {
                        *current = phantom;
                    }
                }
                MobGoal::PhantomCircleAroundAnchor
                    if core.goal_selector.should_tick(def, full_ai) =>
                {
                    let mut phantom = self
                        .entities
                        .get_comp::<PhantomState>(id)
                        .map(|p| *p)
                        .unwrap_or_default();
                    {
                        let mut r = rng.borrow_mut();
                        if r.next_u32_bounded(reduced_tick_delay(350)) == 0 {
                            phantom.circle_height = -4.0 + r.next_f32() * 9.0;
                        }
                        if r.next_u32_bounded(reduced_tick_delay(250)) == 0 {
                            phantom.circle_distance += 1.0;
                            if phantom.circle_distance > 15.0 {
                                phantom.circle_distance = 5.0;
                                phantom.circle_clockwise = -phantom.circle_clockwise;
                            }
                        }
                        if r.next_u32_bounded(reduced_tick_delay(450)) == 0 {
                            phantom.circle_angle = r.next_f32() * std::f32::consts::TAU;
                            phantom_select_next(&mut phantom, inputs.pos.block_pos());
                        }
                    }
                    if phantom.move_target.distance_squared(inputs.pos) < 4.0 {
                        phantom_select_next(&mut phantom, inputs.pos.block_pos());
                    }
                    let feet = inputs.pos.block_pos();
                    let below_air =
                        self.get_world_block_sync(inputs.dim, feet.offset(0, -1, 0)) == 0;
                    let above_air =
                        self.get_world_block_sync(inputs.dim, feet.offset(0, 1, 0)) == 0;
                    if phantom.move_target.y < inputs.pos.y && !below_air {
                        phantom.circle_height = phantom.circle_height.max(1.0);
                        phantom_select_next(&mut phantom, feet);
                    }
                    if phantom.move_target.y > inputs.pos.y && !above_air {
                        phantom.circle_height = phantom.circle_height.min(-1.0);
                        phantom_select_next(&mut phantom, feet);
                    }
                    if let Some(mut current) = self.entities.get_comp_mut::<PhantomState>(id) {
                        *current = phantom;
                    }
                }
                MobGoal::Float if core.goal_selector.should_tick(def, full_ai) => {
                    state.floating = true
                }
                MobGoal::CreeperSwell if core.goal_selector.should_tick(def, full_ai) => {
                    state.creeper_swell = true;
                }
                MobGoal::AvoidEntity(_) => {
                    if core.goal_selector.should_tick(def, full_ai)
                        && let Some((target, _, sprinting)) = &mut look.escape
                    {
                        *sprinting = self
                            .entities
                            .position(*target)
                            .is_some_and(|p| avoid_sprints(inputs.pos.distance_squared(p)));
                    }
                    state.escape = look.escape;
                }
                MobGoal::SpearUse => state.combat_goal = Some(def.goal),
                MobGoal::BlazeAttack
                | MobGoal::MeleeChase
                | MobGoal::RangedBow
                | MobGoal::DrownedTridentAttack
                    if state.combat_goal.is_none()
                        && core.goal_selector.should_tick(def, full_ai) =>
                {
                    state.combat_goal = Some(def.goal);
                }
                MobGoal::TraderPanic
                | MobGoal::RunWild
                | MobGoal::Panic
                | MobGoal::Breed
                | MobGoal::TemptStick
                | MobGoal::TemptFood
                | MobGoal::SulfurCubeTempt
                | MobGoal::SulfurCubeSearchForItems
                | MobGoal::FollowOwner
                | MobGoal::FollowMob
                | MobGoal::GuardianHome
                | MobGoal::FishSwim
                | MobGoal::RandomStroll
                    if state.idle_goal.is_none() =>
                {
                    state.idle_goal = Some(def.goal);
                }
                _ => {}
            }
        }
        if let Some(idle_goal) = state.idle_goal {
            state.idle_target = if idle_goal == MobGoal::Breed {
                partner
            } else if idle_goal == MobGoal::SulfurCubeSearchForItems {
                sulfur_items.get()
            } else {
                idle_goal.tempt_slot().and_then(|slot| targets[slot].get())
            };
        }
        state
    }

    /// Returns whether `player_id` is wearing at least one piece of golden armor (slots 5..=8).
    pub fn player_wearing_gold_armor(&self, player_id: EntityId) -> bool {
        self.with_player(player_id, player_wearing_gold_armor_data)
            .unwrap_or(false)
    }

    /// Triggers an explosion at `center` in `dim_id`: destroys non-blast-resistant blocks in
    /// `radius`, sends `ClientboundSectionBlocksUpdatePacket` (`id = 86`), deals distance-attenuated
    /// explosion damage, and broadcasts `ClientboundExplodePacket` (`id = 36`).
    pub async fn trigger_explosion(
        &mut self,
        dim_id: &str,
        source_id: Option<EntityId>,
        center: Vec3,
        radius: f32,
        break_blocks: bool,
    ) -> usize {
        if radius <= 0. || !radius.is_finite() || !center.length_squared().is_finite() {
            return 0;
        }
        let impulses = self.blast_living(dim_id, source_id, center, radius);
        type SectionUpdates = HashMap<(i32, i32, i32), Vec<(u8, u8, u8, u32)>>;
        let mut destroyed_by_section: SectionUpdates = HashMap::new();
        let mut affected_chunks: HashSet<ChunkPos> = HashSet::new();
        let mut total_destroyed = 0usize;

        let mut chunk_cache = self
            .dimensions
            .get(dim_id)
            .map(|dim| crate::world::TickChunkCache::new(std::sync::Arc::clone(&dim.chunks)));
        if break_blocks && let Some(cache) = chunk_cache.as_mut() {
            let r_i = radius.ceil() as i32;
            let r_sq = f64::from(radius * radius);
            let cpos = center.block_pos();
            for dy in -r_i..=r_i {
                for dz in -r_i..=r_i {
                    for dx in -r_i..=r_i {
                        let d_sq = f64::from(dx * dx + dy * dy + dz * dz);
                        if d_sq > r_sq {
                            continue;
                        }
                        let bp = cpos.offset(dx, dy, dz);
                        let state = cache.get_block(bp);
                        if state == 0 || is_blast_resistant(state) {
                            continue;
                        }
                        if cache.set_block(bp, 0).is_some() {
                            affected_chunks.insert(bp.chunk_pos());
                        }
                        let sec_key = (bp.x >> 4, bp.y >> 4, bp.z >> 4);
                        destroyed_by_section.entry(sec_key).or_default().push((
                            (bp.x & 15) as u8,
                            (bp.y & 15) as u8,
                            (bp.z & 15) as u8,
                            0,
                        ));
                        total_destroyed += 1;
                    }
                }
            }
        }

        // Batch sync destroyed blocks per section (`ClientboundSectionBlocksUpdatePacket` id = 86)
        for ((sx, sy, sz), updates) in destroyed_by_section {
            let body = encode_section_blocks_update(sx, sy, sz, &updates);
            self.broadcast_in_dimension(
                dim_id,
                OutboundPacket::new(ids::PLAY_CB_SECTION_BLOCKS_UPDATE, body),
            );
        }

        // Recompute dual-channel block + sky light around every chunk modified by the explosion
        if !affected_chunks.is_empty()
            && let Some(dim) = self.dimensions.get(dim_id)
        {
            let chunks = std::sync::Arc::clone(&dim.chunks);
            for cpos in affected_chunks {
                for (_lpos, light_body) in chunks.relight_around(cpos).await {
                    self.broadcast_in_dimension(
                        dim_id,
                        OutboundPacket::new(ids::PLAY_CB_LIGHT_UPDATE, light_body),
                    );
                }
            }
        }

        // Broadcast MC 26.3 `ClientboundExplodePacket` (`id = 36`)
        let explosion_particle = GameplayTables::global()
            .particle_type_id("minecraft:explosion_emitter")
            .unwrap_or(29) as i32;
        for (ident, tf, _) in self
            .entities
            .query::<(&EntityIdentity, &Transform, &PlayerState)>()
            .iter()
        {
            if ident.dimension != dim_id || tf.position.distance_squared(center) >= 4096. {
                continue;
            }
            let body = encode_explode(
                center,
                radius,
                total_destroyed as i32,
                impulses.get(&ident.id).copied(),
                explosion_particle,
                "minecraft:entity.generic.explode",
                true,
            );
            self.net
                .send_to(ident.id, OutboundPacket::new(ids::PLAY_CB_EXPLODE, body));
        }
        total_destroyed
    }

    fn cube_attack_sound(&self, source_id: EntityId, target_id: EntityId) {
        let Some(dim) = self
            .entities
            .get_comp::<EntityIdentity>(source_id)
            .map(|i| i.dimension.clone())
        else {
            return;
        };
        let Some(pos) = self.entities.position(target_id) else {
            return;
        };
        if let Some(sound) =
            GameplayTables::global().sound_event_id("minecraft:entity.slime.attack")
        {
            let body = crate::protocol::packets::encode_sound(
                sound,
                0,
                pos,
                1.0,
                1.0,
                self.current_tick as i64,
            );
            self.broadcast_within_range_in_dimension(
                &dim,
                pos,
                -1,
                16.0 * 16.0,
                OutboundPacket::new(ids::PLAY_CB_SOUND, body),
            );
        }
    }

    fn player_holds_sulfur_tempt(
        &self,
        player_id: EntityId,
        _kind: MobKind,
        is_baby: bool,
    ) -> bool {
        self.with_player(player_id, |player| {
            let regs = GameRegistries::global();
            let tag = if is_baby {
                "minecraft:sulfur_cube_food"
            } else {
                "minecraft:sulfur_cube_swallowable"
            };
            [
                player.inventory.held_item(),
                player.inventory.get(crate::entity::OFFHAND_SLOT),
            ]
            .into_iter()
            .any(|held| {
                !held.is_empty()
                    && regs.items.get_key_by_id(held.item_id).is_some_and(|name| {
                        crate::core::TagRegistry::global().has_item_tag(tag, &name.to_string())
                    })
            })
        })
        .unwrap_or(false)
    }

    fn nearest_sulfur_item(
        &self,
        mob_id: EntityId,
        dim: &str,
        pos: Vec3,
        collider: Collider,
    ) -> Option<(EntityId, Vec3)> {
        let mut area = collider.bounding_box(pos);
        area.min_x -= 8.0;
        area.min_y -= 8.0;
        area.min_z -= 8.0;
        area.max_x += 8.0;
        area.max_y += 8.0;
        area.max_z += 8.0;
        let mut best: Option<(f64, EntityId, Vec3)> = None;
        for (ident, tf, col, item) in self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                &crate::entity::ItemEntityData,
            )>()
            .iter()
        {
            if ident.id == mob_id
                || ident.dimension != dim
                || item.pickup_delay_ticks != 0
                || item.stack.is_empty()
                || !SulfurCubeState::is_swallowable(&item.stack)
            {
                continue;
            }
            if !col.bounding_box(tf.position).intersects(&area) {
                continue;
            }
            let d2 = tf.position.distance_squared(pos);
            if best.is_none_or(|(old, _, _)| d2 < old) {
                best = Some((d2, ident.id, tf.position));
            }
        }
        best.map(|(_, id, p)| (id, p))
    }

    /// Paper `SulfurCube.tick`: fuse countdown/explosion, powered priming, and AI timers.
    fn tick_sulfur_pre(
        &mut self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        explosions: &mut Vec<(String, EntityId, Vec3, f32)>,
    ) -> bool {
        let Some(mut state) = self.entities.get_comp_mut::<SulfurCubeState>(id) else {
            return false;
        };
        if state.pickup_timer > 0 {
            state.pickup_timer -= 1;
        }
        if state.push_sound_cooldown > 0 {
            state.push_sound_cooldown -= 1;
        }
        if state.fuse > 0 {
            state.fuse -= 1;
        }
        let can_explode_now = state.explosion.is_some() && state.fuse < 0;
        let (explode_now, power) = if state.explosion.is_some() && state.fuse == 0 {
            (true, state.explosion.map_or(0, |e| e.0))
        } else {
            (false, 0)
        };
        drop(state);
        if explode_now {
            self.entities.despawn(id);
            self.untrack_and_notify_removed(dim, &[id]);
            if self.level_data.tnt_explodes {
                explosions.push((
                    dim.to_owned(),
                    id,
                    Vec3::new(pos.x, pos.y + 0.0625, pos.z),
                    f32::from(power),
                ));
            }
            return true;
        }
        if can_explode_now && self.level_data.tnt_explodes {
            let here = pos.block_pos();
            let mut powered = self.redstone_power_at_sync(dim, here) > 0;
            if !powered {
                for side in [
                    BlockPos::new(1, 0, 0),
                    BlockPos::new(-1, 0, 0),
                    BlockPos::new(0, 1, 0),
                    BlockPos::new(0, -1, 0),
                    BlockPos::new(0, 0, 1),
                    BlockPos::new(0, 0, -1),
                ] {
                    let np = here.offset(side.x, side.y, side.z);
                    if let Some(name) = GameRegistries::global()
                        .block_name_static_from_state(self.get_world_block_sync(dim, np))
                        && matches!(
                            name,
                            "minecraft:redstone_block"
                                | "minecraft:lever"
                                | "minecraft:redstone_torch"
                                | "minecraft:redstone_wall_torch"
                        )
                    {
                        powered = true;
                        break;
                    }
                }
            }
            if powered {
                self.prime_sulfur_cube(id, false);
            }
        }
        false
    }

    /// Paper `Mob.aiStep` looting + `SulfurCube.pickUpItem`.
    fn tick_sulfur_pickup(
        &mut self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        collider: Collider,
        is_baby: bool,
    ) {
        if is_baby || !self.level_data.mob_griefing {
            return;
        }
        let Some((body_empty, pickup_timer)) = self
            .entities
            .get_comp::<SulfurCubeState>(id)
            .map(|s| (s.body_item.is_empty(), s.pickup_timer))
        else {
            return;
        };
        if !body_empty || pickup_timer > 0 {
            return;
        }
        let mut area = collider.bounding_box(pos);
        area.min_x -= 1.0;
        area.min_z -= 1.0;
        area.max_x += 1.0;
        area.max_z += 1.0;
        let mut found: Option<(f64, EntityId)> = None;
        for (ident, tf, col, item) in self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                &crate::entity::ItemEntityData,
            )>()
            .iter()
        {
            if ident.id == id
                || ident.dimension != dim
                || item.pickup_delay_ticks != 0
                || item.stack.is_empty()
                || !SulfurCubeState::is_swallowable(&item.stack)
                || !col.bounding_box(tf.position).intersects(&area)
            {
                continue;
            }
            let d2 = tf.position.distance_squared(pos);
            if found.is_none_or(|(old, _)| d2 < old) {
                found = Some((d2, ident.id));
            }
        }
        let Some((_, item_id)) = found else {
            return;
        };
        let Some(taken) = self
            .entities
            .get_comp_mut::<crate::entity::ItemEntityData>(item_id)
            .map(|mut item| item.stack.split(1))
        else {
            return;
        };
        if taken.is_empty() {
            return;
        }
        let item_empty = self
            .entities
            .get_comp::<crate::entity::ItemEntityData>(item_id)
            .is_some_and(|item| item.stack.is_empty());
        if item_empty {
            self.entities.despawn(item_id);
            self.untrack_and_notify_removed(dim, &[item_id]);
        }
        self.set_mob_sulfur_body_item(id, taken);
        if let Some(sound) =
            GameplayTables::global().sound_event_id("minecraft:entity.sulfur_cube.absorb")
        {
            let body = crate::protocol::packets::encode_sound(
                sound,
                0,
                pos,
                1.0,
                1.0,
                self.current_tick as i64,
            );
            self.broadcast_within_range_in_dimension(
                dim,
                pos,
                -1,
                16.0 * 16.0,
                OutboundPacket::new(ids::PLAY_CB_SOUND, body),
            );
        }
    }

    /// Paper `SulfurCube.playerTouch`/`doPush`: body cubes absorb player pushes and
    /// apply contact damage for `hot` archetypes.
    fn tick_sulfur_post_physics(&mut self) {
        struct SulfurRow {
            id: EntityId,
            dim: String,
            pos: Vec3,
            box_: crate::core::Aabb,
            body: bool,
            hot: bool,
            on_ground: bool,
            threshold: f32,
        }
        let mut rows = Vec::new();
        for (ident, tf, col, state) in self
            .entities
            .query::<(&EntityIdentity, &Transform, &Collider, &SulfurCubeState)>()
            .iter()
        {
            rows.push(SulfurRow {
                id: ident.id,
                dim: ident.dimension.clone(),
                pos: tf.position,
                box_: col.bounding_box(tf.position),
                body: state.has_body_item(),
                hot: state.contact_hot,
                on_ground: tf.on_ground,
                threshold: state.push_sound_threshold,
            });
        }
        if rows.is_empty() {
            return;
        }
        let mut players = Vec::new();
        for (ident, tf, col, velocity, player, living) in self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                Option<&Velocity>,
                &PlayerState,
                &LivingStats,
            )>()
            .iter()
        {
            if living.dead
                || living.health <= 0.0
                || !matches!(player.game_mode, GameMode::Survival | GameMode::Adventure)
            {
                continue;
            }
            players.push((
                ident.id,
                ident.dimension.clone(),
                tf.position,
                col.bounding_box(tf.position),
                velocity.map_or(0.0, |v| v.0.length_squared().sqrt()),
                col.height,
            ));
        }
        let mut hot_targets = Vec::new();
        for row in rows {
            if !row.body {
                continue;
            }
            let mut push_velocity = Vec3::ZERO;
            for (pid, pdim, ppos, pbox, pspeed, pheight) in &players {
                if *pdim != row.dim {
                    continue;
                }
                if row.hot && row.box_.intersects(pbox) {
                    hot_targets.push((row.id, *pid));
                }
                let dx = row.pos.x - ppos.x;
                let dz = row.pos.z - ppos.z;
                let horiz = dx.hypot(dz);
                let feet = ppos.y;
                let cube_bottom = row.pos.y;
                let cube_top = row.pos.y + (row.box_.max_y - row.box_.min_y);
                let pusher_top = feet + pheight;
                if horiz < 1.3 && feet <= cube_top && pusher_top > cube_bottom {
                    let knockback = 1.0;
                    let speed = (*pspeed * 2.0 * 0.3_f64).clamp(0.0, 0.5);
                    let dir = if horiz > 1e-5 {
                        Vec3::new(dx / horiz, 0.0, dz / horiz)
                    } else {
                        Vec3::ZERO
                    };
                    let vel = Vec3::new(
                        dir.x * knockback * speed,
                        if row.on_ground {
                            knockback * 0.3 * speed
                        } else {
                            0.0
                        },
                        dir.z * knockback * speed,
                    );
                    if vel.length_squared() > push_velocity.length_squared() {
                        push_velocity = vel;
                    }
                }
            }
            if push_velocity.length_squared() > 0.0 {
                let sound_now = self
                    .entities
                    .get_comp::<SulfurCubeState>(row.id)
                    .is_some_and(|s| {
                        push_velocity.length_squared() > f64::from(row.threshold * row.threshold)
                            && s.push_sound_cooldown <= 0
                    });
                if let Some(mut v) = self.entities.get_comp_mut::<Velocity>(row.id) {
                    v.0.x += push_velocity.x;
                    v.0.y += push_velocity.y;
                    v.0.z += push_velocity.z;
                }
                if sound_now {
                    if let Some(mut state) = self.entities.get_comp_mut::<SulfurCubeState>(row.id) {
                        state.push_sound_cooldown =
                            (state.push_sound_cooldown_seconds * 20.0) as i32;
                    }
                    if let Some(sound) = GameplayTables::global()
                        .sound_event_id("minecraft:entity.sulfur_cube.regular.push")
                    {
                        let body = crate::protocol::packets::encode_sound(
                            sound,
                            0,
                            row.pos,
                            1.0,
                            1.0,
                            self.current_tick as i64,
                        );
                        self.broadcast_within_range_in_dimension(
                            &row.dim,
                            row.pos,
                            -1,
                            16.0 * 16.0,
                            OutboundPacket::new(ids::PLAY_CB_SOUND, body),
                        );
                    }
                }
            }
        }
        for (_, target) in hot_targets {
            if self
                .entities
                .living(target)
                .is_some_and(|l| !l.dead && l.health > 0.0)
            {
                self.hurt(target, None, DamageKind::HotFloor, 1.0);
            }
        }
    }

    /// Paper `AbstractCubeMob.tick` squash/squish animation plus `playerTouch` / `push`
    /// contact damage after this tick's physics movement.
    fn tick_cube_post_physics(&mut self, attacks: &mut Vec<(EntityId, EntityId, f32)>) {
        for (tf, core, state) in self
            .entities
            .query_mut::<(&Transform, &MobCore, &mut CubeMobState)>()
        {
            if !core.mob_kind.is_cube_mob() {
                continue;
            }
            state.o_squish = state.squish;
            state.squish += (state.target_squish - state.squish) * 0.5;
            if tf.on_ground && !state.was_on_ground {
                state.target_squish = -0.5;
            } else if !tf.on_ground && state.was_on_ground {
                state.target_squish = 1.0;
            }
            state.was_on_ground = tf.on_ground;
            let decrease = if core.mob_kind.entity_type_name() == "minecraft:magma_cube" {
                0.9
            } else {
                0.6
            };
            state.target_squish *= decrease;
        }

        #[derive(Clone, Copy)]
        struct ContactTarget {
            id: EntityId,
            eye: Vec3,
            box_: crate::core::Aabb,
            iron_golem: bool,
            player: bool,
        }
        let mut targets: Vec<(String, ContactTarget)> = Vec::new();
        for (ident, tf, col, core, living, player) in self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                Option<&MobCore>,
                &LivingStats,
                Option<&PlayerState>,
            )>()
            .iter()
        {
            if living.dead || living.health <= 0.0 {
                continue;
            }
            let is_player = player.is_some();
            let iron_golem = core.is_some_and(|c| c.mob_kind == MobKind::IronGolem);
            if !is_player && !iron_golem {
                continue;
            }
            if player
                .is_some_and(|p| !matches!(p.game_mode, GameMode::Survival | GameMode::Adventure))
            {
                continue;
            }
            let eye = if let Some(p) = player {
                Vec3::new(tf.position.x, tf.position.y + p.eye_height(), tf.position.z)
            } else if let Some(c) = core {
                let scale = col.height / c.mob_kind.dimensions().1.max(1e-6);
                Vec3::new(
                    tf.position.x,
                    tf.position.y + c.mob_kind.eye_height() * scale,
                    tf.position.z,
                )
            } else {
                tf.position
            };
            targets.push((
                ident.dimension.clone(),
                ContactTarget {
                    id: ident.id,
                    eye,
                    box_: col.bounding_box(tf.position),
                    iron_golem,
                    player: is_player,
                },
            ));
        }
        if targets.is_empty() {
            return;
        }

        let mut cube_rows: Vec<(EntityId, String, Vec3, crate::core::Aabb, f32)> = Vec::new();
        for (ident, tf, col, core, living, size, state) in self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                &MobCore,
                &LivingStats,
                &CubeSize,
                &CubeMobState,
            )>()
            .iter()
        {
            if !core.mob_kind.is_cube_mob() || living.dead || living.health <= 0.0 {
                continue;
            }
            let _ = state;
            let can_damage = !core.no_ai
                && !core.mob_kind.is_sulfur_cube()
                && (core.mob_kind.entity_type_name() == "minecraft:magma_cube" || size.0 > 1);
            if !can_damage {
                continue;
            }
            let scale = col.height / core.mob_kind.dimensions().1.max(1e-6);
            let eye = Vec3::new(
                tf.position.x,
                tf.position.y + core.mob_kind.eye_height() * scale,
                tf.position.z,
            );
            cube_rows.push((
                ident.id,
                ident.dimension.clone(),
                eye,
                col.bounding_box(tf.position),
                core.mob_kind.cube_effective_attack_damage(size.0),
            ));
        }
        if cube_rows.is_empty() {
            return;
        }
        let mut cache = OwnedDimChunkCache::new(&self.dimensions, &self.chunks);
        for (cube_id, dim, cube_eye, cube_box, damage) in cube_rows {
            let mount_box = self.mob_vehicle_box(cube_id);
            for (target_dim, target) in &targets {
                if *target_dim != dim {
                    continue;
                }
                if target.player && self.level_data.difficulty == 0 {
                    continue;
                }
                let in_range = if target.player {
                    is_within_melee_attack_range(cube_box, mount_box, target.box_)
                } else {
                    target.iron_golem && cube_box.intersects(&target.box_)
                };
                if !in_range {
                    continue;
                }
                if self.ai_allies(cube_id, target.id) {
                    continue;
                }
                let cache = cache.for_dim(&dim);
                if !mob_has_line_of_sight_cached(cache, cube_eye, target.eye) {
                    continue;
                }
                attacks.push((cube_id, target.id, damage));
            }
        }
    }

    /// Ticks multi-dimension modular mob AI (`GoalSelector`), 3D pathfinding, daylight burning,
    /// Creeper swell/explosion, Skeleton arrows, Enderman teleport, and Piglin gold neutrality.
    pub(super) async fn tick_mobs(&mut self) {
        // Paper shares ThreadUnsafeRandom across entities. Keep the same LCG
        // and draw order within this level's selectors without cross-actor locks.
        let mut target_random = self
            .target_random
            .take()
            .unwrap_or_else(|| LegacyRandomSource::new(self.level_data.seed));
        // UUID-based lead references may resolve after the holder's chunk loads.
        for (ident, l) in self
            .entities
            .query::<(&EntityIdentity, &mut Leashable)>()
            .iter()
        {
            if let Some(uuid) = l.holder_uuid {
                l.leashed_to = self.entities.id_by_uuid(uuid).filter(|&id| {
                    id != ident.id
                        && self.entities.dimension(id).as_deref() == Some(ident.dimension.as_str())
                });
            }
        }
        self.sync_mounted_mobs();
        let perception = Perception::collect(&self.entities);
        self.profile.count(
            crate::server::level::TickPhase::MobAi,
            perception.active_mobs.len(),
        );

        let mut expired_mites = Vec::new();
        let mut melee_attacks = Vec::new();
        let mut spear_hits: Vec<(String, EntityId, super::zombie_ai::SpearHit)> = Vec::new();
        let mut melee_swings: Vec<(String, EntityId)> = Vec::new();
        let mut beam_attacks = Vec::new();
        let mut explosions: Vec<(String, EntityId, Vec3, f32)> = Vec::new();
        let mut ranged_shots: Vec<RangedShot> = Vec::new();
        let mut fall_damage: Vec<(EntityId, f32)> = Vec::new();
        let mut metadata_broadcasts: Vec<MetadataBroadcast> = Vec::new();
        let mut brain_side_effects = BrainSideEffects::default();

        let is_daytime = (0..12_500).contains(&self.day_time.rem_euclid(24_000));

        let mut dim_cache = OwnedDimChunkCache::new(&self.dimensions, &self.chunks);
        let mut scratch = std::mem::take(&mut self.navigation_scratch);
        let NavigationScratch { nav_eval, sensing } = &mut scratch;
        let mut dim_id = String::new();

        nav_eval.path_queue.begin(self.ai_budget.max_path_searches);
        self.stroll_queue.begin(self.ai_budget.max_stroll_starts);
        let mut grown_babies = Vec::new();
        let mut equine_events = equine::EquineEvents::default();
        let mut turtle_eggs = Vec::new();
        let mut births = Vec::new();
        let mut tadpoles = Vec::new();
        let mut squids = Vec::new();
        let mut puffers = Vec::new();
        let mut water_damage: Vec<EntityId> = Vec::new();
        let mut cube_attacks: Vec<(EntityId, EntityId, f32)> = Vec::new();
        let mut enderman_teleports: Vec<(EntityId, Option<Vec3>)> = Vec::new();
        let mut piglin_zombifications: Vec<EntityId> = Vec::new();
        let mut hoglin_zombifications: Vec<EntityId> = Vec::new();
        for &(mob_id, mob_handle) in &perception.active_mobs {
            let (
                mob_kind,
                follow_range,
                collider,
                mob_pos,
                mut needs_repath,
                was_burning,
                has_opened_doors,
                hurt_by_target,
                is_sitting,
                owner_uuid,
                leashed_to,
                holds_bow,
                stroll_ready,
                mut active_waypoint,
                previous_target,
                on_ground,
                full_ai,
                aware,
                no_ai,
            ) = {
                let Some((
                    ident,
                    tf,
                    collider,
                    core,
                    intent,
                    nav,
                    combat,
                    mut age,
                    living,
                    ranged,
                    tame,
                    leash,
                    hand,
                    aquatic,
                )) = self.entities.query_handle_mut::<(
                    &EntityIdentity,
                    &Transform,
                    &mut Collider,
                    &mut MobCore,
                    &mut MoveIntent,
                    &mut MobNavigation,
                    &mut MobCombatTarget,
                    Option<&mut Ageable>,
                    &LivingStats,
                    Option<&mut SkeletonRangedState>,
                    Option<&Tameable>,
                    Option<&Leashable>,
                    Option<&HandEquipment>,
                    Option<&mut crate::entity::aquatic::AquaticMob>,
                )>(mob_handle)
                else {
                    continue;
                };
                nav.repath_cooldown = nav.repath_cooldown.saturating_sub(1);
                if !core.mob_kind.is_feline()
                    && (!uses_melee_attack_goal(core.mob_kind)
                        || !core.goal_selector.is_running_in(
                            mob_goal_definitions(core.mob_kind),
                            MobGoal::MeleeChase,
                        ))
                {
                    core.attack_cooldown = core.attack_cooldown.saturating_sub(1);
                }
                if let Some(ranged) = ranged
                    && !(core.mob_kind.is_abstract_skeleton()
                        || core.mob_kind == MobKind::Illusioner)
                {
                    ranged.ranged_cooldown = ranged.ranged_cooldown.saturating_sub(1);
                }
                combat.age_attacker_memory();
                if let Some(fish) = aquatic {
                    // Paper advances the counters before this tick's selector update.
                    if core.mob_kind.is_pufferfish()
                        && core.aware
                        && !core.no_ai
                        && fish.tick_puff(core.goal_selector.is_running_in(
                            mob_goal_definitions(core.mob_kind),
                            MobGoal::PufferfishPuff,
                        ))
                    {
                        *collider = fish.collider(core.mob_kind, false);
                        metadata_broadcasts.push((
                            ident.dimension.clone(),
                            mob_id,
                            vec![(17, EntityDataValue::VarInt(fish.puff.into()))],
                        ));
                    }
                    if fish.hunting_cooldown > 0 {
                        fish.hunting_cooldown -= 1;
                    }
                    if !fish.age_locked {
                        if let Some(age) = age.as_deref_mut() {
                            age.age_ticks -= age.age_ticks.signum();
                            if age.is_baby && age.age_ticks == 0 {
                                grown_babies.push(mob_id);
                            }
                        } else if core.mob_kind.entity_type_name() == "minecraft:tadpole" {
                            fish.tadpole_ticks = fish.tadpole_ticks.saturating_add(1);
                            if fish.tadpole_ticks >= 24000 {
                                tadpoles.push(mob_id);
                            }
                        }
                    }
                }
                let follow_range = core.follow_range;
                if let Some(age) = age {
                    age.panic_ticks = age.panic_ticks.saturating_sub(1);
                    age.love_ticks = age.love_ticks.saturating_sub(1);
                    if (goals_for_mob(core.mob_kind).contains(&MobGoal::Breed)
                        || matches!(
                            core.mob_kind,
                            crate::entity::ai::SNIFFER
                                | crate::entity::ai::ARMADILLO
                                | crate::entity::ai::GOAT
                                | crate::entity::ai::CAMEL
                                | crate::entity::ai::HAPPY_GHAST
                                | crate::entity::ai::HOGLIN
                        )
                        || core.mob_kind.is_sulfur_cube())
                        && !age.age_locked
                        && age.age_ticks != 0
                    {
                        age.age_ticks -= age.age_ticks.signum();
                        if age.is_baby && age.age_ticks == 0 {
                            grown_babies.push(mob_id);
                        }
                    }
                }
                core.stroll_cooldown = core.stroll_cooldown.saturating_sub(1);
                intent.velocity = Vec3::ZERO;
                intent.jump = false;
                intent.jump_velocity = None;
                intent.lava_jump_velocity = None;
                let burning = living.fire_ticks > 0;
                dim_id.clone_from(&ident.dimension);
                (
                    core.mob_kind,
                    follow_range,
                    *collider,
                    tf.position,
                    nav.repath_cooldown == 0
                        || nav.path_index >= nav.path.len()
                        || (nav.delayed_recompute
                            && self.current_tick.saturating_sub(nav.last_recompute_tick) > 20),
                    burning,
                    !nav.opened_doors.is_empty(),
                    combat.hurt_by_target,
                    tame.is_some_and(|t| t.sitting),
                    tame.and_then(|t| t.owner_uuid),
                    leash.and_then(|l| l.leashed_to),
                    hand.is_some_and(|h| h.holds_bow()),
                    core.stroll_cooldown == 0,
                    nav.path.get(nav.path_index).copied(),
                    combat.target_entity,
                    tf.on_ground,
                    combat.advance_ai_tick(mob_id),
                    core.aware,
                    core.no_ai,
                )
            };
            if matches!(mob_kind, SQUID | MobKind::GlowSquid) {
                squids.push((mob_id, full_ai));
            }
            let mut puffer_threat = false;
            if mob_kind.is_pufferfish() {
                let puff = self
                    .entities
                    .get_comp::<crate::entity::aquatic::AquaticMob>(mob_id)
                    .map_or(0, |fish| fish.puff);
                // Already inflated fish still sting on contact without AI.
                if puff > 0 || (full_ai && aware && !no_ai) {
                    let body = collider.bounding_box(mob_pos);
                    let nearby = self.puffer_threats(mob_id, &dim_id, body);
                    puffer_threat = !nearby.is_empty();
                    if puff > 0 && puffer_threat {
                        puffers.push((mob_id, puff, body, nearby));
                    }
                }
            }
            let mut can_climb_snow = false;
            if mob_kind == MobKind::Endermite
                && let Some((mite, core)) = self
                    .entities
                    .query_handle_mut::<(&mut EndermiteState, &MobCore)>(mob_handle)
            {
                // Endermite.aiStep runs even with NoAI. Persistence pauses the counter only.
                if !core.persistence_required {
                    mite.lifetime = mite.lifetime.saturating_add(1);
                }
                if mite.lifetime >= 2400 {
                    expired_mites.push((mob_id, dim_id.clone()));
                }
                can_climb_snow = endermite_can_climb(
                    dim_cache.for_dim(&dim_id),
                    mob_pos,
                    collider,
                    &mut mite.in_powder_snow,
                );
            } else if mob_kind == crate::entity::ai::SILVERFISH
                && let Some(sf) = self
                    .entities
                    .query_handle_mut::<&mut SilverfishState>(mob_handle)
            {
                can_climb_snow = endermite_can_climb(
                    dim_cache.for_dim(&dim_id),
                    mob_pos,
                    collider,
                    &mut sf.in_powder_snow,
                );
            } else if mob_kind == FOX
                && let Some(mut fox) = self.entities.get_comp_mut::<FoxState>(mob_id)
            {
                can_climb_snow = endermite_can_climb(
                    dim_cache.for_dim(&dim_id),
                    mob_pos,
                    collider,
                    &mut fox.in_powder_snow,
                );
            } else if mob_kind == crate::entity::ai::RABBIT {
                let mut previous = self
                    .entities
                    .get_comp::<crate::entity::components::RabbitState>(mob_id)
                    .is_some_and(|r| r.in_powder_snow);
                can_climb_snow = endermite_can_climb(
                    dim_cache.for_dim(&dim_id),
                    mob_pos,
                    collider,
                    &mut previous,
                );
                if let Some(mut rabbit) = self
                    .entities
                    .get_comp_mut::<crate::entity::components::RabbitState>(mob_id)
                {
                    rabbit.in_powder_snow = previous;
                }
            }
            let body_spec = NavigationBody {
                kind: mob_kind,
                collider,
            };
            if has_opened_doors {
                self.close_passed_mob_doors(&dim_id, mob_id, mob_kind, mob_pos)
                    .await;
            }

            if mob_kind.is_sulfur_cube() {
                if self.tick_sulfur_pre(mob_id, &dim_id, mob_pos, &mut explosions) {
                    continue;
                }
                let is_baby = self
                    .entities
                    .get_comp::<Ageable>(mob_id)
                    .is_some_and(|a| a.is_baby);
                self.tick_sulfur_pickup(mob_id, &dim_id, mob_pos, collider, is_baby);
            }
            // Creeper.tick consumes the previous direction before super.tick runs AI.
            // Forced ignition overrides it even on unaware and NoAI creepers.
            if mob_kind == MobKind::Creeper
                && self.advance_creeper_fuse(
                    mob_id,
                    &dim_id,
                    mob_pos,
                    &mut metadata_broadcasts,
                    &mut explosions,
                )
            {
                continue;
            }
            if mob_kind == MobKind::ZombieVillager
                && self.tick_zombie_villager_curing(mob_id, &dim_id, mob_pos, &mut target_random)
            {
                continue;
            }
            if matches!(mob_kind, MobKind::Zombie | crate::entity::ai::HUSK) && !no_ai {
                let eye_y =
                    mob_pos.y + mob_kind.eye_height() * (collider.height / mob_kind.dimensions().1);
                let eye = Vec3::new(mob_pos.x, eye_y, mob_pos.z).block_pos();
                let cache = dim_cache.for_dim(&dim_id);
                let water =
                    crate::entity::physics::eyes_in_water(eye_y, eye, cache.get_block(eye), || {
                        cache.get_block(eye.offset(0, 1, 0))
                    });
                if self.tick_zombie_conversion(mob_id, &dim_id, water, &mut metadata_broadcasts) {
                    continue;
                }
            }
            // Mob.isSunBurnTick checks eye brightness, random burn gate, water/rain/powder snow,
            // and sky visibility at eye height. The helmet still blocks this ignition if it breaks.
            let should_burn_in_day = if mob_kind == MobKind::Phantom {
                self.entities
                    .get_comp::<PhantomState>(mob_id)
                    .is_none_or(|p| p.should_burn_in_day)
            } else {
                true
            };
            if self.monsters_burn_in(&dim_id) && mob_kind.burns_in_daylight() && should_burn_in_day
            {
                let eye = Vec3::new(
                    mob_pos.x,
                    mob_pos.y + mob_kind.eye_height() * collider.height / mob_kind.dimensions().1,
                    mob_pos.z,
                )
                .block_pos();
                let sky_darken = self.sky_darken_for(&dim_id);
                let ambient_light = self
                    .dimensions
                    .get(&dim_id)
                    .map_or(0.0, |d| d.dimension_type.ambient_light);
                let cache = dim_cache.for_dim(&dim_id);
                let sky = cache.get_sky_light(eye);
                let local_light = sky.saturating_sub(sky_darken).max(cache.block_light(eye));
                let br = light_level_magic_value(local_light, ambient_light);
                let in_non_burnable =
                    body_fluid(collider.bounding_box(mob_pos), |p| cache.get_block(p)).water()
                        || (self.level_data.raining && sky >= 15)
                        || GameRegistries::global()
                            .block_name_static_from_state(cache.get_block(mob_pos.block_pos()))
                            == Some("minecraft:powder_snow");
                if br > 0.5
                    && target_random.next_f32() * 30.0 < (br - 0.4) * 2.0
                    && !in_non_burnable
                    && sky >= 15
                {
                    if let Some(head) = self
                        .entities
                        .query_handle_mut::<&mut crate::entity::components::HeadEquipment>(
                            mob_handle,
                        )
                        && !head.0.is_empty()
                    {
                        if let Some(limit) = head.0.max_damage()
                            && limit > 0
                            && !head.0.components().unbreakable
                            && target_random.next_u32_bounded(2) != 0
                        {
                            let damage = head
                                .0
                                .components()
                                .damage
                                .unwrap_or_default()
                                .saturating_add(1);
                            if damage >= limit {
                                head.0 = ItemStack::empty();
                            } else {
                                head.0.components_mut().damage = Some(damage);
                            }
                            let stack = head.0.clone();
                            self.broadcast_to_observers(
                                &dim_id,
                                mob_id,
                                false,
                                OutboundPacket::new(
                                    ids::PLAY_CB_SET_EQUIPMENT,
                                    encode_set_equipment(mob_id, &[(5, stack)]),
                                ),
                            );
                        }
                    } else if let Some(living) = self
                        .entities
                        .query_handle_mut::<&mut LivingStats>(mob_handle)
                    {
                        living.fire_ticks = living.fire_ticks.max(160);
                        if !was_burning {
                            metadata_broadcasts.push((
                                dim_id.clone(),
                                mob_id,
                                vec![(DATA_SHARED_FLAGS, EntityDataValue::Byte(FLAG_ON_FIRE))],
                            ));
                        }
                    }
                }
            }

            let mut eye = mob_pos;
            eye.y += mob_kind.eye_height() * (collider.height / mob_kind.dimensions().1);
            if mob_kind == MobKind::Witch {
                self.tick_witch_ai_step(mob_id, &dim_id, mob_pos, eye, &mut target_random);
            }
            // World effects and aging still run. NoAI suppresses all AI; unaware mobs
            // skip AI unless Paper's `spawnerNerfedMobsShouldJump` runs `goalFloat` + `jumpControl`.
            if no_ai {
                continue;
            }
            if aware && mob_kind == crate::entity::ai::ELDER {
                self.elder_tick(mob_id, &dim_id, mob_pos);
            }
            if mob_kind.is_nautilus() {
                self.tick_nautilus_rider(mob_id);
            }
            if mob_kind.is_camel() {
                self.tick_camel(mob_id);
            }
            if mob_kind == crate::entity::ai::HAPPY_GHAST {
                self.tick_happy_ghast(
                    mob_id,
                    &dim_id,
                    dim_cache.for_dim(&dim_id),
                    &mut target_random,
                );
            }
            if mob_kind.is_abstract_piglin() && self.tick_abstract_piglin_zombification(mob_id) {
                piglin_zombifications.push(mob_id);
            }
            if mob_kind == crate::entity::ai::HOGLIN && self.tick_hoglin_zombification(mob_id) {
                hoglin_zombifications.push(mob_id);
            }
            if mob_kind == STRIDER {
                self.tick_strider(mob_id, &dim_id, mob_pos, collider);
            }
            if !aware {
                let nerfed_jump = self
                    .dimensions
                    .get(&dim_id)
                    .is_some_and(|d| d.runtime.spawner_nerfed_mobs_should_jump);
                if nerfed_jump && mob_kind.has_float_goal() {
                    let cache = dim_cache.for_dim(&dim_id);
                    let fluid =
                        crate::entity::physics::body_fluid(collider.bounding_box(mob_pos), |p| {
                            cache.get_block(p)
                        });
                    let eye_height =
                        mob_kind.eye_height() * collider.height / mob_kind.dimensions().1;
                    if let Some((controls, intent)) = self
                        .entities
                        .query_handle_mut::<(&mut MobControls, &mut MoveIntent)>(mob_handle)
                    {
                        if mob_can_float(mob_kind, fluid, eye_height) {
                            tick_float(controls, &mut target_random);
                        }
                        intent.jump = controls.jump_control.tick();
                    }
                }
                continue;
            }
            if mob_kind == MobKind::Bat {
                self.tick_bat(
                    mob_id,
                    mob_pos,
                    &dim_id,
                    &perception,
                    dim_cache.for_dim(&dim_id),
                    &mut target_random,
                );
                continue;
            }
            if mob_kind.entity_type_name() == "minecraft:ender_dragon" {
                continue;
            }

            // Paper LivingEntity.isSensitiveToWater applies one point of drown damage.
            if matches!(mob_kind, MobKind::Enderman | MobKind::Blaze | STRIDER) {
                let cache = dim_cache.for_dim(&dim_id);
                let in_water =
                    body_fluid(collider.bounding_box(mob_pos), |p| cache.get_block(p)).water();
                let in_rain =
                    self.level_data.raining && cache.get_sky_light(mob_pos.block_pos()) >= 15;
                if in_water || in_rain {
                    water_damage.push(mob_id);
                }
            }

            let nav_kind = navigation_kind(mob_kind);

            let neutral = mob_kind.uses_persistent_anger();
            let angry_at = neutral.then(|| self.anger_target(mob_id)).flatten();
            let is_universally_angry = neutral && self.is_angry_at_all_players(mob_id);
            let can_target = match mob_kind {
                FOX => true,
                k if k.is_llama() => true,
                crate::entity::ai::OCELOT
                | crate::entity::ai::RABBIT
                | crate::entity::ai::POLAR_BEAR
                | crate::entity::ai::PANDADATA => true,
                MobKind::Cat => owner_uuid.is_none(),
                MobKind::Giant => false,
                MobKind::IronGolem | MobKind::Enderman => true,
                BEE if self
                    .entities
                    .get_comp::<BeeState>(mob_id)
                    .is_some_and(|b| b.stung) =>
                {
                    false
                }
                BEE => {
                    angry_at.is_some()
                        || is_universally_angry
                        || self
                            .entities
                            .get_comp::<MobCombatTarget>(mob_id)
                            .is_some_and(|c| c.pending_retaliation.is_some())
                }
                DOLPHIN => self.mob_is_baby(mob_id) != Some(true),
                MobKind::Wolf => true,
                _ if neutral => {
                    is_universally_angry
                        || angry_at.is_some()
                        || hurt_by_target.is_some()
                        || previous_target.is_some()
                }
                _ => mob_kind.is_hostile() && !TargetGoal::registrations(mob_kind).is_empty(),
            };
            let rabbit_evil = mob_kind == crate::entity::ai::RABBIT
                && self
                    .entities
                    .get_comp::<crate::entity::components::RabbitState>(mob_id)
                    .is_some_and(|rabbit| rabbit.variant == 99);
            let polar_baby = mob_kind == crate::entity::ai::POLAR_BEAR
                && self
                    .entities
                    .get_comp::<Ageable>(mob_id)
                    .is_some_and(|age| age.is_baby);
            let polar_attack_players_ready = mob_kind == crate::entity::ai::POLAR_BEAR
                && !polar_baby
                && self.polar_bear_has_nearby_baby(mob_id, &dim_id, mob_pos);
            let range = if mob_kind == MobKind::Phantom {
                64.0
            } else {
                follow_range
            };
            let live_range = if mob_kind == MobKind::Phantom {
                128.0
            } else {
                range
            };

            if !full_ai && let Some(id) = hurt_by_target {
                nav_eval
                    .path_queue
                    .renew(mob_handle, &dim_id, RequestKey::Reach(id));
            }
            // Stage 1: Sensing.tick() — clear per-mob per-tick line-of-sight cache.
            sensing.tick();
            let brain_driven = mob_uses_brain(mob_kind)
                && (mob_kind != crate::entity::ai::HAPPY_GHAST
                    || self.mob_is_baby(mob_id) == Some(true));
            let mut nearest: Option<(EntityId, Vec3)> = None;
            let spider_in_light = mob_kind.is_spider()
                && self.spider_in_light(&dim_id, eye, dim_cache.for_dim(&dim_id));
            let drowned_bright = mob_kind == MobKind::Drowned && self.is_bright_outside(&dim_id);
            if !brain_driven {
                let mut eligible = |id, pos: Vec3, check_sight: bool, require_water: bool| {
                    if self.ai_allies(mob_id, id) || !self.mob_can_attack(mob_kind, id) {
                        return false;
                    }
                    let cache = dim_cache.for_dim(&dim_id);
                    if require_water && !self.entity_in_water(id, pos, cache) {
                        return false;
                    }
                    if !check_sight {
                        return true;
                    }
                    let target_eye = self.target_eye(id, pos);
                    sensing.has_line_of_sight(id, || {
                        mob_has_line_of_sight_cached(cache, eye, target_eye)
                    })
                };
                // Stage 2: targetSelector (full pass on first tick & even id+age; live check on odd ticks).
                if can_target || previous_target.is_some() {
                    // HurtByTargetGoal.canUse uses HURT_BY_TARGETING (range = -1.0),
                    // whereas TargetGoal.canContinueToUse enforces follow_range.
                    let live_target_any_range = |id| {
                        let mut query = self.entities.query_one::<(
                            &EntityIdentity,
                            &Transform,
                            &LivingStats,
                            Option<&PlayerState>,
                        )>(id);
                        let Ok((ident, tf, living, player)) = query.get() else {
                            return None;
                        };
                        (can_target
                            && id != mob_id
                            && self.mob_can_attack(mob_kind, id)
                            && ident.dimension == dim_id
                            && !living.dead
                            && player.is_none_or(|p| {
                                matches!(p.game_mode, GameMode::Survival | GameMode::Adventure)
                                    && (mob_kind != MobKind::Piglin
                                        || !player_wearing_gold_armor_data(p))
                            }))
                        .then_some((id, tf.position))
                    };
                    let live_target = |id| {
                        live_target_any_range(id)
                            .filter(|(_, pos)| within_follow_range(mob_pos, *pos, live_range))
                    };
                    nearest = previous_target
                        .and_then(live_target)
                        .filter(|(id, pos)| eligible(*id, *pos, false, false));
                    let mut alert_attacker = None;
                    let mut reset_universal_anger = false;
                    if full_ai {
                        // SpiderTargetGoal gates acquisition on light only; a locked
                        // target is kept by canContinueToUse regardless of light.
                        let Some(mut combat) =
                            self.entities.get_comp_mut::<MobCombatTarget>(mob_id)
                        else {
                            continue;
                        };
                        let fox_defs;
                        let definitions = if mob_kind == FOX {
                            fox_defs = self.fox_targets(mob_id);
                            &fox_defs[..]
                        } else {
                            TargetGoal::registrations(mob_kind)
                        };
                        if nearest.is_none()
                            && let Some(hurt_id) = hurt_target_fallback(&combat, definitions)
                        {
                            nearest = live_target(hurt_id)
                                .filter(|(id, pos)| eligible(*id, *pos, false, false));
                        }
                        nearest = nearest.filter(|&(id, pos)| {
                            retains_target_in_sight_memory(&mut combat, mob_kind, || {
                                eligible(id, pos, true, false)
                            })
                        });
                        let retained = nearest;
                        let combat = &mut *combat;
                        let mut owner_event = None;
                        let pending = combat.pending_retaliation;
                        let mob_box = collider.bounding_box(mob_pos);
                        let mut enderman_pending_start: Option<EntityId> = None;
                        let em_pending_now = if mob_kind == MobKind::Enderman {
                            self.entities
                                .get_comp::<EndermanState>(mob_id)
                                .and_then(|e| e.pending_target)
                        } else {
                            None
                        };
                        let enderman_passenger = mob_kind == MobKind::Enderman
                            && self
                                .entities
                                .get_comp::<MobMount>(mob_id)
                                .is_some_and(|m| m.passenger_id.is_some());
                        let changes = combat.target_selector.update(
                            definitions,
                            |def| {
                                let goal = def.goal;
                                if mob_kind == crate::entity::ai::RABBIT
                                    && !rabbit_evil
                                    && !(goal == TargetGoal::HurtBy
                                        && pending == Some(Retaliation::Alert))
                                {
                                    return false;
                                }
                                if goal == TargetGoal::ResetUniversalAnger {
                                    return self.level_data.universal_anger
                                        && pending == Some(Retaliation::Direct)
                                        && hurt_by_target
                                            .is_some_and(|id| self.entities.player(id).is_some());
                                }
                                if goal == TargetGoal::EndermanLookForPlayer {
                                    let found = perception.players.get(&dim_id).and_then(|grid| {
                                        grid.nearest_attackable_player(
                                            mob_kind,
                                            mob_pos,
                                            eye,
                                            range,
                                            |id, pos, _| {
                                                let is_passenger = self
                                                    .entities
                                                    .get_comp::<MobMount>(mob_id)
                                                    .is_some_and(|m| m.passenger_id == Some(id));
                                                if is_passenger
                                                    || self.ai_allies(mob_id, id)
                                                    || !self.mob_can_attack(mob_kind, id)
                                                {
                                                    return false;
                                                }
                                                angry_at == Some(id)
                                                    || is_universally_angry
                                                    || self.enderman_is_stared_at(
                                                        &dim_id, eye, id, pos,
                                                    )
                                            },
                                        )
                                    });
                                    if let Some((pid, _)) = found {
                                        enderman_pending_start = Some(pid);
                                        return true;
                                    }
                                    return false;
                                }
                                if !can_target
                                    || (spider_in_light && matches!(goal, TargetGoal::Nearest(_)))
                                    || !can_scan_target(
                                        mob_kind,
                                        goal,
                                        &mut target_random,
                                        &mut combat.phantom_scan_delay,
                                    )
                                {
                                    return false;
                                }
                                let candidate = match goal {
                                    TargetGoal::EndermanLookForPlayer => unreachable!(),
                                    TargetGoal::OwnerHurtBy | TargetGoal::OwnerHurt => self
                                        .protected_entity_target(mob_id, goal)
                                        .and_then(|(id, tick)| {
                                            let pair = live_target(id).filter(|(id, pos)| {
                                                eligible(*id, *pos, true, false)
                                            })?;
                                            owner_event = Some((goal, tick));
                                            Some(pair)
                                        }),
                                    TargetGoal::HurtBy => retaliation_target(
                                        pending,
                                        hurt_by_target,
                                        self.level_data.universal_anger,
                                        |id| self.entities.player(id).is_some(),
                                    )
                                    .and_then(live_target_any_range)
                                    .filter(|(id, pos)| {
                                        !(mob_kind == MobKind::Witch
                                            && self.mob_kind(*id).is_some_and(MobKind::is_raider))
                                            && eligible(*id, *pos, false, false)
                                    }),
                                    TargetGoal::PhantomAttackPlayer => {
                                        let only_insomniacs = self
                                            .dimensions
                                            .get(&dim_id)
                                            .and_then(|d| d.runtime.phantoms_only_attack_insomniacs)
                                            .unwrap_or(true);
                                        let insomnia_ticks = self
                                            .dimensions
                                            .get(&dim_id)
                                            .and_then(|d| d.runtime.player_insomnia_start_ticks)
                                            .unwrap_or(72_000);
                                        perception.players.get(&dim_id).and_then(|grid| {
                                            grid.phantom_attack_players(
                                                mob_kind,
                                                mob_pos,
                                                collider.half_width,
                                                collider.height,
                                                range,
                                                |id, pos| {
                                                    let insomniac =
                                                        self.entities.player(id).is_some_and(|p| {
                                                            insomnia_ticks > 0
                                                                && i32::try_from(
                                                                    p.time_since_rest.max(1),
                                                                )
                                                                .unwrap_or(i32::MAX)
                                                                    >= insomnia_ticks
                                                        });
                                                    (!only_insomniacs || insomniac)
                                                        && eligible(id, pos, true, false)
                                                },
                                            )
                                        })
                                    }
                                    TargetGoal::WitchHealRaiders => {
                                        match self
                                            .entities
                                            .get_comp::<WitchState>(mob_id)
                                            .map(|s| (s.raid_active, s.heal_raiders_cooldown))
                                        {
                                            Some((raid_active, cooldown))
                                                if cooldown <= 0
                                                    && target_random.next(1) != 0
                                                    && raid_active =>
                                            {
                                                self.nearest_witch_healable_raider(
                                                    mob_id,
                                                    &dim_id,
                                                    mob_pos,
                                                    eye,
                                                    range,
                                                    |id, pos| eligible(id, pos, true, false),
                                                )
                                            }
                                            _ => None,
                                        }
                                    }
                                    TargetGoal::PolarBearAttackPlayers => {
                                        if !polar_attack_players_ready {
                                            None
                                        } else {
                                            perception.players.get(&dim_id).and_then(|grid| {
                                                grid.nearest_attackable_player(
                                                    mob_kind,
                                                    mob_pos,
                                                    eye,
                                                    range * 0.5,
                                                    |id, pos, _| eligible(id, pos, true, false),
                                                )
                                            })
                                        }
                                    }
                                    TargetGoal::Nearest(TargetClass::Player) => {
                                        perception.players.get(&dim_id).and_then(|grid| {
                                            grid.nearest_attackable_player(
                                                mob_kind,
                                                mob_pos,
                                                eye,
                                                range,
                                                |id, pos, gold| {
                                                    (!neutral
                                                        || angry_at == Some(id)
                                                        || is_universally_angry)
                                                        && (mob_kind != MobKind::Piglin || !gold)
                                                        && ((!matches!(
                                                            mob_kind,
                                                            MobKind::Ghast | MobKind::MagmaCube
                                                        ) && mob_kind.entity_type_name()
                                                            != "minecraft:slime")
                                                            || (mob_pos.y - pos.y).abs() <= 4.0)
                                                        && !(mob_kind == MobKind::Witch
                                                            && self
                                                                .entities
                                                                .get_comp::<WitchState>(mob_id)
                                                                .is_some_and(|w| {
                                                                    w.heal_raiders_cooldown > 0
                                                                }))
                                                        && eligible(id, pos, true, drowned_bright)
                                                },
                                            )
                                        })
                                    }
                                    TargetGoal::Nearest(
                                        TargetClass::WolfPrey | TargetClass::BabyTurtle,
                                    ) if mob_kind == MobKind::Wolf && owner_uuid.is_some() => None,
                                    TargetGoal::Nearest(class) => perception.nearest_mob(
                                        class,
                                        &self.entities,
                                        &dim_id,
                                        mob_box,
                                        mob_pos,
                                        eye,
                                        range,
                                        |id, pos| {
                                            (!mob_kind.is_llama()
                                                || class != TargetClass::Wolf
                                                || (self.mob_owner_uuid(id).flatten().is_none()
                                                    && mob_pos.distance_squared(pos)
                                                        <= (range * 0.25).powi(2)))
                                                && (class != TargetClass::BabyTurtle
                                                    || self.turtle_on_land(id, &dim_id, pos))
                                                && (class != TargetClass::Fox || !polar_baby)
                                                && eligible(
                                                    id,
                                                    pos,
                                                    !mob_kind.is_feline()
                                                        && mob_kind != MobKind::Wolf,
                                                    false,
                                                )
                                        },
                                    ),
                                    TargetGoal::ResetUniversalAnger => unreachable!(),
                                };
                                if ((goal == TargetGoal::HurtBy && combat.retaliation_must_reach)
                                    || goal == TargetGoal::PolarBearAttackPlayers)
                                    && let Some((id, _)) = candidate
                                {
                                    if !self.check_target_reach(
                                        mob_id,
                                        id,
                                        &mut combat.reach_cache,
                                        &mut target_random,
                                        nav_eval,
                                        Some(mob_handle),
                                    ) {
                                        return false;
                                    }
                                }
                                if candidate.is_some() {
                                    nearest = candidate;
                                }
                                candidate.is_some()
                            },
                            |def| {
                                if def.goal == TargetGoal::ResetUniversalAnger {
                                    return false;
                                }
                                if def.goal == TargetGoal::PhantomAttackPlayer {
                                    return retained.is_some();
                                }
                                if def.goal == TargetGoal::EndermanLookForPlayer {
                                    if let Some(pid) = em_pending_now {
                                        return live_target(pid).is_some_and(|(id, pos)| {
                                            !enderman_passenger
                                                && (angry_at == Some(id)
                                                    || is_universally_angry
                                                    || self.enderman_is_stared_at(
                                                        &dim_id, eye, id, pos,
                                                    ))
                                        });
                                    }
                                    return !enderman_passenger && retained.is_some();
                                }
                                retained.is_some()
                            },
                        );
                        if changes.started.iter().any(|&slot| {
                            definitions
                                .iter()
                                .any(|d| d.slot == slot && d.goal == TargetGoal::WitchHealRaiders)
                        }) && let Some(mut witch) =
                            self.entities.get_comp_mut::<WitchState>(mob_id)
                        {
                            witch.heal_raiders_cooldown = reduced_tick_delay(200) as i32;
                        }
                        let mut enderman_look_at_pending: Option<Vec3> = None;
                        if mob_kind == MobKind::Enderman {
                            let em_slot = definitions
                                .iter()
                                .find(|d| d.goal == TargetGoal::EndermanLookForPlayer)
                                .map(|d| d.slot);
                            if let Some(slot) = em_slot {
                                if changes.started.contains(&slot)
                                    && let Some(mut em) =
                                        self.entities.get_comp_mut::<EndermanState>(mob_id)
                                {
                                    em.pending_target = enderman_pending_start;
                                    em.aggro_time = reduced_tick_delay(5) as u8;
                                    em.teleport_time = 0;
                                    if !em.stared_at {
                                        em.stared_at = true;
                                        metadata_broadcasts.push((
                                            dim_id.clone(),
                                            mob_id,
                                            vec![(
                                                DATA_ENDERMAN_STARED_AT,
                                                EntityDataValue::Boolean(true),
                                            )],
                                        ));
                                    }
                                }
                                if changes.stopped.contains(&slot)
                                    && let Some(mut em) =
                                        self.entities.get_comp_mut::<EndermanState>(mob_id)
                                {
                                    em.pending_target = None;
                                    em.aggro_time = 0;
                                    em.teleport_time = 0;
                                }
                                if combat.target_selector.is_slot_running(slot) {
                                    let pending_pid = self
                                        .entities
                                        .get_comp::<EndermanState>(mob_id)
                                        .and_then(|e| e.pending_target);
                                    if let Some(pid) = pending_pid {
                                        if let Some((_, ppos)) = live_target(pid) {
                                            enderman_look_at_pending =
                                                Some(self.target_eye(pid, ppos));
                                        }
                                        let ready = self
                                            .entities
                                            .get_comp_mut::<EndermanState>(mob_id)
                                            .is_some_and(|mut em| {
                                                em.aggro_time = em.aggro_time.saturating_sub(1);
                                                if em.aggro_time == 0 {
                                                    em.pending_target = None;
                                                    true
                                                } else {
                                                    false
                                                }
                                            });
                                        if ready {
                                            nearest = live_target(pid);
                                        }
                                    } else if let Some((tid, tpos)) = nearest
                                        && self.entities.player(tid).is_some()
                                        && !self
                                            .entities
                                            .get_comp::<MobMount>(mob_id)
                                            .is_some_and(|m| m.vehicle_id.is_some())
                                    {
                                        let stared =
                                            self.enderman_is_stared_at(&dim_id, eye, tid, tpos);
                                        let dist_sq = mob_pos.distance_squared(tpos);
                                        if let Some(mut em) =
                                            self.entities.get_comp_mut::<EndermanState>(mob_id)
                                        {
                                            if stared {
                                                if dist_sq < 16.0 {
                                                    enderman_teleports.push((mob_id, None));
                                                }
                                                em.teleport_time = 0;
                                            } else if dist_sq > 256.0 {
                                                em.teleport_time =
                                                    em.teleport_time.saturating_add(1);
                                                if em.teleport_time >= reduced_tick_delay(30) as u8
                                                {
                                                    enderman_teleports.push((
                                                        mob_id,
                                                        Some(self.target_eye(tid, tpos)),
                                                    ));
                                                    em.teleport_time = 0;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(look_pos) = enderman_look_at_pending
                            && let Some(mut controls) =
                                self.entities.get_comp_mut::<MobControls>(mob_id)
                        {
                            controls.look_control.set_look_at(look_pos, 10.0, 10.0);
                        }
                        alert_attacker = consume_started_retaliation(
                            combat,
                            definitions,
                            &changes.started,
                            hurt_by_target,
                        );
                        if polar_baby && alert_attacker.is_some() {
                            nearest = None;
                            combat.target_entity = None;
                            combat.hurt_target_mob = None;
                            combat.target_selector.stop_flag(definitions, GOAL_TARGET);
                        }
                        sync_hurt_target_mob(
                            combat,
                            definitions,
                            &changes.started,
                            &changes.stopped,
                            nearest.map(|(id, _)| id),
                        );
                        if changes.started.iter().any(|&slot| {
                            definitions.iter().any(|d| {
                                d.slot == slot && d.goal == TargetGoal::ResetUniversalAnger
                            })
                        }) {
                            reset_universal_anger = true;
                            combat.hurt_by_target = None;
                            combat.hurt_by_ticks = 0;
                            combat.pending_retaliation = None;
                            combat.angry_at = None;
                            combat.target_entity = None;
                            combat.hurt_target_mob = None;
                            combat.anger_end_time = self.current_tick
                                + 400
                                + u64::from(target_random.next_u32_bounded(381));
                            combat.target_selector.stop_flag(definitions, GOAL_TARGET);
                            nearest = None;
                        }
                        self.mark_defense_event(mob_id, owner_event);
                        if !changes.started.is_empty() || !changes.stopped.is_empty() {
                            combat.unseen_checks = 0;
                            combat.reach_cache.reset();
                        }
                        if !combat.target_selector.has_running_goal() {
                            nearest = None;
                        }
                    }
                    if let Some(attacker) = alert_attacker {
                        self.alert_nearby_mobs(mob_id, mob_kind, &dim_id, mob_pos, attacker);
                        if polar_baby {
                            nearest = None;
                        }
                    }
                    if reset_universal_anger {
                        self.alert_universal_anger_same_type(
                            mob_id,
                            mob_kind,
                            &dim_id,
                            mob_pos,
                            &mut target_random,
                        );
                    }
                    let target = nearest.map(|(id, _)| id);
                    if target != previous_target
                        && let Some((nav, combat)) =
                            self.entities
                                .query_handle_mut::<(&mut MobNavigation, &mut MobCombatTarget)>(
                                    mob_handle,
                                )
                    {
                        combat.target_entity = target;
                        nav.stop();
                        active_waypoint = None;
                        needs_repath = true;
                    }
                }
            }

            if let Some(core) = self.entities.query_handle_mut::<&MobCore>(mob_handle)
                && core.goal_selector.disabled_flags() & GOAL_MOVE != 0
            {
                if let Some((core, nav, controls)) = self.entities.query_handle_mut::<(
                    &mut MobCore,
                    &mut MobNavigation,
                    Option<&mut MobControls>,
                )>(mob_handle)
                {
                    if core
                        .goal_selector
                        .stop_disabled(mob_goal_definitions(mob_kind), |_| {})
                    {
                        nav.stop();
                    }
                    if let Some(controls) = controls {
                        controls.reset_inputs();
                    }
                }
                continue;
            }

            let fluid = {
                let cache = dim_cache.for_dim(&dim_id);
                body_fluid(collider.bounding_box(mob_pos), |p| cache.get_block(p))
            };
            let mut action_state = ActionGoalState::default();
            let mut combat_goal: Option<MobGoal> = None;
            let mut skip_navigation = false;
            let mut nav_speed_modifier = if brain_driven {
                self.entities
                    .get_comp::<MobNavigation>(mob_id)
                    .and_then(|nav| nav.path_speed_modifier)
                    .map_or(1.0, f64::from)
            } else {
                1.0
            };
            let mut is_stroll_path = false;
            // Stage 3: goalSelector (unified per-species definitions; odd ticks run requiresUpdateEveryTick only).
            // Brain-driven mobs run in customServerAiStep after navigation.
            if !brain_driven || mob_kind == crate::entity::ai::TADPOLE {
                let (can_swell, avoid_ocelot, avoid_cat) =
                    if mob_kind == crate::entity::MobKind::Creeper {
                        // SwellGoal checks sight in tick, after locking MOVE and capturing its target.
                        let can_swell =
                            self.entities
                                .get_comp::<CreeperState>(mob_id)
                                .is_some_and(|c| {
                                    swell_can_use(
                                        c.swell_dir,
                                        nearest.map(|(_, p)| mob_pos.distance_squared(p)),
                                    )
                                });
                        let mut feline_visible = |fid: EntityId, fpos: Vec3| {
                            if self.ai_allies(mob_id, fid) || !self.mob_can_attack(mob_kind, fid) {
                                return false;
                            }
                            let target_eye = self.target_eye(fid, fpos);
                            let cache = dim_cache.for_dim(&dim_id);
                            sensing.has_line_of_sight(fid, || {
                                mob_has_line_of_sight_cached(cache, eye, target_eye)
                            })
                        };
                        let mob_box = body_spec.collider.bounding_box(mob_pos);
                        let avoid_ocelot = perception.nearest_threat(
                            AvoidSpecies::Ocelot,
                            &self.entities,
                            &dim_id,
                            mob_box,
                            mob_pos,
                            6.0,
                            &mut feline_visible,
                        );
                        let avoid_cat = perception.nearest_threat(
                            AvoidSpecies::Cat,
                            &self.entities,
                            &dim_id,
                            mob_box,
                            mob_pos,
                            6.0,
                            &mut feline_visible,
                        );
                        (can_swell, avoid_ocelot, avoid_cat)
                    } else {
                        (false, None, None)
                    };

                let owner_pos = if nearest.is_none() {
                    owner_uuid
                        .and_then(|owner| self.entities.id_by_uuid(owner))
                        .and_then(|owner_id| {
                            self.entities
                                .query_one::<(&EntityIdentity, &Transform)>(owner_id)
                                .get()
                                .ok()
                                .filter(|(ident, _)| {
                                    ident.dimension == dim_id && ident.kind == EntityKind::Player
                                })
                                .map(|(_, tf)| (owner_id, tf.position))
                        })
                } else {
                    None
                };
                let bright = self.is_bright_outside(&dim_id) && !self.has_sun_protection(mob_id);
                let avoid_armadillo = if mob_kind.is_spider() && full_ai {
                    let cache = dim_cache.for_dim(&dim_id);
                    perception.nearest_threat(
                        AvoidSpecies::Armadillo,
                        &self.entities,
                        &dim_id,
                        collider.bounding_box(mob_pos),
                        mob_pos,
                        6.,
                        |id, p| {
                            use crate::entity::components::ArmadilloState;
                            self.entities
                                .get_comp::<ArmadilloState>(id)
                                .is_some_and(|s| *s == ArmadilloState::Idle)
                                && !self.ai_allies(mob_id, id)
                                && self.mob_can_attack(mob_kind, id)
                                && sensing.has_line_of_sight(id, || {
                                    mob_has_line_of_sight_cached(cache, eye, self.target_eye(id, p))
                                })
                        },
                    )
                } else {
                    None
                };
                let (avoid_wolf, on_fire, can_see_sky) = if mob_kind.is_abstract_skeleton() {
                    let cache = dim_cache.for_dim(&dim_id);
                    let mob_box = body_spec.collider.bounding_box(mob_pos);
                    let wolf = perception.nearest_threat(
                        AvoidSpecies::Wolf,
                        &self.entities,
                        &dim_id,
                        mob_box,
                        mob_pos,
                        6.,
                        |id, p| {
                            !self.ai_allies(mob_id, id)
                                && self.mob_can_attack(mob_kind, id)
                                && sensing.has_line_of_sight(id, || {
                                    mob_has_line_of_sight_cached(cache, eye, self.target_eye(id, p))
                                })
                        },
                    );
                    let on_fire = !mob_kind.is_fire_immune()
                        && self
                            .entities
                            .get_comp::<LivingStats>(mob_id)
                            .is_some_and(|c| c.fire_ticks > 0);
                    let can_see_sky = cache.get_sky_light(mob_pos.block_pos()) >= 15;
                    (wolf, on_fire, can_see_sky)
                } else {
                    (
                        None,
                        false,
                        mob_kind == FOX
                            && dim_cache
                                .for_dim(&dim_id)
                                .get_sky_light(mob_pos.block_pos())
                                >= 15,
                    )
                };
                let zombie = if mob_kind.is_zombie_family() {
                    self.zombie_inputs(mob_id)
                } else {
                    Default::default()
                };
                let holds_trident = self
                    .entities
                    .get_comp::<HandEquipment>(mob_id)
                    .is_some_and(|h| h.holds_trident());
                let drowned_ok_target = mob_kind == MobKind::Drowned
                    && nearest.is_some_and(|(tid, tpos)| {
                        !drowned_bright
                            || self.entity_in_water(tid, tpos, dim_cache.for_dim(&dim_id))
                    });
                let sea_level = self.dimensions.get(&dim_id).map_or(63, |d| d.sea_level);
                let (enderman_frozen, enderman_carried) = if mob_kind == MobKind::Enderman {
                    let carried = self
                        .entities
                        .get_comp::<EndermanState>(mob_id)
                        .and_then(|e| e.carried_block);
                    let frozen = nearest.is_some_and(|(tid, tpos)| {
                        self.entities.player(tid).is_some()
                            && mob_pos.distance_squared(tpos) <= 256.0
                            && self.enderman_is_stared_at(&dim_id, eye, tid, tpos)
                    });
                    (frozen, carried)
                } else {
                    (false, None)
                };
                action_state = self.update_mob_action_goals(
                    &ActionGoalInputs {
                        puffer_threat,
                        zombie,
                        eye,
                        mob_id,
                        kind: mob_kind,
                        dim: &dim_id,
                        pos: mob_pos,
                        perception: &perception,
                        has_target: nearest.is_some(),
                        in_liquid: fluid != crate::entity::physics::Fluid::Dry,
                        on_ground,
                        holds_bow,
                        holds_trident,
                        in_water: fluid.water(),
                        drowned_bright,
                        drowned_ok_target,
                        sea_level,
                        enderman_frozen,
                        enderman_carried,
                        is_sitting,
                        owner_distance: owner_pos.map(|(_, pos)| mob_pos.distance_squared(pos)),
                        can_climb_snow,
                        spider_in_light,
                        can_float: mob_can_float(mob_kind, fluid, eye.y - mob_pos.y),
                        can_swell,
                        avoid_ocelot,
                        avoid_cat,
                        avoid_armadillo,
                        avoid_wolf,
                        bright,
                        on_fire,
                        can_see_sky,
                    },
                    full_ai,
                    &mut target_random,
                    nav_eval,
                );

                if mob_kind == MobKind::Wolf && action_state.escape.is_some() {
                    if let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(mob_id)
                    {
                        combat.target_entity = None;
                    }
                    nearest = None;
                    active_waypoint = None;
                }
                if action_state.dropped_target {
                    nearest = None;
                    active_waypoint = None;
                }
                if let Some((tid, damage)) = action_state.phantom_bite
                    && self.valid_mob_attack(mob_id, tid)
                {
                    melee_attacks.push((mob_id, tid, damage));
                }
                if let Some(door_pos) = action_state.door_stop {
                    self.broadcast_destruction(&dim_id, door_pos, mob_id, 255);
                }
                if action_state.eat_start || action_state.eat_now {
                    self.sheep_graze(mob_id, &dim_id, mob_pos.block_pos(), action_state.eat_start)
                        .await;
                }
                if let Some((raid_dim, crop_pos, new_state)) = action_state.raid_effect {
                    let old_state = self.get_world_block_sync(&raid_dim, crop_pos);
                    self.broadcast_within_range_in_dimension(
                        &raid_dim,
                        Vec3::new(
                            f64::from(crop_pos.x) + 0.5,
                            f64::from(crop_pos.y) + 0.5,
                            f64::from(crop_pos.z) + 0.5,
                        ),
                        -1,
                        64. * 64.,
                        OutboundPacket::new(
                            ids::PLAY_CB_LEVEL_EVENT,
                            crate::protocol::packets::encode_level_event(
                                2001,
                                crop_pos,
                                old_state as i32,
                                false,
                            ),
                        ),
                    );
                    if new_state == 0
                        && let Some(carrot) = ItemStack::from_name("minecraft:carrot", 1)
                    {
                        self.spawn_item_entity_in(
                            &raid_dim,
                            carrot,
                            Vec3::new(
                                f64::from(crop_pos.x) + 0.5,
                                f64::from(crop_pos.y) + 0.5,
                                f64::from(crop_pos.z) + 0.5,
                            ),
                            10,
                        );
                    }
                    self.set_world_block_in(&raid_dim, crop_pos, new_state)
                        .await;
                }
                if action_state.silverfish_wake {
                    self.silverfish_wake_friends(&dim_id, mob_pos.block_pos(), &mut target_random)
                        .await;
                }
                if let Some(merge_pos) = action_state.silverfish_merge
                    && self.silverfish_merge_into(&dim_id, mob_id, merge_pos).await
                {
                    expired_mites.push((mob_id, dim_id.clone()));
                    continue;
                }
                if action_state.enderman_leave_block {
                    self.enderman_leave_block(&dim_id, mob_id, mob_pos, &mut target_random)
                        .await;
                }
                if action_state.enderman_take_block {
                    self.enderman_take_block(&dim_id, mob_id, mob_pos, &mut target_random)
                        .await;
                }
                if action_state.climbing_snow
                    && let Some(controls) = self
                        .entities
                        .query_handle_mut::<&mut MobControls>(mob_handle)
                {
                    controls.jump_control.jump();
                }
                if action_state.floating
                    && let Some(controls) = self
                        .entities
                        .query_handle_mut::<&mut MobControls>(mob_handle)
                {
                    tick_float(controls, &mut target_random);
                }

                let skeleton_uses_bow = (mob_kind.is_abstract_skeleton()
                    || mob_kind == crate::entity::MobKind::Illusioner)
                    && holds_bow;
                combat_goal = action_state.combat_goal;
                let mut fire_hold = false;
                if matches!(mob_kind, MobKind::Blaze | MobKind::Ghast) {
                    fire_hold = self.tick_nether_fire(
                        mob_id,
                        body_spec,
                        &dim_id,
                        mob_pos,
                        eye,
                        nearest,
                        follow_range,
                        dim_cache.for_dim(&dim_id),
                        &mut target_random,
                        &mut melee_attacks,
                        &mut ranged_shots,
                    );
                    if mob_kind == MobKind::Ghast {
                        continue;
                    }
                }
                if mob_kind == crate::entity::ai::POLAR_BEAR
                    && combat_goal != Some(MobGoal::MeleeChase)
                    && let Some(mut bear) = self
                        .entities
                        .get_comp_mut::<crate::entity::components::PolarBearState>(mob_id)
                    && bear.standing
                {
                    bear.standing = false;
                    metadata_broadcasts.push((
                        dim_id.clone(),
                        mob_id,
                        vec![(18, EntityDataValue::Boolean(false))],
                    ));
                }

                if mob_kind.is_equine() {
                    self.equine_step(
                        mob_id,
                        &dim_id,
                        mob_pos,
                        full_ai,
                        &mut target_random,
                        &mut equine_events,
                        &mut metadata_broadcasts,
                    );
                }
                let species_destination = if mob_kind == TURTLE {
                    self.turtle_step(mob_id, &dim_id, mob_pos, fluid.water(), &mut target_random)
                        .await
                } else if mob_kind == DOLPHIN {
                    self.dolphin_step(mob_id, &dim_id, mob_pos, full_ai, &mut target_random)
                } else if mob_kind == BEE {
                    let result = self
                        .bee_step(
                            mob_id,
                            &dim_id,
                            mob_pos,
                            fluid.water(),
                            nearest,
                            &mut target_random,
                        )
                        .await;
                    if self.mob_kind(mob_id).is_none() {
                        continue;
                    }
                    if let Some(mut b) = self.entities.get_comp_mut::<BeeState>(mob_id)
                        && b.flags() != b.last_flags
                    {
                        b.last_flags = b.flags();
                        metadata_broadcasts.push((
                            dim_id.clone(),
                            mob_id,
                            vec![(18, EntityDataValue::Byte(b.last_flags))],
                        ));
                    }
                    result
                } else if mob_kind == FOX {
                    self.fox_step(
                        mob_id,
                        &dim_id,
                        mob_pos,
                        nearest,
                        &mut target_random,
                        &mut melee_attacks,
                    )
                    .await
                } else if mob_kind.is_llama() {
                    self.llama_step(
                        mob_id,
                        &dim_id,
                        mob_pos,
                        nearest,
                        &mut equine_events,
                        dim_cache.for_dim(&dim_id),
                    )
                } else if mob_kind == MobKind::Cat {
                    self.cat_rest_step(mob_id, mob_pos, full_ai, &dim_id, &mut metadata_broadcasts)
                } else {
                    None
                };
                if mob_kind == FOX
                    && let Some(mut fox) = self.entities.get_comp_mut::<FoxState>(mob_id)
                {
                    if fluid.water() || self.level_data.thundering || nearest.is_some() {
                        fox.flags &= !32;
                    }
                    if fox.flags != fox.last_flags {
                        fox.last_flags = fox.flags;
                        metadata_broadcasts.push((
                            dim_id.clone(),
                            mob_id,
                            vec![(19, EntityDataValue::Byte(fox.flags))],
                        ));
                    }
                }
                let sitting_pose = if mob_kind == FOX {
                    self.mob_is_goal_running(mob_id, MobGoal::FoxSleep)
                        || self.mob_is_goal_running(mob_id, MobGoal::Faceplant)
                        || self.mob_is_goal_running(mob_id, MobGoal::Perch)
                } else if mob_has_tameable(mob_kind) {
                    self.mob_is_goal_running(mob_id, MobGoal::SitWhenOrdered)
                } else {
                    is_sitting
                };
                if mob_kind == MobKind::Wolf {
                    let pose = (
                        u8::from(sitting_pose) | if owner_uuid.is_some() { 4 } else { 0 },
                        self.mob_is_goal_running(mob_id, MobGoal::Beg),
                    );
                    if let Some(mut tame) = self.entities.get_comp_mut::<Tameable>(mob_id)
                        && tame.wolf_pose != pose
                    {
                        tame.wolf_pose = pose;
                        metadata_broadcasts.push((
                            dim_id.clone(),
                            mob_id,
                            crate::protocol::entity_data::wolf_pose_entries(pose).to_vec(),
                        ));
                    }
                }
                if let Some((goal, speed)) = species_destination {
                    nav_speed_modifier = speed;
                    self.tick_block_path(
                        mob_handle,
                        goal,
                        &dim_id,
                        dim_cache.for_dim(&dim_id),
                        nav_eval,
                        full_ai,
                        0,
                    );
                } else if mob_kind.is_zombie_family()
                    && let Some((goal, reach, force_path)) = self
                        .zombie_blocks(
                            mob_id,
                            &dim_id,
                            mob_pos,
                            action_state.egg_start,
                            &mut target_random,
                        )
                        .await
                {
                    self.tick_block_path(
                        mob_handle,
                        goal,
                        &dim_id,
                        dim_cache.for_dim(&dim_id),
                        nav_eval,
                        full_ai || force_path,
                        reach,
                    );
                } else if mob_kind == MobKind::Enderman && action_state.enderman_freeze {
                    let freeze_look = nearest.map(|(tid, tpos)| self.target_eye(tid, tpos));
                    if let Some((nav, controls)) = self
                        .entities
                        .query_handle_mut::<(&mut MobNavigation, &mut MobControls)>(mob_handle)
                    {
                        nav.stop();
                        controls.move_control.set_wait();
                        if let Some(look_pos) = freeze_look {
                            controls.look_control.set_look_at_default(look_pos);
                        }
                    }
                    skip_navigation = true;
                } else if mob_kind == crate::entity::MobKind::Creeper && action_state.creeper_swell
                {
                    if let Some((nav, controls)) = self
                        .entities
                        .query_handle_mut::<(&mut MobNavigation, &mut MobControls)>(mob_handle)
                    {
                        nav.stop();
                        controls.move_control.set_wait();
                    }
                    skip_navigation = true;
                } else if mob_kind == STRIDER && self.mob_is_goal_running(mob_id, MobGoal::GoToLava)
                {
                    let target =
                        self.entities
                            .get_comp_mut::<StriderState>(mob_id)
                            .and_then(|mut s| {
                                let recalc = full_ai && s.travel_ticks == 0;
                                if recalc {
                                    s.travel_ticks = 20;
                                }
                                s.travel_ticks = s.travel_ticks.saturating_sub(1);
                                s.target.filter(|_| recalc)
                            });
                    if let Some(goal) = target {
                        self.tick_block_path(
                            mob_handle,
                            goal,
                            &dim_id,
                            dim_cache.for_dim(&dim_id),
                            nav_eval,
                            full_ai,
                            0,
                        );
                    }
                } else if action_state.idle_goal == Some(MobGoal::FleeSun) {
                    if let Some(goal) = action_state.shelter {
                        self.tick_block_path(
                            mob_handle,
                            goal,
                            &dim_id,
                            dim_cache.for_dim(&dim_id),
                            nav_eval,
                            full_ai,
                            1,
                        );
                    }
                } else if let Some((_, goal, sprinting)) = action_state.escape {
                    nav_speed_modifier = if mob_kind == FOX || mob_kind.is_abstract_fish() {
                        avoid_speed(sprinting, 1.6, 1.4)
                    } else if mob_kind.is_feline() {
                        avoid_speed(sprinting, 0.8, 1.33)
                    } else if mob_kind == MobKind::Wolf {
                        1.5
                    } else if mob_kind == crate::entity::ai::RABBIT {
                        2.2
                    } else {
                        avoid_speed(sprinting, 1.0, 1.2)
                    };
                    self.tick_block_path(
                        mob_handle,
                        goal,
                        &dim_id,
                        dim_cache.for_dim(&dim_id),
                        nav_eval,
                        full_ai,
                        0,
                    );
                } else if let Some(goal) = action_state
                    .school_path
                    .filter(|_| action_state.idle_goal.is_none())
                {
                    nav_speed_modifier = 1.;
                    self.tick_block_path(
                        mob_handle,
                        goal,
                        &dim_id,
                        dim_cache.for_dim(&dim_id),
                        nav_eval,
                        full_ai,
                        1,
                    );
                } else if sitting_pose {
                    if let Some((nav, controls)) = self
                        .entities
                        .query_handle_mut::<(&mut MobNavigation, &mut MobControls)>(mob_handle)
                    {
                        nav.stop();
                        controls.move_control.set_wait();
                        controls.jump_control.clear();
                    }
                    skip_navigation = true;
                } else if let Some(holder_id) = leashed_to
                    && let Some(hpos) = self.entities.position(holder_id)
                    && {
                        let dsq = mob_pos.distance_squared(hpos);
                        dsq > 16.0 && dsq < 100.0
                    }
                {
                    let target_eye = self.target_eye(holder_id, hpos);
                    let speed_mult = 0.25 / mob_kind.move_speed().max(1e-4);
                    if let Some((nav, controls)) = self
                        .entities
                        .query_handle_mut::<(&mut MobNavigation, &mut MobControls)>(mob_handle)
                    {
                        nav.path.clear();
                        nav.path_index = 0;
                        nav.direct_move = Some((hpos, speed_mult));
                        controls.look_control.set_look_at_default(target_eye);
                    }
                } else if mob_kind == BEE
                    && combat_goal == Some(MobGoal::MeleeChase)
                    && let Some((target, p)) = nearest
                {
                    let aim = self.target_eye(target, p);
                    nav_speed_modifier = 1.4;
                    self.tick_block_path(
                        mob_handle,
                        aim.block_pos(),
                        &dim_id,
                        dim_cache.for_dim(&dim_id),
                        nav_eval,
                        full_ai,
                        0,
                    );
                    if mob_pos.distance_squared(aim) < 2.25
                        && BlockCollisionTable::global()
                            .clear_ray(mob_pos, aim, |p| dim_cache.for_dim(&dim_id).get_block(p))
                    {
                        melee_attacks.push((mob_id, target, 2.));
                    }
                } else if mob_kind.is_feline()
                    && combat_goal == Some(MobGoal::MeleeChase)
                    && let Some((target_id, target_pos)) = nearest
                {
                    let target_eye = self.target_eye(target_id, target_pos);
                    if let Some(mut controls) = self.entities.get_comp_mut::<MobControls>(mob_id) {
                        controls.look_control.set_look_at(target_eye, 30., 30.);
                    }
                    let dist = mob_pos.distance_squared(target_pos);
                    let reach = (collider.half_width * 4.).powi(2);
                    nav_speed_modifier = if dist > reach && dist < 16. {
                        1.33
                    } else if dist < 225. {
                        0.6
                    } else {
                        0.8
                    };
                    self.tick_block_path(
                        mob_handle,
                        target_pos.block_pos(),
                        &dim_id,
                        dim_cache.for_dim(&dim_id),
                        nav_eval,
                        full_ai,
                        0,
                    );
                    if let Some(mut core) = self.entities.get_comp_mut::<MobCore>(mob_id) {
                        core.attack_cooldown = core.attack_cooldown.saturating_sub(1);
                        if dist <= reach && core.attack_cooldown == 0 {
                            core.attack_cooldown = 20;
                            melee_attacks.push((mob_id, target_id, mob_kind.attack_damage()));
                        }
                    }
                } else if combat_goal.is_some()
                    && let Some((target_id, target_pos)) = nearest
                {
                    let target_eye = self.target_eye(target_id, target_pos);
                    if let Some(controls) = self
                        .entities
                        .query_handle_mut::<&mut MobControls>(mob_handle)
                    {
                        controls.look_control.set_look_at(target_eye, 30.0, 30.0);
                    }
                    if let Some(nav) = self
                        .entities
                        .query_handle_mut::<&mut MobNavigation>(mob_handle)
                    {
                        nav.direct_move = None;
                    }
                    let handled_trident = combat_goal == Some(MobGoal::DrownedTridentAttack)
                        && self.tick_drowned_trident(
                            mob_id,
                            mob_handle,
                            &dim_id,
                            mob_pos,
                            eye,
                            target_id,
                            target_pos,
                            target_eye,
                            dim_cache.for_dim(&dim_id),
                            sensing,
                            &mut target_random,
                            &mut ranged_shots,
                        );
                    let handled_ranged = fire_hold
                        || handled_trident
                        || ((skeleton_uses_bow || matches!(mob_kind, MobKind::Witch))
                            && self.tick_ranged_attack(
                                mob_id,
                                body_spec,
                                &dim_id,
                                mob_pos,
                                eye,
                                Some((target_id, target_pos)),
                                dim_cache.for_dim(&dim_id),
                                sensing,
                                &mut target_random,
                                &mut ranged_shots,
                            ));
                    let using_spear = combat_goal == Some(MobGoal::SpearUse);
                    let mut retreat = None;
                    if using_spear && let Some(weapon) = zombie.spear {
                        let query = GroundQuery {
                            kind: mob_kind,
                            pos: mob_pos,
                            day_time: self.day_time,
                            ambient_light: self
                                .dimensions
                                .get(&dim_id)
                                .map_or(0.0, |d| d.dimension_type.ambient_light),
                        };
                        let (away, hits) = self.spear_step(
                            mob_id,
                            target_id,
                            &dim_id,
                            eye,
                            target_eye,
                            weapon,
                            full_ai,
                            dim_cache.for_dim(&dim_id),
                            |cache, radius| {
                                escape_ground(
                                    cache,
                                    query,
                                    target_pos,
                                    &mut target_random,
                                    radius,
                                    true,
                                )
                            },
                            mob_has_line_of_sight_cached,
                        );
                        retreat = away;
                        for hit in hits {
                            spear_hits.push((dim_id.clone(), mob_id, hit));
                        }
                    }
                    if let Some(away) = retreat {
                        self.tick_block_path(
                            mob_handle,
                            away,
                            &dim_id,
                            dim_cache.for_dim(&dim_id),
                            nav_eval,
                            full_ai,
                            1,
                        );
                    } else if handled_ranged {
                        skip_navigation = true;
                    } else if !using_spear
                        && (combat_goal == Some(MobGoal::MeleeChase)
                            && uses_melee_attack_goal(mob_kind)
                            || mob_kind == MobKind::Witch
                                && combat_goal == Some(MobGoal::RangedBow))
                    {
                        nav_speed_modifier = melee_speed(mob_kind);
                        let has_los = sensing.has_line_of_sight(target_id, || {
                            mob_has_line_of_sight_cached(
                                dim_cache.for_dim(&dim_id),
                                eye,
                                target_eye,
                            )
                        });
                        let (initial_path, tick_repath) = if let Some(combat) =
                            self.entities
                                .query_handle_mut::<&mut MobCombatTarget>(mob_handle)
                        {
                            combat.melee.repath_ticks = combat.melee.repath_ticks.saturating_sub(1);
                            let tick_repath = (has_los || mob_kind.is_spider())
                                && combat.melee.repath_ticks == 0
                                && (combat.melee.pathed_target.is_none()
                                    || combat
                                        .melee
                                        .pathed_target
                                        .is_some_and(|p| target_pos.distance_squared(p) >= 1.0)
                                    || target_random.next_f32() < 0.05);
                            (!combat.melee.path_initialized, tick_repath)
                        } else {
                            (false, false)
                        };
                        let delayed_due = self
                            .entities
                            .query_handle::<&MobNavigation>(mob_handle)
                            .get()
                            .ok()
                            .is_some_and(|nav| {
                                nav.delayed_recompute
                                    && self.current_tick
                                        >= nav.last_recompute_tick.saturating_add(20)
                            });
                        if initial_path || tick_repath || delayed_due {
                            if !nav_eval.path_queue.admit(
                                mob_handle,
                                &dim_id,
                                RequestKey::Chase(target_id),
                            ) {
                                if let Some(nav) = self
                                    .entities
                                    .query_handle_mut::<&mut MobNavigation>(mob_handle)
                                {
                                    nav.delayed_recompute = true;
                                }
                            } else {
                                let goal_block = navigation_node(target_pos, nav_kind);
                                let max_fall = self
                                    .entities
                                    .query_handle::<&LivingStats>(mob_handle)
                                    .get()
                                    .ok()
                                    .map(|living| {
                                        max_mob_fall_distance(
                                            mob_kind,
                                            living.health,
                                            living.max_health,
                                            self.level_data.difficulty,
                                            true,
                                        )
                                    })
                                    .unwrap_or(3);
                                let sea_level =
                                    self.dimensions.get(&dim_id).map_or(63, |d| d.sea_level);
                                let avoid_sun = if mob_kind.is_abstract_skeleton() {
                                    action_state.restrict_sun
                                } else {
                                    mob_avoids_sun(mob_kind) && bright
                                };
                                let cache = dim_cache.for_dim(&dim_id);
                                let in_water = crate::entity::physics::body_fluid(
                                    collider.bounding_box(mob_pos),
                                    |p| cache.get_block(p),
                                )
                                .water();
                                let mut eval_cfg = PathEvalConfig::new(
                                    mob_kind,
                                    collider,
                                    mob_pos,
                                    on_ground,
                                    in_water,
                                    follow_range,
                                    max_fall,
                                    sea_level,
                                    avoid_sun,
                                    0,
                                );
                                if mob_kind.is_zombie_family() {
                                    eval_cfg.can_open_doors =
                                        self.zombie_can_plan_doors(mob_id, mob_kind, &dim_id);
                                }
                                let path_start = self.profile.start_path();
                                let path = create_mob_path(cache, eval_cfg, goal_block, nav_eval);
                                self.profile.end_path(path_start);
                                // WallClimberNavigation remembers the requested block even if A* returns no path.
                                if nav_kind == NavigationKind::Climber
                                    && let Some(nav) = self
                                        .entities
                                        .query_handle_mut::<&mut MobNavigation>(mob_handle)
                                {
                                    nav.climb_target = Some(goal_block);
                                }
                                let path_ok = path.is_some();
                                if let Some(paper_path) = path
                                    && let Some(nav) = self
                                        .entities
                                        .query_handle_mut::<&mut MobNavigation>(mob_handle)
                                {
                                    let skip_first = usize::from(
                                        paper_path.nodes.len() > 1
                                            || paper_path.nodes.first().is_some_and(|n| {
                                                n.pos == navigation_node(mob_pos, nav_kind)
                                                    || n.pos == mob_pos.block_pos()
                                            }),
                                    );
                                    nav.path.clear();
                                    nav.path_types.clear();
                                    for node in paper_path.nodes.iter().skip(skip_first) {
                                        nav.path.push(node.pos);
                                        nav.path_types.push(node.path_type);
                                    }
                                    nav.path_index = 0;
                                    nav.target_pos = Some(paper_path.target);
                                    nav.path_reached = paper_path.reached;
                                    nav.delayed_recompute = false;
                                    nav.last_recompute_tick = self.current_tick;
                                    nav.pathfind_failures = 0;
                                    nav.last_failure_tick = 0;
                                } else if let Some(nav) = self
                                    .entities
                                    .query_handle_mut::<&mut MobNavigation>(mob_handle)
                                {
                                    nav.path.clear();
                                    nav.path_types.clear();
                                    nav.path_index = 0;
                                    nav.path_reached = false;
                                    nav.delayed_recompute = false;
                                    nav.last_recompute_tick = self.current_tick;
                                    nav.pathfind_failures = nav.pathfind_failures.saturating_add(1);
                                    nav.last_failure_tick = self.current_tick;
                                    nav.reset_navigation_progress();
                                }
                                if let Some(combat) = self
                                    .entities
                                    .query_handle_mut::<&mut MobCombatTarget>(mob_handle)
                                {
                                    combat.melee.path_initialized = true;
                                    if tick_repath {
                                        combat.melee.pathed_target = Some(target_pos);
                                        combat.melee.repath_ticks = melee_repath_delay(
                                            &mut target_random,
                                            mob_pos.distance_squared(target_pos),
                                            path_ok,
                                        );
                                    }
                                }
                            }
                        }
                        let target_box = self
                            .entities
                            .get_comp::<Collider>(target_id)
                            .map(|c| c.bounding_box(target_pos));
                        let mount_box = self.mob_vehicle_box(mob_id);
                        let in_range = target_box.is_some_and(|tb| {
                            is_within_melee_attack_range(
                                collider.bounding_box(mob_pos),
                                mount_box,
                                tb,
                            )
                        });
                        let mut warning = false;
                        let mut standing = false;
                        if let Some(core) =
                            self.entities.query_handle_mut::<&mut MobCore>(mob_handle)
                        {
                            core.attack_cooldown = core.attack_cooldown.saturating_sub(1);
                            if mob_kind == crate::entity::ai::POLAR_BEAR
                                && !(core.attack_cooldown == 0 && in_range && has_los)
                            {
                                let close = target_box.is_some_and(|tb| {
                                    mob_pos.distance_squared(target_pos)
                                        < (tb.max_x - tb.min_x + 3.).powi(2)
                                });
                                if !close || core.attack_cooldown == 0 {
                                    core.attack_cooldown = 20;
                                }
                                standing = close && core.attack_cooldown <= 10;
                            }
                            if core.attack_cooldown == 0 && in_range && has_los {
                                core.attack_cooldown = 20;
                                melee_swings.push((dim_id.clone(), mob_id));
                                if mob_kind.attack_damage() > 0.0 {
                                    melee_attacks.push((
                                        mob_id,
                                        target_id,
                                        mob_kind.attack_damage(),
                                    ));
                                }
                            }
                        }
                        if mob_kind == crate::entity::ai::POLAR_BEAR
                            && let Some(mut bear) = self
                                .entities
                                .get_comp_mut::<crate::entity::components::PolarBearState>(
                                mob_id,
                            )
                        {
                            if standing != bear.standing {
                                bear.standing = standing;
                                metadata_broadcasts.push((
                                    dim_id.clone(),
                                    mob_id,
                                    vec![(18, EntityDataValue::Boolean(standing))],
                                ));
                            }
                            if standing && bear.warning_sound_ticks <= 0 {
                                warning = true;
                                bear.warning_sound_ticks = 40;
                            }
                        }
                        if warning {
                            self.creeper_sound(
                                &dim_id,
                                mob_pos,
                                "minecraft:entity.polar_bear.warning",
                                1.,
                            );
                        }
                    } else if !using_spear
                        && mob_kind != MobKind::Blaze
                        && mob_pos.distance_squared(target_pos) <= 2.25
                        && mob_kind.attack_damage() > 0.0
                        && (!mob_kind.is_abstract_skeleton() || !skeleton_uses_bow)
                        && sensing.has_line_of_sight(target_id, || {
                            mob_has_line_of_sight_cached(
                                dim_cache.for_dim(&dim_id),
                                eye,
                                target_eye,
                            )
                        })
                    {
                        if let Some(core) =
                            self.entities.query_handle_mut::<&mut MobCore>(mob_handle)
                            && core.attack_cooldown == 0
                        {
                            core.attack_cooldown = 20;
                            melee_attacks.push((mob_id, target_id, mob_kind.attack_damage()));
                        }
                        skip_navigation = true;
                    } else if needs_repath
                        && !nav_eval.path_queue.admit(
                            mob_handle,
                            &dim_id,
                            RequestKey::Chase(target_id),
                        )
                    {
                        if active_waypoint.is_none()
                            || self.mob_target(mob_id).flatten() != Some(target_id)
                        {
                            skip_navigation = true;
                        }
                    } else if needs_repath {
                        let failure_backed_off = self
                            .entities
                            .query_handle::<&MobNavigation>(mob_handle)
                            .get()
                            .ok()
                            .is_some_and(|nav| {
                                nav.pathfind_failures > 10
                                    && nav.path.is_empty()
                                    && self.current_tick < nav.last_failure_tick.saturating_add(40)
                            });
                        if failure_backed_off {
                            skip_navigation = active_waypoint.is_none();
                        } else {
                            let goal_block = navigation_node(target_pos, nav_kind);
                            let max_fall = self
                                .entities
                                .query_handle::<&LivingStats>(mob_handle)
                                .get()
                                .ok()
                                .map(|living| {
                                    max_mob_fall_distance(
                                        mob_kind,
                                        living.health,
                                        living.max_health,
                                        self.level_data.difficulty,
                                        true,
                                    )
                                })
                                .unwrap_or(3);
                            let sea_level =
                                self.dimensions.get(&dim_id).map_or(63, |d| d.sea_level);
                            let avoid_sun = if mob_kind.is_abstract_skeleton() {
                                action_state.restrict_sun
                            } else {
                                mob_avoids_sun(mob_kind) && bright
                            };
                            let cache = dim_cache.for_dim(&dim_id);
                            let in_water = crate::entity::physics::body_fluid(
                                collider.bounding_box(mob_pos),
                                |p| cache.get_block(p),
                            )
                            .water();
                            let mut eval_cfg = PathEvalConfig::new(
                                mob_kind,
                                collider,
                                mob_pos,
                                on_ground,
                                in_water,
                                follow_range,
                                max_fall,
                                sea_level,
                                avoid_sun,
                                0,
                            );
                            if mob_kind.is_zombie_family() {
                                eval_cfg.can_open_doors =
                                    self.zombie_can_plan_doors(mob_id, mob_kind, &dim_id);
                            }
                            let path_start = self.profile.start_path();
                            let path = create_mob_path(cache, eval_cfg, goal_block, nav_eval);
                            self.profile.end_path(path_start);
                            if let Some(paper_path) = path
                                && let Some(nav) = self
                                    .entities
                                    .query_handle_mut::<&mut MobNavigation>(mob_handle)
                            {
                                // Strip leading start node so nav.path[0] is the next waypoint to move to.
                                let skip_first = usize::from(
                                    paper_path.nodes.len() > 1
                                        || paper_path.nodes.first().is_some_and(|n| {
                                            n.pos == navigation_node(mob_pos, nav_kind)
                                                || n.pos == mob_pos.block_pos()
                                        }),
                                );
                                nav.path.clear();
                                nav.path_types.clear();
                                for node in paper_path.nodes.iter().skip(skip_first) {
                                    nav.path.push(node.pos);
                                    nav.path_types.push(node.path_type);
                                }
                                nav.path_index = 0;
                                nav.target_pos = Some(paper_path.target);
                                nav.path_reached = paper_path.reached;
                                nav.delayed_recompute = false;
                                nav.last_recompute_tick = self.current_tick;
                                if nav_kind == NavigationKind::Climber {
                                    nav.climb_target = Some(goal_block);
                                }
                                if !nav.path.is_empty() {
                                    nav.repath_cooldown = 10 + (mob_id.unsigned_abs() as u16 % 5);
                                    nav.pathfind_failures = 0;
                                    nav.last_failure_tick = 0;
                                } else {
                                    nav.repath_cooldown = 10;
                                    nav.pathfind_failures = nav.pathfind_failures.saturating_add(1);
                                    nav.last_failure_tick = self.current_tick;
                                    nav.reset_navigation_progress();
                                }
                            } else if let Some(nav) = self
                                .entities
                                .query_handle_mut::<&mut MobNavigation>(mob_handle)
                            {
                                nav.path.clear();
                                nav.path_types.clear();
                                nav.path_index = 0;
                                nav.path_reached = false;
                                nav.delayed_recompute = false;
                                nav.last_recompute_tick = self.current_tick;
                                if nav_kind == NavigationKind::Climber {
                                    nav.climb_target = Some(goal_block);
                                }
                                nav.repath_cooldown = 10;
                                nav.pathfind_failures = nav.pathfind_failures.saturating_add(1);
                                nav.last_failure_tick = self.current_tick;
                                nav.reset_navigation_progress();
                            }
                        }
                    }
                } else if nearest.is_none() || combat_goal.is_none() {
                    // Unrenewed chase reservations expire at finish(), independently of reach probes.
                    if skeleton_uses_bow {
                        self.tick_ranged_attack(
                            mob_id,
                            body_spec,
                            &dim_id,
                            mob_pos,
                            eye,
                            None,
                            dim_cache.for_dim(&dim_id),
                            sensing,
                            &mut target_random,
                            &mut ranged_shots,
                        );
                    }
                    let active_goal = action_state.idle_goal;
                    let idle_target = action_state.idle_target;
                    if let Some(goal) = action_state.raid_target {
                        nav_speed_modifier = 0.7;
                        self.tick_block_path(
                            mob_handle,
                            goal,
                            &dim_id,
                            dim_cache.for_dim(&dim_id),
                            nav_eval,
                            full_ai,
                            0,
                        );
                    } else if let Some(goal) = action_state.drowned_water {
                        let need_path = self
                            .entities
                            .query_handle_mut::<&mut DrownedState>(mob_handle)
                            .is_some_and(|d| {
                                let fresh = !d.water_admitted;
                                d.water_admitted = true;
                                fresh
                            })
                            || self
                                .entities
                                .query_handle_mut::<&mut MobNavigation>(mob_handle)
                                .is_some_and(|nav| {
                                    nav.delayed_recompute && nav.target_pos == Some(goal)
                                });
                        if need_path {
                            self.tick_block_path(
                                mob_handle,
                                goal,
                                &dim_id,
                                dim_cache.for_dim(&dim_id),
                                nav_eval,
                                true,
                                0,
                            );
                        }
                    } else if let Some(goal) = action_state.drowned_beach {
                        let try_ticks = self
                            .entities
                            .get_comp::<DrownedState>(mob_id)
                            .map_or(0, |d| d.beach_try_ticks);
                        if try_ticks <= 1 || try_ticks.is_multiple_of(40) {
                            self.tick_block_path(
                                mob_handle,
                                goal.offset(0, 1, 0),
                                &dim_id,
                                dim_cache.for_dim(&dim_id),
                                nav_eval,
                                true,
                                1,
                            );
                        }
                    } else if action_state.drowned_swim_up {
                        let sea_level = self.dimensions.get(&dim_id).map_or(63, |d| d.sea_level);
                        let need_up = mob_pos.y < f64::from(sea_level - 1)
                            && self
                                .entities
                                .get_comp::<MobNavigation>(mob_id)
                                .is_some_and(|nav| {
                                    nav.is_done()
                                        || nav.target_pos.is_some_and(|tp| {
                                            mob_pos.distance_squared(Vec3::new(
                                                f64::from(tp.x),
                                                f64::from(tp.y),
                                                f64::from(tp.z),
                                            )) < 4.0
                                        })
                                });
                        if need_up {
                            let cache = dim_cache.for_dim(&dim_id);
                            let base = mob_pos.block_pos();
                            let mut picked = None;
                            for _ in 0..10 {
                                let dx = target_random.next_u32_bounded(9) as i32 - 4;
                                let dy = target_random.next_u32_bounded(8) as i32;
                                let dz = target_random.next_u32_bounded(9) as i32 - 4;
                                let p = BlockPos::new(
                                    base.x + dx,
                                    (base.y + dy).min(sea_level - 1),
                                    base.z + dz,
                                );
                                if cache.is_loaded(p.chunk_pos())
                                    && (crate::entity::physics::is_water(cache.get_block(p))
                                        || cache.get_block(p) == 0)
                                {
                                    picked = Some(p);
                                    break;
                                }
                            }
                            if let Some(goal) = picked {
                                self.tick_block_path(
                                    mob_handle,
                                    goal,
                                    &dim_id,
                                    dim_cache.for_dim(&dim_id),
                                    nav_eval,
                                    true,
                                    1,
                                );
                            } else if let Some(d) = self
                                .entities
                                .query_handle_mut::<&mut DrownedState>(mob_handle)
                            {
                                d.swim_up_stuck = true;
                            }
                        }
                    }
                    let stroll_goal = matches!(
                        active_goal,
                        Some(
                            MobGoal::GuardianHome
                                | MobGoal::FishSwim
                                | MobGoal::RandomStroll
                                | MobGoal::SilverfishMergeWithStone
                        )
                    )
                    .then_some(action_state.stroll)
                    .flatten();
                    if let Some(goal) = stroll_goal {
                        nav_speed_modifier = if matches!(
                            mob_kind,
                            MobKind::Creeper | MobKind::Cat | crate::entity::ai::OCELOT
                        ) || mob_kind.is_spider()
                        {
                            0.8
                        } else {
                            1.0
                        };
                        let mut issue_stroll_path = false;
                        if let Some(idle) = self
                            .entities
                            .query_handle_mut::<&mut crate::entity::components::IdleLook>(
                                mob_handle,
                            )
                        {
                            if !idle.admitted {
                                if full_ai {
                                    idle.admitted = self.stroll_queue.admit(
                                        mob_handle,
                                        &dim_id,
                                        RequestKey::Stroll,
                                    );
                                    issue_stroll_path = idle.admitted;
                                } else {
                                    self.stroll_queue.renew(
                                        mob_handle,
                                        &dim_id,
                                        RequestKey::Stroll,
                                    );
                                }
                            } else if self
                                .entities
                                .query_handle_mut::<&mut MobNavigation>(mob_handle)
                                .is_some_and(|nav| {
                                    nav.delayed_recompute && nav.target_pos == Some(goal)
                                })
                            {
                                issue_stroll_path = true;
                            }
                        } else if let Some(sf) = self
                            .entities
                            .query_handle_mut::<&mut SilverfishState>(mob_handle)
                        {
                            if !sf.admitted {
                                if full_ai {
                                    sf.admitted = self.stroll_queue.admit(
                                        mob_handle,
                                        &dim_id,
                                        RequestKey::Stroll,
                                    );
                                    issue_stroll_path = sf.admitted;
                                } else {
                                    self.stroll_queue.renew(
                                        mob_handle,
                                        &dim_id,
                                        RequestKey::Stroll,
                                    );
                                }
                            } else if self
                                .entities
                                .query_handle_mut::<&mut MobNavigation>(mob_handle)
                                .is_some_and(|nav| {
                                    nav.delayed_recompute && nav.target_pos == Some(goal)
                                })
                            {
                                issue_stroll_path = true;
                            }
                        }
                        if issue_stroll_path {
                            self.tick_block_path(
                                mob_handle,
                                goal,
                                &dim_id,
                                dim_cache.for_dim(&dim_id),
                                nav_eval,
                                full_ai,
                                1,
                            );
                        }
                    }
                    if let Some(parent) = action_state.parent
                        && matches!(active_goal, None | Some(MobGoal::RandomStroll))
                    {
                        if full_ai {
                            self.tick_follow_parent(
                                mob_handle,
                                parent,
                                &dim_id,
                                dim_cache.for_dim(&dim_id),
                                nav_eval,
                            );
                        } else {
                            nav_eval.path_queue.renew(
                                mob_handle,
                                &dim_id,
                                RequestKey::FollowParent(parent),
                            );
                        }
                        if let Some(speed) = self
                            .entities
                            .query_handle_mut::<&mut MobNavigation>(mob_handle)
                            .and_then(|nav| nav.path_speed_modifier)
                        {
                            nav_speed_modifier = f64::from(speed);
                        } else if stroll_goal.is_none() {
                            nav_speed_modifier = parent_speed(mob_kind);
                        }
                    } else if active_goal == Some(MobGoal::RandomStroll) && stroll_goal.is_none() {
                        is_stroll_path = true;
                        nav_speed_modifier = 0.75;
                        if let Some(nav) = self
                            .entities
                            .query_handle_mut::<&mut MobNavigation>(mob_handle)
                        {
                            nav.direct_move = None;
                        }
                        if !full_ai && active_waypoint.is_none() && stroll_ready {
                            self.stroll_queue
                                .renew(mob_handle, &dim_id, RequestKey::Stroll);
                        }
                        if active_waypoint.is_none()
                            && stroll_ready
                            && full_ai
                            && self
                                .stroll_queue
                                .admit(mob_handle, &dim_id, RequestKey::Stroll)
                        {
                            let h = crate::world::noise::coord_hash(
                                self.current_tick as i64,
                                mob_id,
                                0,
                                mob_pos.x as i32,
                            );
                            let angle = ((h & 0xFF) as f64 / 256.0) * std::f64::consts::TAU;
                            let dist = 3.0 + (((h >> 8) & 0xFF) as f64 / 256.0) * 5.0;
                            let wp = BlockPos::new(
                                (mob_pos.x + angle.cos() * dist).floor() as i32,
                                mob_pos.y.floor() as i32
                                    + if nav_kind == NavigationKind::Ground {
                                        0
                                    } else {
                                        ((h >> 24) & 3) as i32 - 1
                                    },
                                (mob_pos.z + angle.sin() * dist).floor() as i32,
                            );
                            if let Some((core, nav)) =
                                self.entities
                                    .query_handle_mut::<(&mut MobCore, &mut MobNavigation)>(
                                        mob_handle,
                                    )
                            {
                                nav.path = vec![wp];
                                nav.path_index = 0;
                                core.stroll_cooldown = 40 + ((h >> 16) & 0x3F) as u8;
                            }
                        }
                    } else if matches!(
                        active_goal,
                        Some(MobGoal::TraderPanic | MobGoal::Panic | MobGoal::RunWild)
                    ) {
                        nav_speed_modifier = if active_goal == Some(MobGoal::TraderPanic) {
                            2.
                        } else {
                            panic_speed(mob_kind)
                        };
                        if let Some(goal) = action_state
                            .panic_start
                            .or_else(|| self.active_block_goal(mob_id))
                        {
                            self.tick_block_path(
                                mob_handle,
                                goal,
                                &dim_id,
                                dim_cache.for_dim(&dim_id),
                                nav_eval,
                                full_ai,
                                1,
                            );
                        }
                    } else {
                        let breeding = active_goal == Some(MobGoal::Breed);
                        nav_speed_modifier = if matches!(
                            active_goal,
                            Some(MobGoal::TemptFood | MobGoal::TemptStick)
                        ) {
                            tempt_speed(mob_kind)
                        } else if mob_kind.is_feline() {
                            0.8
                        } else {
                            1.
                        };
                        if !full_ai {
                            if matches!(
                                active_goal,
                                Some(MobGoal::Breed | MobGoal::TemptFood | MobGoal::TemptStick)
                            ) && let Some(goal) = self.active_block_goal(mob_id)
                            {
                                nav_eval.path_queue.renew(
                                    mob_handle,
                                    &dim_id,
                                    RequestKey::WalkBlock(goal),
                                );
                            }
                        } else if active_goal == Some(MobGoal::FollowMob) {
                            if let Some((goal, eye)) =
                                self.parrot_follow_destination(mob_id, mob_pos)
                            {
                                self.tick_block_path(
                                    mob_handle,
                                    goal,
                                    &dim_id,
                                    dim_cache.for_dim(&dim_id),
                                    nav_eval,
                                    full_ai,
                                    0,
                                );
                                if let Some(mut controls) =
                                    self.entities.get_comp_mut::<MobControls>(mob_id)
                                {
                                    controls.look_control.set_look_at_default(eye);
                                }
                            } else if let Some(mut nav) =
                                self.entities.get_comp_mut::<MobNavigation>(mob_id)
                            {
                                nav.stop();
                            }
                        } else if active_goal == Some(MobGoal::FollowOwner)
                            && let Some((owner_id, owner)) = owner_pos
                        {
                            let owner_eye = self.target_eye(owner_id, owner);
                            nav_speed_modifier = 1.;
                            if mob_pos.distance_squared(owner) >= 144. {
                                let cache = dim_cache.for_dim(&dim_id);
                                for _ in 0..10 {
                                    let dx = target_random.next_u32_bounded(7) as i32 - 3;
                                    let dz = target_random.next_u32_bounded(7) as i32 - 3;
                                    if dx.abs() < 2 && dz.abs() < 2 {
                                        continue;
                                    }
                                    let p = owner.block_pos().offset(
                                        dx,
                                        target_random.next_u32_bounded(3) as i32 - 1,
                                        dz,
                                    );
                                    if cache.is_loaded(p.chunk_pos())
                                        && super::navigation::static_path_type(
                                            cache,
                                            NavigationKind::Ground,
                                            p,
                                        ) == path_type::WALKABLE
                                        && BlockPathTypeTable::global()
                                            .type_id(cache.get_block(p.offset(0, -1, 0)))
                                            != path_type::LEAVES
                                        && mob_can_occupy_feet_cached(cache, body_spec, p).is_some()
                                    {
                                        self.set_entity_transform(
                                            mob_id,
                                            Vec3::new(
                                                p.x as f64 + 0.5,
                                                p.y as f64,
                                                p.z as f64 + 0.5,
                                            ),
                                            None,
                                            None,
                                            true,
                                        );
                                        if let Some(mut nav) =
                                            self.entities.get_comp_mut::<MobNavigation>(mob_id)
                                        {
                                            nav.stop();
                                        }
                                        break;
                                    }
                                }
                            } else {
                                self.tick_block_path(
                                    mob_handle,
                                    owner.block_pos(),
                                    &dim_id,
                                    dim_cache.for_dim(&dim_id),
                                    nav_eval,
                                    full_ai,
                                    if mob_kind == PARROT { 0 } else { 1 },
                                );
                                if let Some(mut controls) =
                                    self.entities.get_comp_mut::<MobControls>(mob_id)
                                {
                                    controls.look_control.set_look_at_default(owner_eye);
                                }
                            }
                        } else if let Some((target, ppos)) = idle_target {
                            let target_eye = self.target_eye(target, ppos);
                            let dist = mob_pos.distance_squared(ppos);
                            if matches!(
                                active_goal,
                                Some(MobGoal::SulfurCubeTempt | MobGoal::SulfurCubeSearchForItems)
                            ) {
                                let dx = ppos.x - mob_pos.x;
                                let dz = ppos.z - mob_pos.z;
                                let yaw = (dz.atan2(dx).to_degrees() as f32) - 90.0;
                                if let Some((controls, cube)) =
                                    self.entities
                                        .query_handle_mut::<(&mut MobControls, &mut CubeMobState)>(
                                            mob_handle,
                                        )
                                {
                                    controls.look_control.set_look_at(target_eye, 10.0, 10.0);
                                    cube.move_y_rot = yaw;
                                    cube.move_aggressive = true;
                                    if active_goal == Some(MobGoal::SulfurCubeTempt) && dist < 1.0 {
                                        cube.move_speed_modifier = 0.0;
                                        cube.move_operation = true;
                                    }
                                }
                            } else {
                                if breeding && let Some(other) = self.entities.handle(target) {
                                    let offspring = if matches!(
                                        mob_kind,
                                        crate::entity::ai::HORSE | crate::entity::ai::DONKEY
                                    ) && self.mob_kind(target) != Some(mob_kind)
                                    {
                                        crate::entity::ai::MULE
                                    } else {
                                        mob_kind
                                    };
                                    let mut parents = self.entities.view_mut::<&mut Ageable>();
                                    if let [Some(age), Some(mate)] =
                                        parents.get_disjoint_mut([mob_handle, other])
                                    {
                                        if breeding_tick(&mut age.breed_checks, dist)
                                            && mate.love_ticks > 0
                                        {
                                            for parent in [age, mate] {
                                                parent.age_ticks = 6000;
                                                parent.love_ticks = 0;
                                            }
                                            if mob_kind == TURTLE {
                                                turtle_eggs.push((mob_id, dim_id.clone(), mob_pos));
                                            } else {
                                                births.push((
                                                    dim_id.clone(),
                                                    offspring,
                                                    mob_pos,
                                                    owner_uuid,
                                                    mob_kind.is_llama().then_some((mob_id, target)),
                                                    (mob_kind == FOX).then(|| {
                                                        (
                                                            mob_id,
                                                            target,
                                                            target_random.next_u32_bounded(2) == 0,
                                                        )
                                                    }),
                                                ));
                                            }
                                        }
                                    }
                                }
                                let (y_rot_speed, x_rot_max) = if breeding {
                                    (
                                        LookControl::DEFAULT_HEAD_ROT_SPEED,
                                        LookControl::DEFAULT_MAX_HEAD_X_ROT,
                                    )
                                } else {
                                    // Paper TemptGoal: `getMaxHeadYRot() + 20`, `getMaxHeadXRot()`.
                                    (
                                        LookControl::DEFAULT_MAX_HEAD_Y_ROT + 20.0,
                                        LookControl::DEFAULT_MAX_HEAD_X_ROT,
                                    )
                                };
                                let approach = breeding || tempt_approaches(dist);
                                if approach {
                                    self.tick_block_path(
                                        mob_handle,
                                        ppos.block_pos(),
                                        &dim_id,
                                        dim_cache.for_dim(&dim_id),
                                        nav_eval,
                                        true,
                                        1,
                                    );
                                }
                                if let Some((nav, controls)) =
                                    self.entities
                                        .query_handle_mut::<(&mut MobNavigation, &mut MobControls)>(
                                            mob_handle,
                                        )
                                {
                                    controls.look_control.set_look_at(
                                        target_eye,
                                        y_rot_speed,
                                        x_rot_max,
                                    );
                                    if !approach {
                                        nav.stop();
                                        controls.move_control.set_wait();
                                    }
                                }
                            }
                        } else if let Some(nav) = self
                            .entities
                            .query_handle_mut::<&mut MobNavigation>(mob_handle)
                        {
                            nav.direct_move = None;
                        }
                    }
                }
            }

            // Stage 4: navigation.tick() — runs every tick (even and odd), advancing paths and
            // feeding desired waypoints into MoveControl.
            let mut water_landing = false;
            if !skip_navigation {
                let next_waypoint = self
                    .entities
                    .query_handle_mut::<&mut MobNavigation>(mob_handle)
                    .and_then(|nav| {
                        let waypoint = nav.path.get(nav.path_index).copied();
                        if waypoint.is_none() {
                            nav.reset_navigation_progress();
                        }
                        waypoint
                    });
                if let Some(wp) = next_waypoint {
                    if is_stroll_path {
                        let tx = f64::from(wp.x) + 0.5;
                        let tz = f64::from(wp.z) + 0.5;
                        let dx = tx - mob_pos.x;
                        let dz = tz - mob_pos.z;
                        let dy = if nav_kind == NavigationKind::Ground {
                            0.0
                        } else {
                            f64::from(wp.y) - mob_pos.y
                        };
                        let dist = dx.hypot(dz).hypot(dy);
                        if dist <= 0.4 {
                            if let Some(nav) = self
                                .entities
                                .query_handle_mut::<&mut MobNavigation>(mob_handle)
                            {
                                nav.path.clear();
                                nav.path_index = 0;
                            }
                        } else {
                            let step_speed = (self.mob_effective_speed(mob_id, mob_kind)
                                * nav_speed_modifier)
                                .min(dist);
                            let probe = Vec3::new(
                                mob_pos.x + dx / dist * step_speed,
                                mob_pos.y + dy / dist * step_speed,
                                mob_pos.z + dz / dist * step_speed,
                            );
                            let allow_wood_doors = can_open_wooden_door(mob_kind)
                                || (mob_kind.is_zombie_family()
                                    && self.zombie_can_plan_doors(mob_id, mob_kind, &dim_id));
                            if mob_can_occupy_feet_with_doors(
                                dim_cache.for_dim(&dim_id),
                                body_spec,
                                navigation_node(probe, nav_kind),
                                allow_wood_doors,
                            )
                            .is_some()
                            {
                                let wanted = Vec3::new(
                                    tx,
                                    if nav_kind == NavigationKind::Ground {
                                        mob_pos.y
                                    } else {
                                        f64::from(wp.y)
                                    },
                                    tz,
                                );
                                if let Some(controls) = self
                                    .entities
                                    .query_handle_mut::<&mut MobControls>(mob_handle)
                                {
                                    controls
                                        .move_control
                                        .set_wanted_position(wanted, nav_speed_modifier);
                                }
                            } else if let Some(nav) = self
                                .entities
                                .query_handle_mut::<&mut MobNavigation>(mob_handle)
                            {
                                nav.path.clear();
                                nav.path_index = 0;
                            }
                        }
                    } else {
                        if can_open_wooden_door(mob_kind)
                            && mob_pos.distance_squared(Vec3::new(
                                f64::from(wp.x) + 0.5,
                                f64::from(wp.y),
                                f64::from(wp.z) + 0.5,
                            )) <= 4.0
                        {
                            if let Some(door) = self.open_mob_door(&dim_id, mob_kind, wp).await
                                && let Some(nav) = self
                                    .entities
                                    .query_handle_mut::<&mut MobNavigation>(mob_handle)
                                && !nav.opened_doors.iter().any(|visit| visit.pos == door)
                            {
                                nav.opened_doors.push(DoorVisit {
                                    pos: door,
                                    approach: mob_pos,
                                });
                            }
                        }
                        let allow_wood_doors = can_open_wooden_door(mob_kind)
                            || (mob_kind.is_zombie_family()
                                && self.zombie_can_plan_doors(mob_id, mob_kind, &dim_id));
                        if let Some(feet_state) = mob_can_occupy_feet_with_doors(
                            dim_cache.for_dim(&dim_id),
                            body_spec,
                            wp,
                            allow_wood_doors,
                        ) {
                            water_landing =
                                !on_ground && path_block(feet_state) == PathBlock::Water;
                            let effective_speed = self.mob_effective_speed(mob_id, mob_kind);
                            let stuck = self
                                .entities
                                .query_handle_mut::<&mut MobNavigation>(mob_handle)
                                .is_some_and(|nav| {
                                    nav.navigation_stuck(mob_pos, effective_speed, wp)
                                });
                            if !stuck {
                                let bb_width = collider.half_width * 2.0;
                                let cache = dim_cache.for_dim(&dim_id);
                                let node_target_pos =
                                    |cache: &mut OwnedChunkReadCache, node: BlockPos| -> Vec3 {
                                        let mut center = if nav_kind == NavigationKind::Climber {
                                            mob_node_center_cached(cache, body_spec, node)
                                        } else {
                                            PaperPath::entity_pos_at_node(bb_width, node)
                                        };
                                        center.y = match nav_kind {
                                            NavigationKind::Ground if mob_kind == STRIDER => {
                                                mob_node_y_cached(cache, body_spec, node)
                                                    .unwrap_or(f64::from(node.y))
                                            }
                                            NavigationKind::Water | NavigationKind::Air => {
                                                f64::from(node.y)
                                            }
                                            NavigationKind::Amphibious
                                                if path_block(cache.get_block(node))
                                                    == PathBlock::Water =>
                                            {
                                                f64::from(node.y)
                                            }
                                            _ => {
                                                if cache.get_block(node.offset(0, -1, 0)) == 0 {
                                                    f64::from(node.y)
                                                } else {
                                                    get_floor_level_static(cache, node)
                                                }
                                            }
                                        };
                                        center
                                    };
                                let in_fluid_now = crate::entity::physics::body_fluid(
                                    collider.bounding_box(mob_pos),
                                    |p| cache.get_block(p),
                                ) != crate::entity::physics::Fluid::Dry;
                                let is_passenger = self
                                    .entities
                                    .get_comp::<MobMount>(mob_id)
                                    .is_some_and(|m| m.vehicle_id.is_some());
                                let wp_pos = node_target_pos(cache, wp);
                                let (wp_pt, next_wp) = self
                                    .entities
                                    .get_comp::<MobNavigation>(mob_id)
                                    .map(|nav| {
                                        (
                                            nav.path_types
                                                .get(nav.path_index)
                                                .copied()
                                                .unwrap_or(path_type::WALKABLE),
                                            nav.path.get(nav.path_index + 1).copied(),
                                        )
                                    })
                                    .unwrap_or((path_type::WALKABLE, None));
                                let next_center = next_wp.map(|n| node_target_pos(cache, n));
                                let can_update = can_update_path(
                                    nav_kind,
                                    mob_kind,
                                    on_ground,
                                    in_fluid_now,
                                    is_passenger,
                                ) || (nav_kind == NavigationKind::Climber
                                    && has_wall_adjacent(cache, mob_pos.block_pos()));
                                let advanced = if can_update {
                                    should_advance_waypoint(
                                        nav_kind, bb_width, mob_pos, wp, wp_pt, next_wp,
                                    )
                                } else {
                                    mob_pos.y > wp_pos.y
                                        && !on_ground
                                        && mob_pos.x.floor() == f64::from(wp.x)
                                        && mob_pos.z.floor() == f64::from(wp.z)
                                };
                                let steer_pos = if advanced {
                                    if let Some(nav) = self
                                        .entities
                                        .query_handle_mut::<&mut MobNavigation>(mob_handle)
                                    {
                                        nav.path_index += 1;
                                    }
                                    next_center
                                } else {
                                    Some(wp_pos)
                                };
                                if let Some(target_wp) = steer_pos
                                    && let Some(controls) = self
                                        .entities
                                        .query_handle_mut::<&mut MobControls>(mob_handle)
                                {
                                    controls
                                        .move_control
                                        .set_wanted_position(target_wp, nav_speed_modifier);
                                }
                            }
                        } else if let Some(nav) = self
                            .entities
                            .query_handle_mut::<&mut MobNavigation>(mob_handle)
                        {
                            nav.path.clear();
                            nav.path_types.clear();
                            nav.path_index = 0;
                            nav.repath_cooldown = 0;
                            nav.reset_navigation_progress();
                        }
                    }
                } else if nav_kind == NavigationKind::Climber
                    && let Some(climb) = self
                        .entities
                        .get_comp::<MobNavigation>(mob_id)
                        .and_then(|nav| nav.climb_target)
                {
                    // Paper WallClimberNavigation.tick(): when path is done, climb straight
                    // toward pathToPosition until within bbWidth.
                    let bb_width = collider.half_width * 2.0;
                    let climb_center = Vec3::new(
                        f64::from(climb.x) + 0.5,
                        f64::from(climb.y),
                        f64::from(climb.z) + 0.5,
                    );
                    let horiz_close =
                        (mob_pos.x - climb_center.x).hypot(mob_pos.z - climb_center.z) < bb_width;
                    let reached_climb = mob_pos.distance_squared(climb_center)
                        < bb_width * bb_width
                        || (mob_pos.y > f64::from(climb.y) && horiz_close);
                    if reached_climb {
                        if let Some(nav) = self
                            .entities
                            .query_handle_mut::<&mut MobNavigation>(mob_handle)
                        {
                            nav.climb_target = None;
                        }
                    } else if let Some(controls) = self
                        .entities
                        .query_handle_mut::<&mut MobControls>(mob_handle)
                    {
                        controls
                            .move_control
                            .set_wanted_position(climb_center, nav_speed_modifier);
                    }
                } else if let Some((target_pos, speed_mult)) = self
                    .entities
                    .get_comp::<MobNavigation>(mob_id)
                    .and_then(|nav| nav.direct_move)
                {
                    let dx = target_pos.x - mob_pos.x;
                    let dz = target_pos.z - mob_pos.z;
                    let len = dx.hypot(dz);
                    if len <= 0.25 {
                        if let Some(nav) = self
                            .entities
                            .query_handle_mut::<&mut MobNavigation>(mob_handle)
                        {
                            nav.direct_move = None;
                        }
                    } else {
                        let step = self.mob_effective_speed(mob_id, mob_kind) * speed_mult;
                        let probe = Vec3::new(
                            mob_pos.x + dx / len * step,
                            mob_pos.y,
                            mob_pos.z + dz / len * step,
                        );
                        if mob_can_occupy_feet_cached(
                            dim_cache.for_dim(&dim_id),
                            body_spec,
                            navigation_node(probe, nav_kind),
                        )
                        .is_some()
                        {
                            if let Some(controls) = self
                                .entities
                                .query_handle_mut::<&mut MobControls>(mob_handle)
                            {
                                controls.move_control.set_wanted_position(
                                    Vec3::new(target_pos.x, mob_pos.y, target_pos.z),
                                    speed_mult,
                                );
                            }
                        } else if let Some(nav) = self
                            .entities
                            .query_handle_mut::<&mut MobNavigation>(mob_handle)
                        {
                            nav.direct_move = None;
                        }
                    }
                }
            }

            // Stage 5: customServerAiStep — species hooks (persistent anger, aggressive flags,
            // Creeper swell fuse, Guardian beam).
            if mob_kind == MobKind::ZombifiedPiglin
                && let Some((attacker, to)) = nearest
                && let Some(z) = self
                    .entities
                    .query_one_mut::<&mut crate::entity::components::ZombieGoals>(mob_id)
            {
                if previous_target.is_none() {
                    z.first_anger_sound = target_random.next_u32_bounded(21) as u8;
                    z.next_alert = 80 + target_random.next_u32_bounded(41) as u8;
                }
                let sound = z.first_anger_sound == 1;
                z.first_anger_sound = z.first_anger_sound.saturating_sub(1);
                let alert = z.next_alert == 0;
                if alert {
                    z.next_alert = 80 + target_random.next_u32_bounded(41) as u8;
                } else {
                    z.next_alert -= 1;
                }
                if sound {
                    self.creeper_sound(
                        &dim_id,
                        mob_pos,
                        "minecraft:entity.zombified_piglin.angry",
                        1.8,
                    );
                }
                if alert
                    && mob_has_line_of_sight_cached(
                        dim_cache.for_dim(&dim_id),
                        eye,
                        self.target_eye(attacker, to),
                    )
                {
                    self.alert_nearby_mobs(mob_id, mob_kind, &dim_id, mob_pos, attacker);
                }
            }
            if neutral {
                let mut target = nearest.map(|(id, _)| id);
                if mob_kind == MobKind::Enderman {
                    if target.is_some() != previous_target.is_some() {
                        let mut entries = vec![(
                            DATA_ENDERMAN_CREEPY,
                            EntityDataValue::Boolean(target.is_some()),
                        )];
                        if let Some(mut em) = self.entities.get_comp_mut::<EndermanState>(mob_id) {
                            if target.is_some() {
                                em.target_change_tick = self.current_tick;
                            } else {
                                em.target_change_tick = 0;
                                if em.stared_at {
                                    em.stared_at = false;
                                    entries.push((
                                        DATA_ENDERMAN_STARED_AT,
                                        EntityDataValue::Boolean(false),
                                    ));
                                }
                            }
                        }
                        metadata_broadcasts.push((dim_id.clone(), mob_id, entries));
                    }
                    // Paper `Enderman.customServerAiStep`: daylight runaway after >= 600 ticks.
                    if target.is_some() && self.is_bright_outside(&dim_id) {
                        let change_tick = self
                            .entities
                            .get_comp::<EndermanState>(mob_id)
                            .map_or(0, |e| e.target_change_tick);
                        if self.current_tick >= change_tick.saturating_add(600) {
                            let bp = mob_pos.block_pos();
                            let sky_darken = self.sky_darken_for(&dim_id);
                            let ambient_light = self
                                .dimensions
                                .get(&dim_id)
                                .map_or(0.0, |d| d.dimension_type.ambient_light);
                            let cache = dim_cache.for_dim(&dim_id);
                            let sky = cache.get_sky_light(bp);
                            let local_light =
                                sky.saturating_sub(sky_darken).max(cache.block_light(bp));
                            let br = light_level_magic_value(local_light, ambient_light);
                            if br > 0.5
                                && sky >= 15
                                && target_random.next_f32() * 30.0 < (br - 0.4) * 2.0
                            {
                                target = None;
                                if let Some(mut combat) =
                                    self.entities.get_comp_mut::<MobCombatTarget>(mob_id)
                                {
                                    combat.target_entity = None;
                                    combat.target_selector.stop_flag(
                                        TargetGoal::registrations(mob_kind),
                                        GOAL_TARGET,
                                    );
                                }
                                if let Some(mut em) =
                                    self.entities.get_comp_mut::<EndermanState>(mob_id)
                                {
                                    em.target_change_tick = 0;
                                    em.stared_at = false;
                                }
                                metadata_broadcasts.push((
                                    dim_id.clone(),
                                    mob_id,
                                    vec![
                                        (DATA_ENDERMAN_CREEPY, EntityDataValue::Boolean(false)),
                                        (DATA_ENDERMAN_STARED_AT, EntityDataValue::Boolean(false)),
                                    ],
                                ));
                                enderman_teleports.push((mob_id, None));
                            }
                        }
                    }
                }
                if let Some(uuid) = target.and_then(|id| self.entity_uuid(id))
                    && let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(mob_id)
                {
                    if mob_kind.entity_type_name() != "minecraft:bee"
                        || combat.angry_at != Some(uuid)
                    {
                        combat.angry_at = Some(uuid);
                        combat.anger_end_time = self.current_tick
                            + 400
                            + u64::from(target_random.next_u32_bounded(381));
                    }
                }
            }
            if (mob_kind.is_abstract_skeleton()
                || mob_kind.is_zombie_family()
                || mob_kind == crate::entity::MobKind::Creeper)
                && let Some(core) = self.entities.query_handle_mut::<&mut MobCore>(mob_handle)
            {
                core.attack_goal_ticks = if combat_goal.is_some() {
                    core.attack_goal_ticks.saturating_add(1)
                } else {
                    0
                };
                let aggressive = if mob_kind.is_feline() {
                    false
                } else if mob_kind.is_zombie_family() {
                    matches!(
                        combat_goal,
                        Some(MobGoal::SpearUse | MobGoal::DrownedTridentAttack)
                    ) || (combat_goal == Some(MobGoal::MeleeChase)
                        && zombie_is_aggressive(core.attack_goal_ticks, core.attack_cooldown))
                } else {
                    combat_goal.is_some()
                };
                if core.aggressive != aggressive {
                    core.aggressive = aggressive;
                    metadata_broadcasts.push((
                        dim_id.clone(),
                        mob_id,
                        vec![(DATA_MOB_FLAGS, EntityDataValue::Byte(core.synced_flags()))],
                    ));
                }
            }
            if mob_kind == crate::entity::MobKind::Creeper
                && action_state.creeper_swell
                && self.tick_creeper_swell(
                    mob_id,
                    &dim_id,
                    mob_pos,
                    eye,
                    dim_cache.for_dim(&dim_id),
                    sensing,
                    &mut metadata_broadcasts,
                )
            {
                if let Some((velocity, controls)) = self
                    .entities
                    .query_handle_mut::<(&mut Velocity, &mut MobControls)>(mob_handle)
                {
                    velocity.0.x = 0.0;
                    velocity.0.z = 0.0;
                    controls.move_control.set_wait();
                }
            }
            if mob_kind.is_guardian()
                && self.tick_guardian_beam(
                    mob_id,
                    &dim_id,
                    mob_pos,
                    eye,
                    nearest,
                    dim_cache.for_dim(&dim_id),
                    sensing,
                    &mut metadata_broadcasts,
                    &mut beam_attacks,
                )
            {
                let target_eye = nearest.map(|(tid, tpos)| self.target_eye(tid, tpos));
                if let Some((nav, controls)) = self
                    .entities
                    .query_handle_mut::<(&mut MobNavigation, &mut MobControls)>(mob_handle)
                {
                    nav.stop();
                    controls.move_control.set_wait();
                    if let Some(target_eye) = target_eye {
                        controls.look_control.set_look_at(target_eye, 90.0, 90.0);
                    }
                }
            }

            if brain_driven {
                self.tick_brain_mob(
                    mob_id,
                    mob_handle,
                    mob_kind,
                    &dim_id,
                    collider,
                    follow_range,
                    is_daytime,
                    dim_cache.for_dim(&dim_id),
                    nav_eval,
                    sensing,
                    &mut target_random,
                    &mut melee_attacks,
                    &mut metadata_broadcasts,
                    &mut brain_side_effects,
                );
            }
            if mob_kind.is_feline()
                && let Some((cat,controls))=self.entities.query_handle_mut::<(&mut crate::entity::components::FelineState,&MobControls)>(mob_handle)
            {
                use crate::protocol::entity_data::{DATA_POSE,POSE_CROUCHING,POSE_STANDING,shared_flags};
                let movement = &controls.move_control;
                let crouching=movement.has_wanted() && movement.speed_modifier==0.6;
                let sprinting=movement.has_wanted() && movement.speed_modifier==1.33;
                if (cat.crouching,cat.sprinting)!=(crouching,sprinting) {
                    cat.crouching=crouching;
                    cat.sprinting=sprinting;
                    metadata_broadcasts.push((dim_id.clone(),mob_id,vec![
                        (DATA_POSE, EntityDataValue::Pose(if crouching {POSE_CROUCHING} else {POSE_STANDING})),
                        (DATA_SHARED_FLAGS,EntityDataValue::Byte(shared_flags(was_burning,false,sprinting)))
                    ]));
                }
            }
            // Stage 6: Controls in Paper order — moveControl -> lookControl -> jumpControl.
            let cache = dim_cache.for_dim(&dim_id);
            let in_fluid = fluid != crate::entity::physics::Fluid::Dry;
            let in_water = fluid.water();
            let ground_mode = nav_kind == NavigationKind::Ground
                || (nav_kind == NavigationKind::Amphibious
                    && !crate::entity::physics::is_water(cache.get_block(mob_pos.block_pos())));
            let feet_bp = mob_pos.block_pos();
            let feet_state = cache.get_block(feet_bp);
            let feet_pt = BlockPathTypeTable::global().type_id(feet_state);
            let block_obstruction = !matches!(
                feet_pt,
                path_type::DOOR_OPEN
                    | path_type::DOOR_WOOD_CLOSED
                    | path_type::DOOR_IRON_CLOSED
                    | path_type::FENCE
            ) && BlockCollisionTable::global()
                .boxes(feet_state)
                .iter()
                .any(|b| mob_pos.y < f64::from(feet_bp.y) + b[4]);
            let move_speed = if mob_kind == MobKind::Witch {
                self.witch_movement_speed(mob_id)
                    .unwrap_or_else(|| mob_kind.move_speed())
            } else {
                self.mob_effective_speed(mob_id, mob_kind)
            };
            if let Some((
                tf,
                nav,
                controls,
                intent,
                ent_vel,
                cube_opt,
                size_opt,
                sulfur_opt,
                phantom_opt,
                aquatic,
                guardian,
                turtle,
            )) = self.entities.query_handle_mut::<(
                &mut Transform,
                &MobNavigation,
                &mut MobControls,
                &mut MoveIntent,
                &mut Velocity,
                Option<&mut CubeMobState>,
                Option<&CubeSize>,
                Option<&SulfurCubeState>,
                Option<&mut PhantomState>,
                Option<&mut crate::entity::aquatic::AquaticMob>,
                Option<&mut GuardianState>,
                Option<&mut crate::entity::aquatic::TurtleState>,
            )>(mob_handle)
            {
                let old_yaw = tf.yaw;
                let old_pitch = tf.pitch;
                let old_head_yaw = controls.head_yaw;
                let old_body_yaw = controls.body_yaw;
                let bb_width = collider.half_width * 2.0;
                let cube_size = size_opt.map(|s| s.0);
                let velocity = if let Some(t) = turtle
                    && in_water
                {
                    ent_vel.0.y += 0.005;
                    let m = &controls.move_control;
                    let delta = Vec3::new(
                        m.wanted.x - mob_pos.x,
                        m.wanted.y - mob_pos.y,
                        m.wanted.z - mob_pos.z,
                    );
                    let len = delta.length_squared().sqrt();
                    if nav.is_done()
                        || m.operation != crate::entity::ai::MoveOperation::MoveTo
                        || len < 1e-5
                    {
                        t.speed = 0.;
                        Vec3::ZERO
                    } else {
                        let home = Vec3::new(
                            t.home.x as f64 + 0.5,
                            t.home.y as f64 + 0.5,
                            t.home.z as f64 + 0.5,
                        );
                        if mob_pos.distance_squared(home) >= 256. {
                            t.speed = (t.speed / 2.).max(0.08);
                        }
                        if collider.height < 0.2 {
                            t.speed = (t.speed / 3.).max(0.06);
                        }
                        tf.yaw = crate::entity::ai::rotlerp(
                            tf.yaw,
                            delta.z.atan2(delta.x).to_degrees() as f32 - 90.,
                            90.,
                        );
                        controls.body_yaw = tf.yaw;
                        t.speed += (move_speed * m.speed_modifier - t.speed) * 0.125;
                        ent_vel.0.y += t.speed * delta.y / len * 0.1;
                        let (sin, cos) = f64::from(tf.yaw).to_radians().sin_cos();
                        Vec3::new(-sin * t.speed, 0., cos * t.speed)
                    }
                } else if let Some(g) = guardian {
                    let old = g.moving;
                    let v = g.steer(mob_id, tf, controls, nav.is_done(), ent_vel, move_speed);
                    if g.moving != old {
                        metadata_broadcasts.push((
                            dim_id.clone(),
                            mob_id,
                            vec![(16, EntityDataValue::Boolean(g.moving))],
                        ));
                    }
                    controls.look_control.tick(
                        mob_pos,
                        eye.y,
                        nav.is_done(),
                        controls.body_yaw,
                        &mut controls.head_yaw,
                        &mut tf.pitch,
                        LookControl::DEFAULT_MAX_HEAD_Y_ROT,
                        false,
                    );
                    v
                } else if let (Some(cube), Some(size)) = (cube_opt, cube_size) {
                    if sulfur_opt.is_some_and(|s| s.has_body_item()) {
                        let mut wrapped = tf.yaw % 90.0;
                        if wrapped >= 45.0 {
                            wrapped -= 90.0;
                        }
                        if wrapped < -45.0 {
                            wrapped += 90.0;
                        }
                        let yaw = tf.yaw - wrapped;
                        tf.yaw = yaw;
                        controls.head_yaw = yaw;
                        controls.body_yaw = yaw;
                        cube.move_operation = false;
                        Vec3::ZERO
                    } else {
                        let yaw = crate::entity::ai::rotlerp(tf.yaw, cube.move_y_rot, 90.0);
                        tf.yaw = yaw;
                        controls.head_yaw = yaw;
                        controls.body_yaw = yaw;
                        let mut vel = Vec3::ZERO;
                        if cube.move_operation {
                            cube.move_operation = false;
                            let speed =
                                cube.move_speed_modifier * MobKind::cube_movement_speed(size);
                            if on_ground {
                                if cube.jump_delay <= 0 {
                                    cube.jump_delay =
                                        target_random.next_u32_bounded(20) as i32 + 10;
                                    if mob_kind.entity_type_name() == "minecraft:magma_cube" {
                                        cube.jump_delay *= 4;
                                    }
                                    if cube.move_aggressive {
                                        cube.jump_delay /= 3;
                                    }
                                    controls.jump_control.jump();
                                    let ground_input =
                                        speed * speed / super::mob_physics::input_scale(true, 0.6);
                                    let rad = f64::from(yaw).to_radians();
                                    vel = Vec3::new(
                                        -rad.sin() * ground_input,
                                        0.0,
                                        rad.cos() * ground_input,
                                    );
                                } else {
                                    cube.jump_delay -= 1;
                                }
                            } else {
                                let rad = f64::from(yaw).to_radians();
                                vel = Vec3::new(-rad.sin() * speed, 0.0, rad.cos() * speed);
                            }
                        }
                        vel
                    }
                } else if let Some(phantom) = phantom_opt {
                    phantom_move_control(
                        phantom,
                        mob_pos,
                        nav.horizontal_collision,
                        &mut tf.yaw,
                        &mut tf.pitch,
                        &mut controls.body_yaw,
                        &mut controls.head_yaw,
                    )
                } else if let Some((max_turn, hovers_in_place)) = flying_control_params(mob_kind) {
                    let vel = controls.move_control.tick_flying(
                        mob_pos,
                        on_ground,
                        mob_kind.move_speed(),
                        if mob_kind == PARROT {
                            0.4
                        } else {
                            mob_kind.move_speed()
                        },
                        max_turn,
                        hovers_in_place,
                        &mut tf.yaw,
                        &mut tf.pitch,
                        &mut controls.no_gravity,
                    );
                    controls.look_control.tick(
                        mob_pos,
                        eye.y,
                        nav.is_done(),
                        controls.body_yaw,
                        &mut controls.head_yaw,
                        &mut tf.pitch,
                        LookControl::DEFAULT_MAX_HEAD_Y_ROT,
                        false,
                    );
                    vel
                } else if mob_kind.is_abstract_fish()
                    && mob_kind != crate::entity::ai::TADPOLE
                    && in_water
                    && let Some(fish) = aquatic
                {
                    let mut input = controls.move_control.tick_fish(
                        mob_pos,
                        nav.is_done(),
                        move_speed,
                        &mut fish.swim_speed,
                        &mut tf.yaw,
                    );
                    controls.body_yaw = tf.yaw;
                    controls.look_control.tick(
                        mob_pos,
                        eye.y,
                        nav.is_done(),
                        controls.body_yaw,
                        &mut controls.head_yaw,
                        &mut tf.pitch,
                        LookControl::DEFAULT_MAX_HEAD_Y_ROT,
                        true,
                    );
                    if matches!(fluid, Fluid::Water(depth) if depth > eye.y-mob_pos.y) {
                        input.y += 0.005;
                    }
                    input
                } else if let Some((swim_params, smooth_look_max)) = smooth_swim_params(mob_kind) {
                    let (vel, buoyancy_dy) = controls.move_control.tick_smooth_swimming(
                        mob_pos,
                        in_water,
                        nav.is_done(),
                        mob_kind.move_speed(),
                        swim_params,
                        &mut tf.yaw,
                        &mut controls.body_yaw,
                        &mut controls.head_yaw,
                        &mut tf.pitch,
                    );
                    if buoyancy_dy != 0.0 {
                        ent_vel.0.y += buoyancy_dy;
                    }
                    if let Some(max_rot) = smooth_look_max {
                        controls.look_control.tick_smooth_swimming(
                            mob_pos,
                            eye.y,
                            nav.is_done(),
                            max_rot,
                            &mut controls.body_yaw,
                            &mut controls.head_yaw,
                            &mut tf.pitch,
                        );
                    } else {
                        controls.look_control.tick(
                            mob_pos,
                            eye.y,
                            nav.is_done(),
                            controls.body_yaw,
                            &mut controls.head_yaw,
                            &mut tf.pitch,
                            LookControl::DEFAULT_MAX_HEAD_Y_ROT,
                            false,
                        );
                    }
                    vel
                } else {
                    let vel = controls.move_control.tick(
                        mob_pos,
                        on_ground,
                        in_fluid,
                        move_speed,
                        mob_max_up_step(mob_kind),
                        bb_width,
                        ground_mode,
                        water_landing,
                        block_obstruction,
                        &mut tf.yaw,
                        &mut controls.jump_control,
                        |dx, dz| {
                            let step = Vec3::new(mob_pos.x + dx, mob_pos.y, mob_pos.z + dz);
                            mob_can_occupy_feet_cached(
                                cache,
                                body_spec,
                                navigation_node(step, nav_kind),
                            )
                            .is_some()
                                && mob_body_clear_at_cached(cache, body_spec, step)
                        },
                    );
                    controls.look_control.tick(
                        mob_pos,
                        eye.y,
                        nav.is_done(),
                        controls.body_yaw,
                        &mut controls.head_yaw,
                        &mut tf.pitch,
                        LookControl::DEFAULT_MAX_HEAD_Y_ROT,
                        true,
                    );
                    vel
                };
                intent.velocity = velocity;
                if mob_kind == STRIDER && tf.on_ground {
                    let speed = velocity.x.hypot(velocity.z);
                    let factor = super::strider_ai::ground_input(speed);
                    intent.velocity.x *= factor;
                    intent.velocity.z *= factor;
                }
                intent.jump = controls.jump_control.tick();
                if mob_kind.entity_type_name() == "minecraft:magma_cube"
                    && let Some(size) = cube_size
                {
                    intent.jump_velocity = Some(0.42 + f64::from(size) * 0.1);
                    intent.lava_jump_velocity = Some(0.22 + f64::from(size) * 0.05);
                }
                if (tf.yaw - old_yaw).abs() > 0.01
                    || (tf.pitch - old_pitch).abs() > 0.01
                    || (controls.head_yaw - old_head_yaw).abs() > 0.01
                    || (controls.body_yaw - old_body_yaw).abs() > 0.01
                {
                    tf.dirty = true;
                }
            }
        }

        let mut grazing = Vec::new();
        self.tick_inactive_mobs(
            &mut grazing,
            &perception,
            &mut dim_cache,
            is_daytime,
            &mut grown_babies,
            &mut target_random,
            nav_eval,
            sensing,
            &mut brain_side_effects,
        );
        for (id, dim, pos, start) in grazing {
            self.sheep_graze(id, &dim, pos, start).await;
        }
        self.forward_mounted_mob_intents();

        fall_damage.extend(self.tick_mob_physics());
        for (id, full) in squids {
            self.squid_step(id, full, &mut target_random);
        }
        self.target_random = Some(target_random);
        self.tick_cube_post_physics(&mut cube_attacks);
        self.tick_sulfur_post_physics();

        (
            self.ai_work.path_searches,
            self.ai_work.paths_deferred,
            self.ai_work.oldest_path_ticks,
            self.ai_work.paths_dropped_stale,
        ) = nav_eval.path_queue.finish();
        (
            self.ai_work.stroll_starts,
            self.ai_work.strolls_deferred,
            self.ai_work.oldest_stroll_ticks,
            _,
        ) = self.stroll_queue.finish();
        self.navigation_scratch = scratch;
        self.apply_equine_events(equine_events);
        for (id, dim, pos) in turtle_eggs {
            if let Some(t) = self
                .entities
                .query_one_mut::<&mut crate::entity::aquatic::TurtleState>(id)
            {
                t.egg = true;
            }
            self.marine_sync(id, (17, EntityDataValue::Boolean(true)));
            self.spawn_experience_orbs(&dim, pos, 3);
        }
        for (dim, kind, pos, owner, llama_parents, fox_parents) in births {
            if let Some(child) = self.spawn_baby_mob(&dim, kind, pos) {
                if let Some(h) = self.entities.query_one_mut::<&mut EquineState>(child) {
                    h.bred = true;
                }
                if let Some((a, b)) = llama_parents {
                    use crate::entity::components::LlamaStrength;
                    let strength = |id| {
                        self.entities
                            .get_comp::<LlamaStrength>(id)
                            .map_or(1, |s| s.0)
                    };
                    let maximum = strength(a).max(strength(b));
                    let random = self
                        .target_random
                        .get_or_insert_with(|| LegacyRandomSource::new(self.level_data.seed));
                    let value = 1
                        + random.next_u32_bounded(maximum.into()) as u8
                        + u8::from(random.next_f32() < 0.03);
                    if let Some(s) = self.entities.query_one_mut::<&mut LlamaStrength>(child) {
                        s.0 = value.min(5);
                    }
                    if kind == crate::entity::ai::TRADER_LLAMA
                        && let Some(core) = self.entities.query_one_mut::<&mut MobCore>(child)
                    {
                        core.persistence_required = true;
                    }
                }
                if mob_has_tameable(kind) {
                    self.set_mob_owner_uuid(child, owner);
                }
                if let Some((a, b, first)) = fox_parents {
                    let snow = self
                        .entities
                        .get_comp::<FoxState>(if first { a } else { b })
                        .is_some_and(|fox| fox.snow);
                    let causes = [a, b].map(|parent| {
                        self.entities
                            .get_comp_mut::<FoxState>(parent)
                            .and_then(|mut fox| fox.love_cause.take())
                            .filter(|uuid| {
                                self.entities.id_by_uuid(*uuid).is_some_and(|id| {
                                    self.entities.kind(id) == Some(EntityKind::Player)
                                })
                            })
                    });
                    if let Some(fox) = self.entities.query_one_mut::<&mut FoxState>(child) {
                        fox.snow = snow;
                        for cause in causes.into_iter().flatten() {
                            if !fox.trusted.contains(&Some(cause)) {
                                fox.trust(cause);
                            }
                        }
                        metadata_broadcasts.push((dim.clone(), child, fox.metadata().to_vec()));
                    }
                }
            }
            self.spawn_experience_orbs(&dim, pos, 3);
        }
        for id in grown_babies {
            if self.mob_kind(id) == Some(TURTLE)
                && let Some(pos) = self.entity_position(id)
                && let Some(scute) = ItemStack::from_name("minecraft:turtle_scute", 1)
            {
                self.spawn_item_entity_in(&self.entity_dimension(id), scute, pos, 10);
            }
            let sulfur = self.mob_kind(id).is_some_and(MobKind::is_sulfur_cube);
            self.set_mob_baby(id, false);
            if self.mob_kind(id) == Some(crate::entity::ai::HAPPY_GHAST) {
                self.happy_ghast_sync_age_mode(id);
            }
            if sulfur {
                self.set_mob_cube_size(id, 2, true);
            }
        }

        for id in tadpoles {
            self.grow_tadpole(id);
        }
        for (id, puff, body, nearby) in puffers {
            for (target, bb, player) in nearby {
                let (x, y) = if player { (1., 0.5) } else { (0.3, 0.3) };
                let contact = crate::core::Aabb::new(
                    body.min_x - x,
                    body.min_y - y,
                    body.min_z - x,
                    body.max_x + x,
                    body.max_y + y,
                    body.max_z + x,
                );
                if contact.intersects(&bb)
                    && self.hurt(target, Some(id), DamageKind::Melee, 1. + f32::from(puff))
                {
                    self.apply_effect(target, "minecraft:poison", 60 * i32::from(puff), 0);
                    if player {
                        self.send_to(
                            target,
                            OutboundPacket::new(
                                ids::PLAY_CB_GAME_EVENT,
                                crate::protocol::packets::encode_game_event(9, 0.),
                            ),
                        );
                    }
                }
            }
        }
        // Apply deferred side effects
        for id in piglin_zombifications {
            self.convert_piglin_to_zombified(id);
        }
        for id in hoglin_zombifications {
            self.convert_hoglin_to_zoglin(id);
        }
        for (id, dim, target_pos) in brain_side_effects.piglin_barter_finish {
            self.finish_piglin_barter(id, &dim, target_pos);
        }
        for (id, item_eid) in brain_side_effects.piglin_pickups {
            self.pickup_piglin_item(id, item_eid);
        }
        for (dim, id, origin, vel, kind) in brain_side_effects.ranged_shots {
            self.spawn_projectile_in(&dim, id, kind, origin, vel);
        }
        for id in brain_side_effects.camel_instant_stands {
            self.camel_stand_up_instantly(id);
        }
        for (id, sit) in brain_side_effects.camel_poses {
            if sit {
                self.camel_sit_down(id);
            } else {
                self.camel_stand_up(id);
            }
        }
        for (id, dim, pos) in brain_side_effects.statues {
            self.copper_statue(id, &dim, pos).await;
        }
        for (dim, pos) in brain_side_effects.copper_chests {
            self.sync_copper_chest(&dim, pos).await;
        }
        for (dim, pos, state) in brain_side_effects.block_placements {
            self.set_world_block_in(&dim, pos, state).await;
        }
        for (dim, pos, name, volume) in brain_side_effects.sounds {
            if let Some(sound) = GameplayTables::global().sound_event_id(name) {
                let body = crate::protocol::packets::encode_sound(
                    sound,
                    6,
                    pos,
                    volume,
                    1.0,
                    self.current_tick as i64,
                );
                self.broadcast_within_range_in_dimension(
                    &dim,
                    pos,
                    -1,
                    32. * 32.,
                    OutboundPacket::new(ids::PLAY_CB_SOUND, body),
                );
            }
        }
        for (dim, eid, entries) in metadata_broadcasts {
            if let Ok(body) = encode_set_entity_data(eid, &entries) {
                self.broadcast_to_observers(
                    &dim,
                    eid,
                    false,
                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                );
            }
        }
        for (dim, mob_id) in melee_swings {
            self.broadcast_to_observers(
                &dim,
                mob_id,
                false,
                OutboundPacket::new(
                    ids::PLAY_CB_ANIMATE,
                    crate::protocol::packets::encode_animate(mob_id, 0),
                ),
            );
        }
        let mut kinetic_event_mobs: Vec<(String, EntityId)> = Vec::new();
        for (dim, mob_id, hit) in spear_hits {
            if !self.valid_mob_attack(mob_id, hit.target) {
                continue;
            }
            let mut affected = hit.knockback.is_some();
            if let Some(dmg) = hit.damage {
                affected |= self.hurt(hit.target, Some(mob_id), DamageKind::Melee, dmg);
            }
            if let Some(kb) = hit.knockback
                && let Some(vel) = self.entity_velocity(hit.target)
            {
                self.set_entity_velocity(
                    hit.target,
                    Vec3::new(vel.x + kb.x, (vel.y + kb.y).min(0.4), vel.z + kb.z),
                );
            }
            if hit.dismount {
                affected |= self.dismount_entity(hit.target);
            }
            if affected && !kinetic_event_mobs.iter().any(|(_, id)| *id == mob_id) {
                kinetic_event_mobs.push((dim, mob_id));
            }
        }
        for (dim, mob_id) in kinetic_event_mobs {
            self.broadcast_to_observers(
                &dim,
                mob_id,
                false,
                OutboundPacket::new(
                    ids::PLAY_CB_ENTITY_EVENT,
                    crate::protocol::packets::encode_entity_event(mob_id, 2),
                ),
            );
        }
        for (mob_id, target_id, dmg) in melee_attacks {
            if !self.valid_mob_attack(mob_id, target_id) {
                continue;
            }
            if self.hurt(target_id, Some(mob_id), DamageKind::Melee, dmg) {
                match self.mob_kind(mob_id) {
                    Some(k) if k.is_nautilus() => {
                        if let Some(away) = self.entity_velocity(mob_id)
                            && away.length_squared() > 1e-8
                        {
                            let speed = if k == crate::entity::ai::NAUTILUS {
                                0.6
                            } else {
                                0.5
                            };
                            self.apply_knockback_to(target_id, away, speed * k.move_speed() * 2.);
                        }
                    }
                    Some(BEE) => self.bee_sting(mob_id, target_id),
                    Some(crate::entity::ai::HOGLIN | crate::entity::ai::ZOGLIN) => {
                        self.hoglin_post_melee_hit(mob_id, target_id);
                    }
                    Some(MobKind::WitherSkeleton) => {
                        self.apply_effect(target_id, "minecraft:wither", 200, 0)
                    }
                    Some(crate::entity::ai::CAVE_SPIDER) => {
                        let duration = match self.level_data.difficulty {
                            2 => 140,
                            3 => 300,
                            _ => 0,
                        };
                        if duration > 0 {
                            self.apply_effect(target_id, "minecraft:poison", duration, 0);
                        }
                    }
                    Some(crate::entity::ai::HUSK) => {
                        let main_hand_empty = self
                            .entities
                            .get_comp::<HandEquipment>(mob_id)
                            .is_none_or(|h| h.main_hand.is_empty());
                        if main_hand_empty {
                            let duration = 140 * (self.effective_difficulty() as i32);
                            if duration > 0 {
                                self.apply_effect(target_id, "minecraft:hunger", duration, 0);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        for (source_id, target_id, dmg) in cube_attacks {
            if self.valid_mob_attack(source_id, target_id)
                && self.hurt(target_id, Some(source_id), DamageKind::Melee, dmg)
            {
                self.cube_attack_sound(source_id, target_id);
            }
        }
        for (guardian_id, target_id) in beam_attacks {
            if self.valid_mob_attack(guardian_id, target_id) {
                let elder = self.mob_kind(guardian_id) == Some(crate::entity::ai::ELDER);
                let magic = 1.
                    + if elder { 2. } else { 0. }
                    + if self.level_data.difficulty == 3 {
                        2.
                    } else {
                        0.
                    };
                // Paper applies the larger second hit only for the excess during invulnerability.
                if self.hurt(target_id, Some(guardian_id), DamageKind::Magic, magic)
                    && self.entity_health(target_id).is_some_and(|h| h > 0.)
                {
                    let delay = self
                        .with_living_mut(target_id, |l| std::mem::take(&mut l.invulnerable_ticks))
                        .unwrap_or_default();
                    if !self.hurt(
                        target_id,
                        Some(guardian_id),
                        DamageKind::Melee,
                        if elder { 8. } else { 6. } - magic,
                    ) {
                        self.with_living_mut(target_id, |l| l.invulnerable_ticks = delay);
                    }
                }
            }
        }
        for (eid, damage) in fall_damage {
            self.hurt(eid, None, DamageKind::Fall, damage);
        }
        for eid in water_damage {
            self.hurt(eid, None, DamageKind::Drown, 1.0);
        }
        for (eid, toward) in enderman_teleports {
            if let Some(target_pos) = toward {
                self.enderman_teleport_towards(eid, target_pos);
            } else {
                self.enderman_teleport(eid);
            }
        }
        for (dim, shooter_id, origin, vel, kind, potion) in ranged_shots {
            let shooter_kind = self.mob_kind(shooter_id);
            let target = self.mob_target(shooter_id).flatten();
            let witch_raider_target = shooter_kind == Some(MobKind::Witch)
                && target
                    .and_then(|tid| self.mob_kind(tid))
                    .is_some_and(MobKind::is_raider);
            if target.is_some_and(|target| self.valid_mob_attack(shooter_id, target))
                && let Some(id) = self.spawn_projectile_in(&dim, shooter_id, kind, origin, vel)
                && let Some(projectile) = self.entities.query_one_mut::<&mut ProjectileData>(id)
            {
                if kind == ProjectileKind::SplashPotion {
                    projectile.potion_name =
                        Some(potion.unwrap_or_else(|| "minecraft:poison".to_owned()));
                } else if kind == ProjectileKind::Arrow {
                    match shooter_kind {
                        Some(crate::entity::ai::BOGGED) => {
                            projectile.arrow.effect = Some(("minecraft:poison", 100, 0));
                        }
                        Some(crate::entity::ai::STRAY) => {
                            projectile.arrow.effect = Some(("minecraft:slowness", 600, 0));
                        }
                        Some(crate::entity::ai::PARCHED) => {
                            projectile.arrow.effect = Some(("minecraft:weakness", 600, 0));
                        }
                        Some(MobKind::WitherSkeleton) => {
                            projectile.arrow.burning = true;
                        }
                        _ => {}
                    }
                }
            }
            if witch_raider_target
                && let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(shooter_id)
            {
                combat.target_entity = None;
            }
        }
        for (id, dim) in expired_mites {
            if self.entities.despawn(id) {
                self.untrack_and_notify_removed(&dim, &[id]);
            }
        }
        for (dim, creeper_id, pos, radius) in explosions {
            self.entities.despawn(creeper_id);
            self.untrack_and_notify_removed(&dim, &[creeper_id]);
            self.trigger_explosion(
                &dim,
                Some(creeper_id),
                pos,
                radius,
                self.level_data.mob_griefing,
            )
            .await;
        }
    }

    /// NeutralMob.isAngryAt keys the player predicate by UUID. Missing
    /// entities remain remembered until the absolute deadline, and dead players
    /// keep anger unless `tell_neutral_mobs_player_died` forgave them (`forgive_dead_players`).
    fn anger_target(&self, mob: EntityId) -> Option<EntityId> {
        let mut combat = self.entities.get_comp_mut::<MobCombatTarget>(mob)?;
        let uuid = combat.angry_at?;
        if combat.anger_end_time <= self.current_tick {
            combat.angry_at = None;
            combat.anger_end_time = 0;
            return None;
        }
        let target = self.entities.id_by_uuid(uuid)?;
        if let Some(player) = self.entities.get_comp::<PlayerState>(target) {
            if self.level_data.difficulty == 0
                || !matches!(player.game_mode, GameMode::Survival | GameMode::Adventure)
            {
                combat.angry_at = None;
                combat.anger_end_time = 0;
                return None;
            }
            if self
                .entities
                .get_comp::<LivingStats>(target)
                .is_none_or(|living| living.dead)
            {
                // Player is currently dead: cannot target the corpse, but keep persistent anger
                // intact if `forgive_dead_players == false` so respawn resumes pursuit.
                return None;
            }
            return Some(target);
        }
        if self
            .entities
            .get_comp::<LivingStats>(target)
            .is_none_or(|living| living.dead)
        {
            combat.angry_at = None;
            combat.anger_end_time = 0;
            return None;
        }
        Some(target)
    }

    /// Paper `NeutralMob.isAngryAtAllPlayers`: true when `universal_anger` is enabled,
    /// the anger deadline is active, and no specific UUID is bound yet.
    fn is_angry_at_all_players(&self, mob: EntityId) -> bool {
        if !self.level_data.universal_anger {
            return false;
        }
        let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(mob) else {
            return false;
        };
        if combat.angry_at.is_some() {
            return false;
        }
        if combat.anger_end_time > self.current_tick {
            true
        } else {
            if combat.anger_end_time != 0 {
                combat.anger_end_time = 0;
            }
            false
        }
    }

    /// Paper `ServerPlayer.tellNeutralMobsThatIDied` + `NeutralMob.playerDied`.
    pub(super) fn tell_neutral_mobs_player_died(
        &mut self,
        player_id: EntityId,
        dim: &str,
        pos: Vec3,
    ) {
        if !self.level_data.forgive_dead_players {
            return;
        }
        let Some(player_uuid) = self.entity_uuid(player_id) else {
            return;
        };
        let bp = pos.block_pos();
        let area = crate::core::Aabb::new(
            f64::from(bp.x) - 32.0,
            f64::from(bp.y) - 10.0,
            f64::from(bp.z) - 32.0,
            f64::from(bp.x) + 33.0,
            f64::from(bp.y) + 11.0,
            f64::from(bp.z) + 33.0,
        );
        let to_forgive: Vec<(EntityId, MobKind)> = self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                &MobCore,
                &MobCombatTarget,
            )>()
            .iter()
            .filter(|(ident, tf, col, core, combat)| {
                ident.dimension == dim
                    && core.mob_kind.uses_persistent_anger()
                    && combat.angry_at == Some(player_uuid)
                    && area.intersects(&col.bounding_box(tf.position))
            })
            .map(|(ident, _, _, core, _)| (ident.id, core.mob_kind))
            .collect();
        for (mob_id, kind) in to_forgive {
            if let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(mob_id) {
                combat.hurt_by_target = None;
                combat.hurt_by_ticks = 0;
                combat.pending_retaliation = None;
                combat.angry_at = None;
                combat.anger_end_time = 0;
                combat.target_entity = None;
                combat.hurt_target_mob = None;
                combat.unseen_checks = 0;
                combat.reach_cache.reset();
                combat
                    .target_selector
                    .stop_flag(TargetGoal::registrations(kind), GOAL_TARGET);
            }
        }
    }

    /// Paper `ResetUniversalAngerTargetGoal.start` pack refresh when
    /// `alertOthersOfSameType` is true (`ZombifiedPiglin`, `Wolf`, `Bee`).
    fn alert_universal_anger_same_type(
        &self,
        source: EntityId,
        kind: MobKind,
        dim: &str,
        pos: Vec3,
        random: &mut crate::world::noise::LegacyRandomSource,
    ) {
        if !kind.universal_anger_alerts_same_type() {
            return;
        }
        let Some(range) = self
            .entities
            .get_comp::<MobCore>(source)
            .map(|core| core.follow_range)
        else {
            return;
        };
        let search = crate::core::Aabb::new(
            pos.x - range,
            pos.y - 10.0,
            pos.z - range,
            pos.x + 1.0 + range,
            pos.y + 11.0,
            pos.z + 1.0 + range,
        );
        let nearby: Vec<EntityId> = self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                &MobCore,
                &LivingStats,
            )>()
            .iter()
            .filter(|(ident, tf, col, core, living)| {
                ident.id != source
                    && ident.dimension == dim
                    && !living.dead
                    && core.mob_kind == kind
                    && search.intersects(&col.bounding_box(tf.position))
            })
            .map(|(ident, _, _, _, _)| ident.id)
            .collect();
        let defs = TargetGoal::registrations(kind);
        for other_id in nearby {
            if let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(other_id) {
                combat.hurt_by_target = None;
                combat.hurt_by_ticks = 0;
                combat.pending_retaliation = None;
                combat.angry_at = None;
                combat.target_entity = None;
                combat.hurt_target_mob = None;
                combat.anger_end_time =
                    self.current_tick + 400 + u64::from(random.next_u32_bounded(381));
                combat.unseen_checks = 0;
                combat.reach_cache.reset();
                combat.target_selector.stop_flag(defs, GOAL_TARGET);
            }
        }
    }

    /// HurtByTargetGoal.start broadcasts only for registrations with setAlertOthers.
    fn alert_nearby_mobs(
        &self,
        source: EntityId,
        kind: MobKind,
        dim: &str,
        pos: Vec3,
        attacker: EntityId,
    ) {
        let rabbit_alert = kind == crate::entity::ai::RABBIT
            && self
                .entities
                .get_comp::<crate::entity::components::RabbitState>(source)
                .is_some_and(|rabbit| rabbit.variant == 99);
        let polar_bear_baby_alert = kind == crate::entity::ai::POLAR_BEAR
            && self
                .entities
                .get_comp::<Ageable>(source)
                .is_some_and(|age| age.is_baby);
        if !(kind.is_zombie_family()
            || matches!(
                kind,
                MobKind::Wolf
                    | MobKind::Blaze
                    | MobKind::ZombifiedPiglin
                    | MobKind::Illusioner
                    | MobKind::Endermite
                    | crate::entity::ai::SILVERFISH
            )
            || kind == DOLPHIN
            || kind.entity_type_name() == "minecraft:bee"
            || rabbit_alert
            || polar_bear_baby_alert
            || kind == crate::entity::ai::PANDADATA)
        {
            return;
        }
        let owner = self.tame_owner(source);
        let Some(range) = self
            .entities
            .get_comp::<MobCore>(source)
            .map(|core| core.follow_range)
        else {
            return;
        };
        let alert_box = hurt_by_alert_box(pos, range);
        for (ident, tf, other_collider, core, living, other_age) in self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                &MobCore,
                &LivingStats,
                Option<&Ageable>,
            )>()
            .iter()
        {
            let id = ident.id;
            let same_alert_class = core.mob_kind == kind
                || (kind == MobKind::Zombie
                    && (matches!(core.mob_kind, MobKind::Drowned | MobKind::ZombieVillager)
                        || core.mob_kind.entity_type_name() == "minecraft:husk"));
            if id == source
                || id == attacker
                || ident.dimension != dim
                || living.dead
                || !same_alert_class
                || !alert_box.intersects(&other_collider.bounding_box(tf.position))
                || (kind == MobKind::Wolf && self.tame_owner(id) != owner)
                || (kind == crate::entity::ai::POLAR_BEAR
                    && other_age.is_some_and(|age| age.is_baby))
                || (kind == crate::entity::ai::PANDADATA
                    && !self
                        .entities
                        .get_comp::<crate::entity::components::PandaState>(id)
                        .is_some_and(|p| p.is_aggressive()))
                || self.ai_allies(id, attacker)
            {
                continue;
            }
            if let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(id)
                && combat.target_entity.is_none()
                && combat.pending_retaliation.is_none()
            {
                combat.hurt_by_target = Some(attacker);
                combat.hurt_by_ticks = 100;
                combat.pending_retaliation = Some(Retaliation::Alert);
            }
        }
    }

    /// OwnerHurtByTargetGoal and OwnerHurtTargetGoal only spend a timestamp
    /// when the selector starts the corresponding registration.
    fn protected_entity_target(&self, wolf: EntityId, goal: TargetGoal) -> Option<(EntityId, u64)> {
        if let Some(fox) = self.entities.get_comp::<FoxState>(wolf) {
            return fox.trusted.iter().flatten().find_map(|uuid| {
                let owner = self.entities.id_by_uuid(*uuid)?;
                let (attacker, tick) = self
                    .entities
                    .get_comp::<super::combat::CombatHistory>(owner)?
                    .attacked_by?;
                if fox.trusted.contains(&Some(attacker))
                    || self.current_tick.saturating_sub(tick) > 100
                    || fox.defended_at == Some(tick)
                {
                    return None;
                }
                Some((self.entities.id_by_uuid(attacker)?, tick))
            });
        }
        if let Some(h) = self.entities.get_comp::<EquineState>(wolf) {
            let owner = self.entities.get_comp::<Leashable>(wolf)?.leashed_to?;
            if self.mob_kind(owner)?.entity_type_name() != "minecraft:wandering_trader" {
                return None;
            }
            let (uuid, tick) = self
                .entities
                .get_comp::<super::combat::CombatHistory>(owner)?
                .attacked_by?;
            return (Some(tick) != h.defended_at && self.current_tick.saturating_sub(tick) <= 100)
                .then_some((self.entities.id_by_uuid(uuid)?, tick));
        }
        let tame = self.entities.get_comp::<Tameable>(wolf)?;
        if tame.sitting {
            return None;
        }
        let owner = self.tame_owner(wolf)?;
        let history = self
            .entities
            .get_comp::<super::combat::CombatHistory>(owner)?;
        let (uuid, tick) = match goal {
            TargetGoal::OwnerHurtBy => history.attacked_by.filter(|&(_, tick)| {
                self.current_tick.saturating_sub(tick) <= 100 && Some(tick) != tame.defended_at
            })?,
            TargetGoal::OwnerHurt => history
                .attacked
                .filter(|&(_, tick)| Some(tick) != tame.assisted_at)?,
            _ => return None,
        };
        let target = self.entities.id_by_uuid(uuid)?;
        match self.mob_kind(target) {
            Some(MobKind::Creeper | MobKind::Ghast) => return None,
            Some(MobKind::Wolf) if self.tame_owner(target) == Some(owner) => return None,
            Some(MobKind::Wolf) => {}
            _ if self.mob_owner_uuid(target).flatten().is_some() => return None,
            _ => {}
        }
        Some((target, tick))
    }

    fn mark_defense_event(&self, wolf: EntityId, event: Option<(TargetGoal, u64)>) {
        if let Some((_, tick)) = event
            && let Some(mut fox) = self.entities.get_comp_mut::<FoxState>(wolf)
        {
            fox.defended_at = Some(tick);
            fox.flags = 128;
            return;
        }
        if let Some((_, tick)) = event
            && let Some(mut h) = self.entities.get_comp_mut::<EquineState>(wolf)
        {
            h.defended_at = Some(tick);
            return;
        }
        if let Some((goal, tick)) = event
            && let Some(mut tame) = self.entities.get_comp_mut::<Tameable>(wolf)
        {
            match goal {
                TargetGoal::OwnerHurtBy => tame.defended_at = Some(tick),
                TargetGoal::OwnerHurt => tame.assisted_at = Some(tick),
                _ => unreachable!(),
            }
        }
    }

    /// Paper `Mob.canAttack` + `LivingEntity.canAttack` + species overrides
    /// (`IronGolem.canAttack`, `AbstractIllager.canAttack`).
    pub(super) fn mob_can_attack(&self, mob_kind: MobKind, target_id: EntityId) -> bool {
        let mut q = self.entities.query_one::<(
            &LivingStats,
            Option<&PlayerState>,
            Option<&MobCore>,
            Option<&Ageable>,
        )>(target_id);
        let Ok((living, player, target_mob, target_age)) = q.get() else {
            return false;
        };
        if living.dead {
            return false;
        }
        if let Some(player) = player {
            if self.level_data.difficulty == 0
                || !matches!(player.game_mode, GameMode::Survival | GameMode::Adventure)
            {
                return false;
            }
        }
        if let Some(target_mob) = target_mob {
            // Mob.canAttack: `!target.is(EntityTypes.GHAST)`.
            if target_mob.mob_kind == MobKind::Ghast {
                return false;
            }
            // IronGolem.canAttack: `!target.is(EntityTypes.CREEPER)`.
            if mob_kind == MobKind::IronGolem && target_mob.mob_kind == MobKind::Creeper {
                return false;
            }
            // Creeper.setTarget: `!(target instanceof Goat)`.
            if mob_kind == MobKind::Creeper
                && target_mob.mob_kind.entity_type_name() == "minecraft:goat"
            {
                return false;
            }
            // AbstractIllager.canAttack: `!(target instanceof AbstractVillager && target.isBaby())`.
            let is_illager = matches!(mob_kind, MobKind::Illusioner)
                || matches!(
                    mob_kind.entity_type_name(),
                    "minecraft:evoker" | "minecraft:vindicator" | "minecraft:pillager"
                );
            if is_illager
                && target_mob.mob_kind == MobKind::Villager
                && target_age.is_some_and(|a| a.is_baby)
            {
                return false;
            }
        }
        true
    }

    /// Paper `ServerLevel.sendBlockUpdated` -> `PathNavigation.shouldRecomputePath`: marks
    /// navigating mobs whose active path region intersects a collision-changing block edit.
    pub(super) fn notify_block_changed_for_navigation(
        &mut self,
        dim_id: &str,
        pos: BlockPos,
        old_state: u32,
        new_state: u32,
    ) {
        if old_state == new_state {
            return;
        }
        let shapes = BlockCollisionTable::global();
        if shapes.boxes(old_state) == shapes.boxes(new_state) {
            return;
        }
        for (ident, tf, nav) in self
            .entities
            .query_mut::<(&EntityIdentity, &Transform, &mut MobNavigation)>()
        {
            if ident.dimension == dim_id && nav.should_recompute_path(tf.position, pos) {
                nav.delayed_recompute = true;
            }
        }
    }

    /// Paper HurtByTargetGoal defaults to mustReach=false. Custom registrations
    /// can opt in without changing nearest-target acquisition or line of sight.
    pub fn set_mob_retaliation_must_reach(&mut self, id: EntityId, enabled: bool) -> bool {
        if !self.mob_kind(id).is_some_and(|kind| {
            TargetGoal::registrations(kind)
                .iter()
                .any(|d| d.goal == TargetGoal::HurtBy)
        }) {
            return false;
        }
        let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(id) else {
            return false;
        };
        combat.retaliation_must_reach = enabled;
        combat.reach_cache.reset();
        true
    }

    /// Explicit out-of-tick query. Gameplay probes use the same check with tick admission.
    pub fn mob_can_reach_target(&mut self, mob_id: EntityId, target_id: EntityId) -> bool {
        let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(mob_id) else {
            return false;
        };
        let mut rng = self
            .target_random
            .take()
            .unwrap_or_else(|| LegacyRandomSource::new(self.level_data.seed));
        let mut scratch = std::mem::take(&mut self.navigation_scratch);
        let result = self.check_target_reach(
            mob_id,
            target_id,
            &mut combat.reach_cache,
            &mut rng,
            &mut scratch.nav_eval,
            None,
        );
        self.navigation_scratch = scratch;
        self.target_random = Some(rng);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn check_target_reach(
        &self,
        mob_id: EntityId,
        target_id: EntityId,
        reach_cache: &mut crate::entity::ai::TargetReachCache,
        target_random: &mut LegacyRandomSource,
        scratch: &mut NavEvalScratch,
        budgeted: Option<hecs::Entity>,
    ) -> bool {
        let Some((dim_id, mob_kind, mob_pos, on_ground, collider, follow_range, max_fall)) = self
            .entities
            .query_one::<(
                &EntityIdentity,
                &MobCore,
                &Transform,
                &Collider,
                &LivingStats,
            )>(mob_id)
            .get()
            .ok()
            .map(|(ident, core, tf, col, living)| {
                (
                    ident.dimension.clone(),
                    core.mob_kind,
                    tf.position,
                    tf.on_ground,
                    *col,
                    core.follow_range,
                    max_mob_fall_distance(
                        core.mob_kind,
                        living.health,
                        living.max_health,
                        self.level_data.difficulty,
                        true,
                    ),
                )
            })
        else {
            return false;
        };
        let Some((target_dim, target_pos)) = self
            .entities
            .query_one::<(&EntityIdentity, &Transform)>(target_id)
            .get()
            .ok()
            .map(|(ident, tf)| (ident.dimension.clone(), tf.position))
        else {
            return false;
        };
        if dim_id != target_dim {
            return false;
        }
        reach_cache.select_target(target_id);
        if let Some(handle) = budgeted
            && reach_cache.remaining_passes() <= 1
            && !scratch
                .path_queue
                .admit(handle, &dim_id, RequestKey::Reach(target_id))
        {
            return false;
        }
        let nav_kind = navigation_kind(mob_kind);
        let sea_level = self.dimensions.get(&dim_id).map_or(63, |d| d.sea_level);
        let target_block = target_pos.block_pos();
        reach_cache.check(
            || target_random.next_u32_bounded(5),
            || {
                let goal_block = navigation_node(target_pos, nav_kind);
                let chunks = self
                    .dimensions
                    .get(&dim_id)
                    .map_or(&self.chunks, |d| &d.chunks);
                let cache = &mut OwnedChunkReadCache::new(chunks.clone());
                let in_water =
                    crate::entity::physics::body_fluid(collider.bounding_box(mob_pos), |p| {
                        cache.get_block(p)
                    })
                    .water();
                let cfg = PathEvalConfig::new(
                    mob_kind,
                    collider,
                    mob_pos,
                    on_ground,
                    in_water,
                    follow_range,
                    max_fall,
                    sea_level,
                    false,
                    0,
                );
                create_mob_path(cache, cfg, goal_block, scratch).and_then(|path| path.end_pos())
            },
            target_block,
        )
    }

    /// Earlier queued hits can kill or convert either participant in this tick.
    pub(super) fn valid_mob_attack(&self, attacker: EntityId, target: EntityId) -> bool {
        let mut source = self
            .entities
            .query_one::<(&EntityIdentity, &LivingStats)>(attacker);
        let mut victim = self
            .entities
            .query_one::<(&EntityIdentity, &LivingStats, Option<&PlayerState>)>(target);
        let (Ok((actor, stats)), Ok((other, health, player))) = (source.get(), victim.get()) else {
            return false;
        };
        attacker != target
            && !self.ai_allies(attacker, target)
            && !stats.dead
            && !health.dead
            && actor.dimension == other.dimension
            && player
                .is_none_or(|p| matches!(p.game_mode, GameMode::Survival | GameMode::Adventure))
    }

    /// SwellGoal.tick chooses the direction for the next Creeper.tick.
    #[allow(clippy::too_many_arguments)]
    fn tick_creeper_swell(
        &mut self,
        mob_id: EntityId,
        dim_id: &str,
        mob_pos: Vec3,
        eye: Vec3,
        cache: &mut OwnedChunkReadCache,
        sensing: &mut MobSensing,
        metadata_broadcasts: &mut Vec<MetadataBroadcast>,
    ) -> bool {
        let target = self
            .entities
            .get_comp::<CreeperState>(mob_id)
            .and_then(|c| c.swell_target);
        let can_swell = target.is_some_and(|target_id| {
            let mut query = self.entities.query_one::<(
                &EntityIdentity,
                &Transform,
                &LivingStats,
                Option<&PlayerState>,
            )>(target_id);
            let Ok((ident, tf, stats, player)) = query.get() else {
                return false;
            };
            swell_in_reach(
                mob_pos.distance_squared(tf.position),
                !stats.dead && stats.health > 0.,
                ident.dimension == dim_id
                    && player.is_none_or(|p| {
                        !matches!(p.game_mode, GameMode::Creative | GameMode::Spectator)
                    }),
                || {
                    sensing.has_line_of_sight(target_id, || {
                        mob_has_line_of_sight_cached(
                            cache,
                            eye,
                            self.target_eye(target_id, tf.position),
                        )
                    })
                },
            )
        });
        if let Some(c) = self.entities.query_one_mut::<&mut CreeperState>(mob_id) {
            Self::set_swell_direction(c, mob_id, dim_id, can_swell, metadata_broadcasts);
        }
        can_swell
    }

    fn set_swell_direction(
        creeper: &mut CreeperState,
        mob_id: EntityId,
        dim_id: &str,
        can_swell: bool,
        metadata_broadcasts: &mut Vec<MetadataBroadcast>,
    ) {
        let direction = if can_swell { 1 } else { -1 };
        if creeper.swell_dir != direction {
            creeper.swell_dir = direction;
            metadata_broadcasts.push((
                dim_id.to_owned(),
                mob_id,
                vec![(DATA_CREEPER_SWELL_DIR, EntityDataValue::VarInt(direction))],
            ));
        }
    }

    pub(super) fn creeper_sound(&self, dim: &str, pos: Vec3, name: &str, pitch: f32) {
        if let Some(sound) = GameplayTables::global().sound_event_id(name) {
            self.broadcast_within_range_in_dimension(
                dim,
                pos,
                -1,
                256.,
                OutboundPacket::new(
                    ids::PLAY_CB_SOUND,
                    crate::protocol::packets::encode_sound(
                        sound,
                        5,
                        pos,
                        1.,
                        pitch,
                        self.current_tick as i64,
                    ),
                ),
            );
        }
    }

    fn advance_creeper_fuse(
        &mut self,
        mob_id: EntityId,
        dim_id: &str,
        mob_pos: Vec3,
        metadata_broadcasts: &mut Vec<MetadataBroadcast>,
        explosions: &mut Vec<(String, EntityId, Vec3, f32)>,
    ) -> bool {
        if let Some(creeper) = self.entities.query_one_mut::<&mut CreeperState>(mob_id) {
            if creeper.ignited {
                Self::set_swell_direction(creeper, mob_id, dim_id, true, metadata_broadcasts);
            }
            let can_swell = creeper.swell_dir > 0;
            let primed = can_swell && creeper.fuse == 0;
            creeper.fuse = if can_swell {
                creeper.fuse.saturating_add(1)
            } else {
                creeper.fuse.saturating_sub(1)
            };
            let detonated = creeper.fuse >= creeper.max_fuse;
            if detonated {
                explosions.push((
                    dim_id.to_owned(),
                    mob_id,
                    mob_pos,
                    f32::from(creeper.explosion_radius) * if creeper.powered { 2. } else { 1. },
                ));
            }
            if primed {
                self.creeper_sound(dim_id, mob_pos, "minecraft:entity.creeper.primed", 0.5);
            }
            return detonated;
        }
        false
    }

    /// Evaluates Guardian laser beam charge via native [`GuardianState`] and [`MobCombatTarget`].
    /// Returns `true` when the guardian holds position to charge or fire its beam.
    #[allow(clippy::too_many_arguments)]
    fn tick_guardian_beam(
        &mut self,
        mob_id: EntityId,
        dim_id: &str,
        mob_pos: Vec3,
        eye: Vec3,
        nearest: Option<(EntityId, Vec3)>,
        cache: &mut OwnedChunkReadCache,
        sensing: &mut MobSensing,
        metadata_broadcasts: &mut Vec<MetadataBroadcast>,
        beam_attacks: &mut Vec<(EntityId, EntityId)>,
    ) -> bool {
        let beam_target = nearest.filter(|&(target_id, pos)| {
            if !self.mob_is_goal_running(mob_id, MobGoal::GuardianBeam)
                || (self.mob_kind(mob_id) == Some(MobKind::Guardian)
                    && mob_pos.distance_squared(pos) <= 9.)
            {
                return false;
            }
            let target_eye = self.target_eye(target_id, pos);
            sensing.has_line_of_sight(target_id, || {
                mob_has_line_of_sight_cached(cache, eye, target_eye)
            })
        });
        let previous = self
            .entities
            .get_comp::<GuardianState>(mob_id)
            .and_then(|g| g.beam_target);
        if let Some((target, _)) = beam_target {
            let duration = if self.mob_kind(mob_id) == Some(MobKind::Guardian) {
                80
            } else {
                60
            };
            let mut fired = false;
            let mut started = false;
            if let Some(guardian) = self.entities.query_one_mut::<&mut GuardianState>(mob_id) {
                if previous != Some(target) {
                    guardian.beam_ticks = 0;
                    guardian.warmup = 10;
                    guardian.beam_target = Some(target);
                }
                if guardian.warmup > 0 {
                    guardian.warmup -= 1;
                    started = guardian.warmup == 0;
                } else {
                    guardian.beam_ticks += 1;
                }
                fired = guardian.beam_ticks >= duration;
                if fired {
                    guardian.beam_ticks = 0;
                    guardian.beam_target = None;
                }
            }
            if started {
                self.marine_event(mob_id, 21);
                metadata_broadcasts.push((
                    dim_id.to_owned(),
                    mob_id,
                    vec![(DATA_GUARDIAN_ATTACK_TARGET, EntityDataValue::VarInt(target))],
                ));
            }
            if fired {
                beam_attacks.push((mob_id, target));
                self.stop_guardian_attack(mob_id);
                metadata_broadcasts.push((
                    dim_id.to_owned(),
                    mob_id,
                    vec![(DATA_GUARDIAN_ATTACK_TARGET, EntityDataValue::VarInt(0))],
                ));
            }
            return true;
        }
        if previous.is_some() {
            self.stop_guardian_attack(mob_id);
            if let Some(guardian) = self.entities.query_one_mut::<&mut GuardianState>(mob_id) {
                guardian.beam_ticks = 0;
                guardian.beam_target = None;
            }
            metadata_broadcasts.push((
                dim_id.to_owned(),
                mob_id,
                vec![(DATA_GUARDIAN_ATTACK_TARGET, EntityDataValue::VarInt(0))],
            ));
        }
        false
    }

    /// Evaluates ranged attack charge, firing, and skeleton strafing via native
    /// [`SkeletonRangedState`] and [`MobControls`]. Returns `true` when ranged movement replaces A* chase.
    #[allow(clippy::too_many_arguments)]
    fn tick_ranged_attack(
        &mut self,
        mob_id: EntityId,
        body_spec: NavigationBody,
        dim_id: &str,
        mob_pos: Vec3,
        eye: Vec3,
        target: Option<(EntityId, Vec3)>,
        cache: &mut OwnedChunkReadCache,
        sensing: &mut MobSensing,
        rng: &mut LegacyRandomSource,
        ranged_shots: &mut Vec<RangedShot>,
    ) -> bool {
        let mob_kind = body_spec.kind;
        let Some((target_id, target_pos)) = target else {
            if (mob_kind.is_abstract_skeleton() || mob_kind == MobKind::Illusioner)
                && let Some(ranged) = self
                    .entities
                    .query_one_mut::<&mut SkeletonRangedState>(mob_id)
            {
                ranged.reset_bow();
            }
            return false;
        };

        let dist_sq = mob_pos.distance_squared(target_pos);
        let target_eye = self.target_eye(target_id, target_pos);
        let has_los = sensing.has_line_of_sight(target_id, || {
            mob_has_line_of_sight_cached(cache, eye, target_eye)
        });
        if mob_kind == MobKind::Witch {
            let mut state = self
                .entities
                .get_comp::<SkeletonRangedState>(mob_id)
                .map(|s| *s)
                .unwrap_or_default();
            if has_los {
                state.bow_see_ticks = state.bow_see_ticks.saturating_add(1);
            } else {
                state.bow_see_ticks = 0;
            }
            let stop_nav = dist_sq <= 100.0 && state.bow_see_ticks >= 5;
            state.bow_attack_time -= 1;
            let mut fire = false;
            if state.bow_attack_time == 0 {
                if has_los {
                    state.bow_attack_time = 60;
                    fire = true;
                }
            } else if state.bow_attack_time < 0 {
                state.bow_attack_time = 60;
            }
            if let Some(mut ranged) = self.entities.get_comp_mut::<SkeletonRangedState>(mob_id) {
                *ranged = state;
            }
            if let Some(mut controls) = self.entities.get_comp_mut::<MobControls>(mob_id) {
                controls.look_control.set_look_at(target_eye, 30.0, 30.0);
            }
            if fire {
                let drinking = self
                    .entities
                    .get_comp::<WitchState>(mob_id)
                    .is_some_and(|w| w.using_item);
                if !drinking {
                    let target_is_raider = self.mob_kind(target_id).is_some_and(MobKind::is_raider);
                    let target_health = self
                        .entities
                        .get_comp::<LivingStats>(target_id)
                        .map_or(20.0, |l| l.health);
                    let target_vel = self.entities.velocity(target_id).unwrap_or(Vec3::ZERO);
                    let xd = target_pos.x + target_vel.x - mob_pos.x;
                    let yd = target_eye.y - 1.1 - mob_pos.y;
                    let zd = target_pos.z + target_vel.z - mob_pos.z;
                    let dist = xd.hypot(zd);
                    let potion = if target_is_raider {
                        if target_health <= 4.0 {
                            "minecraft:healing"
                        } else {
                            "minecraft:regeneration"
                        }
                    } else if dist >= 8.0 && !self.has_effect(target_id, "minecraft:slowness") {
                        "minecraft:slowness"
                    } else if target_health >= 8.0
                        && !self.has_effect(target_id, "minecraft:poison")
                    {
                        "minecraft:poison"
                    } else if dist <= 3.0
                        && !self.has_effect(target_id, "minecraft:weakness")
                        && rng.next_f32() < 0.25
                    {
                        "minecraft:weakness"
                    } else {
                        "minecraft:harming"
                    };
                    let speed = if dist <= 2.0 { 0.45 } else { 0.75 };
                    let origin = Vec3::new(mob_pos.x, eye.y - 0.1, mob_pos.z);
                    let aim = Vec3::new(xd, yd + dist * 0.2, zd);
                    let len = aim.length_squared().sqrt().max(1e-6);
                    let vel = Vec3::new(
                        aim.x / len * speed,
                        aim.y / len * speed,
                        aim.z / len * speed,
                    );
                    ranged_shots.push((
                        dim_id.to_owned(),
                        mob_id,
                        origin,
                        vel,
                        ProjectileKind::SplashPotion,
                        Some(potion.to_owned()),
                    ));
                }
            }
            if stop_nav {
                if let Some((nav, controls)) = self
                    .entities
                    .query_one_mut::<(&mut MobNavigation, &mut MobControls)>(mob_id)
                {
                    nav.stop();
                    controls.move_control.set_wait();
                }
                return true;
            }
            return false;
        }
        if mob_kind.is_abstract_skeleton() || mob_kind == MobKind::Illusioner {
            let interval = skeleton_bow_interval(mob_kind, self.level_data.difficulty);
            let (strafe, fired) = self
                .entities
                .query_one_mut::<&mut SkeletonRangedState>(mob_id)
                .map(|r| step_bow_goal(r, dist_sq, has_los, interval, rng))
                .unwrap_or((None, false));
            if fired {
                let target_height = self
                    .entities
                    .get_comp::<Collider>(target_id)
                    .map(|c| c.height)
                    .unwrap_or(1.8);
                let origin = Vec3::new(mob_pos.x, eye.y - 0.1, mob_pos.z);
                let vel = skeleton_arrow_velocity(
                    origin,
                    target_pos,
                    target_height,
                    self.level_data.difficulty,
                    rng,
                );
                ranged_shots.push((
                    dim_id.to_owned(),
                    mob_id,
                    origin,
                    vel,
                    ProjectileKind::Arrow,
                    None,
                ));
            }
            if let Some((forward, side)) = strafe {
                let dx = target_pos.x - mob_pos.x;
                let dz = target_pos.z - mob_pos.z;
                let y_rot_d = dz.atan2(dx).to_degrees() as f32 - 90.0;
                if let Some((nav, tf, controls)) =
                    self.entities
                        .query_one_mut::<(&mut MobNavigation, &mut Transform, &mut MobControls)>(
                            mob_id,
                        )
                {
                    nav.stop();
                    tf.yaw = rotate_towards(tf.yaw, y_rot_d, 30.0);
                    tf.dirty = true;
                    controls.move_control.strafe(forward, side);
                    controls.look_control.set_look_at(target_eye, 30.0, 30.0);
                }
                return true;
            }
            return false;
        }
        false
    }

    /// Reads the cached sky light level at `pos` in `dim_id` (0 for skylight-less dimensions).
    #[allow(dead_code)]
    pub(super) async fn get_sky_light_in(&self, dim_id: &str, pos: BlockPos) -> u8 {
        let Some(dim) = self.dimensions.get(dim_id) else {
            return 0;
        };
        let Ok(handle) = dim.chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return 0;
        };
        let chunk = handle.read().expect("chunk lock poisoned");
        if !chunk.has_skylight() {
            return 0;
        }
        if pos.y < chunk.min_y() || pos.y >= chunk.max_y() {
            return 15;
        }
        let sec_idx = ((pos.y - chunk.min_y()) >> 4) as usize;
        let ly = ((pos.y - chunk.min_y()) & 15) as usize;
        let lx = (pos.x & 15) as usize;
        let lz = (pos.z & 15) as usize;
        chunk
            .sky_light()
            .and_then(|l| l.get(sec_idx))
            .map_or(15, |layer| layer.get(lx, ly, lz))
    }

    /// Explicit provocation has no damage source. Bind it to the nearest
    /// eligible player once so that bystanders cannot inherit the anger.
    pub fn anger_enderman(&mut self, mob_id: EntityId) {
        if self.mob_kind(mob_id) != Some(MobKind::Enderman) || self.level_data.difficulty == 0 {
            return;
        }
        let (Some(dim), Some(pos)) = (
            self.entities.dimension(mob_id),
            self.entities.position(mob_id),
        ) else {
            return;
        };
        let Some(range) = self
            .entities
            .get_comp::<MobCore>(mob_id)
            .map(|core| core.follow_range)
        else {
            return;
        };
        let target = self
            .entities
            .query::<(&EntityIdentity, &Transform, &PlayerState, &LivingStats)>()
            .iter()
            .filter(|(ident, _, player, health)| {
                ident.dimension == dim
                    && !health.dead
                    && matches!(player.game_mode, GameMode::Survival | GameMode::Adventure)
                    && !self.ai_allies(mob_id, ident.id)
            })
            .map(|(ident, tf, _, _)| (pos.distance_squared(tf.position), ident.uuid))
            .filter(|(dist, _)| *dist <= range.powi(2))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let Some((_, uuid)) = target else {
            return;
        };
        if let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(mob_id) {
            combat.angry_at = Some(uuid);
            combat.anger_end_time = self.current_tick + 600;
        }
        if let Ok(body) = encode_set_entity_data(
            mob_id,
            &[(DATA_ENDERMAN_CREEPY, EntityDataValue::Boolean(true))],
        ) {
            self.broadcast_to_observers(
                &dim,
                mob_id,
                false,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
            );
        }
    }

    pub(super) fn sync_play_dead(&self, id: EntityId, dim: &str, active: bool) {
        if let Ok(body) = encode_set_entity_data(id, &[(19, EntityDataValue::Boolean(active))]) {
            self.broadcast_to_observers(
                dim,
                id,
                false,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
            );
        }
    }

    fn frog_variant(&self, dim: &str, pos: BlockPos) -> i32 {
        let Some(chunk) = self
            .chunks_for_dimension(dim)
            .get_loaded_sync(pos.chunk_pos())
        else {
            return 1;
        };
        let chunk = chunk.read().expect("chunk lock poisoned");
        let y = (pos.y - chunk.min_y()) as usize;
        let Some(section) = chunk.sections().get(y >> 4) else {
            return 1;
        };
        let id = section.get_biome(
            (pos.x & 15) as usize >> 2,
            (y & 15) >> 2,
            (pos.z & 15) as usize >> 2,
        );
        let Some(biome) = GameRegistries::global().biome_name_static(id) else {
            return 1;
        };
        let tags = crate::core::TagRegistry::global();
        if tags.has_tag(
            "worldgen/biome",
            "minecraft:spawns_cold_variant_frogs",
            biome,
        ) {
            0
        } else if tags.has_tag(
            "worldgen/biome",
            "minecraft:spawns_warm_variant_frogs",
            biome,
        ) {
            2
        } else {
            1
        }
    }

    fn grow_tadpole(&mut self, id: EntityId) {
        use crate::entity::aquatic::AquaticMob;
        let Some(kind) = MobKind::from_spawn_egg("minecraft:frog_spawn_egg") else {
            return;
        };
        let Some((ident, tf, fish, velocity, living)) = self.entities.query_one_mut::<(
            &EntityIdentity,
            &Transform,
            &AquaticMob,
            &Velocity,
            &LivingStats,
        )>(id) else {
            return;
        };
        if living.dead {
            return;
        }
        let (dim, pos, name, motion) = (
            ident.dimension.clone(),
            tf.position,
            fish.name.clone(),
            velocity.0,
        );
        // Release the old entity's chunk slot before creating the replacement.
        if self.entities.despawn(id) {
            self.untrack_and_notify_removed(&dim, &[id]);
            let frog = self.insert_mob(&dim, kind, pos, |builder| {
                builder
                    .get_mut::<&mut MobCore>()
                    .unwrap()
                    .persistence_required = true;
                builder.get_mut::<&mut AquaticMob>().unwrap().name = name;
                builder.add(Velocity(motion));
            });
            self.marine_sound(frog, "minecraft:entity.tadpole.grow_up");
        }
    }

    /// Spawns a baby animal from breeding and marks it persistent + `DATA_AGEABLE_BABY = 16`.
    pub fn spawn_baby_mob(
        &mut self,
        dim_id: &str,
        mob_kind: MobKind,
        pos: Vec3,
    ) -> Option<EntityId> {
        let id = self.spawn_mob_in(dim_id, mob_kind, pos)?;
        if let Some(core) = self.entities.query_one_mut::<&mut MobCore>(id) {
            core.persistence_required = true;
        }
        self.set_mob_baby(id, true);
        Some(id)
    }

    fn player_controls_mob_mount(
        &self,
        player_id: EntityId,
        mount_id: EntityId,
        mount_kind: MobKind,
    ) -> bool {
        if mount_kind.is_nautilus() {
            return self.mob_owner_uuid(mount_id).flatten().is_some()
                && self
                    .entities
                    .get_comp::<crate::entity::components::NautilusState>(mount_id)
                    .is_some_and(|n| n.saddle.is_some());
        }
        if mount_kind == crate::entity::ai::HAPPY_GHAST {
            return self.happy_ghast_has_harness(mount_id)
                && !self.happy_ghast_stays_still(mount_id);
        }
        if mount_kind.is_camel() {
            return self
                .entities
                .get_comp::<crate::entity::components::CamelState>(mount_id)
                .is_some_and(|c| c.saddle.is_some());
        }
        if mount_kind.is_equine() {
            return !mount_kind.is_llama()
                && self
                    .entities
                    .get_comp::<EquineState>(mount_id)
                    .is_some_and(|h| h.tamed && h.saddle.is_some());
        }
        if mount_kind == STRIDER
            && !self
                .entities
                .get_comp::<StriderState>(mount_id)
                .is_some_and(|s| s.saddle.is_some())
        {
            return false;
        }
        self.with_player(player_id, |player| match mount_kind {
            MobKind::Pig | STRIDER => {
                let regs = GameRegistries::global();
                [
                    player.inventory.held_item(),
                    player.inventory.get(crate::entity::OFFHAND_SLOT),
                ]
                .into_iter()
                .any(|stack| {
                    !stack.is_empty()
                        && regs.items.get_key_by_id(stack.item_id).is_some_and(|key| {
                            key.namespace() == "minecraft"
                                && key.path()
                                    == if mount_kind == STRIDER {
                                        "warped_fungus_on_a_stick"
                                    } else {
                                        "carrot_on_a_stick"
                                    }
                        })
                })
            }
            _ => matches!(
                mount_kind.entity_type_name(),
                "minecraft:horse"
                    | "minecraft:donkey"
                    | "minecraft:mule"
                    | "minecraft:camel"
                    | "minecraft:camel_husk"
                    | "minecraft:happy_ghast"
            ),
        })
        .unwrap_or(false)
    }

    /// Recomputes `Mob.updateControlFlags` for `mob_id` from its current passenger and vehicle.
    pub(super) fn refresh_mob_control_flags(&mut self, mob_id: EntityId) {
        let Some((dim, mob_kind, no_ai, mount)) = self
            .entities
            .query_one::<(&EntityIdentity, &MobCore, Option<&MobMount>)>(mob_id)
            .get()
            .ok()
            .map(|(ident, core, m)| {
                (
                    ident.dimension.clone(),
                    core.mob_kind,
                    core.no_ai,
                    m.copied().unwrap_or_default(),
                )
            })
        else {
            return;
        };

        let mut has_controller = false;
        if !no_ai && let Some(pid) = mount.passenger_id {
            if let Ok((p_ident, p_living, p_mob)) = self
                .entities
                .query_one::<(&EntityIdentity, &LivingStats, Option<&MobCore>)>(pid)
                .get()
                && !p_living.dead
                && p_ident.dimension == dim
            {
                if p_mob.is_some() {
                    has_controller = true;
                } else if p_ident.kind == EntityKind::Player {
                    has_controller = self.player_controls_mob_mount(pid, mob_id, mob_kind);
                }
            }
        }
        let in_boat = mount.vehicle_id.is_some_and(|vid| {
            self.entities
                .get_comp::<VehicleData>(vid)
                .is_some_and(|v| v.kind == VehicleKind::Boat)
        });

        if let Some((core, nav, intent, controls, age, ranged)) = self.entities.query_one_mut::<(
            &mut MobCore,
            &mut MobNavigation,
            &mut MoveIntent,
            Option<&mut MobControls>,
            Option<&mut Ageable>,
            Option<&mut SkeletonRangedState>,
        )>(mob_id)
        {
            let no_controller = !has_controller;
            core.goal_selector
                .set_control_enabled(GOAL_MOVE | GOAL_LOOK, no_controller);
            core.goal_selector
                .set_control_enabled(GOAL_JUMP, no_controller && !in_boat);
            let mut stopped_tempt = [false; 2];
            let mut stopped_breed = false;
            let mut stopped_ranged = false;
            let mut stopped_movement = false;
            core.goal_selector
                .stop_disabled(mob_goal_definitions(mob_kind), |def| {
                    stopped_movement |= def.flags & GOAL_MOVE != 0;
                    if let Some(slot) = def.goal.tempt_slot() {
                        stopped_tempt[slot] = true;
                    }
                    if def.goal == MobGoal::Breed {
                        stopped_breed = true;
                    }
                    if def.goal == MobGoal::RangedBow {
                        stopped_ranged = true;
                    }
                });
            if let Some(age) = age {
                for (slot, stopped) in stopped_tempt.into_iter().enumerate() {
                    if stopped {
                        age.tempt_cooldowns[slot] = tempt_cooldown();
                    }
                }
                if stopped_breed || has_controller {
                    age.breed_partner = None;
                    age.breed_checks = 0;
                }
            }
            if stopped_ranged && let Some(r) = ranged {
                r.reset_bow();
            }
            if stopped_movement || !no_controller {
                nav.stop();
                if !no_controller {
                    *intent = MoveIntent::default();
                    if let Some(controls) = controls {
                        controls.reset_inputs();
                    }
                }
            }
        }
    }

    fn sync_mounted_mobs(&mut self) {
        let mounted: Vec<(EntityId, MobMount)> = self
            .entities
            .query::<(&EntityIdentity, &MobMount)>()
            .iter()
            .map(|(ident, m)| (ident.id, *m))
            .collect();
        if mounted.is_empty() {
            return;
        }
        for (id, mount) in mounted {
            let dim = self.entity_dimension(id).to_owned();
            if let Some(vid) = mount.vehicle_id {
                let valid = self
                    .entities
                    .query_one::<(&EntityIdentity, Option<&LivingStats>)>(vid)
                    .get()
                    .ok()
                    .is_some_and(|(ident, l)| ident.dimension == dim && l.is_none_or(|s| !s.dead));
                if !valid {
                    let _ = self.dismount_entity(id);
                    continue;
                }
            }
            for pid in mount.passenger_list() {
                let valid = self
                    .entities
                    .query_one::<(&EntityIdentity, Option<&LivingStats>)>(pid)
                    .get()
                    .ok()
                    .is_some_and(|(ident, l)| ident.dimension == dim && l.is_none_or(|s| !s.dead));
                if !valid {
                    let _ = self.dismount_entity(pid);
                }
            }
            self.refresh_mob_control_flags(id);
        }
    }

    /// Routes controlling rider intents (`Mob` jockeys or `carrot_on_a_stick` `Pig` riders)
    /// onto their controlled `Mob` mount (`Mob.getMoveControl` / `ItemSteerable.travel`).
    fn forward_mounted_mob_intents(&mut self) {
        let pairs: Vec<(EntityId, EntityId, MobKind, bool)> = self
            .entities
            .query::<(&EntityIdentity, &MobCore, &MobMount)>()
            .iter()
            .filter_map(|(ident, core, mount)| {
                mount
                    .passenger_id
                    .map(|pid| (ident.id, pid, core.mob_kind, core.no_ai))
            })
            .collect();
        for (mount_id, passenger_id, mount_kind, no_ai) in pairs {
            if no_ai {
                continue;
            }
            if self.entities.get_comp::<MobCore>(passenger_id).is_some() {
                let rider_step = self
                    .entities
                    .query_one_mut::<(&Transform, &mut MoveIntent)>(passenger_id)
                    .map(|(tf, intent)| {
                        let taken = *intent;
                        *intent = MoveIntent::default();
                        (taken, tf.yaw)
                    });
                if let Some((step, yaw)) = rider_step {
                    if mount_kind.is_camel() {
                        let now = self.current_tick as i64;
                        if step.velocity.length_squared() > 1e-8
                            && self
                                .entities
                                .get_comp::<crate::entity::components::CamelState>(mount_id)
                                .is_some_and(|c| c.is_sitting() && !c.is_in_pose_transition(now))
                        {
                            self.camel_stand_up(mount_id);
                        }
                        if self.camel_refuses_to_move(mount_id) {
                            continue;
                        }
                    }
                    if let Some((tf, intent)) = self
                        .entities
                        .query_one_mut::<(&mut Transform, &mut MoveIntent)>(mount_id)
                    {
                        *intent = step;
                        if step.velocity.length_squared() > 1e-8 && (tf.yaw - yaw).abs() > 0.01 {
                            tf.yaw = yaw;
                            tf.dirty = true;
                        }
                    }
                }
            } else if self.player_controls_mob_mount(passenger_id, mount_id, mount_kind)
                && (mount_kind.is_equine()
                    || mount_kind.is_camel()
                    || mount_kind == crate::entity::ai::HAPPY_GHAST
                    || mount_kind.is_nautilus()
                    || matches!(mount_kind, MobKind::Pig | STRIDER))
                && let Some((yaw, pitch)) = self
                    .entities
                    .transform(passenger_id)
                    .map(|tf| (tf.yaw, tf.pitch))
            {
                if mount_kind == crate::entity::ai::HAPPY_GHAST {
                    self.steer_happy_ghast(mount_id, yaw, pitch);
                    continue;
                }
                if mount_kind.is_camel() {
                    self.steer_camel(mount_id, mount_kind, passenger_id, yaw, pitch);
                    continue;
                }
                if mount_kind.is_nautilus() {
                    self.steer_nautilus(mount_id, mount_kind, yaw, pitch);
                    continue;
                }
                if let Some((tf, intent, h)) =
                    self.entities
                        .query_one_mut::<(&mut Transform, &mut MoveIntent, &mut EquineState)>(
                            mount_id,
                        )
                {
                    let rad = f64::from(yaw).to_radians();
                    let axis = |mask: u8| f64::from(u8::from(h.input & mask != 0));
                    let x = (axis(4) - axis(8)) * 0.5 * mount_kind.move_speed();
                    let z = (axis(1) - axis(2)) * mount_kind.move_speed();
                    let z = if z < 0. { z * 0.25 } else { z };
                    tf.yaw = yaw;
                    tf.pitch = pitch * 0.5;
                    tf.dirty = true;
                    intent.velocity = Vec3::new(
                        x * rad.cos() - z * rad.sin(),
                        0.,
                        z * rad.cos() + x * rad.sin(),
                    );
                    intent.jump = tf.on_ground && h.jump > 0.;
                    if intent.jump {
                        intent.jump_velocity = Some(0.7 * f64::from(std::mem::take(&mut h.jump)));
                    }
                    continue;
                }
                let speed = self
                    .entities
                    .get_comp_mut::<StriderState>(mount_id)
                    .map_or_else(
                        || mount_kind.move_speed() * 0.55,
                        |mut s| s.tick_ridden_speed(),
                    );
                if let Some((tf, intent)) = self
                    .entities
                    .query_one_mut::<(&mut Transform, &mut MoveIntent)>(mount_id)
                {
                    let rad = f64::from(yaw).to_radians();
                    if mount_kind == STRIDER {
                        tf.pitch = pitch * 0.5;
                        tf.dirty = true;
                    }
                    let speed = if mount_kind == STRIDER && tf.on_ground {
                        super::strider_ai::ground_input(speed)
                    } else {
                        speed
                    };
                    intent.velocity = Vec3::new(-rad.sin() * speed, 0.0, rad.cos() * speed);
                    intent.jump = false;
                    if (tf.yaw - yaw).abs() > 0.01 {
                        tf.yaw = yaw;
                        tf.dirty = true;
                    }
                }
            }
        }
    }
    /// Paper EAR 2 `Mob.inactiveTick` + `AgeableMob.inactiveTick`: ages inactive juveniles and
    /// ticks `targetSelector` / `goalSelector` every 3rd inactive tick without stepping movement.
    #[allow(clippy::too_many_arguments)]
    fn tick_inactive_mobs(
        &mut self,
        grazing: &mut Vec<(EntityId, String, BlockPos, bool)>,
        perception: &Perception,
        dim_cache: &mut OwnedDimChunkCache,
        is_daytime: bool,
        grown_babies: &mut Vec<EntityId>,
        target_random: &mut LegacyRandomSource,
        nav_eval: &mut NavEvalScratch,
        sensing: &mut MobSensing,
        brain_side_effects: &mut BrainSideEffects,
    ) {
        for &(mob_id, mob_handle) in &perception.inactive_mobs {
            let Some((
                dim_id,
                mob_kind,
                follow_range,
                collider,
                mob_pos,
                aware,
                no_ai,
                target_due,
                goal_due,
                mut previous_target,
                hurt_by_target,
                owner_uuid,
            )) = self
                .entities
                .query_handle_mut::<(
                    &EntityIdentity,
                    &Transform,
                    &Collider,
                    &mut MobCore,
                    &mut MoveIntent,
                    &mut MobCombatTarget,
                    Option<&mut Ageable>,
                    Option<&Tameable>,
                    Option<&crate::entity::aquatic::AquaticMob>,
                )>(mob_handle)
                .map(
                    |(ident, tf, col, core, intent, combat, age, tame, aquatic)| {
                        *intent = MoveIntent::default();
                        let age_locked = aquatic.is_some_and(|f| f.age_locked);
                        if let Some(age) = age {
                            age.panic_ticks = age.panic_ticks.saturating_sub(1);
                            if !age_locked && !age.age_locked && age.age_ticks != 0 {
                                age.age_ticks -= age.age_ticks.signum();
                                if age.is_baby && age.age_ticks == 0 {
                                    grown_babies.push(mob_id);
                                }
                            }
                        }
                        let ai_ok = core.aware && !core.no_ai;
                        let goal_due = ai_ok && core.goal_selector.inactive_tick();
                        combat.age_attacker_memory();
                        let target_due = ai_ok && combat.target_selector.inactive_tick();
                        (
                            ident.dimension.clone(),
                            core.mob_kind,
                            core.follow_range,
                            *col,
                            tf.position,
                            core.aware,
                            core.no_ai,
                            target_due,
                            goal_due,
                            combat.target_entity,
                            combat.hurt_by_target,
                            tame.and_then(|t| t.owner_uuid),
                        )
                    },
                )
            else {
                continue;
            };

            if !aware || no_ai {
                continue;
            }
            if mob_uses_brain(mob_kind) {
                if mob_kind == MobKind::Villager
                    && self
                        .dimensions
                        .get(&dim_id)
                        .is_some_and(|d| d.entity_activation.tick_inactive_villagers)
                {
                    self.tick_brain_mob(
                        mob_id,
                        mob_handle,
                        mob_kind,
                        &dim_id,
                        collider,
                        follow_range,
                        is_daytime,
                        dim_cache.for_dim(&dim_id),
                        nav_eval,
                        sensing,
                        target_random,
                        &mut Vec::new(),
                        &mut Vec::new(),
                        brain_side_effects,
                    );
                }
                continue;
            }
            if !target_due && let Some(id) = hurt_by_target {
                nav_eval
                    .path_queue
                    .renew(mob_handle, &dim_id, RequestKey::Reach(id));
            }
            let is_throttled = self
                .dimensions
                .get(&dim_id)
                .and_then(|d| d.runtime.inactive_mob_goal_selector_throttle_rate)
                .filter(|&rate| rate > 0)
                .is_some_and(|rate| {
                    let Some(nav) = self
                        .entities
                        .query_handle_mut::<&mut MobNavigation>(mob_handle)
                    else {
                        return false;
                    };
                    let counter = nav.inactive_goal_throttle_counter;
                    nav.inactive_goal_throttle_counter = counter.wrapping_add(1);
                    !counter.is_multiple_of(rate)
                });
            let goal_due = goal_due && !is_throttled;
            if !goal_due
                && let Some((id, _)) = self
                    .entities
                    .get_comp::<Ageable>(mob_id)
                    .and_then(|age| age.follow_parent)
            {
                nav_eval
                    .path_queue
                    .renew(mob_handle, &dim_id, RequestKey::FollowParent(id));
            }
            if !target_due && !goal_due {
                continue;
            }
            if mob_kind.entity_type_name() == "minecraft:ender_dragon" || mob_kind == MobKind::Giant
            {
                continue;
            }

            let neutral = mob_kind.uses_persistent_anger();
            let angry_at = neutral.then(|| self.anger_target(mob_id)).flatten();
            let is_universally_angry = neutral && self.is_angry_at_all_players(mob_id);
            let can_target = match mob_kind {
                FOX => true,
                k if k.is_llama() => true,
                crate::entity::ai::OCELOT
                | crate::entity::ai::RABBIT
                | crate::entity::ai::POLAR_BEAR
                | crate::entity::ai::PANDADATA => true,
                MobKind::Cat => owner_uuid.is_none(),
                MobKind::IronGolem => true,
                BEE if self
                    .entities
                    .get_comp::<BeeState>(mob_id)
                    .is_some_and(|b| b.stung) =>
                {
                    false
                }
                BEE => {
                    angry_at.is_some()
                        || is_universally_angry
                        || self
                            .entities
                            .get_comp::<MobCombatTarget>(mob_id)
                            .is_some_and(|c| c.pending_retaliation.is_some())
                }
                DOLPHIN => self.mob_is_baby(mob_id) != Some(true),
                MobKind::Wolf => true,
                _ if neutral => {
                    is_universally_angry
                        || angry_at.is_some()
                        || hurt_by_target.is_some()
                        || previous_target.is_some()
                }
                _ => mob_kind.is_hostile() && !TargetGoal::registrations(mob_kind).is_empty(),
            };
            let rabbit_evil = mob_kind == crate::entity::ai::RABBIT
                && self
                    .entities
                    .get_comp::<crate::entity::components::RabbitState>(mob_id)
                    .is_some_and(|rabbit| rabbit.variant == 99);
            let polar_baby = mob_kind == crate::entity::ai::POLAR_BEAR
                && self
                    .entities
                    .get_comp::<Ageable>(mob_id)
                    .is_some_and(|age| age.is_baby);
            let polar_attack_players_ready = mob_kind == crate::entity::ai::POLAR_BEAR
                && !polar_baby
                && self.polar_bear_has_nearby_baby(mob_id, &dim_id, mob_pos);
            let range = if mob_kind == MobKind::Phantom {
                64.0
            } else {
                follow_range
            };
            let live_range = if mob_kind == MobKind::Phantom {
                128.0
            } else {
                range
            };
            let mut eye = mob_pos;
            eye.y += mob_kind.eye_height() * (collider.height / mob_kind.dimensions().1);
            let can_float = goal_due && goals_for_mob(mob_kind).contains(&MobGoal::Float) && {
                let cache = dim_cache.for_dim(&dim_id);
                mob_can_float(
                    mob_kind,
                    body_fluid(collider.bounding_box(mob_pos), |p| cache.get_block(p)),
                    eye.y - mob_pos.y,
                )
            };
            let can_climb_snow = goal_due
                && if mob_kind == MobKind::Endermite {
                    self.entities
                        .get_comp_mut::<EndermiteState>(mob_id)
                        .is_some_and(|mut mite| {
                            endermite_can_climb(
                                dim_cache.for_dim(&dim_id),
                                mob_pos,
                                collider,
                                &mut mite.in_powder_snow,
                            )
                        })
                } else if mob_kind == crate::entity::ai::SILVERFISH {
                    self.entities
                        .get_comp_mut::<SilverfishState>(mob_id)
                        .is_some_and(|mut sf| {
                            endermite_can_climb(
                                dim_cache.for_dim(&dim_id),
                                mob_pos,
                                collider,
                                &mut sf.in_powder_snow,
                            )
                        })
                } else if mob_kind == FOX {
                    self.entities
                        .get_comp_mut::<FoxState>(mob_id)
                        .is_some_and(|mut fox| {
                            endermite_can_climb(
                                dim_cache.for_dim(&dim_id),
                                mob_pos,
                                collider,
                                &mut fox.in_powder_snow,
                            )
                        })
                } else if mob_kind == crate::entity::ai::RABBIT {
                    self.entities
                        .get_comp_mut::<crate::entity::components::RabbitState>(mob_id)
                        .is_some_and(|mut rabbit| {
                            endermite_can_climb(
                                dim_cache.for_dim(&dim_id),
                                mob_pos,
                                collider,
                                &mut rabbit.in_powder_snow,
                            )
                        })
                } else {
                    false
                };
            let can_see_sky = goal_due
                && (mob_kind == FOX || mob_kind.is_abstract_skeleton())
                && dim_cache.get_sky_light_if_dim(&dim_id, mob_pos.block_pos()) >= 15;
            let spider_in_light = mob_kind.is_spider()
                && self.spider_in_light(&dim_id, eye, dim_cache.for_dim(&dim_id));
            let drowned_bright = mob_kind == MobKind::Drowned && self.is_bright_outside(&dim_id);
            let drowned_in_water = mob_kind == MobKind::Drowned
                && self.entity_in_water(mob_id, mob_pos, dim_cache.for_dim(&dim_id));
            let inactive_fluid = {
                let cache = dim_cache.for_dim(&dim_id);
                body_fluid(collider.bounding_box(mob_pos), |p| cache.get_block(p))
            };
            let inactive_on_ground = self
                .entities
                .get_comp::<Transform>(mob_id)
                .is_some_and(|tf| tf.on_ground);
            let mut eligible = |id, pos: Vec3, check_sight: bool, require_water: bool| {
                if self.ai_allies(mob_id, id) || !self.mob_can_attack(mob_kind, id) {
                    return false;
                }
                let cache = dim_cache.for_dim(&dim_id);
                if require_water && !self.entity_in_water(id, pos, cache) {
                    return false;
                }
                !check_sight || mob_has_line_of_sight_cached(cache, eye, self.target_eye(id, pos))
            };

            // Mob.inactiveTick runs goalSelector before targetSelector, unlike
            // serverAiStep. New targets can drive actions only on a later pass.
            let mut parent = None;
            let mut panic_goal = None;
            if goal_due {
                let holds_bow = self
                    .entities
                    .get_comp::<HandEquipment>(mob_id)
                    .is_some_and(|h| h.holds_bow());
                let is_sitting = self
                    .entities
                    .get_comp::<Tameable>(mob_id)
                    .is_some_and(|t| t.sitting);
                let holds_trident = self
                    .entities
                    .get_comp::<HandEquipment>(mob_id)
                    .is_some_and(|h| h.holds_trident());
                let sea_level = self.dimensions.get(&dim_id).map_or(63, |d| d.sea_level);
                let mut inactive_nav = NavEvalScratch::default();
                let state = self.update_mob_action_goals(
                    &ActionGoalInputs {
                        puffer_threat: false,
                        zombie: Default::default(),
                        eye,
                        mob_id,
                        kind: mob_kind,
                        dim: &dim_id,
                        pos: mob_pos,
                        perception,
                        has_target: previous_target.is_some(),
                        in_liquid: inactive_fluid != crate::entity::physics::Fluid::Dry,
                        on_ground: inactive_on_ground,
                        holds_bow,
                        holds_trident,
                        in_water: drowned_in_water,
                        drowned_bright,
                        drowned_ok_target: mob_kind == MobKind::Drowned && !drowned_bright,
                        sea_level,
                        enderman_frozen: false,
                        enderman_carried: None,
                        is_sitting,
                        owner_distance: None,
                        can_float,
                        can_climb_snow,
                        spider_in_light,
                        can_swell: false,
                        avoid_ocelot: None,
                        avoid_cat: None,
                        avoid_armadillo: None,
                        avoid_wolf: None,
                        bright: self.is_bright_outside(&dim_id) && !self.has_sun_protection(mob_id),
                        on_fire: !mob_kind.is_fire_immune()
                            && self
                                .entities
                                .get_comp::<LivingStats>(mob_id)
                                .is_some_and(|c| c.fire_ticks > 0),
                        can_see_sky,
                    },
                    true,
                    target_random,
                    &mut inactive_nav,
                );
                if state.dropped_target {
                    previous_target = None;
                }
                if state.idle_goal == Some(MobGoal::Panic) {
                    panic_goal = state.panic_start.or_else(|| self.active_block_goal(mob_id));
                }
                if state.eat_start || state.eat_now {
                    grazing.push((mob_id, dim_id.clone(), mob_pos.block_pos(), state.eat_start));
                }
                if matches!(state.idle_goal, None | Some(MobGoal::RandomStroll)) {
                    parent = state.parent;
                }
            }

            if target_due {
                let live_target_any_range = |id| {
                    let mut query = self.entities.query_one::<(
                        &EntityIdentity,
                        &Transform,
                        &LivingStats,
                        Option<&PlayerState>,
                    )>(id);
                    let Ok((ident, tf, living, player)) = query.get() else {
                        return None;
                    };
                    (can_target
                        && id != mob_id
                        && self.mob_can_attack(mob_kind, id)
                        && ident.dimension == dim_id
                        && !living.dead
                        && player.is_none_or(|p| {
                            matches!(p.game_mode, GameMode::Survival | GameMode::Adventure)
                                && (mob_kind != MobKind::Piglin
                                    || !player_wearing_gold_armor_data(p))
                        }))
                    .then_some((id, tf.position))
                };
                let live_target = |id| {
                    live_target_any_range(id)
                        .filter(|(_, pos)| within_follow_range(mob_pos, *pos, live_range))
                };
                let mut nearest = previous_target
                    .and_then(live_target)
                    .filter(|(id, pos)| eligible(*id, *pos, false, false));
                let mut alert_attacker = None;
                let mut reset_universal_anger = false;
                if let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(mob_id) {
                    let fox_defs;
                    let definitions = if mob_kind == FOX {
                        fox_defs = self.fox_targets(mob_id);
                        &fox_defs[..]
                    } else {
                        TargetGoal::registrations(mob_kind)
                    };
                    if nearest.is_none()
                        && let Some(hurt_id) = hurt_target_fallback(&combat, definitions)
                    {
                        nearest = live_target(hurt_id)
                            .filter(|(id, pos)| eligible(*id, *pos, false, false));
                    }
                    nearest = nearest.filter(|&(id, pos)| {
                        retains_target_in_sight_memory(&mut combat, mob_kind, || {
                            eligible(id, pos, true, false)
                        })
                    });
                    let retained = nearest;
                    let combat = &mut *combat;
                    let mut owner_event = None;
                    let pending = combat.pending_retaliation;
                    let mob_box = collider.bounding_box(mob_pos);
                    let changes = combat.target_selector.update(
                        definitions,
                        |def| {
                            let goal = def.goal;
                            if mob_kind == crate::entity::ai::RABBIT
                                && !rabbit_evil
                                && !(goal == TargetGoal::HurtBy
                                    && pending == Some(Retaliation::Alert))
                            {
                                return false;
                            }
                            if goal == TargetGoal::ResetUniversalAnger {
                                return self.level_data.universal_anger
                                    && pending == Some(Retaliation::Direct)
                                    && hurt_by_target
                                        .is_some_and(|id| self.entities.player(id).is_some());
                            }
                            if !can_target
                                || (spider_in_light && matches!(goal, TargetGoal::Nearest(_)))
                                || !can_scan_target(
                                    mob_kind,
                                    goal,
                                    target_random,
                                    &mut combat.phantom_scan_delay,
                                )
                            {
                                return false;
                            }
                            let candidate = match goal {
                                TargetGoal::OwnerHurtBy | TargetGoal::OwnerHurt => self
                                    .protected_entity_target(mob_id, goal)
                                    .and_then(|(id, tick)| {
                                        let pair = live_target(id)
                                            .filter(|(id, pos)| eligible(*id, *pos, true, false))?;
                                        owner_event = Some((goal, tick));
                                        Some(pair)
                                    }),
                                TargetGoal::HurtBy => retaliation_target(
                                    pending,
                                    hurt_by_target,
                                    self.level_data.universal_anger,
                                    |id| self.entities.player(id).is_some(),
                                )
                                .and_then(live_target_any_range)
                                .filter(|(id, pos)| {
                                    !(mob_kind == MobKind::Witch
                                        && self.mob_kind(*id).is_some_and(MobKind::is_raider))
                                        && eligible(*id, *pos, false, false)
                                }),
                                TargetGoal::EndermanLookForPlayer => {
                                    perception.players.get(&dim_id).and_then(|grid| {
                                        grid.nearest_attackable_player(
                                            mob_kind,
                                            mob_pos,
                                            eye,
                                            range,
                                            |id, pos, _| {
                                                (angry_at == Some(id) || is_universally_angry)
                                                    && eligible(id, pos, false, false)
                                            },
                                        )
                                    })
                                }
                                TargetGoal::PhantomAttackPlayer => {
                                    let only_insomniacs = self
                                        .dimensions
                                        .get(&dim_id)
                                        .and_then(|d| d.runtime.phantoms_only_attack_insomniacs)
                                        .unwrap_or(true);
                                    let insomnia_ticks = self
                                        .dimensions
                                        .get(&dim_id)
                                        .and_then(|d| d.runtime.player_insomnia_start_ticks)
                                        .unwrap_or(72_000);
                                    perception.players.get(&dim_id).and_then(|grid| {
                                        grid.phantom_attack_players(
                                            mob_kind,
                                            mob_pos,
                                            collider.half_width,
                                            collider.height,
                                            range,
                                            |id, pos| {
                                                let insomniac =
                                                    self.entities.player(id).is_some_and(|p| {
                                                        insomnia_ticks > 0
                                                            && i32::try_from(
                                                                p.time_since_rest.max(1),
                                                            )
                                                            .unwrap_or(i32::MAX)
                                                                >= insomnia_ticks
                                                    });
                                                (!only_insomniacs || insomniac)
                                                    && eligible(id, pos, true, false)
                                            },
                                        )
                                    })
                                }
                                TargetGoal::WitchHealRaiders => {
                                    match self
                                        .entities
                                        .get_comp::<WitchState>(mob_id)
                                        .map(|s| (s.raid_active, s.heal_raiders_cooldown))
                                    {
                                        Some((raid_active, cooldown))
                                            if cooldown <= 0
                                                && target_random.next(1) != 0
                                                && raid_active =>
                                        {
                                            self.nearest_witch_healable_raider(
                                                mob_id,
                                                &dim_id,
                                                mob_pos,
                                                eye,
                                                range,
                                                |id, pos| eligible(id, pos, true, false),
                                            )
                                        }
                                        _ => None,
                                    }
                                }
                                TargetGoal::PolarBearAttackPlayers => {
                                    if !polar_attack_players_ready {
                                        None
                                    } else {
                                        perception.players.get(&dim_id).and_then(|grid| {
                                            grid.nearest_attackable_player(
                                                mob_kind,
                                                mob_pos,
                                                eye,
                                                range * 0.5,
                                                |id, pos, _| eligible(id, pos, true, false),
                                            )
                                        })
                                    }
                                }
                                TargetGoal::Nearest(TargetClass::Player) => {
                                    perception.players.get(&dim_id).and_then(|grid| {
                                        grid.nearest_attackable_player(
                                            mob_kind,
                                            mob_pos,
                                            eye,
                                            range,
                                            |id, pos, gold| {
                                                (!neutral
                                                    || angry_at == Some(id)
                                                    || is_universally_angry)
                                                    && (mob_kind != MobKind::Piglin || !gold)
                                                    && ((!matches!(
                                                        mob_kind,
                                                        MobKind::Ghast | MobKind::MagmaCube
                                                    ) && mob_kind.entity_type_name()
                                                        != "minecraft:slime")
                                                        || (mob_pos.y - pos.y).abs() <= 4.0)
                                                    && !(mob_kind == MobKind::Witch
                                                        && self
                                                            .entities
                                                            .get_comp::<WitchState>(mob_id)
                                                            .is_some_and(|w| {
                                                                w.heal_raiders_cooldown > 0
                                                            }))
                                                    && eligible(id, pos, true, drowned_bright)
                                            },
                                        )
                                    })
                                }
                                TargetGoal::Nearest(
                                    TargetClass::WolfPrey | TargetClass::BabyTurtle,
                                ) if mob_kind == MobKind::Wolf && owner_uuid.is_some() => None,
                                TargetGoal::Nearest(class) => perception.nearest_mob(
                                    class,
                                    &self.entities,
                                    &dim_id,
                                    mob_box,
                                    mob_pos,
                                    eye,
                                    range,
                                    |id, pos| {
                                        (!mob_kind.is_llama()
                                            || class != TargetClass::Wolf
                                            || (self.mob_owner_uuid(id).flatten().is_none()
                                                && mob_pos.distance_squared(pos)
                                                    <= (range * 0.25).powi(2)))
                                            && (class != TargetClass::BabyTurtle
                                                || self.turtle_on_land(id, &dim_id, pos))
                                            && (class != TargetClass::Fox || !polar_baby)
                                            && eligible(
                                                id,
                                                pos,
                                                !mob_kind.is_feline() && mob_kind != MobKind::Wolf,
                                                false,
                                            )
                                    },
                                ),
                                TargetGoal::ResetUniversalAnger => unreachable!(),
                            };
                            if ((goal == TargetGoal::HurtBy && combat.retaliation_must_reach)
                                || goal == TargetGoal::PolarBearAttackPlayers)
                                && let Some((id, _)) = candidate
                            {
                                if !self.check_target_reach(
                                    mob_id,
                                    id,
                                    &mut combat.reach_cache,
                                    target_random,
                                    nav_eval,
                                    Some(mob_handle),
                                ) {
                                    return false;
                                }
                            }
                            if candidate.is_some() {
                                nearest = candidate;
                            }
                            candidate.is_some()
                        },
                        |def| def.goal != TargetGoal::ResetUniversalAnger && retained.is_some(),
                    );
                    if changes.started.iter().any(|&slot| {
                        definitions
                            .iter()
                            .any(|d| d.slot == slot && d.goal == TargetGoal::WitchHealRaiders)
                    }) && let Some(mut witch) = self.entities.get_comp_mut::<WitchState>(mob_id)
                    {
                        witch.heal_raiders_cooldown = reduced_tick_delay(200) as i32;
                    }
                    alert_attacker = consume_started_retaliation(
                        combat,
                        definitions,
                        &changes.started,
                        hurt_by_target,
                    );
                    if polar_baby && alert_attacker.is_some() {
                        nearest = None;
                        combat.target_entity = None;
                        combat.hurt_target_mob = None;
                        combat.target_selector.stop_flag(definitions, GOAL_TARGET);
                    }
                    sync_hurt_target_mob(
                        combat,
                        definitions,
                        &changes.started,
                        &changes.stopped,
                        nearest.map(|(id, _)| id),
                    );
                    if changes.started.iter().any(|&slot| {
                        definitions
                            .iter()
                            .any(|d| d.slot == slot && d.goal == TargetGoal::ResetUniversalAnger)
                    }) {
                        reset_universal_anger = true;
                        combat.hurt_by_target = None;
                        combat.hurt_by_ticks = 0;
                        combat.pending_retaliation = None;
                        combat.angry_at = None;
                        combat.target_entity = None;
                        combat.hurt_target_mob = None;
                        combat.anger_end_time = self.current_tick
                            + 400
                            + u64::from(target_random.next_u32_bounded(381));
                        combat.target_selector.stop_flag(definitions, GOAL_TARGET);
                        nearest = None;
                    }
                    self.mark_defense_event(mob_id, owner_event);
                    if !changes.started.is_empty() || !changes.stopped.is_empty() {
                        combat.unseen_checks = 0;
                        combat.reach_cache.reset();
                    }
                    if !combat.target_selector.has_running_goal() {
                        nearest = None;
                    }
                }
                if let Some(attacker) = alert_attacker {
                    self.alert_nearby_mobs(mob_id, mob_kind, &dim_id, mob_pos, attacker);
                    if polar_baby {
                        nearest = None;
                    }
                }
                if reset_universal_anger {
                    self.alert_universal_anger_same_type(
                        mob_id,
                        mob_kind,
                        &dim_id,
                        mob_pos,
                        target_random,
                    );
                }
                let next_target = nearest.map(|(id, _)| id);
                if next_target != previous_target
                    && let Some((combat, nav, act)) = self.entities.query_handle_mut::<(
                        &mut MobCombatTarget,
                        &mut MobNavigation,
                        &mut ActivationState,
                    )>(mob_handle)
                {
                    combat.target_entity = next_target;
                    nav.path.clear();
                    nav.path_index = 0;
                    nav.repath_cooldown = 0;
                    nav.reset_navigation_progress();
                    if next_target.is_some() {
                        act.dirty = true;
                    }
                }
            }
            if let Some(goal) = panic_goal {
                self.tick_block_path(
                    mob_handle,
                    goal,
                    &dim_id,
                    dim_cache.for_dim(&dim_id),
                    nav_eval,
                    true,
                    1,
                );
            }
            if let Some(id) = parent {
                self.tick_follow_parent(
                    mob_handle,
                    id,
                    &dim_id,
                    dim_cache.for_dim(&dim_id),
                    nav_eval,
                );
            }
        }
    }
}

impl ServerLevel {
    // Witch.aiStep runs before Mob.aiStep, including for NoAI witches.
    fn tick_witch_ai_step(
        &mut self,
        mob_id: EntityId,
        dim: &str,
        mob_pos: Vec3,
        eye: Vec3,
        rng: &mut LegacyRandomSource,
    ) {
        let Some(living) = self.entity_living(mob_id).filter(|l| !l.dead) else {
            return;
        };
        let Some(mut state) = self.entities.get_comp_mut::<WitchState>(mob_id) else {
            return;
        };
        state.heal_raiders_cooldown = state.heal_raiders_cooldown.saturating_sub(1);
        let drinking = state.using_item;
        let recent_fire = state
            .last_fire_damage_tick
            .is_some_and(|tick| self.current_tick.saturating_sub(tick) <= 40);
        // Paper checks usingTime-- <= 0, so zero is still a visible drinking tick.
        let finished = drinking && state.using_time <= 0;
        if drinking {
            state.using_time -= 1;
        }
        drop(state);
        if finished {
            let potion = self
                .entities
                .get_comp::<HandEquipment>(mob_id)
                .and_then(|hand| {
                    (Some(hand.main_hand.item_id)
                        == GameRegistries::global().item_id("minecraft:potion"))
                    .then(|| hand.main_hand.components().potion_id.clone())
                    .flatten()
                });
            self.set_witch_drink(mob_id, dim, None);
            match potion.as_deref() {
                Some(name @ ("minecraft:water_breathing" | "minecraft:fire_resistance")) => {
                    self.apply_effect(mob_id, name, 3600, 0);
                }
                Some("minecraft:swiftness") => {
                    self.apply_effect(mob_id, "minecraft:speed", 3600, 0)
                }
                Some("minecraft:healing") => {
                    if let Some(living) = self.entities.living_mut(mob_id) {
                        living.health = (living.health + 4.0).min(living.max_health);
                    }
                }
                _ => {}
            }
        } else if !drinking {
            let bp = eye.block_pos();
            let potion = if rng.next_f32() < 0.15
                && crate::entity::physics::eyes_in_water(
                    eye.y,
                    bp,
                    self.get_world_block_sync(dim, bp),
                    || self.get_world_block_sync(dim, bp.offset(0, 1, 0)),
                )
                && !self.has_effect(mob_id, "minecraft:water_breathing")
            {
                Some("minecraft:water_breathing")
            } else if rng.next_f32() < 0.15
                && (living.fire_ticks > 0 || recent_fire)
                && !self.has_effect(mob_id, "minecraft:fire_resistance")
            {
                Some("minecraft:fire_resistance")
            } else if rng.next_f32() < 0.05 && living.health < living.max_health {
                Some("minecraft:healing")
            } else if rng.next_f32() < 0.5
                && !self.has_effect(mob_id, "minecraft:speed")
                && self
                    .mob_target(mob_id)
                    .flatten()
                    .and_then(|id| self.entities.position(id))
                    .is_some_and(|pos| pos.distance_squared(mob_pos) > 121.0)
            {
                Some("minecraft:swiftness")
            } else {
                None
            };
            if potion.is_some() {
                self.set_witch_drink(mob_id, dim, potion);
            }
        }
        if rng.next_f32() < 7.5e-4 {
            self.broadcast_to_observers(
                dim,
                mob_id,
                false,
                OutboundPacket::new(
                    ids::PLAY_CB_ENTITY_EVENT,
                    crate::protocol::packets::encode_entity_event(mob_id, 15),
                ),
            );
        }
    }

    fn set_witch_drink(&mut self, id: EntityId, dim: &str, potion: Option<&str>) {
        let Some((state, hand)) = self
            .entities
            .query_one_mut::<(&mut WitchState, &mut HandEquipment)>(id)
        else {
            return;
        };
        let stack = if let Some(name) = potion {
            let Some(mut stack) = ItemStack::from_name("minecraft:potion", 1) else {
                return;
            };
            stack.components_mut().potion_id = Some(name.to_owned());
            stack
        } else {
            ItemStack::empty()
        };
        hand.main_hand = stack.clone();
        state.using_item = potion.is_some();
        state.using_time = if state.using_item { 32 } else { -1 };
        state.potion = potion.map(str::to_owned);
        self.broadcast_to_observers(
            dim,
            id,
            false,
            OutboundPacket::new(
                ids::PLAY_CB_SET_EQUIPMENT,
                encode_set_equipment(id, &[(0, stack)]),
            ),
        );
        let entry = (
            crate::protocol::entity_data::DATA_WITCH_USING_ITEM,
            EntityDataValue::Boolean(potion.is_some()),
        );
        if let Ok(body) = encode_set_entity_data(id, &[entry]) {
            self.broadcast_to_observers(
                dim,
                id,
                false,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
            );
        }
    }

    fn nearest_witch_healable_raider(
        &self,
        mob_id: EntityId,
        dim: &str,
        mob_pos: Vec3,
        origin: Vec3,
        range: f64,
        mut eligible: impl FnMut(EntityId, Vec3) -> bool,
    ) -> Option<(EntityId, Vec3)> {
        let regs = GameRegistries::global();
        let raider_ids: Vec<u32> = [
            "minecraft:pillager",
            "minecraft:vindicator",
            "minecraft:evoker",
            "minecraft:illusioner",
            "minecraft:ravager",
        ]
        .into_iter()
        .filter_map(|name| {
            crate::core::Identifier::parse(name)
                .ok()
                .and_then(|ident| regs.entity_types.id_of(&ident))
        })
        .collect();
        let range_sq = range * range;
        let mut best: Option<(f64, EntityId, Vec3)> = None;
        for (ident, tf, living) in self
            .entities
            .query::<(&EntityIdentity, &Transform, &LivingStats)>()
            .iter()
        {
            if ident.dimension != dim
                || living.dead
                || ident.id == mob_id
                || ident.kind != EntityKind::Mob
                || !raider_ids.contains(&ident.entity_type_id)
            {
                continue;
            }
            let pos = tf.position;
            if pos.distance_squared(mob_pos) > range_sq || !eligible(ident.id, pos) {
                continue;
            }
            let d2 = pos.distance_squared(origin);
            if best
                .is_none_or(|(d, id, _)| d2.total_cmp(&d).then_with(|| ident.id.cmp(&id)).is_lt())
            {
                best = Some((d2, ident.id, pos));
            }
        }
        best.map(|(_, id, pos)| (id, pos))
    }

    fn phantom_cat_near(&self, dim: &str, pos: Vec3, collider: Collider) -> bool {
        let bb = collider.bounding_box(pos);
        let scan = crate::core::Aabb::new(
            bb.min_x - 16.0,
            bb.min_y - 16.0,
            bb.min_z - 16.0,
            bb.max_x + 16.0,
            bb.max_y + 16.0,
            bb.max_z + 16.0,
        );
        let cat_type_id = GameRegistries::global()
            .entity_types
            .id_of(&crate::core::Identifier::parse("minecraft:cat").unwrap())
            .unwrap_or(0);
        let cat = Collider::for_mob(MobKind::Cat, false);
        self.entities
            .query::<(&EntityIdentity, &Transform, &LivingStats)>()
            .iter()
            .any(|(ident, tf, living)| {
                ident.dimension == dim
                    && !living.dead
                    && ident.kind == EntityKind::Mob
                    && ident.entity_type_id == cat_type_id
                    && scan.intersects(&cat.bounding_box(tf.position))
            })
    }

    fn phantom_motion_blocking_y(&self, dim: &str, x: i32, z: i32) -> i32 {
        let Some(world) = self.dimensions.get(dim) else {
            return 0;
        };
        let min_y = world.dimension_type.min_y;
        let max_y = world.dimension_type.max_y();
        let regs = GameRegistries::global();
        let tags = crate::core::TagRegistry::global();
        for y in (min_y..max_y).rev() {
            let state = self.get_world_block_sync(dim, BlockPos::new(x, y, z));
            if state == 0 {
                continue;
            }
            if regs.is_fluid_state(state)
                || regs
                    .block_name_static_from_state(state)
                    .is_some_and(|name| {
                        tags.has_block_tag("minecraft:blocks_motion_in_heightmap", name)
                    })
            {
                return y + 1;
            }
        }
        min_y
    }
}

#[cfg(test)]
mod navigation_tests {
    use super::*;

    #[test]
    fn cached_path_blocks_match_all_registered_states() {
        let regs = GameRegistries::global();
        for state in 0..regs.total_block_states() {
            let expected = match regs.block_name_from_state(state).as_deref() {
                Some("minecraft:lava" | "minecraft:cactus" | "minecraft:sweet_berry_bush") => {
                    PathBlock::Hazard
                }
                Some("minecraft:fire" | "minecraft:soul_fire" | "minecraft:magma_block") => {
                    PathBlock::Burning
                }
                Some("minecraft:honey_block") => PathBlock::Honey,
                Some("minecraft:water") => PathBlock::Water,
                _ => PathBlock::Ordinary,
            };
            assert_eq!(path_block(state), expected, "state {state}");
        }
    }

    #[tokio::test]
    async fn ground_candidates_rank_grass_and_local_light() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let handle = chunks.get_or_load_chunk(ChunkPos::ZERO).await.unwrap();
        let regs = GameRegistries::global();
        {
            let mut chunk = handle.write().unwrap();
            for x in [4, 5] {
                chunk.set_block(x, -49, 4, regs.block_state_id("minecraft:dirt").unwrap());
            }
            chunk.set_block(
                6,
                -49,
                4,
                regs.block_state_id("minecraft:grass_block").unwrap(),
            );
            chunk.set_block(
                7,
                -49,
                4,
                regs.block_state_id("minecraft:mycelium").unwrap(),
            );
            chunk.reset_light_layers();
            chunk.set_block_light_at(5, -48, 4, 14);
        }
        let mut cache = OwnedChunkReadCache::new(chunks);
        let mut select = |kind, dx: &[i32]| {
            let query = GroundQuery {
                kind,
                pos: Vec3::new(3.5, -48., 4.5),
                day_time: 18000,
                ambient_light: 0.0,
            };
            let mut offsets = dx.iter();
            sample_ground(&mut cache, query, true, || {
                offsets.next().map(|&x| (x, 0, 0))
            })
            .unwrap()
            .x
        };
        assert_eq!(select(MobKind::Cow, &[1, 2]), 5);
        assert_eq!(select(MobKind::Cow, &[1, 2, 3]), 6);
        assert_eq!(select(crate::entity::ai::MOOSHROOM, &[1, 2, 3]), 5);
        assert_eq!(select(crate::entity::ai::MOOSHROOM, &[1, 2, 3, 4]), 7);
        assert_eq!(select(MobKind::Skeleton, &[2, 1]), 4);
    }

    #[test]
    fn spider_goals_replay_patched_paper() {
        let mut lines = include_str!("../../../tests/fixtures/ai/spider.txt").lines();
        for dist in [1.999_f64, 2.0, 4.0, 4.001] {
            for ground in [false, true] {
                let row = lines.next().unwrap();
                let mut rng = LegacyRandomSource::new(42);
                let mut hits = String::new();
                for _ in 0..6 {
                    let ok = ground
                        && (4.0..=16.0).contains(&(dist * dist))
                        && rng.next_u32_bounded(reduced_tick_delay(5)) == 0;
                    hits.push(if ok { '1' } else { '0' });
                }
                assert_eq!(row, format!("leap {dist:?} {ground} {hits} {}", !ground));
            }
        }
        let vel_row = lines.next().unwrap();
        let vel = leap_velocity(
            Vec3::ZERO,
            Vec3::new(2.4, 0.0, 1.8),
            Vec3::new(0.1, 0.0, -0.05),
        );
        assert_eq!(
            vel_row,
            format!("leap_vel {:.9} {:.9} {:.9}", vel.x, vel.y, vel.z)
        );
        for riding in [true, false] {
            assert_eq!(
                lines.next().unwrap(),
                format!("vehicle {riding} {}", !riding)
            );
        }
        for light in [0.49_f32, 0.50] {
            let mut rng = LegacyRandomSource::new(12345);
            let mut drop_at = -1_i32;
            for i in 0..200 {
                if light >= 0.5 && rng.next_u32_bounded(100) == 0 {
                    drop_at = i;
                    break;
                }
            }
            assert_eq!(
                lines.next().unwrap(),
                format!("disengage {light:?} {drop_at} {}", drop_at >= 0)
            );
        }
        // Replay paired HurtByTargetGoal + SpiderAttackGoal in daylight.
        let mut combat = MobCombatTarget::default();
        let defs = TargetGoal::registrations(MobKind::Spider);
        let mut goal_sel = crate::entity::ai::GoalSelector::default();
        let gdefs = mob_goal_definitions(MobKind::Spider);
        let mut rng = LegacyRandomSource::new(12345);
        let mut drops = 0;
        let mut restored = 0;
        let mut was_none = false;
        let attacker = 77;
        combat.hurt_by_target = Some(attacker);
        combat.pending_retaliation = Some(Retaliation::Direct);
        let mut last_can_use = None;
        for t in 0..200_u64 {
            let tick = 1000 + t * 2;
            let had_target = combat
                .target_entity
                .or_else(|| hurt_target_fallback(&combat, defs));
            let changes = combat.target_selector.update(
                defs,
                |def| def.goal == TargetGoal::HurtBy && combat.pending_retaliation.is_some(),
                |def| def.goal == TargetGoal::HurtBy && had_target.is_some(),
            );
            if defs
                .iter()
                .any(|d| d.goal == TargetGoal::HurtBy && changes.started.contains(&d.slot))
            {
                combat.pending_retaliation = None;
                combat.target_entity = Some(attacker);
            } else if had_target.is_some() && combat.target_selector.has_running_goal() {
                combat.target_entity = had_target;
            }
            let target = combat.target_entity;
            sync_hurt_target_mob(
                &mut combat,
                defs,
                &changes.started,
                &changes.stopped,
                target,
            );
            let after_target = combat.target_entity.is_some();
            if was_none && after_target {
                restored += 1;
            }
            let mut dropped = false;
            goal_sel.update(
                gdefs,
                |d| {
                    if d.goal != MobGoal::MeleeChase {
                        return false;
                    }
                    if !melee_can_use_cooldown_ready(tick, last_can_use) {
                        return false;
                    }
                    last_can_use = Some(tick);
                    combat.target_entity.is_some()
                },
                |d| {
                    if d.goal != MobGoal::MeleeChase || combat.target_entity.is_none() {
                        return false;
                    }
                    if rng.next_u32_bounded(100) == 0 {
                        dropped = true;
                        return false;
                    }
                    true
                },
            );
            if dropped {
                combat.target_entity = None;
            }
            let after_goal = combat.target_entity.is_some();
            if after_target && !after_goal {
                drops += 1;
            }
            was_none = !after_goal;
        }
        assert_eq!(
            lines.next().unwrap(),
            format!(
                "hurt_retains {drops} {restored} {}",
                combat.target_entity.is_some()
            )
        );
        assert_eq!(lines.next(), None);
    }

    #[test]
    fn targeting_replays_patched_paper() {
        let mut store = crate::entity::EntityStore::new();
        let spawn_villager = |store: &mut crate::entity::EntityStore, id: i32, pos: Vec3| {
            let uuid = uuid::Uuid::new_v4();
            let dim = DIM_OVERWORLD.to_string();
            let core = MobCore::new(MobKind::Villager);
            let collider = Collider::for_mob(MobKind::Villager, false);
            store.spawn_bundle(
                id,
                uuid,
                (
                    EntityIdentity {
                        id,
                        uuid,
                        kind: EntityKind::Mob,
                        entity_type_id: 0,
                        dimension: dim,
                    },
                    Transform {
                        position: pos,
                        yaw: 0.0,
                        pitch: 0.0,
                        on_ground: true,
                        dirty: false,
                    },
                    collider,
                    LivingStats::default(),
                    ActivationState::default(),
                    core,
                ),
            );
        };
        spawn_villager(&mut store, 1, Vec3::new(4.0, 0.0, 0.0));
        spawn_villager(&mut store, 2, Vec3::new(4.2, 1.74, 0.0));

        // Also spawn adult and baby turtles to verify Perception::collect + BABY_ON_LAND_SELECTOR.
        let turtle_kind = MobKind::by_name("turtle").unwrap();
        for (id, baby) in [(10, false), (11, true)] {
            let uuid = uuid::Uuid::new_v4();
            store.spawn_bundle(
                id,
                uuid,
                (
                    EntityIdentity {
                        id,
                        uuid,
                        kind: EntityKind::Mob,
                        entity_type_id: 0,
                        dimension: DIM_OVERWORLD.to_string(),
                    },
                    Transform {
                        position: Vec3::new(3.0, 0.0, 0.0),
                        yaw: 0.0,
                        pitch: 0.0,
                        on_ground: true,
                        dirty: false,
                    },
                    Collider::for_mob(turtle_kind, baby),
                    LivingStats::default(),
                    ActivationState::default(),
                    MobCore::new(turtle_kind),
                    Ageable {
                        age_ticks: if baby { -24000 } else { 0 },
                        is_baby: baby,
                        ..Default::default()
                    },
                ),
            );
        }

        let perception = Perception::collect(&store);
        let mob_collider = Collider::for_mob(MobKind::Zombie, false);
        let mob_box = mob_collider.bounding_box(Vec3::ZERO);
        let mob_eye = Vec3::new(0.0, 1.74, 0.0);
        let defs = TargetGoal::registrations(MobKind::Zombie);

        for row in include_str!("../../../tests/fixtures/ai/targeting.txt").lines() {
            let v: Vec<_> = row.split_whitespace().collect();
            match v[0] {
                "villager_no_los_use" => {
                    let picked = perception.nearest_mob(
                        TargetClass::Villager,
                        &store,
                        DIM_OVERWORLD,
                        mob_box,
                        Vec3::ZERO,
                        mob_eye,
                        16.0,
                        |_, _| false,
                    );
                    assert_eq!(picked.is_some(), v[1].parse::<bool>().unwrap(), "{row}");
                }
                "villager_eye_rank" => {
                    let picked = perception.nearest_mob(
                        TargetClass::Villager,
                        &store,
                        DIM_OVERWORLD,
                        mob_box,
                        Vec3::ZERO,
                        mob_eye,
                        16.0,
                        |_, _| true,
                    );
                    assert_eq!(picked.is_some(), v[1].parse::<bool>().unwrap(), "{row}");
                    let want_tag: i32 = v[2].strip_prefix("tag=").unwrap().parse().unwrap();
                    assert_eq!(picked.unwrap().0, want_tag, "{row}");
                }
                "villager_unseen_200" => {
                    let mut combat = MobCombatTarget::default();
                    let _ = combat.target_selector.update(
                        defs,
                        |d| d.goal == TargetGoal::Nearest(TargetClass::Villager),
                        |_| true,
                    );
                    let mut stayed = true;
                    for _ in 0..200 {
                        stayed &=
                            retains_target_in_sight_memory(&mut combat, MobKind::Zombie, || false);
                    }
                    assert_eq!(stayed, v[1].parse::<bool>().unwrap(), "{row}");
                }
                "nearest_unseen_limit" => {
                    let mut combat = MobCombatTarget::default();
                    let _ = combat.target_selector.update(
                        defs,
                        |d| d.goal == TargetGoal::Nearest(TargetClass::IronGolem),
                        |_| true,
                    );
                    let mut unseen = 0_usize;
                    while unseen <= 300
                        && retains_target_in_sight_memory(&mut combat, MobKind::Zombie, || false)
                    {
                        unseen += 1;
                    }
                    assert_eq!(unseen, v[1].parse::<usize>().unwrap(), "{row}");
                }
                "hurt_far" => {
                    let want_use: bool = v[1].strip_prefix("use=").unwrap().parse().unwrap();
                    let want_same_ts: bool =
                        v[2].strip_prefix("same_ts=").unwrap().parse().unwrap();
                    let want_cont: bool = v[3].strip_prefix("cont=").unwrap().parse().unwrap();
                    let want_peer_in: bool =
                        v[4].strip_prefix("peer_in=").unwrap().parse().unwrap();
                    let want_peer_out: bool =
                        v[5].strip_prefix("peer_out=").unwrap().parse().unwrap();
                    let coords: Vec<f64> = v[6]
                        .strip_prefix("alert=")
                        .unwrap()
                        .split(',')
                        .map(|s| s.parse().unwrap())
                        .collect();
                    let mut combat = MobCombatTarget {
                        pending_retaliation: Some(Retaliation::Direct),
                        ..Default::default()
                    };
                    let defs = TargetGoal::registrations(MobKind::Zombie);
                    let attacker = Some(42);
                    let candidate =
                        |pending| retaliation_target(pending, attacker, false, |_| false);
                    let pending = combat.pending_retaliation;
                    let changes = combat.target_selector.update(
                        defs,
                        |d| d.goal == TargetGoal::HurtBy && candidate(pending).is_some(),
                        |_| true,
                    );
                    let alerted =
                        consume_started_retaliation(&mut combat, defs, &changes.started, attacker);
                    assert_eq!(alerted.is_some(), want_use, "{row}");
                    assert_eq!(
                        candidate(combat.pending_retaliation).is_some(),
                        want_same_ts,
                        "{row}"
                    );
                    assert_eq!(
                        within_follow_range(Vec3::ZERO, Vec3::new(50.0, 0.0, 0.0), 16.0),
                        want_cont,
                        "{row}"
                    );
                    let alert = hurt_by_alert_box(Vec3::ZERO, 16.0);
                    assert_eq!(
                        [
                            alert.min_x,
                            alert.min_y,
                            alert.min_z,
                            alert.max_x,
                            alert.max_y,
                            alert.max_z
                        ],
                        [
                            coords[0], coords[1], coords[2], coords[3], coords[4], coords[5]
                        ],
                        "{row}"
                    );
                    let peer_in_box = mob_collider.bounding_box(Vec3::new(16.8, 10.5, 0.0));
                    let peer_out_box = mob_collider.bounding_box(Vec3::new(17.4, 0.0, 0.0));
                    assert_eq!(alert.intersects(&peer_in_box), want_peer_in, "{row}");
                    assert_eq!(alert.intersects(&peer_out_box), want_peer_out, "{row}");
                }
                "hurt_unseen_limit" => {
                    let mut combat = MobCombatTarget::default();
                    let _ = combat.target_selector.update(
                        defs,
                        |d| d.goal == TargetGoal::HurtBy,
                        |_| true,
                    );
                    let mut unseen = 0_usize;
                    while unseen <= 300
                        && retains_target_in_sight_memory(&mut combat, MobKind::Zombie, || false)
                    {
                        unseen += 1;
                    }
                    assert_eq!(unseen, v[1].parse::<usize>().unwrap(), "{row}");
                }
                "turtle" => {
                    let baby: bool = v[1].strip_prefix("baby=").unwrap().parse().unwrap();
                    let wet: bool = v[2].strip_prefix("wet=").unwrap().parse().unwrap();
                    let want: bool = v[3].parse().unwrap();
                    let tid = if baby { 11 } else { 10 };
                    let picked = perception.nearest_mob(
                        TargetClass::BabyTurtle,
                        &store,
                        DIM_OVERWORLD,
                        mob_box,
                        Vec3::ZERO,
                        mob_eye,
                        16.0,
                        |id, _| id == tid && !wet,
                    );
                    assert_eq!(picked.is_some(), want, "{row}");
                }
                other => panic!("unexpected targeting trace row: {other}"),
            }
        }
    }

    #[test]
    fn bow_goal_replays_patched_paper() {
        let mut state = SkeletonRangedState::default();
        let mut rng = LegacyRandomSource::new(42);
        let mut shots = 0_u32;
        let mut cur_interval = 0_i16;
        let mut cur_tick = 0_usize;
        let mut los_state = SkeletonRangedState::default();
        let mut los_rng = LegacyRandomSource::new(73);
        let mut los_init = false;
        let mut los_tick = 0_usize;
        for row in include_str!("../../../tests/fixtures/ai/bow.txt").lines() {
            let v: Vec<_> = row.split_whitespace().collect();
            match v[0] {
                "cadence" => {
                    let interval: i16 = v[1].parse().unwrap();
                    let target_t: usize = v[2].parse().unwrap();
                    if interval != cur_interval {
                        cur_interval = interval;
                        cur_tick = 0;
                        shots = 0;
                        state = SkeletonRangedState::default();
                        rng = LegacyRandomSource::new(42);
                    }
                    let mut strafe = None;
                    while cur_tick <= target_t {
                        let (s, fired) = step_bow_goal(&mut state, 100.0, true, interval, &mut rng);
                        strafe = s;
                        if fired {
                            shots += 1;
                        }
                        cur_tick += 1;
                    }
                    assert_eq!(state.bow_using, v[3].parse::<bool>().unwrap(), "{row}");
                    assert_eq!(state.bow_draw_ticks, v[4].parse::<u8>().unwrap(), "{row}");
                    assert_eq!(shots, v[5].parse::<u32>().unwrap(), "{row}");
                    assert_eq!(state.bow_attack_time, v[6].parse::<i16>().unwrap(), "{row}");
                    assert_eq!(state.bow_see_ticks, v[7].parse::<i16>().unwrap(), "{row}");
                    assert_eq!(
                        state.bow_strafe_ticks,
                        v[8].parse::<i16>().unwrap(),
                        "{row}"
                    );
                    let (fwd, side) = strafe.unwrap_or((0.0, 0.0));
                    assert_eq!(fwd, v[9].parse::<f32>().unwrap(), "{row}");
                    assert_eq!(side, v[10].parse::<f32>().unwrap(), "{row}");
                }
                "los" => {
                    if !los_init {
                        los_init = true;
                        for _ in 0..10 {
                            step_bow_goal(&mut los_state, 100.0, true, 20, &mut los_rng);
                        }
                    }
                    let target_t: usize = v[1].parse().unwrap();
                    let mut fired_any = 0_u32;
                    while los_tick < target_t {
                        let (_, fired) =
                            step_bow_goal(&mut los_state, 100.0, false, 20, &mut los_rng);
                        if fired {
                            fired_any += 1;
                        }
                        los_tick += 1;
                    }
                    assert_eq!(
                        los_state.bow_see_ticks,
                        v[2].parse::<i16>().unwrap(),
                        "{row}"
                    );
                    assert_eq!(los_state.bow_using, v[3].parse::<bool>().unwrap(), "{row}");
                    assert_eq!(fired_any, v[4].parse::<u32>().unwrap(), "{row}");
                }
                "regain" => {
                    // Advance tick 62 (seeTime = -62) before regaining LOS on next tick.
                    step_bow_goal(&mut los_state, 100.0, false, 20, &mut los_rng);
                    step_bow_goal(&mut los_state, 100.0, true, 20, &mut los_rng);
                    assert_eq!(
                        los_state.bow_see_ticks,
                        v[1].parse::<i16>().unwrap(),
                        "{row}"
                    );
                    assert_eq!(los_state.bow_using, v[2].parse::<bool>().unwrap(), "{row}");
                }
                "band" => {
                    let dist: f64 = v[1].parse().unwrap();
                    los_state.bow_see_ticks = 25;
                    los_state.bow_strafe_ticks = 0;
                    let (s, _) = step_bow_goal(&mut los_state, dist * dist, true, 20, &mut los_rng);
                    assert_eq!(
                        los_state.bow_strafe_ticks,
                        v[2].parse::<i16>().unwrap(),
                        "{row}"
                    );
                    let (fwd, side) = s.unwrap_or((0.0, 0.0));
                    assert_eq!(fwd, v[3].parse::<f32>().unwrap(), "{row}");
                    assert_eq!(side, v[4].parse::<f32>().unwrap(), "{row}");
                }
                _ => {}
            }
        }
    }

    #[test]
    fn melee_replays_patched_paper() {
        let zombie_box = Collider::new(0.3, 1.95).bounding_box(Vec3::new(0.5, 0.0, 0.5));
        let mut ticks_until_attack = 0_u16;
        let mut raise_arm_ticks = 0_u8;
        let mut swings = 0_u32;
        let mut hits = 0_u32;
        for row in include_str!("../../../tests/fixtures/ai/melee.txt").lines() {
            let v: Vec<_> = row.split_whitespace().collect();
            match v[0] {
                "reach" => {
                    let dx: f64 = v[1].parse().unwrap();
                    let dy: f64 = v[2].parse().unwrap();
                    let width: f64 = v[3].parse().unwrap();
                    let height = if width > 1.0 { 2.7 } else { 1.8 };
                    let target_box = Collider::new(width * 0.5, height).bounding_box(Vec3::new(
                        0.5 + dx,
                        dy,
                        0.5,
                    ));
                    let expected: bool = v[4].parse().unwrap();
                    assert_eq!(
                        is_within_melee_attack_range(zombie_box, None, target_box),
                        expected,
                        "{row}"
                    );
                }
                "cooldown" => {
                    let mut last = Some(0_u64);
                    let u20 = melee_can_use_cooldown_ready(20, last);
                    if u20 {
                        last = Some(20);
                    }
                    let u39 = melee_can_use_cooldown_ready(39, last);
                    let u40 = melee_can_use_cooldown_ready(40, last);
                    assert_eq!(u20, v[1].parse::<bool>().unwrap(), "{row}");
                    assert_eq!(u39, v[2].parse::<bool>().unwrap(), "{row}");
                    assert_eq!(u40, v[3].parse::<bool>().unwrap(), "{row}");
                }
                "tick" => {
                    ticks_until_attack = ticks_until_attack.saturating_sub(1);
                    if ticks_until_attack == 0 {
                        ticks_until_attack = 20;
                        swings += 1;
                        hits += 1;
                    }
                    raise_arm_ticks = raise_arm_ticks.saturating_add(1);
                    let aggro = zombie_is_aggressive(raise_arm_ticks, ticks_until_attack);
                    assert_eq!(aggro, v[2].parse::<bool>().unwrap(), "{row}");
                    assert_eq!(swings, v[3].parse::<u32>().unwrap(), "{row}");
                    assert_eq!(hits, v[4].parse::<u32>().unwrap(), "{row}");
                }
                "repath" => {
                    let dist: f64 = v[1].parse().unwrap();
                    let path_ok: bool = v[2].parse().unwrap();
                    let mut rng = LegacyRandomSource::new(73);
                    let delay = melee_repath_delay(&mut rng, dist * dist, path_ok);
                    assert_eq!(delay, v[3].parse::<u16>().unwrap(), "{row}");
                    assert_eq!(
                        melee_speed(MobKind::Skeleton),
                        v[4].parse::<f64>().unwrap(),
                        "{row}"
                    );
                }
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn sunlight_replays_patched_paper() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        for x in -1..=1 {
            for z in -1..=1 {
                chunks.get_or_load_chunk(ChunkPos::new(x, z)).await.unwrap();
            }
        }
        for row in include_str!("../../../tests/fixtures/ai/sunlight.txt").lines() {
            let v: Vec<_> = row.split_whitespace().collect();
            if v[0] == "restrict" {
                let bright: bool = v[1].parse().unwrap();
                let helmet: bool = v[2].parse().unwrap();
                let ground: bool = v[3].parse().unwrap();
                let expected_use: bool = v[4].parse().unwrap();
                let actual = bright && !helmet && ground;
                assert_eq!(actual, expected_use, "{row}");
            } else {
                let sky: u8 = v[1].parse().unwrap();
                let expected_use: bool = v[2].parse().unwrap();
                let mut rng = LegacyRandomSource::new(42);
                let mut found = None;
                for _ in 0..10 {
                    let p = BlockPos::new(
                        rng.next_u32_bounded(20) as i32 - 10,
                        rng.next_u32_bounded(6) as i32 - 3,
                        rng.next_u32_bounded(20) as i32 - 10,
                    );
                    let shaded = (3..=10).contains(&p.x)
                        && (-3..=2).contains(&p.y)
                        && (-10..=10).contains(&p.z);
                    if shaded && walk_target_value(MobKind::Skeleton, 0, sky, 0.0) < 0.0 {
                        found = Some(p);
                        break;
                    }
                }
                assert_eq!(found.is_some(), expected_use, "{row}");
                if let Some(p) = found {
                    assert_eq!(
                        p,
                        BlockPos::new(
                            v[3].parse().unwrap(),
                            v[4].parse().unwrap(),
                            v[5].parse().unwrap(),
                        ),
                        "{row}"
                    );
                }
            }
        }
        // Verify Paper Timelines + WeatherAttributes boundaries.
        assert_eq!(overworld_sky_darken(6000, false, false), 0);
        assert_eq!(overworld_sky_darken(6000, true, false), 3);
        assert_eq!(overworld_sky_darken(6000, true, true), 5);
        assert_eq!(overworld_sky_darken(18000, false, false), 11);
        assert!(monsters_burn_at(12_541));
        assert!(!monsters_burn_at(12_542));
        assert!(!monsters_burn_at(23_459));
        assert!(monsters_burn_at(23_460));
    }

    #[tokio::test]
    async fn avoidance_replays_patched_paper() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        for x in -1..=1 {
            for z in -1..=1 {
                chunks.get_or_load_chunk(ChunkPos::new(x, z)).await.unwrap();
            }
        }
        let mut cache = OwnedChunkReadCache::new(chunks);
        let mob_pos = Vec3::new(0.5, -48.0, 0.5);
        let mob_box = Collider::new(0.6, 1.7).bounding_box(mob_pos);
        let scan = crate::core::Aabb {
            min_x: mob_box.min_x - 6.0,
            min_y: mob_box.min_y - 3.0,
            min_z: mob_box.min_z - 6.0,
            max_x: mob_box.max_x + 6.0,
            max_y: mob_box.max_y + 3.0,
            max_z: mob_box.max_z + 6.0,
        };
        let threat_collider = Collider::new(0.6, 0.7);
        for row in include_str!("../../../tests/fixtures/ai/avoidance.txt").lines() {
            let v: Vec<_> = row.split_whitespace().collect();
            let threat = Vec3::new(
                v[0].parse().unwrap(),
                -48.0 + v[1].parse::<f64>().unwrap(),
                0.5,
            );
            let expected_seed: i32 = v[2].parse().unwrap();
            let expected_use: bool = v[3].parse().unwrap();
            let visible = scan.intersects(&threat_collider.bounding_box(threat))
                && mob_pos.distance_squared(threat) <= 36.0;
            let mut hit_seed = -1;
            if visible {
                let query = GroundQuery {
                    kind: MobKind::Creeper,
                    pos: mob_pos,
                    day_time: 18000,
                    ambient_light: 0.0,
                };
                for s in 1..=10 {
                    let mut rng = LegacyRandomSource::new(s);
                    if escape_ground(&mut cache, query, threat, &mut rng, (0.0, 16.0), false)
                        .is_some()
                    {
                        hit_seed = s as i32;
                        break;
                    }
                }
            }
            assert_eq!(hit_seed, expected_seed, "{row}");
            assert_eq!(hit_seed >= 0, expected_use, "{row}");
            if expected_use {
                assert_eq!(avoid_speed(false, 1.0, 1.2), v[4].parse::<f64>().unwrap());
                for (i, dist) in [6.99_f64, 7.0, 7.01].into_iter().enumerate() {
                    let speed = avoid_speed(avoid_sprints(dist * dist), 1.0, 1.2);
                    assert_eq!(speed, v[5 + i].parse::<f64>().unwrap(), "{row}");
                }
            }
        }
    }

    #[tokio::test]
    async fn stroll_positions_replay_patched_paper() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        for x in -1..=0 {
            for z in -1..=0 {
                chunks.get_or_load_chunk(ChunkPos::new(x, z)).await.unwrap();
            }
        }
        let mut cache = OwnedChunkReadCache::new(chunks);
        for row in include_str!("../../../tests/fixtures/ai/strolling.txt").lines() {
            let v: Vec<_> = row.split_whitespace().collect();
            let mut rng = LegacyRandomSource::new(v[0].parse().unwrap());
            let y = if v[1] == "2" { 80. } else { -48. };
            let query = GroundQuery {
                kind: MobKind::Cow,
                pos: Vec3::new(0.5, y, 0.5),
                day_time: 6000,
                ambient_light: 0.0,
            };
            let selected = stroll_ground(&mut cache, query, &mut rng, v[1] != "0");
            let expected = (v.len() > 3).then(|| {
                Vec3::new(
                    v[3].parse().unwrap(),
                    y + v[4].parse::<f64>().unwrap(),
                    v[5].parse().unwrap(),
                )
                .block_pos()
            });
            assert_eq!(selected, expected, "{row}");
            assert_eq!(
                rng.next_u32_bounded(1000000),
                v[2].parse::<u32>().unwrap(),
                "{row}"
            );
        }
    }

    #[test]
    fn panic_replays_patched_paper() {
        let ponds: [&[(i32, i32, i32)]; 5] = [
            &[(3, 0, 0), (2, 0, 2)],
            &[(0, 0, -3), (0, 0, 3)],
            &[(2, 0, 0), (-2, 0, 0)],
            &[(1, 2, 0), (-5, -1, 5)],
            &[(6, 0, 0)],
        ];
        let rows: Vec<_> = include_str!("../../../tests/fixtures/ai/panic.txt")
            .lines()
            .collect();
        for (kind, group) in [
            (MobKind::Pig, 0),
            (MobKind::Sheep, 0),
            (MobKind::Chicken, 1),
            (MobKind::Cow, 2),
            (crate::entity::ai::MOOSHROOM, 2),
        ] {
            for (i, water) in ponds.iter().enumerate() {
                let row = rows[group * ponds.len() + i];
                let v: Vec<_> = row.split_whitespace().collect();
                let goal =
                    panic_water(BlockPos::new(0, 0, 0), |p| water.contains(&(p.x, p.y, p.z)));
                assert_eq!(
                    panic_recent(Some(0), 40) && goal.is_some(),
                    v[1] == "true",
                    "{row}"
                );
                if let Some(p) = goal {
                    let n = |i: usize| v[i].parse::<i32>().unwrap();
                    assert_eq!(p, BlockPos::new(n(2), n(3), n(4)));
                    assert_eq!(panic_speed(kind), v[5].parse::<f64>().unwrap());
                    assert_eq!(panic_recent(Some(0), 41), v[6] == "true");
                    let mut nav = MobNavigation::default();
                    nav.path.push(p);
                    assert_eq!(!nav.is_done(), v[7] == "true");
                    nav.stop();
                    assert_eq!(!nav.is_done(), v[8] == "true");
                }
            }
        }
    }

    #[test]
    fn grazing_replays_patched_paper() {
        for row in include_str!("../../../tests/fixtures/ai/grazing.txt").lines() {
            let v: Vec<_> = row
                .split_whitespace()
                .map(|s| s.parse::<i32>().unwrap())
                .collect();
            let mut rng = LegacyRandomSource::new(i64::from(v[0]));
            for attempt in 1..=v[2] {
                assert_eq!(try_graze(&mut rng, v[1] < 0), attempt == v[2], "{row}");
            }
            assert_eq!(i32::from(EAT_GRASS_EVENT), v[3]);
            let mut left = grazing_duration();
            assert_eq!(i32::from(left), v[4]);
            for tick in 1..=v[4] {
                assert_eq!(grazing_check_due(&mut left), tick == v[5], "{row}");
            }
            assert_eq!(left, 0);
        }
    }

    #[test]
    fn swell_replays_patched_paper() {
        for row in include_str!("../../../tests/fixtures/ai/swell.txt").lines() {
            let v: Vec<_> = row.split_whitespace().collect();
            let distance = v[0].parse::<f64>().unwrap().powi(2);
            let flags = v[1].parse::<u8>().unwrap();
            let alive = flags & 2 != 0;
            assert_eq!(
                swell_can_use(
                    if flags & 1 != 0 { 1 } else { -1 },
                    alive.then_some(distance)
                ),
                v[2] == "true",
                "{row}"
            );
            let dir = if swell_in_reach(distance, alive, true, || flags & 4 != 0) {
                1
            } else {
                -1
            };
            assert_eq!(dir, v[3].parse::<i32>().unwrap(), "{row}");
            assert_eq!(swell_can_use(dir, None), v[4] == "true", "{row}");
        }
    }

    #[test]
    fn temptation_replays_patched_paper() {
        let tags: std::collections::HashMap<String, Vec<String>> =
            serde_json::from_str(include_str!("../../../tests/fixtures/ai/farm_food.json"))
                .unwrap();
        let rows: Vec<_> = include_str!("../../../tests/fixtures/ai/temptation.txt")
            .lines()
            .collect();
        for (name, index) in [
            ("chicken", 0),
            ("sheep", 1),
            ("pig", 2),
            ("cow", 3),
            ("mooshroom", 3),
        ] {
            let kind = MobKind::by_name(name).unwrap();
            let tag = if name == "mooshroom" { "cow" } else { name };
            assert_eq!(kind.tempt_item_names(), tags[tag]);
            let v: Vec<_> = rows[index].split_whitespace().collect();
            assert_eq!(tempt_speed(kind), v[0].parse::<f64>().unwrap());
            for (i, dist) in [2.499_f64, 2.5, 10.].into_iter().enumerate() {
                assert_eq!(tempt_approaches(dist.powi(2)), v[i + 1] == "true");
            }
            assert_eq!(v[4], "false");
            assert_eq!(tempt_cooldown(), v[5].parse::<u8>().unwrap());
        }
    }

    #[test]
    fn breeding_replays_patched_paper() {
        for row in include_str!("../../../tests/fixtures/ai/breeding.txt").lines() {
            let v: Vec<_> = row.split_whitespace().collect();
            let dist = v[0].parse::<f64>().unwrap().powi(2);
            for flags in 0..8 {
                assert_eq!(
                    available_mate(flags & 1 != 0, flags & 2 != 0, flags & 4 != 0),
                    v[1 + flags] == "true",
                    "{row}"
                );
            }
            let mut checks = 0;
            let mut born = false;
            while checks < 60 && !born {
                born = breeding_tick(&mut checks, dist);
            }
            assert_eq!(checks, v[9].parse::<u8>().unwrap(), "{row}");
            assert_eq!(born, v[10] == "true", "{row}");
        }
    }

    #[test]
    fn look_goals_replay_patched_paper() {
        for row in include_str!("../../../tests/fixtures/ai/looking.txt").lines() {
            let v: Vec<_> = row.split_whitespace().collect();
            let mut rng = LegacyRandomSource::new(v[0].parse().unwrap());
            let f = |n: usize| v[n].parse::<f64>().unwrap();
            let range = f(1);
            let (goal, mut remaining, target) = if range == 0. {
                let (angle, time) = turn_duration(&mut rng);
                (
                    MobGoal::RandomLookAround,
                    time,
                    turn_target(Vec3::new(1., 3.25, 3.), angle),
                )
            } else {
                for (i, extra) in [0., 0.001, -0.001, -0.001].into_iter().enumerate() {
                    assert_eq!(
                        watch_continues(1, i != 3, (range + extra).powi(2), range),
                        v[i + 7] == "true",
                        "{row}"
                    );
                }
                assert!(!watch_continues(0, true, 0., range));
                (
                    MobGoal::LookAtPlayer,
                    watch_duration(&mut rng),
                    Vec3::new(1. + range, 3.5, 3.),
                )
            };
            assert_eq!(goal.requires_update_every_tick(), v[2] == "true");
            let mut control = LookControl::default();
            let mut updates = 0;
            while if range == 0. {
                turn_continues(remaining)
            } else {
                watch_continues(remaining, true, range * range, range)
            } {
                control.set_look_at_default(target);
                updates += 1;
                remaining -= 1;
            }
            assert_eq!(updates, v[3].parse::<i8>().unwrap());
            assert!(
                control.wanted.distance_squared(Vec3::new(f(4), f(5), f(6))) < 1e-20,
                "{row}"
            );
        }
    }

    #[test]
    fn escape_directions_replay_patched_paper() {
        let mut rows = include_str!("../../../tests/fixtures/ai/escape.txt").lines();
        for seed in [0, 1, 42, 1000] {
            let mut rng = LegacyRandomSource::new(seed);
            for _ in 0..18 {
                let line = rows.next().unwrap();
                let v: Vec<_> = line.split_whitespace().collect();
                assert_eq!(v[0].parse::<i64>().unwrap(), seed);
                let f = |i: usize| v[i].parse::<f64>().unwrap();
                let result = escape_direction(&mut rng, f(1), f(2), (f(3), f(4)));
                let expected = (v[5] != "-").then(|| (f(5) as i32, f(6) as i32, f(7) as i32));
                assert_eq!(result, expected, "{line}");
            }
        }
        assert!(rows.next().is_none());
    }

    #[test]
    fn idle_goals_replay_patched_paper() {
        let mut rows = include_str!("../../../tests/fixtures/ai/idle.txt").lines();
        for seed in [0, 1, 42, 73, 101, 257, 1000, 65535] {
            let mut rng = LegacyRandomSource::new(seed);
            for i in 0..256 {
                let walk = try_stroll(&mut rng, 0);
                let rotate = try_look(&mut rng);
                if !walk && !rotate {
                    continue;
                }
                let (angle, ticks) = if rotate {
                    turn_duration(&mut rng)
                } else {
                    (0., -1)
                };
                let row = rows.next().unwrap();
                let fields: Vec<_> = row.split_whitespace().collect();
                assert_eq!(fields[..4].join(" "), format!("{seed} {i} {walk} {ticks}"));
                let x: f64 = fields[4].parse().unwrap();
                assert!(
                    ((if rotate { angle.cos() } else { 0. }) - x).abs() < 1e-12,
                    "{row}"
                );
                assert_eq!(watch_duration(&mut rng).to_string(), fields[5]);
            }
        }
        assert!(rows.next().is_none());
    }

    #[test]
    fn follow_parent_replays_patched_paper() {
        for row in include_str!("../../../tests/fixtures/ai/parent.txt").lines() {
            let mut fields = row.split_whitespace();
            let distance: f64 = fields.next().unwrap().parse().unwrap();
            let age = fields.next().unwrap().parse().unwrap();
            let alive = fields.next().unwrap().parse().unwrap();
            let expected = fields.next().unwrap();
            let mut delay = 0;
            let actual: String = if can_continue_parent(age, alive, distance * distance) {
                (0..12)
                    .map(|_| {
                        if parent_path_due(&mut delay) {
                            '1'
                        } else {
                            '0'
                        }
                    })
                    .collect()
            } else {
                "-".into()
            };
            assert_eq!(actual, expected, "{row}");
        }
    }

    #[test]
    fn float_goal_replays_patched_paper() {
        let mut rng = LegacyRandomSource::new(73);
        let mut controls = MobControls::default();
        for row in include_str!("../../../tests/fixtures/ai/float.txt").lines() {
            let mut fields = row.split_whitespace();
            let eye = fields.next().unwrap().parse().unwrap();
            let depth: f64 = fields.next().unwrap().parse().unwrap();
            let expected = fields.next().unwrap();
            let fluid = if depth < 0.0 {
                Fluid::Lava(0.1)
            } else {
                Fluid::Water(depth)
            };
            assert_eq!(float_can_use(fluid, eye), expected != "-", "{row}");
            if expected != "-" {
                for bit in expected.bytes() {
                    tick_float(&mut controls, &mut rng);
                    assert_eq!(controls.jump_control.tick(), bit == b'1', "{row}");
                }
            }
        }
    }

    #[test]
    fn paper_fall_limit_tracks_health_difficulty_and_creeper_override() {
        assert_eq!(
            max_mob_fall_distance(MobKind::Zombie, 20.0, 20.0, 1, true),
            8
        );
        assert_eq!(
            max_mob_fall_distance(MobKind::Zombie, 20.0, 20.0, 2, true),
            12
        );
        assert_eq!(
            max_mob_fall_distance(MobKind::Zombie, 20.0, 20.0, 3, true),
            16
        );
        assert_eq!(
            max_mob_fall_distance(MobKind::Zombie, 5.0, 20.0, 2, true),
            3
        );
        assert_eq!(
            max_mob_fall_distance(MobKind::Zombie, 20.0, 20.0, 3, false),
            3
        );
        assert_eq!(
            max_mob_fall_distance(MobKind::Creeper, 20.0, 20.0, 2, true),
            22
        );
    }

    #[test]
    fn species_use_distinct_navigation_kinds() {
        assert_eq!(navigation_kind(MobKind::Zombie), NavigationKind::Ground);
        assert_eq!(navigation_kind(MobKind::Guardian), NavigationKind::Water);
        assert_eq!(
            navigation_kind(MobKind::by_name("minecraft:dolphin").unwrap()),
            NavigationKind::Water
        );
        assert_eq!(navigation_kind(MobKind::Phantom), NavigationKind::Air);
        assert_eq!(
            navigation_kind(MobKind::by_name("minecraft:bee").unwrap()),
            NavigationKind::Air
        );
        assert_eq!(
            navigation_kind(MobKind::Drowned),
            NavigationKind::Amphibious
        );
        assert_eq!(
            navigation_kind(MobKind::by_name("minecraft:axolotl").unwrap()),
            NavigationKind::Amphibious
        );
        assert_eq!(navigation_kind(MobKind::Spider), NavigationKind::Climber);
        assert_eq!(
            navigation_kind(MobKind::by_name("minecraft:cave_spider").unwrap()),
            NavigationKind::Climber
        );
    }
    use crate::world::{ChunkManager, SuperflatGenerator};
    use std::sync::Arc;

    #[test]
    fn vertical_ground_waypoints_do_not_advance_or_normalize_zero() {
        let fall = waypoint_intent(Vec3::new(0., -3., 0.), 0.1, true, false).unwrap();
        assert_eq!(fall.velocity, Vec3::ZERO);
        assert!(!fall.jump);
        let rise = waypoint_intent(Vec3::new(0., 1., 0.), 0.1, true, false).unwrap();
        assert!(rise.jump);
        assert_eq!(rise.velocity, Vec3::ZERO);
        assert!(waypoint_intent(Vec3::ZERO, 0.1, true, false).is_none());
    }

    #[tokio::test]
    async fn navigation_uses_slab_top_and_actual_baby_collider() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let handle = chunks.get_or_load_chunk(ChunkPos::ZERO).await.unwrap();
        let slab = GameRegistries::global()
            .block_state_id("minecraft:stone_slab")
            .unwrap();
        handle.write().unwrap().set_block(3, -48, 3, slab);
        handle.write().unwrap().set_block(6, -47, 3, 1);
        let mut cache = OwnedChunkReadCache::new(chunks);
        let body = |kind, baby| NavigationBody {
            kind,
            collider: Collider::for_mob(kind, baby),
        };
        let pos = Vec3::new(3.5, -47.5, 3.5);
        let node = navigation_node(pos, NavigationKind::Ground);
        for kind in [MobKind::Skeleton, MobKind::Cow] {
            assert!(mob_can_occupy_feet_cached(&mut cache, body(kind, false), node).is_some());
        }
        let tunnel = BlockPos::new(6, -48, 3);
        let mut scratch = NavEvalScratch::default();
        for baby in [true, false] {
            let cfg = PathEvalConfig::new(
                MobKind::Zombie,
                Collider::for_mob(MobKind::Zombie, baby),
                Vec3::new(5.5, -48.0, 3.5),
                true,
                false,
                16.0,
                3,
                63,
                false,
                0,
            );
            let path = create_mob_path(&mut cache, cfg, tunnel, &mut scratch).unwrap();
            assert_eq!(path.reached, baby, "baby={baby}, path={:?}", path.nodes);
        }
    }
}

#[cfg(test)]
mod target_memory_tests {
    use super::*;

    #[test]
    fn shared_target_scans_match_moonrise_random() {
        for line in include_str!("../../../tests/fixtures/ai/target_scans.txt").lines() {
            let (seed, expected) = line.split_once(' ').unwrap();
            let mut random = LegacyRandomSource::new(seed.parse().unwrap());
            let mut delay = None;
            for (i, result) in expected.bytes().enumerate() {
                // Interleaving retaliation must not advance the shared stream.
                assert!(can_scan_target(
                    MobKind::Zombie,
                    TargetGoal::HurtBy,
                    &mut random,
                    &mut delay
                ));
                let (kind, class) = if i % 3 == 2 {
                    (MobKind::IronGolem, TargetClass::Hostile)
                } else {
                    (MobKind::Zombie, TargetClass::Player)
                };
                assert_eq!(
                    can_scan_target(kind, TargetGoal::Nearest(class), &mut random, &mut delay),
                    result == b'Y',
                    "seed {seed}, scan {i}"
                );
            }
        }
    }

    #[test]
    fn inactive_sight_memory_counts_only_due_selector_passes() {
        let kind = MobKind::Zombie;
        for (goal, limit) in [
            (TargetGoal::Nearest(TargetClass::Player), 30),
            (TargetGoal::HurtBy, 150),
        ] {
            let mut combat = MobCombatTarget::default();
            let defs = TargetGoal::registrations(kind);
            combat
                .target_selector
                .update(defs, |d| d.goal == goal, |_| false);
            assert!(combat.target_selector.is_running_in(defs, goal));
            for tick in 1u32..=(limit + 1) * 3 {
                if combat.target_selector.inactive_tick() {
                    assert_eq!(
                        retains_target_in_sight_memory(&mut combat, kind, || false),
                        tick <= limit * 3
                    );
                }
                assert_eq!(u32::from(combat.unseen_checks), tick / 3);
            }
        }
    }
}

impl ServerLevel {
    pub(super) fn sync_sheep_wool(&mut self, dim: &str, id: EntityId, sheared: bool) {
        if let Ok(body) = encode_set_entity_data(
            id,
            &[(
                crate::protocol::entity_data::DATA_SHEEP_WOOL,
                EntityDataValue::Byte(if sheared { 16 } else { 0 }),
            )],
        ) {
            self.broadcast_to_observers(
                dim,
                id,
                false,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
            );
        }
    }

    /// `RaidGardenGoal.isValidTarget`: a crop-support block with ripe carrots above.
    fn rabbit_raid_block_valid(&self, dim: &str, support: BlockPos) -> bool {
        let regs = GameRegistries::global();
        let Some(support_name) =
            regs.block_name_from_state(self.get_world_block_sync(dim, support))
        else {
            return false;
        };
        if !crate::core::TagRegistry::global()
            .has_block_tag("minecraft:supports_crops", &support_name)
        {
            return false;
        }
        let crop_state = self.get_world_block_sync(dim, support.offset(0, 1, 0));
        regs.block_name_from_state(crop_state).as_deref() == Some("minecraft:carrots")
    }

    fn rabbit_raid_target_ripe(&self, dim: &str, support: BlockPos) -> bool {
        if !self.rabbit_raid_block_valid(dim, support) {
            return false;
        }
        let table = BlockStateTable::global();
        let crop_state = self.get_world_block_sync(dim, support.offset(0, 1, 0));
        table
            .get_property(crop_state, "age")
            .and_then(|age| age.parse::<u32>().ok())
            == Some(7)
    }

    /// `MoveToBlockGoal.findNearestBlock` scan order for `RaidGardenGoal`.
    fn find_rabbit_raid_block(&self, dim: &str, origin: BlockPos) -> Option<BlockPos> {
        super::zombie_ai::move_to_block_find_nearest(origin, 16, 1, 0, |pos| {
            self.rabbit_raid_target_ripe(dim, pos)
        })
    }

    fn rabbit_consume_carrot(&self, dim: &str, crop: BlockPos) -> Option<u32> {
        let table = BlockStateTable::global();
        let state = self.get_world_block_sync(dim, crop);
        let regs = GameRegistries::global();
        if regs.block_name_from_state(state).as_deref() != Some("minecraft:carrots") {
            return None;
        }
        let age = table
            .get_property(state, "age")
            .and_then(|a| a.parse::<u32>().ok())?;
        if age == 0 {
            Some(0)
        } else {
            Some(table.with_property(state, "age", &(age - 1).to_string()))
        }
    }

    fn panda_bamboo_nearby(&self, dim: &str, origin: BlockPos) -> bool {
        let regs = GameRegistries::global();
        for dx in -8..=8 {
            for dz in -8..=8 {
                for dy in 0..3 {
                    let p = origin.offset(dx, dy, dz);
                    if regs.block_name_static_from_state(self.get_world_block_sync(dim, p))
                        == Some("minecraft:bamboo")
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn mob_effective_speed(&self, id: EntityId, kind: MobKind) -> f64 {
        if kind == MobKind::ZombifiedPiglin
            && self.mob_is_baby(id) == Some(false)
            && self
                .entities
                .get_comp::<MobCombatTarget>(id)
                .is_some_and(|c| c.anger_end_time > self.current_tick)
        {
            return kind.move_speed() + 0.05;
        }
        if kind == STRIDER {
            return self
                .strider_movement_speed(id)
                .unwrap_or_else(|| kind.move_speed());
        }
        if kind == crate::entity::ai::PANDADATA
            && self
                .entities
                .get_comp::<crate::entity::components::PandaState>(id)
                .is_some_and(|p| p.is_lazy())
        {
            0.07
        } else {
            kind.move_speed()
        }
    }

    fn panda_can_perform(&self, id: EntityId) -> bool {
        self.entities
            .get_comp::<crate::entity::components::PandaState>(id)
            .is_some_and(|p| super::panda_ai::can_perform_action(&p, self.level_data.thundering))
    }

    fn polar_bear_has_nearby_baby(&self, id: EntityId, dim: &str, pos: Vec3) -> bool {
        let adult_box = Collider::for_mob(crate::entity::ai::POLAR_BEAR, false).bounding_box(pos);
        let area = crate::core::Aabb::new(
            adult_box.min_x - 8.0,
            adult_box.min_y - 4.0,
            adult_box.min_z - 8.0,
            adult_box.max_x + 8.0,
            adult_box.max_y + 4.0,
            adult_box.max_z + 8.0,
        );
        self.entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                &MobCore,
                Option<&Ageable>,
            )>()
            .iter()
            .any(|(ident, tf, col, core, age)| {
                ident.id != id
                    && ident.dimension == dim
                    && core.mob_kind == crate::entity::ai::POLAR_BEAR
                    && age.is_some_and(|a| a.is_baby)
                    && area.intersects(&col.bounding_box(tf.position))
            })
    }

    fn sheep_food(&self, dim: &str, pos: BlockPos) -> Option<(BlockPos, u32)> {
        let regs = GameRegistries::global();
        let name = |p| regs.block_name_from_state(self.get_world_block_sync(dim, p));
        if matches!(
            name(pos).as_deref(),
            Some(
                "minecraft:short_grass"
                    | "minecraft:fern"
                    | "minecraft:short_dry_grass"
                    | "minecraft:tall_dry_grass"
            )
        ) {
            return Some((pos, 0));
        }
        let below = pos.offset(0, -1, 0);
        (name(below).as_deref() == Some("minecraft:grass_block"))
            .then_some((below, regs.block_state_id("minecraft:dirt")?))
    }

    /// Paper `EnderMan.isBeingStaredBy0`: checks `#gaze_disguise_equipment` (carved pumpkin)
    /// and `LivingEntity.isLookingAtMe(player, 0.025, true, false, mob_eye.y)`.
    fn enderman_is_stared_at(
        &self,
        dim: &str,
        mob_eye: Vec3,
        player_id: EntityId,
        player_pos: Vec3,
    ) -> bool {
        let disguised = self
            .with_player(player_id, |player| {
                let helmet = player.inventory.get(5);
                if helmet.is_empty() {
                    return false;
                }
                let Some(name) = GameRegistries::global().items.get_key_by_id(helmet.item_id)
                else {
                    return false;
                };
                crate::core::TagRegistry::global().has_tag(
                    "item",
                    "minecraft:gaze_disguise_equipment",
                    &name.to_string(),
                )
            })
            .unwrap_or(false);
        if disguised {
            return false;
        }
        let Some(tf) = self.entities.transform(player_id) else {
            return false;
        };
        let pitch_rad = f64::from(tf.pitch).to_radians();
        let yaw_rad = f64::from(-tf.yaw).to_radians();
        let cos_pitch = pitch_rad.cos();
        let look = Vec3::new(
            yaw_rad.sin() * cos_pitch,
            -pitch_rad.sin(),
            yaw_rad.cos() * cos_pitch,
        );
        let player_eye = self.target_eye(player_id, player_pos);
        let dir = Vec3::new(
            mob_eye.x - player_eye.x,
            mob_eye.y - player_eye.y,
            mob_eye.z - player_eye.z,
        );
        let dist = (dir.x * dir.x + dir.y * dir.y + dir.z * dir.z).sqrt();
        if dist < 1e-7 || dist > 128.0 {
            return false;
        }
        let dot = (look.x * dir.x + look.y * dir.y + look.z * dir.z) / dist;
        if dot <= 1.0 - 0.025 / dist {
            return false;
        }
        BlockCollisionTable::global()
            .clear_ray(player_eye, mob_eye, |bp| self.get_world_block_sync(dim, bp))
    }

    /// Paper `EnderMan.teleport()`: random offset `x,z ± 32`, `y in [-32, +31]`.
    pub(super) fn enderman_teleport(&mut self, mob_id: EntityId) -> bool {
        let is_alive = self
            .entities
            .get_comp::<LivingStats>(mob_id)
            .is_some_and(|s| !s.dead && s.health > 0.0);
        if !is_alive {
            return false;
        }
        let Some(pos) = self.entities.position(mob_id) else {
            return false;
        };
        let mut rng = self
            .target_random
            .take()
            .unwrap_or_else(|| LegacyRandomSource::new(self.level_data.seed));
        let xx = pos.x + (rng.next_f64() - 0.5) * 64.0;
        let yy = pos.y + f64::from(rng.next_u32_bounded(64) as i32 - 32);
        let zz = pos.z + (rng.next_f64() - 0.5) * 64.0;
        self.target_random = Some(rng);
        self.enderman_random_teleport(mob_id, xx, yy, zz)
    }

    /// Paper `EnderMan.repeatedlyTryToTeleport()`: up to 64 attempts.
    pub(super) fn enderman_repeatedly_teleport(&mut self, mob_id: EntityId) -> bool {
        if self
            .entities
            .get_comp::<MobMount>(mob_id)
            .is_some_and(|m| m.vehicle_id.is_some())
        {
            return false;
        }
        for _ in 0..64 {
            if self.enderman_teleport(mob_id) {
                return true;
            }
        }
        false
    }

    /// Paper `EnderMan.teleportTowards(Entity)`: jump 16 blocks toward `target_eye` with jitter.
    pub(super) fn enderman_teleport_towards(&mut self, mob_id: EntityId, target_eye: Vec3) -> bool {
        let Some((pos, height)) = self
            .entities
            .query_one::<(&Transform, &Collider)>(mob_id)
            .get()
            .ok()
            .map(|(tf, col)| (tf.position, col.height))
        else {
            return false;
        };
        let raw = Vec3::new(
            pos.x - target_eye.x,
            (pos.y + height * 0.5) - target_eye.y,
            pos.z - target_eye.z,
        );
        let len = (raw.x * raw.x + raw.y * raw.y + raw.z * raw.z).sqrt();
        let dir = if len > 1e-7 {
            Vec3::new(raw.x / len, raw.y / len, raw.z / len)
        } else {
            Vec3::ZERO
        };
        let mut rng = self
            .target_random
            .take()
            .unwrap_or_else(|| LegacyRandomSource::new(self.level_data.seed));
        let xx = pos.x + (rng.next_f64() - 0.5) * 8.0 - dir.x * 16.0;
        let yy = pos.y + f64::from(rng.next_u32_bounded(16) as i32 - 8) - dir.y * 16.0;
        let zz = pos.z + (rng.next_f64() - 0.5) * 8.0 - dir.z * 16.0;
        self.target_random = Some(rng);
        self.enderman_random_teleport(mob_id, xx, yy, zz)
    }

    /// Paper `EnderMan.teleport(double, double, double)` + `LivingEntity.randomTeleport`.
    pub fn enderman_random_teleport(&mut self, mob_id: EntityId, x: f64, y: f64, z: f64) -> bool {
        self.living_random_teleport(mob_id, Vec3::new(x, y, z), true)
    }

    pub(super) fn living_random_teleport(
        &mut self,
        mob_id: EntityId,
        target: Vec3,
        enderman: bool,
    ) -> bool {
        let Vec3 { x, y, z } = target;
        let excluded = if enderman {
            "minecraft:enderman_does_not_teleport_to"
        } else {
            "minecraft:cat_does_not_teleport_to"
        };

        if self
            .entities
            .get_comp::<MobMount>(mob_id)
            .is_some_and(|m| m.vehicle_id.is_some())
        {
            return false;
        }
        let Some((dim, collider, yaw, pitch)) = self
            .entities
            .query_one::<(&EntityIdentity, &Transform, &Collider)>(mob_id)
            .get()
            .ok()
            .map(|(ident, tf, col)| (ident.dimension.clone(), *col, tf.yaw, tf.pitch))
        else {
            return false;
        };
        let mut pos = BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let chunks = self.chunks_for_dimension(&dim);
        if !chunks.is_loaded_sync(pos.chunk_pos()) {
            return false;
        }
        let min_y = self
            .dimensions
            .get(&dim)
            .map_or(-64, |d| d.dimension_type.min_y);
        let regs = GameRegistries::global();
        let tags = crate::core::TagRegistry::global();
        let mut ty = y;
        let mut landed_name: Option<&'static str> = None;
        while pos.y > min_y {
            pos.y -= 1;
            let state = self.get_world_block_sync(&dim, pos);
            if let Some(name) = regs.block_name_static_from_state(state)
                && tags.has_tag("block", "minecraft:entities_can_teleport_to", name)
            {
                landed_name = Some(name);
                break;
            }
            ty -= 1.0;
        }
        let Some(landed_name) = landed_name else {
            return false;
        };
        if tags.has_tag("block", excluded, landed_name) {
            return false;
        }
        let dest = Vec3::new(x, ty, z);
        let aabb = collider.bounding_box(dest);
        let table = BlockCollisionTable::global();
        for bx in aabb.min_x.floor() as i32..=(aabb.max_x - 1e-7).floor() as i32 {
            for by in aabb.min_y.floor() as i32..=(aabb.max_y - 1e-7).floor() as i32 {
                for bz in aabb.min_z.floor() as i32..=(aabb.max_z - 1e-7).floor() as i32 {
                    let bp = BlockPos::new(bx, by, bz);
                    if !chunks.is_loaded_sync(bp.chunk_pos()) {
                        return false;
                    }
                    let state = self.get_world_block_sync(&dim, bp);
                    if state != 0 {
                        if table.intersects(state, bp, &aabb) {
                            return false;
                        }
                        if let Some(name) = regs.block_name_static_from_state(state)
                            && tags.has_tag("block", excluded, name)
                        {
                            return false;
                        }
                    }
                }
            }
        }
        let fluid = body_fluid(aabb, |bp| self.get_world_block_sync(&dim, bp));
        if fluid != Fluid::Dry {
            return false;
        }
        // Paper `EnderMan.canRandomlyTeleportTo`: block below landing pos must not contain water.
        let pos_below = BlockPos::new(x.floor() as i32, ty.floor() as i32 - 1, z.floor() as i32);
        let below_state = self.get_world_block_sync(&dim, pos_below);
        if enderman && BlockPathTypeTable::global().type_id(below_state) == path_type::WATER {
            return false;
        }
        let old_pos = if let Some((tf, vel, nav)) =
            self.entities
                .query_one_mut::<(&mut Transform, &mut Velocity, Option<&mut MobNavigation>)>(
                    mob_id,
                ) {
            let prev = tf.position;
            tf.position = dest;
            tf.dirty = true;
            vel.0 = Vec3::ZERO;
            if let Some(nav) = nav {
                nav.stop();
            }
            prev
        } else {
            return false;
        };
        if enderman {
            let portal_particle = GameplayTables::global()
                .particle_type_id("minecraft:portal")
                .unwrap_or(70) as i32;
            for pt in [old_pos, dest] {
                let body = encode_level_particles(
                    false,
                    false,
                    pt,
                    [0.5, 0.8, 0.5],
                    0.1,
                    16,
                    portal_particle,
                );
                self.broadcast_within_range_in_dimension(
                    &dim,
                    pt,
                    -1,
                    64.0 * 64.0,
                    OutboundPacket::new(ids::PLAY_CB_LEVEL_PARTICLES, body),
                );
            }
        }
        self.broadcast_to_observers(
            &dim,
            mob_id,
            false,
            OutboundPacket::new(
                ids::PLAY_CB_ENTITY_POSITION_SYNC,
                crate::protocol::packets::encode_entity_position_sync(
                    mob_id, dest, yaw, pitch, false,
                ),
            ),
        );
        self.broadcast_to_observers(
            &dim,
            mob_id,
            false,
            OutboundPacket::new(
                ids::PLAY_CB_ENTITY_EVENT,
                crate::protocol::packets::encode_entity_event(mob_id, 46),
            ),
        );
        true
    }

    /// Paper `EndermanTakeBlockGoal.tick`: picks a random `#enderman_holdable` block within
    /// `[-2..2, 0..3, -2..2]` if reachable without obstruction, removes it, and stores its default state.
    async fn enderman_take_block(
        &mut self,
        dim: &str,
        mob_id: EntityId,
        mob_pos: Vec3,
        rng: &mut LegacyRandomSource,
    ) {
        if !self.level_data.mob_griefing {
            return;
        }
        let xt = (mob_pos.x - 2.0 + rng.next_f64() * 4.0).floor() as i32;
        let yt = (mob_pos.y + rng.next_f64() * 3.0).floor() as i32;
        let zt = (mob_pos.z - 2.0 + rng.next_f64() * 4.0).floor() as i32;
        let pos = BlockPos::new(xt, yt, zt);
        if !self
            .chunks_for_dimension(dim)
            .is_loaded_sync(pos.chunk_pos())
        {
            return;
        }
        let state = self.get_world_block_sync(dim, pos);
        let Some(name) = GameRegistries::global().block_name_static_from_state(state) else {
            return;
        };
        if !crate::core::TagRegistry::global().has_tag("block", "minecraft:enderman_holdable", name)
        {
            return;
        }
        let from = Vec3::new(
            mob_pos.x.floor() + 0.5,
            f64::from(yt) + 0.5,
            mob_pos.z.floor() + 0.5,
        );
        let to = Vec3::new(
            f64::from(xt) + 0.5,
            f64::from(yt) + 0.5,
            f64::from(zt) + 0.5,
        );
        let reachable = BlockCollisionTable::global().clear_ray(from, to, |bp| {
            if bp == pos {
                0
            } else {
                self.get_world_block_sync(dim, bp)
            }
        });
        if !reachable {
            return;
        }
        let carried = GameRegistries::global()
            .block_state_id(name)
            .unwrap_or(state);
        self.set_world_block_in(dim, pos, 0).await;
        if let Some(mut em) = self.entities.get_comp_mut::<EndermanState>(mob_id) {
            em.carried_block = Some(carried);
        }
        if let Ok(payload) = encode_set_entity_data(
            mob_id,
            &[(
                DATA_ENDERMAN_CARRY_STATE,
                EntityDataValue::OptionalBlockState(carried),
            )],
        ) {
            self.broadcast_to_observers(
                dim,
                mob_id,
                false,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, payload),
            );
        }
    }

    /// Paper `EndermanLeaveBlockGoal.tick`: places carried block on an empty air block above a
    /// full non-bedrock block with no entity occupying the destination cube.
    async fn enderman_leave_block(
        &mut self,
        dim: &str,
        mob_id: EntityId,
        mob_pos: Vec3,
        rng: &mut LegacyRandomSource,
    ) {
        if !self.level_data.mob_griefing {
            return;
        }
        let Some(carried) = self
            .entities
            .get_comp::<EndermanState>(mob_id)
            .and_then(|e| e.carried_block)
        else {
            return;
        };
        let xt = (mob_pos.x - 1.0 + rng.next_f64() * 2.0).floor() as i32;
        let yt = (mob_pos.y + rng.next_f64() * 2.0).floor() as i32;
        let zt = (mob_pos.z - 1.0 + rng.next_f64() * 2.0).floor() as i32;
        let pos = BlockPos::new(xt, yt, zt);
        if !self
            .chunks_for_dimension(dim)
            .is_loaded_sync(pos.chunk_pos())
        {
            return;
        }
        if self.get_world_block_sync(dim, pos) != 0 {
            return;
        }
        let below = pos.offset(0, -1, 0);
        let below_state = self.get_world_block_sync(dim, below);
        if below_state == 0
            || GameRegistries::global().block_name_static_from_state(below_state)
                == Some("minecraft:bedrock")
        {
            return;
        }
        let table = BlockCollisionTable::global();
        let full_below = [
            crate::core::Direction::Up,
            crate::core::Direction::Down,
            crate::core::Direction::North,
            crate::core::Direction::South,
            crate::core::Direction::East,
            crate::core::Direction::West,
        ]
        .into_iter()
        .all(|dir| table.has_full_face(below_state, dir));
        if !full_below {
            return;
        }
        let unit_box = crate::core::Aabb::new(
            f64::from(pos.x),
            f64::from(pos.y),
            f64::from(pos.z),
            f64::from(pos.x + 1),
            f64::from(pos.y + 1),
            f64::from(pos.z + 1),
        );
        let occupied = self
            .entities
            .query::<(&EntityIdentity, &Transform, &Collider)>()
            .iter()
            .any(|(ident, tf, col)| {
                ident.id != mob_id
                    && ident.dimension == dim
                    && unit_box.intersects(&col.bounding_box(tf.position))
            });
        if occupied {
            return;
        }
        self.set_world_block_in(dim, pos, carried).await;
        if let Some(mut em) = self.entities.get_comp_mut::<EndermanState>(mob_id) {
            em.carried_block = None;
        }
        if let Ok(payload) = encode_set_entity_data(
            mob_id,
            &[(
                DATA_ENDERMAN_CARRY_STATE,
                EntityDataValue::OptionalBlockState(0),
            )],
        ) {
            self.broadcast_to_observers(
                dim,
                mob_id,
                false,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, payload),
            );
        }
    }

    pub(super) fn entity_in_water(
        &self,
        id: EntityId,
        pos: Vec3,
        cache: &mut OwnedChunkReadCache,
    ) -> bool {
        let collider = self
            .entities
            .get_comp::<Collider>(id)
            .map(|c| *c)
            .unwrap_or_else(|| Collider::new(0.3, 1.8));
        body_fluid(collider.bounding_box(pos), |p| cache.get_block(p)).water()
    }

    #[allow(clippy::too_many_arguments)]
    fn tick_drowned_trident(
        &mut self,
        mob_id: EntityId,
        mob_handle: hecs::Entity,
        dim_id: &str,
        mob_pos: Vec3,
        eye: Vec3,
        target_id: EntityId,
        target_pos: Vec3,
        target_eye: Vec3,
        cache: &mut OwnedChunkReadCache,
        sensing: &mut MobSensing,
        rng: &mut LegacyRandomSource,
        ranged_shots: &mut Vec<RangedShot>,
    ) -> bool {
        let dist_sq = mob_pos.distance_squared(target_pos);
        let has_los = sensing.has_line_of_sight(target_id, || {
            mob_has_line_of_sight_cached(cache, eye, target_eye)
        });
        let (stop_nav, fire) = if let Some(d) = self
            .entities
            .query_handle_mut::<&mut DrownedState>(mob_handle)
        {
            if has_los {
                d.trident_see_time = d.trident_see_time.saturating_add(1);
            } else {
                d.trident_see_time = 0;
            }
            let stop_nav = dist_sq <= 100.0 && d.trident_see_time >= 5;
            d.trident_attack_time -= 1;
            let fire = if d.trident_attack_time == 0 {
                if has_los {
                    d.trident_attack_time = 40;
                    true
                } else {
                    false
                }
            } else {
                if d.trident_attack_time < 0 {
                    d.trident_attack_time = 40;
                }
                false
            };
            (stop_nav, fire)
        } else {
            return false;
        };
        if fire {
            let target_height = self
                .entities
                .get_comp::<Collider>(target_id)
                .map_or(1.8, |c| c.height);
            let origin = Vec3::new(mob_pos.x, eye.y - 0.1, mob_pos.z);
            let vel = skeleton_arrow_velocity(
                origin,
                target_pos,
                target_height,
                self.level_data.difficulty,
                rng,
            );
            ranged_shots.push((
                dim_id.to_owned(),
                mob_id,
                origin,
                vel,
                ProjectileKind::Trident,
                None,
            ));
        }
        if stop_nav {
            if let Some((nav, controls)) = self
                .entities
                .query_handle_mut::<(&mut MobNavigation, &mut MobControls)>(mob_handle)
            {
                nav.stop();
                controls.move_control.set_wait();
            }
            true
        } else {
            false
        }
    }

    async fn silverfish_merge_into(&mut self, dim: &str, mob_id: EntityId, pos: BlockPos) -> bool {
        if !self.level_data.mob_griefing {
            return false;
        }
        let state = self.get_world_block_sync(dim, pos);
        let Some(infested) = infested_state_by_host(state) else {
            return false;
        };
        self.set_world_block_in(dim, pos, infested).await;
        self.broadcast_to_observers(
            dim,
            mob_id,
            false,
            OutboundPacket::new(
                ids::PLAY_CB_ENTITY_EVENT,
                crate::protocol::packets::encode_entity_event(mob_id, 60),
            ),
        );
        true
    }

    /// Paper `SilverfishWakeUpFriendsGoal.tick`: spiral search `y in [-5..5]`, `x,z in [-10..10]`.
    async fn silverfish_wake_friends(
        &mut self,
        dim: &str,
        base: BlockPos,
        rng: &mut LegacyRandomSource,
    ) {
        const Y_OFFS: [i32; 11] = [0, 1, -1, 2, -2, 3, -3, 4, -4, 5, -5];
        const H_OFFS: [i32; 21] = [
            0, 1, -1, 2, -2, 3, -3, 4, -4, 5, -5, 6, -6, 7, -7, 8, -8, 9, -9, 10, -10,
        ];
        let chunks = self.chunks_for_dimension(dim);
        for y in Y_OFFS {
            for x in H_OFFS {
                for z in H_OFFS {
                    let pos = base.offset(x, y, z);
                    if !chunks.is_loaded_sync(pos.chunk_pos()) {
                        continue;
                    }
                    let state = self.get_world_block_sync(dim, pos);
                    let Some(host_state) = host_state_by_infested(state) else {
                        continue;
                    };
                    if self.level_data.mob_griefing {
                        self.broadcast_within_range_in_dimension(
                            dim,
                            Vec3::new(pos.x as f64, pos.y as f64, pos.z as f64),
                            -1,
                            64. * 64.,
                            OutboundPacket::new(
                                ids::PLAY_CB_LEVEL_EVENT,
                                crate::protocol::packets::encode_level_event(
                                    2001,
                                    pos,
                                    state as i32,
                                    false,
                                ),
                            ),
                        );
                        self.set_world_block_in(dim, pos, 0).await;
                        if let Some(sf) = self.spawn_mob_in(
                            dim,
                            crate::entity::ai::SILVERFISH,
                            Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5),
                        ) {
                            self.broadcast_to_observers(
                                dim,
                                sf,
                                false,
                                OutboundPacket::new(
                                    ids::PLAY_CB_ENTITY_EVENT,
                                    crate::protocol::packets::encode_entity_event(sf, 60),
                                ),
                            );
                        }
                    } else {
                        self.set_world_block_in(dim, pos, host_state).await;
                    }
                    if rng.next_u32_bounded(2) != 0 {
                        return;
                    }
                }
            }
        }
    }

    async fn sheep_graze(&mut self, id: EntityId, dim: &str, pos: BlockPos, start: bool) {
        if start {
            self.broadcast_to_observers(
                dim,
                id,
                false,
                OutboundPacket::new(
                    ids::PLAY_CB_ENTITY_EVENT,
                    crate::protocol::packets::encode_entity_event(id, EAT_GRASS_EVENT),
                ),
            );
            return;
        }
        let Some((block, replacement)) = self.sheep_food(dim, pos) else {
            return;
        };
        if self.level_data.mob_griefing {
            // Level.destroyBlock and the grass-to-dirt branch both play event
            // 2001 with the original state, before sending the replacement.
            let state = self.get_world_block_sync(dim, block);
            self.broadcast_within_range_in_dimension(
                dim,
                Vec3::new(block.x as f64, block.y as f64, block.z as f64),
                -1,
                64. * 64.,
                OutboundPacket::new(
                    ids::PLAY_CB_LEVEL_EVENT,
                    crate::protocol::packets::encode_level_event(2001, block, state as i32, false),
                ),
            );
            self.set_world_block_in(dim, block, replacement).await;
        }
        if let Some(sheep) = self
            .entities
            .query_one_mut::<&mut crate::entity::SheepState>(id)
            && sheep.sheared
        {
            sheep.sheared = false;
            self.sync_sheep_wool(dim, id, false);
        }
        if let Some(age) = self.entities.query_one_mut::<&mut Ageable>(id)
            && age.age_ticks < 0
        {
            age.age_ticks = (age.age_ticks + 1200).min(0);
            if age.age_ticks == 0 {
                self.set_mob_baby(id, false);
            }
        }
    }
}

/// Paper `RangedBowAttackGoal.tick` + `LivingEntity.updatingUsingItem` step.
fn step_bow_goal(
    r: &mut SkeletonRangedState,
    dist_sq: f64,
    has_los: bool,
    attack_interval: i16,
    rng: &mut LegacyRandomSource,
) -> (Option<(f32, f32)>, bool) {
    // LivingEntity.updatingUsingItem runs before serverAiStep each tick.
    if r.bow_using {
        r.bow_draw_ticks = r.bow_draw_ticks.saturating_add(1);
    }
    let had_los = r.bow_see_ticks > 0;
    if has_los != had_los {
        r.bow_see_ticks = 0;
    }
    if has_los {
        r.bow_see_ticks = r.bow_see_ticks.saturating_add(1);
    } else {
        r.bow_see_ticks = r.bow_see_ticks.saturating_sub(1);
    }
    let radius_sq = 225.0_f64;
    if dist_sq <= radius_sq && r.bow_see_ticks >= 20 {
        r.bow_strafe_ticks = r.bow_strafe_ticks.saturating_add(1);
    } else {
        r.bow_strafe_ticks = -1;
    }
    if r.bow_strafe_ticks >= 20 {
        if f64::from(rng.next_f32()) < 0.3 {
            r.bow_strafe_clockwise = !r.bow_strafe_clockwise;
        }
        if f64::from(rng.next_f32()) < 0.3 {
            r.bow_strafe_backwards = !r.bow_strafe_backwards;
        }
        r.bow_strafe_ticks = 0;
    }
    let strafe = if r.bow_strafe_ticks > -1 {
        if dist_sq > radius_sq * 0.75 {
            r.bow_strafe_backwards = false;
        } else if dist_sq < radius_sq * 0.25 {
            r.bow_strafe_backwards = true;
        }
        Some((
            if r.bow_strafe_backwards { -0.5 } else { 0.5 },
            if r.bow_strafe_clockwise { 0.5 } else { -0.5 },
        ))
    } else {
        None
    };
    let mut fired = false;
    if r.bow_using {
        if !has_los && r.bow_see_ticks < -60 {
            r.bow_using = false;
            r.bow_draw_ticks = 0;
        } else if has_los && r.bow_draw_ticks >= 20 {
            r.bow_using = false;
            r.bow_draw_ticks = 0;
            r.bow_attack_time = attack_interval;
            fired = true;
        }
    } else {
        r.bow_attack_time = r.bow_attack_time.saturating_sub(1);
        if r.bow_attack_time <= 0 && r.bow_see_ticks >= -60 {
            r.bow_using = true;
            r.bow_draw_ticks = 0;
        }
    }
    r.ranged_cooldown = r.bow_attack_time.max(0) as u16;
    (strafe, fired)
}

/// Paper `AbstractSkeleton.performRangedAttack` + `Projectile.getMovementToShoot`.
fn skeleton_arrow_velocity(
    origin: Vec3,
    target_pos: Vec3,
    target_height: f64,
    difficulty: u8,
    rng: &mut LegacyRandomSource,
) -> Vec3 {
    let xd = target_pos.x - origin.x;
    let yd = (target_pos.y + target_height / 3.0) - origin.y;
    let zd = target_pos.z - origin.z;
    let dist = (xd * xd + zd * zd).sqrt();
    let aim = Vec3::new(xd, yd + dist * f64::from(0.2_f32), zd);
    let len = (aim.x * aim.x + aim.y * aim.y + aim.z * aim.z).sqrt();
    let dir = if len > 1.0e-7 {
        Vec3::new(aim.x / len, aim.y / len, aim.z / len)
    } else {
        Vec3::ZERO
    };
    let uncertainty = f64::from(14_i32 - i32::from(difficulty) * 4);
    let spread = 0.0172275 * uncertainty;
    let mut tri = || (rng.next_f64() - rng.next_f64()) * spread;
    let speed = f64::from(1.6_f32);
    Vec3::new(
        (dir.x + tri()) * speed,
        (dir.y + tri()) * speed,
        (dir.z + tri()) * speed,
    )
}

fn skeleton_bow_interval(kind: MobKind, difficulty: u8) -> i16 {
    let hard = difficulty == 3;
    match kind {
        crate::entity::ai::BOGGED | crate::entity::ai::PARCHED => {
            if hard {
                50
            } else {
                70
            }
        }
        _ => {
            if hard {
                20
            } else {
                40
            }
        }
    }
}

fn is_valid_drowned_beach(cache: &mut OwnedChunkReadCache, pos: BlockPos) -> bool {
    if !cache.is_loaded(pos.chunk_pos()) {
        return false;
    }
    let state = cache.get_block(pos);
    if state == 0 || crate::entity::physics::is_water(state) {
        return false;
    }
    if BlockCollisionTable::global().boxes(state).is_empty() {
        return false;
    }
    let above1 = pos.offset(0, 1, 0);
    let above2 = pos.offset(0, 2, 0);
    cache.get_block(above1) == 0 && cache.get_block(above2) == 0
}

fn find_drowned_beach(cache: &mut OwnedChunkReadCache, base: BlockPos) -> Option<BlockPos> {
    // Paper `MoveToBlockGoal(drowned, 1.0, 8, 2)` spiral search order.
    const Y_OFFS: [i32; 3] = [0, 1, -1];
    for y in Y_OFFS {
        for r in 0..=8_i32 {
            let mut x = 0_i32;
            while x <= r {
                let mut z = if x < r && x > -r { r } else { 0 };
                while z <= r {
                    let p = base.offset(x, y, z);
                    if is_valid_drowned_beach(cache, p) {
                        return Some(p);
                    }
                    z = if z > 0 { -z } else { 1 - z };
                }
                x = if x > 0 { -x } else { 1 - x };
            }
        }
    }
    None
}

fn uses_melee_attack_goal(kind: MobKind) -> bool {
    kind == DOLPHIN
        || kind == FOX
        || kind.is_spider()
        || kind.is_abstract_skeleton()
        || kind.is_zombie_family()
        || matches!(
            kind,
            MobKind::Wolf
                | MobKind::Creeper
                | MobKind::Enderman
                | MobKind::Endermite
                | crate::entity::ai::SILVERFISH
                | crate::entity::ai::RABBIT
                | crate::entity::ai::POLAR_BEAR
                | crate::entity::ai::PANDADATA
        )
}

fn melee_attack_reach() -> f64 {
    f64::from(2.04_f32).sqrt() - f64::from(0.6_f32)
}

fn attack_bounding_box(
    mob_box: crate::core::Aabb,
    mount_box: Option<crate::core::Aabb>,
    expansion: f64,
) -> crate::core::Aabb {
    let base = if let Some(mount) = mount_box {
        crate::core::Aabb {
            min_x: mob_box.min_x.min(mount.min_x),
            min_y: mob_box.min_y,
            min_z: mob_box.min_z.min(mount.min_z),
            max_x: mob_box.max_x.max(mount.max_x),
            max_y: mob_box.max_y,
            max_z: mob_box.max_z.max(mount.max_z),
        }
    } else {
        mob_box
    };
    crate::core::Aabb {
        min_x: base.min_x - expansion,
        min_y: base.min_y,
        min_z: base.min_z - expansion,
        max_x: base.max_x + expansion,
        max_y: base.max_y,
        max_z: base.max_z + expansion,
    }
}

fn is_within_melee_attack_range(
    mob_box: crate::core::Aabb,
    mount_box: Option<crate::core::Aabb>,
    target_box: crate::core::Aabb,
) -> bool {
    attack_bounding_box(mob_box, mount_box, melee_attack_reach()).intersects(&target_box)
}

fn melee_can_use_cooldown_ready(current_tick: u64, last_check: Option<u64>) -> bool {
    last_check.is_none_or(|last| current_tick.saturating_sub(last) >= 20)
}

fn melee_speed(kind: MobKind) -> f64 {
    if kind == DOLPHIN || kind.is_abstract_skeleton() {
        1.2
    } else if kind == MobKind::Enderman {
        1.5
    } else if kind == crate::entity::ai::RABBIT {
        1.4
    } else if kind == crate::entity::ai::POLAR_BEAR {
        1.25
    } else if kind == crate::entity::ai::PANDADATA {
        1.2
    } else {
        1.0
    }
}

fn melee_repath_delay(rng: &mut LegacyRandomSource, dist_sq: f64, path_ok: bool) -> u16 {
    let mut ticks = 4 + rng.next_u32_bounded(7) as u16;
    if dist_sq > 1024.0 {
        ticks += 10;
    } else if dist_sq > 256.0 {
        ticks += 5;
    }
    if !path_ok {
        ticks += 15;
    }
    ticks
}

fn zombie_is_aggressive(raise_arm_ticks: u8, ticks_until_next_attack: u16) -> bool {
    raise_arm_ticks >= 5 && ticks_until_next_attack < 10
}

fn avoid_sprints(distance_squared: f64) -> bool {
    distance_squared < 49.0
}

fn avoid_speed(sprinting: bool, walk: f64, sprint: f64) -> f64 {
    if sprinting { sprint } else { walk }
}

fn overworld_sky_darken(day_time: i64, raining: bool, thundering: bool) -> u8 {
    let tod = day_time.rem_euclid(24_000) as f32;
    let factor = if (133.0..=11_867.0).contains(&tod) {
        1.0_f32
    } else if (13_670.0..=22_330.0).contains(&tod) {
        4.0 / 15.0
    } else if tod > 11_867.0 && tod < 13_670.0 {
        let t = (tod - 11_867.0) / (13_670.0 - 11_867.0);
        1.0 + t * (4.0 / 15.0 - 1.0)
    } else {
        let elapsed = if tod > 22_330.0 {
            tod - 22_330.0
        } else {
            tod + (24_000.0 - 22_330.0)
        };
        let t = elapsed / (24_133.0 - 22_330.0);
        (4.0 / 15.0) + t * (1.0 - 4.0 / 15.0)
    };
    let mut level = 15.0 * factor;
    if thundering {
        level = level * (1.0 - 0.52734375) + 4.0 * 0.52734375;
    } else if raining {
        level = level * (1.0 - 0.3125) + 4.0 * 0.3125;
    }
    (15.0 - level).clamp(0.0, 15.0) as u8
}

fn monsters_burn_at(day_time: i64) -> bool {
    let tod = day_time.rem_euclid(24_000);
    !(12_542..23_460).contains(&tod)
}

fn find_shade(
    cache: &mut OwnedChunkReadCache,
    query: GroundQuery,
    sky_darken: u8,
    rng: &mut LegacyRandomSource,
) -> Option<BlockPos> {
    let pos = query.pos.block_pos();
    for _ in 0..10 {
        let p = pos.offset(
            rng.next_u32_bounded(20) as i32 - 10,
            rng.next_u32_bounded(6) as i32 - 3,
            rng.next_u32_bounded(20) as i32 - 10,
        );
        if !cache.is_loaded(p.chunk_pos()) {
            continue;
        }
        let sky = cache.get_sky_light(p);
        if sky >= 15 {
            continue;
        }
        let local_light = sky.saturating_sub(sky_darken).max(cache.block_light(p));
        if walk_target_value(query.kind, 0, local_light, query.ambient_light) < 0.0 {
            return Some(p);
        }
    }
    None
}

#[derive(Clone, Copy)]
pub(super) struct GroundQuery {
    pub(super) kind: MobKind,
    pub(super) pos: Vec3,
    pub(super) day_time: i64,
    pub(super) ambient_light: f32,
}

fn light_level_magic_value(light: u8, ambient_light: f32) -> f32 {
    let v = f32::from(light) / 15.0;
    let curved = v / (4.0 - 3.0 * v);
    curved + ambient_light * (1.0 - curved)
}

fn walk_target_value(kind: MobKind, below_block: u32, light: u8, ambient_light: f32) -> f32 {
    if kind == crate::entity::ai::SILVERFISH && infested_state_by_host(below_block).is_some() {
        return 10.0;
    }
    let light_cost = light_level_magic_value(light, ambient_light) - 0.5;
    if kind.is_hostile() {
        return -light_cost;
    }
    let below_name = GameRegistries::global().block_name_static_from_state(below_block);
    if kind == crate::entity::ai::MOOSHROOM {
        if below_name == Some("minecraft:mycelium") {
            10.0
        } else {
            light_cost
        }
    } else if below_name == Some("minecraft:grass_block") {
        10.0
    } else {
        light_cost
    }
}

fn stroll_ground(
    cache: &mut OwnedChunkReadCache,
    query: GroundQuery,
    rng: &mut LegacyRandomSource,
    water: bool,
) -> Option<BlockPos> {
    // WaterAvoidingRandomStrollGoal skips the probability draw in water.
    if water {
        if let Some(p) = random_ground(cache, query, rng, 15, 7, true) {
            return Some(p);
        }
        return random_ground(cache, query, rng, 10, 7, false);
    }
    let land = rng.next_f32()
        >= if query.kind.is_feline() {
            1.0000001e-5
        } else {
            0.001
        };
    random_ground(cache, query, rng, 10, 7, land)
}

fn random_ground(
    cache: &mut OwnedChunkReadCache,
    query: GroundQuery,
    rng: &mut LegacyRandomSource,
    radius: i32,
    height: i32,
    land: bool,
) -> Option<BlockPos> {
    sample_ground(cache, query, land, || {
        let mut draw = |r: i32| rng.next_u32_bounded((2 * r + 1) as u32) as i32 - r;
        Some((draw(radius), draw(height), draw(radius)))
    })
}

// RandomPos.generateRandomDirectionWithinRadians rejects the horizontal
// offset before drawing Y. Drawing Y early shifts every later goal roll.
pub(super) fn escape_direction(
    rng: &mut LegacyRandomSource,
    dx: f64,
    dz: f64,
    (min, max): (f64, f64),
) -> Option<(i32, i32, i32)> {
    let half_pi = f64::from(std::f32::consts::FRAC_PI_2);
    let angle = dz.atan2(dx) - half_pi + f64::from(2. * rng.next_f32() - 1.) * half_pi;
    let dist = (min + f64::from(rng.next_f64() as f32).sqrt() * (max - min))
        * f64::from(std::f32::consts::SQRT_2);
    let x = -dist * angle.sin();
    let z = dist * angle.cos();
    if x.abs() > max || z.abs() > max {
        return None;
    }
    Some((
        x.floor() as i32,
        rng.next_u32_bounded(15) as i32 - 7,
        z.floor() as i32,
    ))
}

fn swim_destination(
    cache: &mut OwnedChunkReadCache,
    pos: Vec3,
    rng: &mut LegacyRandomSource,
    horizontal: i32,
    vertical: i32,
    threat: Option<Vec3>,
) -> Option<BlockPos> {
    let origin = pos.block_pos();
    for _ in 0..10 {
        let (x, y, z) = if let Some(t) = threat {
            let Some(offset) =
                escape_direction(rng, pos.x - t.x, pos.z - t.z, (0., f64::from(horizontal)))
            else {
                continue;
            };
            offset
        } else {
            let mut draw =
                |radius: i32| rng.next_u32_bounded((2 * radius + 1) as u32) as i32 - radius;
            (draw(horizontal), draw(vertical), draw(horizontal))
        };
        let p = origin.offset(x, y, z);
        if p != origin
            && cache.is_loaded(p.chunk_pos())
            && crate::entity::physics::is_water(cache.get_block(p))
            && BlockCollisionTable::global()
                .boxes(cache.get_block(p))
                .is_empty()
            && threat.is_none_or(|t| {
                Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5).distance_squared(t)
                    >= pos.distance_squared(t)
            })
        {
            return Some(p);
        }
    }
    None
}

fn escape_ground(
    cache: &mut OwnedChunkReadCache,
    query: GroundQuery,
    threat: Vec3,
    rng: &mut LegacyRandomSource,
    radius: (f64, f64),
    land: bool,
) -> Option<BlockPos> {
    let pos = query.pos;
    let (mut dx, mut dz) = (pos.x - threat.x, pos.z - threat.z);
    if land && pos.distance_squared(threat) == 0. {
        dx = f64::from(rng.next_f64() as f32) - 0.5;
        dz = f64::from(rng.next_f64() as f32) - 0.5;
    }
    sample_ground(cache, query, land, || escape_direction(rng, dx, dz, radius)).filter(|p| {
        land || Vec3::new(p.x as f64 + 0.5, p.y as f64, p.z as f64 + 0.5).distance_squared(threat)
            >= pos.distance_squared(threat)
    })
}

pub(super) fn sample_ground(
    cache: &mut OwnedChunkReadCache,
    query: GroundQuery,
    land: bool,
    draw: impl FnMut() -> Option<(i32, i32, i32)>,
) -> Option<BlockPos> {
    let in_lava =
        query.kind == STRIDER && super::strider_ai::lava(cache.get_block(query.pos.block_pos()));
    sample_ground_weighted(cache, query, land, draw, |c, p| {
        if query.kind == STRIDER {
            return if super::strider_ai::lava(c.get_block(p)) {
                10.
            } else if in_lava {
                f64::NEG_INFINITY
            } else {
                0.
            };
        }
        let light = effective_sky_light(c.get_sky_light(p), query.day_time).max(c.block_light(p));
        f64::from(walk_target_value(
            query.kind,
            c.get_block(p.offset(0, -1, 0)),
            light,
            query.ambient_light,
        ))
    })
}

pub(super) fn sample_ground_weighted(
    cache: &mut OwnedChunkReadCache,
    query: GroundQuery,
    land: bool,
    mut draw: impl FnMut() -> Option<(i32, i32, i32)>,
    mut score_fn: impl FnMut(&mut OwnedChunkReadCache, BlockPos) -> f64,
) -> Option<BlockPos> {
    let table = crate::world::BlockLightTable::global();
    let mut best = None;
    let mut weight = f64::NEG_INFINITY;
    for _ in 0..10 {
        let Some((dx, dy, dz)) = draw() else { continue };
        let mut p = query.pos.block_pos().offset(dx, dy, dz);
        // PathNavigation.isStableDestination runs before LandRandomPos lifts
        // a point out of solid blocks. DefaultRandomPos does not lift it.
        if !cache.contains_height(p)
            || !(table.is_solid_render(cache.get_block(p.offset(0, -1, 0)))
                || (query.kind == STRIDER && super::strider_ai::lava(cache.get_block(p))))
        {
            continue;
        }
        if land {
            while table.is_solid(cache.get_block(p)) && cache.contains_height(p) {
                p = p.offset(0, 1, 0);
            }
            if crate::entity::physics::is_water(cache.get_block(p)) {
                continue;
            }
        }
        let nav = navigation_kind(query.kind);
        let path_type = super::navigation::static_path_type(cache, nav, p);
        if super::navigation::mob_base_path_malus(query.kind, path_type) != 0. {
            continue;
        }
        let score = score_fn(cache, p);
        if score > weight {
            weight = score;
            best = Some(p);
        }
    }
    best
}

mod bee;
mod equine;
mod fox;
mod guardian;
mod marine;
mod nautilus;
mod nether_fire;
mod school;
mod turtle;
