//! Paper 26.3 `NodeEvaluator` and `PathNavigation` implementations:
//! - `WalkNodeEvaluator` (`GroundPathNavigation`, `WallClimberNavigation`)
//! - `SwimNodeEvaluator` (`WaterBoundPathNavigation`)
//! - `AmphibiousNodeEvaluator` (`AmphibiousPathNavigation`)
//! - `FlyNodeEvaluator` (`FlyingPathNavigation`)
//!
//! Uses `paper_find_path` (Euclidean `f32` costs, `FUDGING = 1.5`, `reachRange`, partial paths)
//! without loading unloaded chunks during pathfinding.

use std::collections::HashMap;

use crate::core::{Aabb, BlockPos, GameRegistries, Vec3};
use crate::entity::ai::{
    PaperNeighbor, PaperPath, PaperPathScratch, SmoothSwimParams, paper_find_path,
};
use crate::entity::{Collider, MobKind};
use crate::world::path_type::{self, BlockPathTypeTable, kind as pt};
use crate::world::{BlockCollisionTable, BlockLightTable};

use super::world_sim::OwnedChunkReadCache;

/// Paper `PathNavigation` family assigned per mob species.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NavigationKind {
    Ground,
    Water,
    Air,
    Amphibious,
    Climber,
}

/// Paper `Mob.createNavigation` species mapping across all 90 mob types.
pub(super) fn navigation_kind(kind: MobKind) -> NavigationKind {
    match kind {
        MobKind::GlowSquid | MobKind::Guardian => NavigationKind::Water,
        MobKind::Bat | MobKind::Blaze | MobKind::Ghast | MobKind::Phantom => NavigationKind::Air,
        MobKind::Drowned => NavigationKind::Amphibious,
        MobKind::Spider => NavigationKind::Climber,
        MobKind::Generic(_) => match kind.entity_type_name() {
            "minecraft:cod"
            | "minecraft:salmon"
            | "minecraft:tropical_fish"
            | "minecraft:pufferfish"
            | "minecraft:squid"
            | "minecraft:dolphin"
            | "minecraft:elder_guardian"
            | "minecraft:tadpole"
            | "minecraft:nautilus"
            | "minecraft:zombie_nautilus" => NavigationKind::Water,
            "minecraft:axolotl" | "minecraft:frog" | "minecraft:turtle" => {
                NavigationKind::Amphibious
            }
            "minecraft:allay"
            | "minecraft:bee"
            | "minecraft:happy_ghast"
            | "minecraft:parrot"
            | "minecraft:vex"
            | "minecraft:wither" => NavigationKind::Air,
            "minecraft:cave_spider" => NavigationKind::Climber,
            _ => NavigationKind::Ground,
        },
        _ => NavigationKind::Ground,
    }
}

/// Paper `GroundPathNavigation.setCanOpenDoors(true)` species set.
pub(super) fn can_open_wooden_door(kind: MobKind) -> bool {
    matches!(
        kind,
        MobKind::Villager | MobKind::Piglin | MobKind::Illusioner
    ) || matches!(
        kind.entity_type_name(),
        "minecraft:piglin_brute"
            | "minecraft:vindicator"
            | "minecraft:evoker"
            | "minecraft:pillager"
    )
}

/// Paper `LivingEntity.maxUpStep` (`Attributes.STEP_HEIGHT`) per species.
pub(super) fn mob_max_up_step(kind: MobKind) -> f64 {
    match kind {
        MobKind::IronGolem | MobKind::Drowned | MobKind::Enderman => 1.0,
        MobKind::Generic(_) => match kind.entity_type_name() {
            "minecraft:camel" | "minecraft:camel_husk" => 1.5,
            "minecraft:horse"
            | "minecraft:donkey"
            | "minecraft:mule"
            | "minecraft:skeleton_horse"
            | "minecraft:zombie_horse"
            | "minecraft:copper_golem"
            | "minecraft:ravager"
            | "minecraft:strider"
            | "minecraft:sniffer" => 1.0,
            _ => 0.6,
        },
        _ => 0.6,
    }
}

/// Paper `PathNavigation.setRequiredPathLength` species overrides (default 16.0).
pub(super) fn mob_required_path_length(kind: MobKind) -> f32 {
    match kind {
        MobKind::Villager => 48.0,
        MobKind::Generic(_) => match kind.entity_type_name() {
            "minecraft:allay"
            | "minecraft:bee"
            | "minecraft:copper_golem"
            | "minecraft:happy_ghast" => 48.0,
            "minecraft:llama" | "minecraft:trader_llama" => 40.0,
            "minecraft:fox" => 32.0,
            _ => 16.0,
        },
        _ => 16.0,
    }
}

/// Paper `FlyingMoveControl(mob, maxTurn, hoversInPlace)` parameters for flying species.
pub(super) fn flying_control_params(kind: MobKind) -> Option<(f32, bool)> {
    if navigation_kind(kind) != NavigationKind::Air {
        return None;
    }
    Some(match kind.entity_type_name() {
        "minecraft:happy_ghast" => (180.0, true),
        "minecraft:parrot" | "minecraft:wither" => (10.0, false),
        _ => (20.0, true),
    })
}

/// Paper `SmoothSwimmingMoveControl` + optional `SmoothSwimmingLookControl(maxYRotFromCenter)`
/// parameters for smooth-swimming aquatic and semi-aquatic species.
pub(super) fn smooth_swim_params(kind: MobKind) -> Option<(SmoothSwimParams, Option<f32>)> {
    match kind.entity_type_name() {
        "minecraft:dolphin" | "minecraft:tadpole" => Some((SmoothSwimParams::DOLPHIN, Some(10.0))),
        "minecraft:nautilus" | "minecraft:zombie_nautilus" => Some((
            SmoothSwimParams {
                max_turn_x: 85.0,
                max_turn_y: 10.0,
                in_water_speed_modifier: 0.011,
                outside_water_speed_modifier: 0.0,
                apply_gravity: true,
            },
            Some(10.0),
        )),
        "minecraft:axolotl" => Some((SmoothSwimParams::AXOLOTL, Some(20.0))),
        "minecraft:frog" => Some((
            SmoothSwimParams {
                max_turn_x: 85.0,
                max_turn_y: 10.0,
                in_water_speed_modifier: 1.0,
                outside_water_speed_modifier: 0.5,
                apply_gravity: true,
            },
            None,
        )),
        _ => None,
    }
}

/// Paper `RestrictSunGoal` species set (`AbstractSkeleton` hierarchy).
pub(super) fn mob_avoids_sun(kind: MobKind) -> bool {
    matches!(kind, MobKind::Skeleton | MobKind::WitherSkeleton)
        || matches!(
            kind.entity_type_name(),
            "minecraft:stray" | "minecraft:bogged" | "minecraft:parched"
        )
}

/// Paper `Mob.getMaxFallDistance` with the Creeper override, using world difficulty ID.
pub(super) fn max_mob_fall_distance(
    kind: MobKind,
    health: f32,
    max_health: f32,
    difficulty: u8,
    has_target: bool,
) -> i32 {
    if !has_target {
        return 3;
    }
    if kind == MobKind::Creeper {
        return (health - 1.0 + 3.0).floor().max(3.0) as i32;
    }
    let sacrifice =
        ((health - max_health * 0.33) as i32 - (3 - i32::from(difficulty.min(3))) * 4).max(0);
    3 + sacrifice
}

/// Paper `PathNavigation.canUpdatePath` per navigator subclass.
pub(super) fn can_update_path(
    nav: NavigationKind,
    kind: MobKind,
    on_ground: bool,
    in_fluid: bool,
    is_passenger: bool,
) -> bool {
    match nav {
        NavigationKind::Ground | NavigationKind::Climber => on_ground || in_fluid || is_passenger,
        NavigationKind::Water => kind.entity_type_name() == "minecraft:dolphin" || in_fluid,
        NavigationKind::Amphibious => true,
        NavigationKind::Air => (kind.has_float_goal() && in_fluid) || !is_passenger,
    }
}

/// Paper `Mob.getPathfindingMalus(PathType)` outside `AmphibiousNodeEvaluator.prepare()`
/// (used by `RandomPos.generateRandomPosTowardDirection`).
pub(super) fn mob_base_path_malus(kind: MobKind, path_type: u8) -> f32 {
    if navigation_kind(kind) == NavigationKind::Amphibious && path_type == pt::WATER {
        return 0.0;
    }
    match kind {
        crate::entity::ai::STRIDER => match path_type {
            pt::WATER => return -1.,
            pt::LAVA | pt::FIRE | pt::FIRE_IN_NEIGHBOR => return 0.,
            _ => {}
        },
        MobKind::Enderman if path_type == pt::WATER => return -1.0,
        MobKind::Blaze => match path_type {
            pt::WATER => return -1.0,
            pt::LAVA => return 8.0,
            pt::FIRE | pt::FIRE_IN_NEIGHBOR => return 0.0,
            _ => {}
        },
        MobKind::WitherSkeleton => match path_type {
            pt::LAVA => return 8.0,
            pt::FIRE | pt::FIRE_IN_NEIGHBOR => return 0.0,
            _ => {}
        },
        MobKind::ZombifiedPiglin | MobKind::MagmaCube
            if matches!(path_type, pt::FIRE | pt::FIRE_IN_NEIGHBOR) =>
        {
            return 0.0;
        }
        _ => {}
    }
    path_type::default_malus(path_type)
}

/// Paper `Mob.getPathfindingMalus(PathType)` including `AmphibiousNodeEvaluator` and species overrides.
pub(super) fn mob_path_malus(kind: MobKind, nav: NavigationKind, path_type: u8) -> f32 {
    match nav {
        NavigationKind::Amphibious => match path_type {
            pt::WATER => return 0.0,
            pt::WALKABLE => return 6.0,
            pt::WATER_BORDER => return 4.0,
            _ => {}
        },
        NavigationKind::Water => match path_type {
            pt::WATER => return 0.0,
            pt::BREACH => return 4.0,
            _ => return -1.0,
        },
        NavigationKind::Air => match path_type {
            pt::OPEN | pt::WALKABLE | pt::ON_TOP_OF_TRAPDOOR | pt::ON_TOP_OF_POWDER_SNOW => {
                return 0.0;
            }
            _ => {}
        },
        NavigationKind::Ground | NavigationKind::Climber => {}
    }
    mob_base_path_malus(kind, path_type)
}

/// Per-search configuration mirroring Paper `NodeEvaluator.prepare(level, mob)`.
#[derive(Debug, Clone, Copy)]
pub(super) struct PathEvalConfig {
    pub nav: NavigationKind,
    pub kind: MobKind,
    pub collider: Collider,
    pub entity_width: i32,
    pub entity_height: i32,
    pub entity_depth: i32,
    pub max_fall: i32,
    pub max_up_step: f64,
    pub can_open_doors: bool,
    pub can_pass_doors: bool,
    pub can_float: bool,
    pub allow_breaching: bool,
    pub prefers_shallow_swimming: bool,
    pub sea_level: i32,
    pub avoid_sun: bool,
    pub mob_pos: Vec3,
    pub on_ground: bool,
    pub in_water: bool,
    pub max_path_length: f32,
    pub reach_range: i32,
}

impl PathEvalConfig {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        kind: MobKind,
        collider: Collider,
        mob_pos: Vec3,
        on_ground: bool,
        in_water: bool,
        follow_range: f64,
        max_fall: i32,
        sea_level: i32,
        avoid_sun: bool,
        reach_range: i32,
    ) -> Self {
        let nav = navigation_kind(kind);
        let bb_width = collider.half_width * 2.0;
        let entity_width = (bb_width + 1.0).floor().max(1.0) as i32;
        let entity_height = (collider.height + 1.0).floor().max(1.0) as i32;
        let name = kind.entity_type_name();
        let max_path_length = (follow_range as f32).max(mob_required_path_length(kind));
        Self {
            nav,
            kind,
            collider,
            entity_width,
            entity_height,
            entity_depth: entity_width,
            max_fall,
            max_up_step: mob_max_up_step(kind),
            can_open_doors: can_open_wooden_door(kind),
            can_pass_doors: nav != NavigationKind::Water,
            can_float: kind.has_float_goal(),
            allow_breaching: name == "minecraft:dolphin",
            prefers_shallow_swimming: matches!(
                name,
                "minecraft:axolotl" | "minecraft:frog" | "minecraft:turtle"
            ),
            sea_level,
            avoid_sun,
            mob_pos,
            on_ground,
            in_water,
            max_path_length,
            reach_range,
        }
    }

    pub(super) fn bb_width(&self) -> f64 {
        self.collider.half_width * 2.0
    }

    pub(super) fn max_visited_nodes(&self) -> usize {
        (self.max_path_length * 16.0).floor().max(64.0) as usize
    }

    fn mob_jump_height(&self) -> f64 {
        self.max_up_step.max(1.125)
    }

    fn is_amphibious(&self) -> bool {
        self.nav == NavigationKind::Amphibious
    }
}

/// Reusable caches cleared at the start of every Paper path search.
#[derive(Default)]
pub(super) struct NavEvalScratch {
    pub(super) path_queue: super::ai_budget::WorkQueue,
    pub paper_scratch: PaperPathScratch,
    path_type_cache: HashMap<BlockPos, u8>,
    floor_cache: HashMap<BlockPos, f64>,
}

struct EvalContext<'a> {
    cache: &'a mut OwnedChunkReadCache,
    cfg: PathEvalConfig,
    mob_start_on_rail: bool,
    path_type_cache: &'a mut HashMap<BlockPos, u8>,
    floor_cache: &'a mut HashMap<BlockPos, f64>,
}

/// Paper `Direction.Plane.HORIZONTAL`: `[NORTH, EAST, SOUTH, WEST]`.
const HORIZONTAL_DIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];

/// Paper `Direction.values()`: `[DOWN, UP, NORTH, SOUTH, WEST, EAST]`.
const ALL_DIRS: [(i32, i32, i32); 6] = [
    (0, -1, 0),
    (0, 1, 0),
    (0, 0, -1),
    (0, 0, 1),
    (-1, 0, 0),
    (1, 0, 0),
];

fn is_cauldron_state(state: u32) -> bool {
    matches!(
        GameRegistries::global().block_name_static_from_state(state),
        Some(
            "minecraft:cauldron"
                | "minecraft:water_cauldron"
                | "minecraft:lava_cauldron"
                | "minecraft:powder_snow_cauldron"
        )
    )
}

#[inline]
fn is_water_state(state: u32) -> bool {
    BlockPathTypeTable::global().type_id(state) == pt::WATER
}

/// Paper `WalkNodeEvaluator.getPathTypeFromState` without loading unloaded chunks.
fn raw_path_type(cache: &mut OwnedChunkReadCache, pos: BlockPos) -> u8 {
    if !cache.is_loaded(pos.chunk_pos()) {
        return pt::BLOCKED;
    }
    BlockPathTypeTable::global().type_id(cache.get_block(pos))
}

/// Paper `WalkNodeEvaluator.checkNeighbourBlocks` (3x3x3 around `pos`, skipping center column).
fn check_neighbour_blocks(cache: &mut OwnedChunkReadCache, pos: BlockPos, base: u8) -> u8 {
    for dx in -1..=1 {
        for dy in -1..=1 {
            for dz in -1..=1 {
                if dx == 0 && dz == 0 {
                    continue;
                }
                let n = raw_path_type(cache, pos.offset(dx, dy, dz));
                if n == pt::DAMAGING {
                    return pt::DAMAGING_IN_NEIGHBOR;
                }
                if n == pt::FIRE || n == pt::LAVA {
                    return pt::FIRE_IN_NEIGHBOR;
                }
                if n == pt::WATER {
                    return pt::WATER_BORDER;
                }
                if n == pt::DAMAGE_CAUTIOUS {
                    return pt::DAMAGE_CAUTIOUS;
                }
            }
        }
    }
    base
}

/// Paper `FlyNodeEvaluator.getPathType`: treats `OPEN` over air/water/walkable as `OPEN`,
/// maps hazards below (`FIRE`/`LAVA`/`DAMAGING`/`COCOA`/`FENCE`), and applies
/// `checkNeighbourBlocks` to both `WALKABLE` and `OPEN` cells.
fn fly_static_path_type(cache: &mut OwnedChunkReadCache, mob_pos: BlockPos, pos: BlockPos) -> u8 {
    let mut block_pt = raw_path_type(cache, pos);
    if block_pt == pt::OPEN {
        let below_pos = pos.offset(0, -1, 0);
        let below = raw_path_type(cache, below_pos);
        block_pt = match below {
            pt::FIRE | pt::LAVA => pt::FIRE,
            pt::DAMAGING => pt::DAMAGING,
            pt::COCOA => pt::COCOA,
            pt::FENCE => {
                if below_pos != mob_pos {
                    pt::FENCE
                } else {
                    pt::WALKABLE
                }
            }
            pt::WALKABLE | pt::OPEN | pt::WATER => pt::OPEN,
            _ => pt::WALKABLE,
        };
    }
    if matches!(block_pt, pt::WALKABLE | pt::OPEN) {
        block_pt = check_neighbour_blocks(cache, pos, block_pt);
    }
    block_pt
}

/// Paper `WalkNodeEvaluator.getPathTypeStatic` + `AmphibiousNodeEvaluator.getPathType`.
pub(super) fn static_path_type(
    cache: &mut OwnedChunkReadCache,
    nav: NavigationKind,
    pos: BlockPos,
) -> u8 {
    let block_pt = raw_path_type(cache, pos);
    if nav == NavigationKind::Amphibious && block_pt == pt::WATER {
        for (dx, dy, dz) in ALL_DIRS {
            if raw_path_type(cache, pos.offset(dx, dy, dz)) == pt::BLOCKED {
                return pt::WATER_BORDER;
            }
        }
        return pt::WATER;
    }
    if block_pt == pt::OPEN {
        let below = raw_path_type(cache, pos.offset(0, -1, 0));
        return match below {
            pt::OPEN | pt::WATER | pt::LAVA | pt::WALKABLE => pt::OPEN,
            pt::FIRE => pt::FIRE,
            pt::DAMAGING => pt::DAMAGING,
            pt::STICKY_HONEY => pt::STICKY_HONEY,
            pt::POWDER_SNOW => pt::ON_TOP_OF_POWDER_SNOW,
            pt::DAMAGE_CAUTIOUS => pt::DAMAGE_CAUTIOUS,
            pt::TRAPDOOR => pt::ON_TOP_OF_TRAPDOOR,
            _ => check_neighbour_blocks(cache, pos, pt::WALKABLE),
        };
    }
    block_pt
}

/// Paper `WalkNodeEvaluator.getFloorLevel(level, pos)`.
pub(super) fn get_floor_level_static(cache: &mut OwnedChunkReadCache, pos: BlockPos) -> f64 {
    let below = pos.offset(0, -1, 0);
    let state = cache.get_block(below);
    let max_y = BlockCollisionTable::global()
        .boxes(state)
        .iter()
        .map(|b| b[4])
        .fold(0.0_f64, f64::max);
    f64::from(below.y) + max_y
}

pub(super) fn has_wall_adjacent(cache: &mut OwnedChunkReadCache, pos: BlockPos) -> bool {
    let light = BlockLightTable::global();
    HORIZONTAL_DIRS
        .iter()
        .any(|&(dx, dz)| light.has_collision(cache.get_block(pos.offset(dx, 0, dz))))
}

/// Checks whether a mob's AABB collides with any solid block shape in `cache`.
fn aabb_has_collisions(cache: &mut OwnedChunkReadCache, aabb: Aabb, pass_wood_doors: bool) -> bool {
    let shapes = BlockCollisionTable::global();
    let types = BlockPathTypeTable::global();
    let min_x = aabb.min_x.floor() as i32;
    let max_x = (aabb.max_x - 1.0e-4).floor() as i32;
    let min_y = aabb.min_y.floor() as i32;
    let max_y = (aabb.max_y - 1.0e-4).floor() as i32;
    let min_z = aabb.min_z.floor() as i32;
    let max_z = (aabb.max_z - 1.0e-4).floor() as i32;
    for x in min_x..=max_x {
        for z in min_z..=max_z {
            if !cache.is_loaded(BlockPos::new(x, min_y, z).chunk_pos()) {
                return true;
            }
            for y in min_y..=max_y {
                let bp = BlockPos::new(x, y, z);
                let state = cache.get_block(bp);
                if pass_wood_doors
                    && matches!(types.type_id(state), pt::DOOR_WOOD_CLOSED | pt::DOOR_OPEN)
                {
                    continue;
                }
                if shapes.intersects(state, bp, &aabb) {
                    return true;
                }
            }
        }
    }
    false
}

/// Checks whether a block column can see the sky (handles both generated skylight and runtime edits).
pub(super) fn can_see_sky(cache: &mut OwnedChunkReadCache, pos: BlockPos) -> bool {
    if !cache.is_loaded(pos.chunk_pos()) {
        return false;
    }
    if cache.get_sky_light(pos) < 15 {
        return false;
    }
    let light = BlockLightTable::global();
    for dy in 1..=64 {
        let above = pos.offset(0, dy, 0);
        let state = cache.get_block(above);
        if state != 0
            && (light.has_collision(state)
                || !BlockCollisionTable::global().boxes(state).is_empty())
        {
            return false;
        }
    }
    true
}

impl<'a> EvalContext<'a> {
    fn floor_level(&mut self, pos: BlockPos) -> f64 {
        if let Some(&y) = self.floor_cache.get(&pos) {
            return y;
        }
        let y = if (self.cfg.can_float || self.cfg.is_amphibious())
            && is_water_state(self.cache.get_block(pos))
        {
            f64::from(pos.y) + 0.5
        } else if self.cfg.nav == NavigationKind::Climber && has_wall_adjacent(self.cache, pos) {
            get_floor_level_static(self.cache, pos).max(f64::from(pos.y))
        } else {
            get_floor_level_static(self.cache, pos)
        };
        self.floor_cache.insert(pos, y);
        y
    }

    fn malus(&self, path_type: u8) -> f32 {
        mob_path_malus(self.cfg.kind, self.cfg.nav, path_type)
    }

    /// Cached `NodeEvaluator.getPathTypeOfMob`.
    fn cached_path_type(&mut self, pos: BlockPos) -> u8 {
        if let Some(&cached) = self.path_type_cache.get(&pos) {
            return cached;
        }
        let computed = match self.cfg.nav {
            NavigationKind::Water => self.swim_path_type(pos),
            NavigationKind::Air => self.fly_path_type(pos),
            NavigationKind::Ground | NavigationKind::Amphibious | NavigationKind::Climber => {
                self.walk_path_type(pos)
            }
        };
        self.path_type_cache.insert(pos, computed);
        computed
    }

    /// Paper `SwimNodeEvaluator.getPathTypeOfMob`.
    fn swim_path_type(&mut self, pos: BlockPos) -> u8 {
        for dx in 0..self.cfg.entity_width {
            for dy in 0..self.cfg.entity_height {
                for dz in 0..self.cfg.entity_depth {
                    let p = pos.offset(dx, dy, dz);
                    if !self.cache.is_loaded(p.chunk_pos()) {
                        return pt::BLOCKED;
                    }
                    let state = self.cache.get_block(p);
                    if is_water_state(state) {
                        continue;
                    }
                    if state == 0 && is_water_state(self.cache.get_block(p.offset(0, -1, 0))) {
                        return pt::BREACH;
                    }
                    return pt::BLOCKED;
                }
            }
        }
        pt::WATER
    }

    /// Paper `FlyNodeEvaluator.getPathTypeOfMob`: delegates to `WalkNodeEvaluator` footprint check
    /// while treating `OPEN` / air above void as flyable (`malus == 0.0`).
    fn fly_path_type(&mut self, pos: BlockPos) -> u8 {
        let mut highest_pt = pt::BLOCKED;
        let mut highest_malus = f32::NEG_INFINITY;
        let mob_bp = self.cfg.mob_pos.block_pos();
        for dx in 0..self.cfg.entity_width {
            for dy in 0..self.cfg.entity_height {
                for dz in 0..self.cfg.entity_depth {
                    let p = pos.offset(dx, dy, dz);
                    let mut cell = fly_static_path_type(self.cache, mob_bp, p);
                    if cell == pt::DOOR_WOOD_CLOSED
                        && self.cfg.can_open_doors
                        && self.cfg.can_pass_doors
                    {
                        cell = pt::WALKABLE_DOOR;
                    }
                    if cell == pt::DOOR_OPEN && !self.cfg.can_pass_doors {
                        cell = pt::BLOCKED;
                    }
                    let m = self.malus(cell);
                    if m < 0.0 {
                        return cell;
                    }
                    if m >= highest_malus {
                        highest_malus = m;
                        highest_pt = cell;
                    }
                }
            }
        }
        highest_pt
    }

    /// Paper `WalkNodeEvaluator.getPathTypeOfMob` + `getPathTypeWithinMobBB`.
    fn walk_path_type(&mut self, pos: BlockPos) -> u8 {
        let (w, d) = if self.cfg.nav == NavigationKind::Climber {
            // Spiders climb 1-block pillar faces using wall-inset node centers.
            (1, 1)
        } else {
            (self.cfg.entity_width, self.cfg.entity_depth)
        };
        let mut types = [false; 27];
        let mut count = 0usize;
        let mut single_type = pt::BLOCKED;

        for dx in 0..w {
            for dy in 0..self.cfg.entity_height {
                for dz in 0..d {
                    let p = pos.offset(dx, dy, dz);
                    let mut cell = static_path_type(self.cache, self.cfg.nav, p);
                    if cell == pt::DOOR_WOOD_CLOSED
                        && self.cfg.can_open_doors
                        && self.cfg.can_pass_doors
                    {
                        cell = pt::WALKABLE_DOOR;
                    }
                    if cell == pt::DOOR_OPEN && !self.cfg.can_pass_doors {
                        cell = pt::BLOCKED;
                    }
                    if cell == pt::RAIL && !self.mob_start_on_rail {
                        cell = pt::UNPASSABLE_RAIL;
                    }
                    // For WallClimber, OPEN cells adjacent to a solid wall are climbable.
                    if self.cfg.nav == NavigationKind::Climber
                        && dy == 0
                        && cell == pt::OPEN
                        && has_wall_adjacent(self.cache, p)
                    {
                        cell = pt::WALKABLE;
                    }
                    let idx = usize::from(cell);
                    if idx < types.len() && !types[idx] {
                        types[idx] = true;
                        count += 1;
                        single_type = cell;
                    }
                }
            }
        }

        if count == 1 {
            return single_type;
        }
        if types[usize::from(pt::FENCE)] {
            return pt::FENCE;
        }
        if types[usize::from(pt::UNPASSABLE_RAIL)] {
            return pt::UNPASSABLE_RAIL;
        }

        let mut highest_pt = pt::BLOCKED;
        let mut highest_malus = self.malus(pt::BLOCKED);
        for (idx, &present) in types.iter().enumerate() {
            if !present {
                continue;
            }
            let cell = idx as u8;
            let m = self.malus(cell);
            if m < 0.0 {
                return cell;
            }
            if m >= highest_malus {
                highest_malus = m;
                highest_pt = cell;
            }
        }

        let current_pt = static_path_type(self.cache, self.cfg.nav, pos);
        if w > 1 {
            let current_cheaper = self.malus(current_pt) < highest_malus;
            let big_cap = self.malus(pt::BIG_MOBS_CLOSE_TO_DANGER) < highest_malus;
            if current_cheaper && big_cap {
                pt::BIG_MOBS_CLOSE_TO_DANGER
            } else {
                highest_pt
            }
        } else if current_pt == pt::OPEN && highest_pt != pt::OPEN && highest_malus == 0.0 {
            pt::OPEN
        } else {
            highest_pt
        }
    }

    fn can_start_at(&mut self, pos: BlockPos) -> bool {
        let cell = self.cached_path_type(pos);
        if self.cfg.nav == NavigationKind::Air {
            self.malus(cell) >= 0.0
        } else {
            cell != pt::OPEN && self.malus(cell) >= 0.0
        }
    }

    /// Paper `NodeEvaluator.getStart()` for Walk, Swim, Amphibious, and Fly evaluators.
    fn start_node(&mut self) -> (BlockPos, u8, f32) {
        let bb = self.cfg.collider.bounding_box(self.cfg.mob_pos);
        let pos = match self.cfg.nav {
            NavigationKind::Water => BlockPos::new(
                bb.min_x.floor() as i32,
                (bb.min_y + 0.5).floor() as i32,
                bb.min_z.floor() as i32,
            ),
            NavigationKind::Amphibious if self.cfg.in_water => BlockPos::new(
                bb.min_x.floor() as i32,
                (bb.min_y + 0.5).floor() as i32,
                bb.min_z.floor() as i32,
            ),
            NavigationKind::Air => {
                let mut start_y = if self.cfg.can_float && self.cfg.in_water {
                    let mut y = self.cfg.mob_pos.y.floor() as i32;
                    let bx = self.cfg.mob_pos.x.floor() as i32;
                    let bz = self.cfg.mob_pos.z.floor() as i32;
                    let mut steps = 0;
                    while steps < 16
                        && is_water_state(self.cache.get_block(BlockPos::new(bx, y, bz)))
                    {
                        y += 1;
                        steps += 1;
                    }
                    y
                } else {
                    (self.cfg.mob_pos.y + 0.5).floor() as i32
                };
                let base = BlockPos::new(
                    self.cfg.mob_pos.x.floor() as i32,
                    start_y,
                    self.cfg.mob_pos.z.floor() as i32,
                );
                if self.can_start_at(base) {
                    base
                } else {
                    let corners = [
                        BlockPos::new(bb.min_x.floor() as i32, start_y, bb.min_z.floor() as i32),
                        BlockPos::new(bb.min_x.floor() as i32, start_y, bb.max_z.floor() as i32),
                        BlockPos::new(bb.max_x.floor() as i32, start_y, bb.min_z.floor() as i32),
                        BlockPos::new(bb.max_x.floor() as i32, start_y, bb.max_z.floor() as i32),
                    ];
                    start_y = corners
                        .into_iter()
                        .find(|&c| self.can_start_at(c))
                        .map_or(base.y, |c| c.y);
                    corners
                        .into_iter()
                        .find(|&c| self.can_start_at(c))
                        .unwrap_or(BlockPos::new(base.x, start_y, base.z))
                }
            }
            NavigationKind::Ground | NavigationKind::Climber | NavigationKind::Amphibious => {
                let bx = self.cfg.mob_pos.x.floor() as i32;
                let bz = self.cfg.mob_pos.z.floor() as i32;
                let start_y = if self.cfg.can_float && self.cfg.in_water {
                    let mut y = self.cfg.mob_pos.y.floor() as i32;
                    let mut steps = 0;
                    while steps < 16
                        && is_water_state(self.cache.get_block(BlockPos::new(bx, y, bz)))
                    {
                        y += 1;
                        steps += 1;
                    }
                    y - 1
                } else if self.cfg.on_ground
                    || (self.cfg.nav == NavigationKind::Climber
                        && has_wall_adjacent(
                            self.cache,
                            BlockPos::new(bx, (self.cfg.mob_pos.y + 0.5).floor() as i32, bz),
                        ))
                {
                    (self.cfg.mob_pos.y + 0.5).floor() as i32
                } else {
                    // Airborne: walk down to first non-air supporting block (max 64 blocks).
                    let mut cur_y = (self.cfg.mob_pos.y + 1.0).floor() as i32;
                    let mut found = cur_y;
                    for _ in 0..64 {
                        found = cur_y;
                        cur_y -= 1;
                        let below = self.cache.get_block(BlockPos::new(bx, cur_y, bz));
                        if below != 0 && !BlockCollisionTable::global().boxes(below).is_empty() {
                            break;
                        }
                    }
                    found
                };
                let center = BlockPos::new(bx, start_y, bz);
                if self.can_start_at(center) {
                    center
                } else {
                    let corners = [
                        BlockPos::new(bb.min_x.floor() as i32, start_y, bb.min_z.floor() as i32),
                        BlockPos::new(bb.min_x.floor() as i32, start_y, bb.max_z.floor() as i32),
                        BlockPos::new(bb.max_x.floor() as i32, start_y, bb.min_z.floor() as i32),
                        BlockPos::new(bb.max_x.floor() as i32, start_y, bb.max_z.floor() as i32),
                    ];
                    corners
                        .into_iter()
                        .find(|&c| self.can_start_at(c))
                        .unwrap_or(center)
                }
            }
        };
        let cell = self.cached_path_type(pos);
        let malus = self.malus(cell);
        (pos, cell, malus)
    }

    /// Paper `WalkNodeEvaluator.findAcceptedNode`.
    #[allow(clippy::too_many_arguments)]
    fn walk_find_accepted(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        jump_size: i32,
        node_height: f64,
        dir_dx: i32,
        dir_dz: i32,
        current_pt: u8,
    ) -> Option<PaperNeighbor> {
        let pos = BlockPos::new(x, y, z);
        let max_y_target = self.floor_level(pos);
        if max_y_target - node_height > self.cfg.mob_jump_height() {
            return None;
        }
        let cell = self.cached_path_type(pos);
        let malus = self.malus(cell);
        let mut best = (malus >= 0.0).then_some(PaperNeighbor {
            pos,
            path_type: cell,
            cost_malus: malus,
        });

        if path_type::has_partial_collision(current_pt)
            && let Some(candidate) = best
            && candidate.cost_malus >= 0.0
            && !self.can_reach_without_collision(candidate.pos)
        {
            best = None;
        }

        if cell == pt::WALKABLE || (self.cfg.is_amphibious() && cell == pt::WATER) {
            return best;
        }

        if best.is_none_or(|b| b.cost_malus < 0.0)
            && jump_size > 0
            && cell != pt::FENCE
            && cell != pt::UNPASSABLE_RAIL
            && cell != pt::TRAPDOOR
            && cell != pt::POWDER_SNOW
        {
            best = self.try_jump_on(x, y, z, jump_size, node_height, dir_dx, dir_dz, current_pt);
        } else if !self.cfg.is_amphibious() && cell == pt::WATER && !self.cfg.can_float {
            best = self.try_find_first_non_water_below(x, y, z, best);
        } else if cell == pt::OPEN {
            best = self.try_find_first_ground_below(x, y, z);
        } else if path_type::has_partial_collision(cell) && best.is_none() {
            // Closed partial-collision sentinel used to reject diagonal cuts past fences/doors.
            return Some(PaperNeighbor {
                pos,
                path_type: cell,
                cost_malus: -1.0,
            });
        }
        best
    }

    fn can_reach_without_collision(&mut self, to: BlockPos) -> bool {
        let bb = self.cfg.collider.bounding_box(self.cfg.mob_pos);
        let x_size = bb.max_x - bb.min_x;
        let y_size = bb.max_y - bb.min_y;
        let z_size = bb.max_z - bb.min_z;
        let avg_size = ((x_size + y_size + z_size) / 3.0).max(0.1);
        let delta = Vec3::new(
            f64::from(to.x) - self.cfg.mob_pos.x + x_size * 0.5,
            f64::from(to.y) - self.cfg.mob_pos.y + y_size * 0.5,
            f64::from(to.z) - self.cfg.mob_pos.z + z_size * 0.5,
        );
        let steps = (delta.length_squared().sqrt() / avg_size).ceil().max(1.0) as i32;
        let step = Vec3::new(
            delta.x / f64::from(steps),
            delta.y / f64::from(steps),
            delta.z / f64::from(steps),
        );
        let mut cur = bb;
        for _ in 0..steps {
            cur = Aabb::new(
                cur.min_x + step.x,
                cur.min_y + step.y,
                cur.min_z + step.z,
                cur.max_x + step.x,
                cur.max_y + step.y,
                cur.max_z + step.z,
            );
            if aabb_has_collisions(self.cache, cur, self.cfg.can_open_doors) {
                return false;
            }
        }
        true
    }

    /// Paper `WalkNodeEvaluator.tryJumpOn`: validates step-up node and narrow-mob headroom AABB.
    #[allow(clippy::too_many_arguments)]
    fn try_jump_on(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        jump_size: i32,
        node_height: f64,
        dir_dx: i32,
        dir_dz: i32,
        current_pt: u8,
    ) -> Option<PaperNeighbor> {
        let above = self.walk_find_accepted(
            x,
            y + 1,
            z,
            jump_size - 1,
            node_height,
            dir_dx,
            dir_dz,
            current_pt,
        )?;
        if self.cfg.bb_width() >= 1.0 {
            return Some(above);
        }
        if above.path_type != pt::OPEN && above.path_type != pt::WALKABLE {
            return Some(above);
        }
        let cx = f64::from(x - dir_dx) + 0.5;
        let cz = f64::from(z - dir_dz) + 0.5;
        let hw = self.cfg.collider.half_width;
        let from_above = BlockPos::new(x - dir_dx, y + 1, z - dir_dz);
        let min_y = self.floor_level(from_above) + 0.001;
        let max_y = self.cfg.collider.height + self.floor_level(above.pos) - 0.002;
        let grow = Aabb::new(cx - hw, min_y, cz - hw, cx + hw, max_y, cz + hw);
        (!aabb_has_collisions(self.cache, grow, self.cfg.can_open_doors)).then_some(above)
    }

    /// Paper `WalkNodeEvaluator.tryFindFirstNonWaterBelow`.
    fn try_find_first_non_water_below(
        &mut self,
        x: i32,
        mut y: i32,
        z: i32,
        mut best: Option<PaperNeighbor>,
    ) -> Option<PaperNeighbor> {
        y -= 1;
        for _ in 0..32 {
            let p = BlockPos::new(x, y, z);
            let cell = self.cached_path_type(p);
            if cell != pt::WATER {
                return best;
            }
            let malus = self.malus(cell);
            best = Some(PaperNeighbor {
                pos: p,
                path_type: cell,
                cost_malus: malus,
            });
            y -= 1;
        }
        best
    }

    /// Paper `WalkNodeEvaluator.tryFindFirstGroundNodeBelow` (bounded by `max_fall`).
    fn try_find_first_ground_below(&mut self, x: i32, y: i32, z: i32) -> Option<PaperNeighbor> {
        for drop in 1..=self.cfg.max_fall {
            let cur_y = y - drop;
            let p = BlockPos::new(x, cur_y, z);
            let cell = self.cached_path_type(p);
            if cell != pt::OPEN {
                let malus = self.malus(cell);
                if malus >= 0.0 {
                    return Some(PaperNeighbor {
                        pos: p,
                        path_type: cell,
                        cost_malus: malus,
                    });
                }
                return None;
            }
        }
        None
    }

    fn is_neighbor_valid(nb: Option<PaperNeighbor>, current_malus: f32) -> bool {
        nb.is_some_and(|n| n.cost_malus >= 0.0 || current_malus < 0.0)
    }

    /// Paper `WalkNodeEvaluator.isDiagonalValid(pos, d1, d2)`.
    fn is_diagonal_pair_valid(
        &self,
        pos: BlockPos,
        d1: Option<PaperNeighbor>,
        d2: Option<PaperNeighbor>,
    ) -> bool {
        let (Some(n1), Some(n2)) = (d1, d2) else {
            return false;
        };
        if n1.pos.y > pos.y || n2.pos.y > pos.y {
            return false;
        }
        if n1.path_type == pt::WALKABLE_DOOR || n2.path_type == pt::WALKABLE_DOOR {
            return false;
        }
        if self.cfg.bb_width() > 1.0 && (n1.cost_malus > 0.0 || n2.cost_malus > 0.0) {
            return false;
        }
        let between_posts =
            n1.path_type == pt::FENCE && n2.path_type == pt::FENCE && self.cfg.bb_width() < 0.5;
        (n1.pos.y < pos.y || n1.cost_malus >= 0.0 || between_posts)
            && (n2.pos.y < pos.y || n2.cost_malus >= 0.0 || between_posts)
    }

    /// Paper `WalkNodeEvaluator.getNeighbors` (+ `AmphibiousNodeEvaluator` & `WallClimber` vertical).
    fn expand_walk(
        &mut self,
        pos: BlockPos,
        current_pt: u8,
        current_malus: f32,
        out: &mut Vec<PaperNeighbor>,
    ) {
        let above_pt = self.cached_path_type(pos.offset(0, 1, 0));
        let jump_size = if self.malus(above_pt) >= 0.0 && current_pt != pt::STICKY_HONEY {
            self.cfg.max_up_step.max(1.0).floor() as i32
        } else {
            0
        };
        let pos_height = self.floor_level(pos);

        let mut cardinals = [None; 4];
        for (i, &(dx, dz)) in HORIZONTAL_DIRS.iter().enumerate() {
            let nb = self.walk_find_accepted(
                pos.x + dx,
                pos.y,
                pos.z + dz,
                jump_size,
                pos_height,
                dx,
                dz,
                current_pt,
            );
            cardinals[i] = nb;
            if Self::is_neighbor_valid(nb, current_malus) {
                out.push(nb.unwrap());
            }
        }

        for i in 0..4 {
            let j = (i + 1) % 4;
            if self.is_diagonal_pair_valid(pos, cardinals[i], cardinals[j]) {
                let (dx1, dz1) = HORIZONTAL_DIRS[i];
                let (dx2, dz2) = HORIZONTAL_DIRS[j];
                let diag = self.walk_find_accepted(
                    pos.x + dx1 + dx2,
                    pos.y,
                    pos.z + dz1 + dz2,
                    jump_size,
                    pos_height,
                    dx1,
                    dz1,
                    current_pt,
                );
                if let Some(d) = diag
                    && d.path_type != pt::WALKABLE_DOOR
                    && d.cost_malus >= 0.0
                {
                    out.push(d);
                }
            }
        }

        // Paper `AmphibiousNodeEvaluator.getNeighbors`: add vertical water neighbors + shallow bias.
        if self.cfg.nav == NavigationKind::Amphibious {
            let up = self.walk_find_accepted(
                pos.x,
                pos.y + 1,
                pos.z,
                (jump_size - 1).max(0),
                pos_height,
                0,
                0,
                current_pt,
            );
            if Self::is_neighbor_valid(up, current_malus)
                && let Some(n) = up
                && n.path_type == pt::WATER
            {
                out.push(n);
            }
            if current_pt != pt::TRAPDOOR {
                let down = self.walk_find_accepted(
                    pos.x,
                    pos.y - 1,
                    pos.z,
                    jump_size,
                    pos_height,
                    0,
                    0,
                    current_pt,
                );
                if Self::is_neighbor_valid(down, current_malus)
                    && let Some(n) = down
                    && n.path_type == pt::WATER
                {
                    out.push(n);
                }
            }
            if self.cfg.prefers_shallow_swimming {
                for n in out.iter_mut() {
                    if n.path_type == pt::WATER && n.pos.y < self.cfg.sea_level - 10 {
                        n.cost_malus += 1.0;
                    }
                }
            }
        } else if self.cfg.nav == NavigationKind::Climber {
            // Allow WallClimber to ascend/descend directly along vertical wall faces.
            for dy in [1, -1] {
                let p = pos.offset(0, dy, 0);
                if has_wall_adjacent(self.cache, p) {
                    let cell = self.cached_path_type(p);
                    let m = self.malus(cell);
                    if m >= 0.0 {
                        out.push(PaperNeighbor {
                            pos: p,
                            path_type: cell,
                            cost_malus: m,
                        });
                    }
                }
            }
        }
    }

    /// Paper `SwimNodeEvaluator.findAcceptedNode`.
    fn swim_find_accepted(&mut self, pos: BlockPos) -> Option<PaperNeighbor> {
        let cell = self.cached_path_type(pos);
        if (self.cfg.allow_breaching && cell == pt::BREACH) || cell == pt::WATER {
            let mut malus = self.malus(cell);
            if malus >= 0.0 {
                if !is_water_state(self.cache.get_block(pos)) {
                    malus += 8.0;
                }
                return Some(PaperNeighbor {
                    pos,
                    path_type: cell,
                    cost_malus: malus,
                });
            }
        }
        None
    }

    /// Paper `SwimNodeEvaluator.getNeighbors`: 6 cardinals (`ALL_DIRS`) + 4 horizontal diagonals.
    fn expand_swim(&mut self, pos: BlockPos, out: &mut Vec<PaperNeighbor>) {
        let mut dirs = [None; 6];
        for (i, &(dx, dy, dz)) in ALL_DIRS.iter().enumerate() {
            let nb = self.swim_find_accepted(pos.offset(dx, dy, dz));
            dirs[i] = nb;
            if let Some(n) = nb {
                out.push(n);
            }
        }
        // Horizontal indices in ALL_DIRS: NORTH=2, SOUTH=3, WEST=4, EAST=5.
        // Clockwise pairs: (N,E), (E,S), (S,W), (W,N).
        for (a, b, dx, dz) in [(2, 5, 1, -1), (5, 3, 1, 1), (3, 4, -1, 1), (4, 2, -1, -1)] {
            if dirs[a].is_some_and(|n| n.cost_malus >= 0.0)
                && dirs[b].is_some_and(|n| n.cost_malus >= 0.0)
                && let Some(diag) = self.swim_find_accepted(pos.offset(dx, 0, dz))
            {
                out.push(diag);
            }
        }
    }

    /// Paper `FlyNodeEvaluator.findAcceptedNode`.
    fn fly_find_accepted(&mut self, pos: BlockPos) -> Option<PaperNeighbor> {
        let cell = self.cached_path_type(pos);
        let mut malus = self.malus(cell);
        if malus >= 0.0 {
            if cell == pt::WALKABLE {
                malus += 1.0;
            }
            Some(PaperNeighbor {
                pos,
                path_type: cell,
                cost_malus: malus,
            })
        } else {
            None
        }
    }

    /// Paper `FlyNodeEvaluator.getNeighbors`: exact 26-neighbor order with face/edge corner gating.
    fn expand_fly(&mut self, pos: BlockPos, out: &mut Vec<PaperNeighbor>) {
        let has_malus = |n: Option<PaperNeighbor>| n.is_some_and(|v| v.cost_malus >= 0.0);

        // 6 cardinals: S, W, E, N, U, D.
        let s = self.fly_find_accepted(pos.offset(0, 0, 1));
        if let Some(n) = s {
            out.push(n);
        }
        let w = self.fly_find_accepted(pos.offset(-1, 0, 0));
        if let Some(n) = w {
            out.push(n);
        }
        let e = self.fly_find_accepted(pos.offset(1, 0, 0));
        if let Some(n) = e {
            out.push(n);
        }
        let n_dir = self.fly_find_accepted(pos.offset(0, 0, -1));
        if let Some(n) = n_dir {
            out.push(n);
        }
        let u = self.fly_find_accepted(pos.offset(0, 1, 0));
        if let Some(n) = u {
            out.push(n);
        }
        let d = self.fly_find_accepted(pos.offset(0, -1, 0));
        if let Some(n) = d {
            out.push(n);
        }

        // 8 vertical-cardinal diagonals.
        let su = self.fly_find_accepted(pos.offset(0, 1, 1));
        if has_malus(su) && has_malus(s) && has_malus(u) {
            out.push(su.unwrap());
        }
        let wu = self.fly_find_accepted(pos.offset(-1, 1, 0));
        if has_malus(wu) && has_malus(w) && has_malus(u) {
            out.push(wu.unwrap());
        }
        let eu = self.fly_find_accepted(pos.offset(1, 1, 0));
        if has_malus(eu) && has_malus(e) && has_malus(u) {
            out.push(eu.unwrap());
        }
        let nu = self.fly_find_accepted(pos.offset(0, 1, -1));
        if has_malus(nu) && has_malus(n_dir) && has_malus(u) {
            out.push(nu.unwrap());
        }

        let sd = self.fly_find_accepted(pos.offset(0, -1, 1));
        if has_malus(sd) && has_malus(s) && has_malus(d) {
            out.push(sd.unwrap());
        }
        let wd = self.fly_find_accepted(pos.offset(-1, -1, 0));
        if has_malus(wd) && has_malus(w) && has_malus(d) {
            out.push(wd.unwrap());
        }
        let ed = self.fly_find_accepted(pos.offset(1, -1, 0));
        if has_malus(ed) && has_malus(e) && has_malus(d) {
            out.push(ed.unwrap());
        }
        let nd = self.fly_find_accepted(pos.offset(0, -1, -1));
        if has_malus(nd) && has_malus(n_dir) && has_malus(d) {
            out.push(nd.unwrap());
        }

        // 4 horizontal diagonals: NE, SE, NW, SW.
        let ne = self.fly_find_accepted(pos.offset(1, 0, -1));
        if has_malus(ne) && has_malus(n_dir) && has_malus(e) {
            out.push(ne.unwrap());
        }
        let se = self.fly_find_accepted(pos.offset(1, 0, 1));
        if has_malus(se) && has_malus(s) && has_malus(e) {
            out.push(se.unwrap());
        }
        let nw = self.fly_find_accepted(pos.offset(-1, 0, -1));
        if has_malus(nw) && has_malus(n_dir) && has_malus(w) {
            out.push(nw.unwrap());
        }
        let sw = self.fly_find_accepted(pos.offset(-1, 0, 1));
        if has_malus(sw) && has_malus(s) && has_malus(w) {
            out.push(sw.unwrap());
        }

        // 8 3D corner diagonals (all 6 intermediate edges/faces must be passable).
        if let Some(c) = self.fly_find_accepted(pos.offset(1, 1, -1))
            && has_malus(ne)
            && has_malus(n_dir)
            && has_malus(e)
            && has_malus(u)
            && has_malus(nu)
            && has_malus(eu)
        {
            out.push(c);
        }
        if let Some(c) = self.fly_find_accepted(pos.offset(1, 1, 1))
            && has_malus(se)
            && has_malus(s)
            && has_malus(e)
            && has_malus(u)
            && has_malus(su)
            && has_malus(eu)
        {
            out.push(c);
        }
        if let Some(c) = self.fly_find_accepted(pos.offset(-1, 1, -1))
            && has_malus(nw)
            && has_malus(n_dir)
            && has_malus(w)
            && has_malus(u)
            && has_malus(nu)
            && has_malus(wu)
        {
            out.push(c);
        }
        if let Some(c) = self.fly_find_accepted(pos.offset(-1, 1, 1))
            && has_malus(sw)
            && has_malus(s)
            && has_malus(w)
            && has_malus(u)
            && has_malus(su)
            && has_malus(wu)
        {
            out.push(c);
        }

        if let Some(c) = self.fly_find_accepted(pos.offset(1, -1, -1))
            && has_malus(ne)
            && has_malus(n_dir)
            && has_malus(e)
            && has_malus(d)
            && has_malus(nd)
            && has_malus(ed)
        {
            out.push(c);
        }
        if let Some(c) = self.fly_find_accepted(pos.offset(1, -1, 1))
            && has_malus(se)
            && has_malus(s)
            && has_malus(e)
            && has_malus(d)
            && has_malus(sd)
            && has_malus(ed)
        {
            out.push(c);
        }
        if let Some(c) = self.fly_find_accepted(pos.offset(-1, -1, -1))
            && has_malus(nw)
            && has_malus(n_dir)
            && has_malus(w)
            && has_malus(d)
            && has_malus(nd)
            && has_malus(wd)
        {
            out.push(c);
        }
        if let Some(c) = self.fly_find_accepted(pos.offset(-1, -1, 1))
            && has_malus(sw)
            && has_malus(s)
            && has_malus(w)
            && has_malus(d)
            && has_malus(sd)
            && has_malus(wd)
        {
            out.push(c);
        }
    }
}

/// Paper `GroundPathNavigation.findSurfacePosition`: rejects unloaded chunks, drops through
/// air to the highest solid below, and climbs out of solid blocks.
pub(super) fn find_surface_position(
    cache: &mut OwnedChunkReadCache,
    pos: BlockPos,
) -> Option<BlockPos> {
    if !cache.is_loaded(pos.chunk_pos()) {
        return None;
    }
    let shapes = BlockCollisionTable::global();
    let mut cur = pos;
    if cache.get_block(cur) == 0 {
        let mut down = cur.offset(0, -1, 0);
        for _ in 0..64 {
            if cache.get_block(down) != 0 {
                return Some(down.offset(0, 1, 0));
            }
            down = down.offset(0, -1, 0);
        }
        let mut up = cur.offset(0, 1, 0);
        for _ in 0..64 {
            if cache.get_block(up) != 0 {
                cur = up;
                break;
            }
            up = up.offset(0, 1, 0);
        }
    }
    if shapes.boxes(cache.get_block(cur)).is_empty() {
        return Some(cur);
    }
    let mut up = cur.offset(0, 1, 0);
    for _ in 0..32 {
        if shapes.boxes(cache.get_block(up)).is_empty() {
            return Some(up);
        }
        up = up.offset(0, 1, 0);
    }
    Some(up)
}

/// Paper `PathNavigation.trimPath` (cauldron bump) + `GroundPathNavigation.trimPath` (`avoidSun`).
pub(super) fn trim_path(
    cache: &mut OwnedChunkReadCache,
    cfg: &PathEvalConfig,
    path: &mut PaperPath,
) {
    // 1. Cauldron elevation (`PathNavigation.trimPath`).
    let len = path.nodes.len();
    for i in 0..len {
        let node = path.nodes[i].pos;
        if is_cauldron_state(cache.get_block(node)) {
            path.nodes[i].pos = node.offset(0, 1, 0);
            if i + 1 < len && node.y >= path.nodes[i + 1].pos.y {
                let next = path.nodes[i + 1].pos;
                path.nodes[i + 1].pos = BlockPos::new(next.x, node.y + 1, next.z);
            }
        }
    }
    // 2. Sunlight avoidance (`GroundPathNavigation.trimPath`).
    if cfg.avoid_sun && matches!(cfg.nav, NavigationKind::Ground | NavigationKind::Climber) {
        let mob_bp = BlockPos::new(
            cfg.mob_pos.x.floor() as i32,
            (cfg.mob_pos.y + 0.5).floor() as i32,
            cfg.mob_pos.z.floor() as i32,
        );
        if can_see_sky(cache, mob_bp) {
            return;
        }
        if let Some(sun_idx) = path.nodes.iter().position(|n| can_see_sky(cache, n.pos)) {
            path.nodes.truncate(sun_idx);
            if sun_idx < len {
                path.reached = false;
            }
        }
    }
}

/// Runs Paper's `PathNavigation.createPath` + `PathFinder.findPath` + `trimPath`.
pub(super) fn create_mob_path(
    cache: &mut OwnedChunkReadCache,
    cfg: PathEvalConfig,
    raw_target: BlockPos,
    scratch: &mut NavEvalScratch,
) -> Option<PaperPath> {
    if !cache.is_loaded(raw_target.chunk_pos()) {
        return None;
    }
    let target = match cfg.nav {
        NavigationKind::Ground | NavigationKind::Climber => {
            find_surface_position(cache, raw_target)?
        }
        NavigationKind::Amphibious => {
            if is_water_state(cache.get_block(raw_target)) {
                raw_target
            } else {
                find_surface_position(cache, raw_target).unwrap_or(raw_target)
            }
        }
        NavigationKind::Water | NavigationKind::Air => raw_target,
    };

    scratch.path_type_cache.clear();
    scratch.floor_cache.clear();

    let mob_bp = cfg.mob_pos.block_pos();
    let mob_start_on_rail = [mob_bp, mob_bp.offset(0, -1, 0)]
        .into_iter()
        .any(|p| raw_path_type(cache, p) == pt::RAIL);

    let mut ctx = EvalContext {
        cache,
        cfg,
        mob_start_on_rail,
        path_type_cache: &mut scratch.path_type_cache,
        floor_cache: &mut scratch.floor_cache,
    };
    let (start_pos, start_pt, start_malus) = ctx.start_node();
    let max_visited = cfg.max_visited_nodes();

    let mut path = paper_find_path(
        start_pos,
        start_pt,
        start_malus,
        &[target],
        cfg.max_path_length,
        cfg.reach_range,
        max_visited,
        &mut ctx,
        &mut scratch.paper_scratch,
        |eval, pos, cur_pt, cur_malus, out| match eval.cfg.nav {
            NavigationKind::Water => eval.expand_swim(pos, out),
            NavigationKind::Air => eval.expand_fly(pos, out),
            NavigationKind::Ground | NavigationKind::Amphibious | NavigationKind::Climber => {
                eval.expand_walk(pos, cur_pt, cur_malus, out)
            }
        },
    )?;
    trim_path(cache, &cfg, &mut path);
    Some(path)
}

/// Paper `PathNavigation.followThePath` waypoint advancement & corner-cutting check.
#[allow(clippy::too_many_arguments)]
pub(super) fn should_advance_waypoint(
    nav: NavigationKind,
    bb_width: f64,
    mob_pos: Vec3,
    current_node: BlockPos,
    current_path_type: u8,
    next_node: Option<BlockPos>,
) -> bool {
    let max_dist = if bb_width > 0.75 {
        bb_width * 0.5
    } else {
        0.75 - bb_width * 0.5
    };
    let max_vert = if nav == NavigationKind::Water {
        0.5
    } else {
        1.0
    };
    let current_center = Vec3::new(
        f64::from(current_node.x) + 0.5,
        f64::from(current_node.y),
        f64::from(current_node.z) + 0.5,
    );
    let close_enough = (mob_pos.x - current_center.x).abs() < max_dist
        && (mob_pos.z - current_center.z).abs() < max_dist
        && (mob_pos.y - current_center.y).abs() < max_vert;
    if close_enough {
        return true;
    }
    if !path_type::can_cut_corner(current_path_type) {
        return false;
    }
    let Some(next_bp) = next_node else {
        return false;
    };
    let next = Vec3::new(
        f64::from(next_bp.x) + 0.5,
        f64::from(next_bp.y),
        f64::from(next_bp.z) + 0.5,
    );
    if mob_pos.distance_squared(current_center) >= 4.0 {
        return false;
    }
    let to_cur = Vec3::new(
        current_center.x - mob_pos.x,
        current_center.y - mob_pos.y,
        current_center.z - mob_pos.z,
    );
    let to_next = Vec3::new(next.x - mob_pos.x, next.y - mob_pos.y, next.z - mob_pos.z);
    let to_cur_sq = to_cur.length_squared();
    let to_next_sq = to_next.length_squared();
    if to_next_sq >= to_cur_sq && to_cur_sq >= 0.5 {
        return false;
    }
    let dot = to_cur.x * to_next.x + to_cur.y * to_next.y + to_cur.z * to_next.z;
    dot < 0.0
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use super::*;
    use crate::core::{BlockStateTable, ChunkPos};
    use crate::world::{ChunkManager, SuperflatGenerator};

    async fn flat_cache(chunks: &[ChunkPos]) -> (Arc<ChunkManager>, OwnedChunkReadCache) {
        let mgr = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        for &cp in chunks {
            mgr.encode_chunk_cached(cp).await.unwrap();
        }
        let cache = OwnedChunkReadCache::new(Arc::clone(&mgr));
        (mgr, cache)
    }

    async fn set_block(mgr: &ChunkManager, pos: BlockPos, state: u32) {
        let handle = mgr.get_or_load_chunk(pos.chunk_pos()).await.unwrap();
        let (lx, _, lz) = pos.section_local();
        handle
            .write()
            .unwrap()
            .set_block(usize::from(lx), pos.y, usize::from(lz), state);
    }

    #[tokio::test]
    async fn terrain_replays_patched_paper() {
        use std::fmt::Write;
        let mut trace = String::new();
        let mut scratch = NavEvalScratch::default();
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        let water = GameRegistries::global()
            .block_state_id("minecraft:water")
            .unwrap();
        for (name, kind, y, wet) in [
            ("walk", MobKind::Zombie, -48, false),
            (
                "swim",
                MobKind::by_name("minecraft:cod").unwrap(),
                -47,
                true,
            ),
            ("amphibious", MobKind::Drowned, -47, true),
            ("fly", MobKind::Blaze, -46, false),
        ] {
            let (mgr, mut cache) = flat_cache(&[ChunkPos::ZERO]).await;
            if wet {
                for x in 2..=12 {
                    for z in 2..=10 {
                        for h in -48..=-45 {
                            set_block(&mgr, BlockPos::new(x, h, z), water).await;
                        }
                    }
                }
            }
            for h in -48..-43 {
                set_block(&mgr, BlockPos::new(6, h, 6), stone).await;
            }
            let cfg = PathEvalConfig::new(
                kind,
                Collider::for_mob(kind, false),
                Vec3::new(3.5, f64::from(y), 6.5),
                y == -48,
                wet,
                32.0,
                3,
                63,
                false,
                0,
            );
            let path =
                create_mob_path(&mut cache, cfg, BlockPos::new(10, y, 6), &mut scratch).unwrap();
            assert!(path.reached);
            trace.push_str(name);
            for n in path.nodes {
                write!(trace, " {},{},{}", n.pos.x, n.pos.y, n.pos.z).unwrap();
            }
            trace.push('\n');
        }
        assert_eq!(
            trace,
            include_str!("../../../tests/fixtures/ai/terrain.txt")
        );
    }

    #[tokio::test]
    async fn walk_evaluator_uses_diagonals_avoids_sticky_honey_jump_and_respects_unloaded_chunks() {
        let (mgr, mut cache) = flat_cache(&[ChunkPos::ZERO]).await;
        let mut scratch = NavEvalScratch::default();

        // 1. Open diagonal route from (2, -48, 2) to (6, -48, 6) takes 4 diagonal steps (5 nodes incl. start).
        let cfg = PathEvalConfig::new(
            MobKind::Zombie,
            Collider::for_mob(MobKind::Zombie, false),
            Vec3::new(2.5, -48.0, 2.5),
            true,
            false,
            35.0,
            3,
            63,
            false,
            0,
        );
        let diag = create_mob_path(&mut cache, cfg, BlockPos::new(6, -48, 6), &mut scratch)
            .expect("diagonal ground path");
        assert!(diag.reached);
        assert_eq!(diag.nodes.len(), 5, "4 diagonal steps: {:?}", diag.nodes);

        // 2. Standing on honey block disables jumpSize (cannot step onto 1-block ledge while on honey).
        let honey = GameRegistries::global()
            .block_state_id("minecraft:honey_block")
            .unwrap();
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        set_block(&mgr, BlockPos::new(2, -49, 10), honey).await;
        // Surround (2, -48, 10) on all 4 sides with a 1-block stone ring so the only way out is jumping up.
        for (dx, dz) in HORIZONTAL_DIRS {
            set_block(&mgr, BlockPos::new(2 + dx, -48, 10 + dz), stone).await;
        }
        cache = OwnedChunkReadCache::new(Arc::clone(&mgr));
        let honey_cfg = PathEvalConfig::new(
            MobKind::Zombie,
            Collider::for_mob(MobKind::Zombie, false),
            Vec3::new(2.5, -48.0, 10.5),
            true,
            false,
            16.0,
            3,
            63,
            false,
            0,
        );
        let honey_path = create_mob_path(
            &mut cache,
            honey_cfg,
            BlockPos::new(4, -48, 10),
            &mut scratch,
        )
        .unwrap();
        assert!(
            !honey_path.reached && honey_path.nodes.len() == 1,
            "STICKY_HONEY must set jumpSize=0: {:?}",
            honey_path.nodes
        );

        // 3. Target in unloaded chunk (1, 0) returns None without loading the chunk.
        let unloaded = create_mob_path(&mut cache, cfg, BlockPos::new(20, -48, 2), &mut scratch);
        assert!(unloaded.is_none());
        assert!(!mgr.is_loaded_sync(ChunkPos::new(1, 0)));
    }

    #[tokio::test]
    async fn ground_trim_path_bumps_cauldrons_and_truncates_sunlit_nodes_for_skeletons() {
        let (mgr, _) = flat_cache(&[ChunkPos::ZERO]).await;
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        let cauldron = GameRegistries::global()
            .block_state_id("minecraft:cauldron")
            .unwrap();
        // Roof over x=1..=4, z=8 at y=-45 -> skeleton at x=1 is shaded, x=5..=8 is sunlit.
        for x in 1..=4 {
            set_block(&mgr, BlockPos::new(x, -45, 8), stone).await;
        }
        let mut cache = OwnedChunkReadCache::new(Arc::clone(&mgr));
        let mut scratch = NavEvalScratch::default();
        let cfg = PathEvalConfig::new(
            MobKind::Skeleton,
            Collider::for_mob(MobKind::Skeleton, false),
            Vec3::new(1.5, -48.0, 8.5),
            true,
            false,
            16.0,
            3,
            63,
            true,
            0,
        );
        let trimmed = create_mob_path(&mut cache, cfg, BlockPos::new(7, -48, 8), &mut scratch)
            .expect("shaded prefix path");
        assert!(!trimmed.reached);
        assert!(
            trimmed.nodes.iter().all(|n| n.pos.x <= 4),
            "avoidSun must truncate before sunlit x=5: {:?}",
            trimmed.nodes
        );

        // Cauldron bump: PathNavigation.trimPath raises cauldron node y by +1.
        set_block(&mgr, BlockPos::new(3, -48, 4), cauldron).await;
        let mut cache = OwnedChunkReadCache::new(Arc::clone(&mgr));
        let mut synthetic = PaperPath {
            nodes: vec![
                crate::entity::PaperPathNode {
                    pos: BlockPos::new(2, -48, 4),
                    path_type: pt::WALKABLE,
                    cost_malus: 0.0,
                },
                crate::entity::PaperPathNode {
                    pos: BlockPos::new(3, -48, 4),
                    path_type: pt::WALKABLE,
                    cost_malus: 0.0,
                },
                crate::entity::PaperPathNode {
                    pos: BlockPos::new(4, -48, 4),
                    path_type: pt::WALKABLE,
                    cost_malus: 0.0,
                },
            ],
            target: BlockPos::new(4, -48, 4),
            reached: true,
            dist_to_target: 0.0,
        };
        let mut no_sun = cfg;
        no_sun.avoid_sun = false;
        trim_path(&mut cache, &no_sun, &mut synthetic);
        assert_eq!(synthetic.nodes[1].pos, BlockPos::new(3, -47, 4));
        assert_eq!(synthetic.nodes[2].pos, BlockPos::new(4, -47, 4));
    }

    #[tokio::test]
    async fn swim_amphibious_and_fly_evaluators_match_paper_media_and_corner_rules() {
        let (mgr, _) = flat_cache(&[ChunkPos::ZERO]).await;
        let water = GameRegistries::global()
            .block_state_id("minecraft:water")
            .unwrap();
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        // Water tank x=2..=10, z=2..=6, y=-48..-46.
        for x in 2..=10 {
            for z in 2..=6 {
                for y in -48..=-46 {
                    set_block(&mgr, BlockPos::new(x, y, z), water).await;
                }
            }
        }
        let mut cache = OwnedChunkReadCache::new(Arc::clone(&mgr));
        let mut scratch = NavEvalScratch::default();

        // 1. SwimNodeEvaluator: Cod stays strictly inside water, Dolphin can breach air above water.
        let cod = MobKind::by_name("minecraft:cod").unwrap();
        let cod_cfg = PathEvalConfig::new(
            cod,
            Collider::for_mob(cod, false),
            Vec3::new(3.5, -47.5, 4.5),
            false,
            true,
            16.0,
            3,
            63,
            false,
            0,
        );
        let cod_air =
            create_mob_path(&mut cache, cod_cfg, BlockPos::new(5, -45, 4), &mut scratch).unwrap();
        assert!(!cod_air.reached, "Cod cannot breach into air above water");
        assert!(cod_air.nodes.iter().all(|n| n.pos.y <= -46));

        let dolphin = MobKind::by_name("minecraft:dolphin").unwrap();
        let dolphin_cfg = PathEvalConfig::new(
            dolphin,
            Collider::for_mob(dolphin, false),
            Vec3::new(3.5, -47.5, 4.5),
            false,
            true,
            16.0,
            3,
            63,
            false,
            0,
        );
        let dolphin_breach = create_mob_path(
            &mut cache,
            dolphin_cfg,
            BlockPos::new(5, -45, 4),
            &mut scratch,
        )
        .unwrap();
        assert!(
            dolphin_breach.reached,
            "Dolphin SwimNodeEvaluator(allowBreaching=true) must reach air cell directly above water"
        );

        // 2. AmphibiousNodeEvaluator: Drowned transitions from water onto dry land at x=11.
        let drowned_cfg = PathEvalConfig::new(
            MobKind::Drowned,
            Collider::for_mob(MobKind::Drowned, false),
            Vec3::new(4.5, -48.0, 4.5),
            false,
            true,
            35.0,
            3,
            63,
            false,
            0,
        );
        let amp = create_mob_path(
            &mut cache,
            drowned_cfg,
            BlockPos::new(12, -48, 4),
            &mut scratch,
        )
        .unwrap();
        assert!(amp.reached, "Drowned must transition from water to land");
        assert!(amp.nodes.iter().any(|n| n.pos.x <= 10) && amp.nodes.last().unwrap().pos.x == 12);

        // 3. FlyNodeEvaluator: Bee routes around a solid wall without clipping corners.
        for y in -48..=-44 {
            for z in 9..=13 {
                set_block(&mgr, BlockPos::new(6, y, z), stone).await;
            }
        }
        cache = OwnedChunkReadCache::new(Arc::clone(&mgr));
        let bee = MobKind::by_name("minecraft:bee").unwrap();
        let bee_cfg = PathEvalConfig::new(
            bee,
            Collider::for_mob(bee, false),
            Vec3::new(4.5, -46.0, 11.5),
            false,
            false,
            16.0,
            3,
            63,
            false,
            0,
        );
        let fly =
            create_mob_path(&mut cache, bee_cfg, BlockPos::new(8, -46, 11), &mut scratch).unwrap();
        assert!(
            fly.reached,
            "Bee must navigate over or around solid wall: {fly:?}"
        );
        assert!(
            fly.nodes.iter().all(|n| !(n.pos.x == 6
                && (-48..=-44).contains(&n.pos.y)
                && (9..=13).contains(&n.pos.z))),
            "FlyNodeEvaluator must never enter solid wall blocks: {:?}",
            fly.nodes
        );

        // 4. Keep unused import warnings away while verifying door path type helper.
        let door = BlockStateTable::global()
            .state_id("minecraft:oak_door", &[("half".into(), "lower".into())])
            .unwrap();
        assert_eq!(
            BlockPathTypeTable::global().type_id(door),
            pt::DOOR_WOOD_CLOSED
        );
        let _unused: HashMap<BlockPos, u8> = HashMap::new();
    }
}
