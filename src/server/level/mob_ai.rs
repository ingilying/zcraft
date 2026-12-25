//! Multi-dimension mob spawning, 3D A* pathfinding, modular `GoalSelector` AI,
//! Creeper explosions, Skeleton ranged arrows, Enderman teleport, Piglin gold neutrality,
//! and undead daylight burning for `ServerLevel`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use uuid::Uuid;

use crate::api::DamageKind;
use crate::core::{
    Aabb, BlockPos, BlockStateTable, ChunkPos, GameRegistries, GameplayTables, Vec3,
};
use crate::entity::ai::{DoorVisit, PathScratch, find_path_with_context};
use crate::entity::ai::{GOAL_LOOK, GOAL_MOVE, GoalDefinition, MobGoal, goals_for_mob};
use crate::entity::{
    ActivationState, Ageable, CreeperState, EntityId, EntityIdentity, EntityKind, GameMode,
    GuardianState, HandEquipment, ItemStack, Leashable, LivingStats, MobCombatTarget, MobCore,
    MobKind, MobNavigation, PlayerState, ProjectileData, ProjectileKind, SkeletonRangedState,
    Tameable, Transform, build_mob_entity,
};
use crate::protocol::entity_data::{
    DATA_AGEABLE_BABY, DATA_CREEPER_SWELL_DIR, DATA_ENDERMAN_CREEPY, DATA_GUARDIAN_ATTACK_TARGET,
    DATA_MOB_FLAGS, DATA_SHARED_FLAGS, DATA_VILLAGER_DATA, DATA_ZOMBIE_VILLAGER_DATA,
    EntityDataValue, FLAG_ON_FIRE, encode_set_entity_data, encode_set_equipment,
};
use crate::protocol::packets::{
    encode_add_entity, encode_explode, encode_level_particles, encode_remove_entities,
    encode_section_blocks_update, ids,
};
use crate::world::path_type::kind as path_type;
use crate::world::{BlockCollisionTable, BlockPathTypeTable, DIM_OVERWORLD, effective_sky_light};

use super::world_sim::{OwnedChunkReadCache, OwnedDimChunkCache};
use super::{OutboundPacket, ServerLevel};

type MetadataBroadcast = (String, EntityId, Vec<(u8, EntityDataValue)>);

#[inline]
fn spatial_cell(pos: Vec3) -> (i32, i32) {
    ((pos.x.floor() as i32) >> 5, (pos.z.floor() as i32) >> 5)
}

fn player_wearing_gold_armor_data(player: &crate::entity::PlayerData) -> bool {
    let regs = GameRegistries::global();
    for slot in 5..=8 {
        let stack = player.inventory.get(slot);
        if !stack.is_empty()
            && let Some(name) = regs.items.get_key_by_id(stack.item_id)
            && name.to_string().starts_with("minecraft:golden_")
        {
            return true;
        }
    }
    false
}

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
fn is_burning_block(state: u32) -> bool {
    path_block(state) == PathBlock::Burning
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavigationKind {
    Ground,
    Water,
    Air,
    Amphibious,
    Climber,
}

fn navigation_kind(kind: MobKind) -> NavigationKind {
    match kind {
        MobKind::GlowSquid | MobKind::Guardian => NavigationKind::Water,
        MobKind::Bat | MobKind::Blaze | MobKind::Ghast | MobKind::Phantom => NavigationKind::Air,
        MobKind::Drowned => NavigationKind::Amphibious,
        MobKind::Spider => NavigationKind::Climber,
        _ => NavigationKind::Ground,
    }
}

fn can_open_wooden_door(kind: MobKind) -> bool {
    matches!(kind, MobKind::Villager | MobKind::Piglin)
}

/// `Mob.getMaxFallDistance` with the Creeper override, using the world's difficulty ID.
fn max_mob_fall_distance(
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

impl NavigationKind {
    fn neighbors(self, current: BlockPos, out: &mut Vec<BlockPos>) {
        match self {
            Self::Ground | Self::Climber => {
                for (dx, dz) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
                    for dy in [0, 1, -1, -2, -3] {
                        out.push(current.offset(dx, dy, dz));
                    }
                }
                if self == Self::Climber {
                    out.push(current.offset(0, -1, 0));
                    out.push(current.offset(0, 1, 0));
                }
            }
            Self::Water => {
                // SwimNodeEvaluator permits swimming in all three axes.
                for dx in -1..=1 {
                    for dy in -1..=1 {
                        for dz in -1..=1 {
                            if dx != 0 || dy != 0 || dz != 0 {
                                out.push(current.offset(dx, dy, dz));
                            }
                        }
                    }
                }
            }
            Self::Air => {
                // FlyNodeEvaluator explores diagonals as well as axis-aligned cells.
                for dx in -1..=1 {
                    for dy in -1..=1 {
                        for dz in -1..=1 {
                            if dx != 0 || dy != 0 || dz != 0 {
                                out.push(current.offset(dx, dy, dz));
                            }
                        }
                    }
                }
            }
            Self::Amphibious => {
                for (dx, dz) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
                    for dy in [0, 1, -1] {
                        out.push(current.offset(dx, dy, dz));
                    }
                }
                out.push(current.offset(0, -1, 0));
                out.push(current.offset(0, 1, 0));
            }
        }
    }
}

fn mob_node_center_cached(cache: &mut OwnedChunkReadCache, kind: MobKind, pos: BlockPos) -> Vec3 {
    let mut x = f64::from(pos.x) + 0.5;
    let mut z = f64::from(pos.z) + 0.5;
    if navigation_kind(kind) == NavigationKind::Climber {
        let (radius, _) = kind.dimensions();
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

fn mob_body_clear_at_cached(cache: &mut OwnedChunkReadCache, kind: MobKind, center: Vec3) -> bool {
    let (radius, height) = kind.dimensions();
    let body = Aabb::new(
        center.x - radius,
        center.y,
        center.z - radius,
        center.x + radius,
        center.y + height,
        center.z + radius,
    );
    let shapes = BlockCollisionTable::global();
    for x in body.min_x.floor() as i32..=(body.max_x - 0.001).floor() as i32 {
        for z in body.min_z.floor() as i32..=(body.max_z - 0.001).floor() as i32 {
            if !cache.is_loaded(BlockPos::new(x, center.y.floor() as i32, z).chunk_pos()) {
                return false;
            }
            for y in body.min_y.floor() as i32..=(body.max_y - 0.001).floor() as i32 {
                let block = BlockPos::new(x, y, z);
                let state = cache.get_block(block);
                if shapes.intersects(state, block, &body) || is_hazard_block(state) {
                    return false;
                }
            }
        }
    }
    true
}

/// Height of the highest supporting surface directly below this ground node.
fn mob_node_y_cached(cache: &mut OwnedChunkReadCache, kind: MobKind, pos: BlockPos) -> Option<f64> {
    let nav = navigation_kind(kind);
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
    let (half_width, _) = kind.dimensions();
    let x = f64::from(pos.x) + 0.5;
    let z = f64::from(pos.z) + 0.5;
    let mut support: Option<f64> = None;
    let blocks = BlockCollisionTable::global();
    for bx in (x - half_width).floor() as i32..=(x + half_width).floor() as i32 {
        for bz in (z - half_width).floor() as i32..=(z + half_width).floor() as i32 {
            let below = BlockPos::new(bx, pos.y - 1, bz);
            let state = cache.get_block(below);
            if is_hazard_block(state) {
                continue;
            }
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
    }
    support
}

#[inline]
fn mob_node_y_memoized(
    cache: &mut OwnedChunkReadCache,
    kind: MobKind,
    pos: BlockPos,
    heights: &mut HashMap<BlockPos, Option<f64>>,
) -> Option<f64> {
    if let Some(&cached) = heights.get(&pos) {
        return cached;
    }
    let y = mob_node_y_cached(cache, kind, pos);
    heights.insert(pos, y);
    y
}

fn mob_ground_edge_clear_cached(
    cache: &mut OwnedChunkReadCache,
    kind: MobKind,
    from: BlockPos,
    to: BlockPos,
    max_fall: i32,
    heights: &mut HashMap<BlockPos, Option<f64>>,
) -> bool {
    let Some(from_y) = mob_node_y_memoized(cache, kind, from, heights) else {
        return false;
    };
    let Some(to_y) = mob_node_y_memoized(cache, kind, to, heights) else {
        return false;
    };
    let rise = to_y - from_y;
    if rise > 1.125 || rise < -f64::from(max_fall) {
        return false;
    }
    if rise < -1.0 {
        for y in (to.y + 1)..=from.y {
            let mut center = mob_node_center_cached(cache, kind, BlockPos::new(to.x, y, to.z));
            center.y = f64::from(y);
            if !mob_body_clear_at_cached(cache, kind, center) {
                return false;
            }
        }
    }
    true
}

fn mob_transition_clear_cached(
    cache: &mut OwnedChunkReadCache,
    kind: MobKind,
    from: BlockPos,
    to: BlockPos,
    heights: &mut HashMap<BlockPos, Option<f64>>,
) -> bool {
    let Some(from_y) = mob_node_y_memoized(cache, kind, from, heights) else {
        return false;
    };
    let Some(to_y) = mob_node_y_memoized(cache, kind, to, heights) else {
        return false;
    };
    for fraction in [0.25, 0.5, 0.75] {
        let center = Vec3::new(
            f64::from(from.x) + 0.5 + f64::from(to.x - from.x) * fraction,
            from_y + (to_y - from_y) * fraction,
            f64::from(from.z) + 0.5 + f64::from(to.z - from.z) * fraction,
        );
        if !mob_body_clear_at_cached(cache, kind, center) {
            return false;
        }
    }
    true
}

/// Checks the mob's actual bounding box against every intersecting Paper collision shape,
/// returning `Some(feet_state)` when passable so callers avoid re-reading `pos`.
fn mob_can_occupy_feet_cached(
    cache: &mut OwnedChunkReadCache,
    kind: MobKind,
    pos: BlockPos,
    heights: Option<&mut HashMap<BlockPos, Option<f64>>>,
) -> Option<u32> {
    let (half_width, height) = kind.dimensions();
    let feet = cache.get_block(pos);
    let nav = match navigation_kind(kind) {
        NavigationKind::Amphibious if path_block(feet) == PathBlock::Water => NavigationKind::Water,
        NavigationKind::Amphibious => NavigationKind::Ground,
        other => other,
    };
    let feet_y = match heights {
        Some(h) => mob_node_y_memoized(cache, kind, pos, h)?,
        None => mob_node_y_cached(cache, kind, pos)?,
    };
    let path_types = BlockPathTypeTable::global();
    if matches!(nav, NavigationKind::Ground | NavigationKind::Climber) {
        let pt = path_types.type_id(feet);
        if matches!(
            pt,
            path_type::BLOCKED
                | path_type::FENCE
                | path_type::POWDER_SNOW
                | path_type::LAVA
                | path_type::DAMAGING
                | path_type::DOOR_IRON_CLOSED
                | path_type::LEAVES
        ) || (pt == path_type::DOOR_WOOD_CLOSED && !can_open_wooden_door(kind))
        {
            return None;
        }
    }
    let center = mob_node_center_cached(cache, kind, pos);
    let cx = center.x;
    let cz = center.z;
    let body = Aabb::new(
        cx - half_width,
        feet_y,
        cz - half_width,
        cx + half_width,
        feet_y + height,
        cz + half_width,
    );
    let shapes = BlockCollisionTable::global();
    let min_x = body.min_x.floor() as i32;
    let max_x = (body.max_x - 0.001).floor() as i32;
    let min_z = body.min_z.floor() as i32;
    let max_z = (body.max_z - 0.001).floor() as i32;
    let min_y = body.min_y.floor() as i32;
    let max_y = (body.max_y - 0.001).floor() as i32;
    let opens_wood_door = can_open_wooden_door(kind);
    for x in min_x..=max_x {
        for z in min_z..=max_z {
            if !cache.is_loaded(BlockPos::new(x, pos.y, z).chunk_pos()) {
                return None;
            }
            for y in min_y..=max_y {
                let block = BlockPos::new(x, y, z);
                let state = if block == pos {
                    feet
                } else {
                    cache.get_block(block)
                };
                let passable_door =
                    opens_wood_door && path_types.type_id(state) == path_type::DOOR_WOOD_CLOSED;
                if (!passable_door && shapes.intersects(state, block, &body))
                    || is_hazard_block(state)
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

/// Integer form of the relevant Paper `PathType` malus values.
fn mob_path_cost_cached(
    cache: &mut OwnedChunkReadCache,
    kind: MobKind,
    pos: BlockPos,
    on_rail: bool,
    heights: &mut HashMap<BlockPos, Option<f64>>,
) -> Option<i32> {
    let feet = mob_can_occupy_feet_cached(cache, kind, pos, Some(heights))?;
    if BlockPathTypeTable::global().type_id(feet) == path_type::RAIL && !on_rail {
        return None;
    }
    if navigation_kind(kind) == NavigationKind::Air {
        return Some(1);
    }
    let in_water = path_block(feet) == PathBlock::Water;
    let swims = matches!(
        navigation_kind(kind),
        NavigationKind::Water | NavigationKind::Amphibious
    );
    let mut malus = if in_water && !swims { 8 } else { 0 };
    let ground = cache.get_block(pos.offset(0, -1, 0));
    if is_burning_block(feet) || is_burning_block(ground) {
        malus = malus.max(16);
    }
    if path_block(ground) == PathBlock::Honey {
        malus = malus.max(8);
    }
    if !swims {
        for neighbor in [
            pos.offset(1, 0, 0),
            pos.offset(-1, 0, 0),
            pos.offset(0, 0, 1),
            pos.offset(0, 0, -1),
        ] {
            let state = cache.get_block(neighbor);
            if matches!(
                path_block(state),
                PathBlock::Hazard | PathBlock::Burning | PathBlock::Water
            ) {
                malus = malus.max(8);
            }
        }
    }
    Some(1 + malus)
}

fn mob_has_line_of_sight_cached(cache: &mut OwnedChunkReadCache, from: Vec3, to: Vec3) -> bool {
    let delta = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
    let steps = (delta.x.hypot(delta.z).hypot(delta.y) * 4.0).ceil() as u32;
    let shapes = BlockCollisionTable::global();
    let mut last_block = None;
    for step in 1..steps {
        let t = f64::from(step) / f64::from(steps);
        let p = Vec3::new(
            from.x + delta.x * t,
            from.y + delta.y * t,
            from.z + delta.z * t,
        );
        let block = p.block_pos();
        if last_block != Some(block) {
            last_block = Some(block);
            if shapes.ray_intersects(cache.get_block(block), block, from, to) {
                return false;
            }
        }
    }
    true
}

struct PathSearchCtx<'a> {
    cache: &'a mut OwnedChunkReadCache,
    cost_cache: &'a mut HashMap<BlockPos, Option<i32>>,
    heights: &'a mut HashMap<BlockPos, Option<f64>>,
}

impl ServerLevel {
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

    /// Spawns a mob in `dim_id` and broadcasts `AddEntity` (+ initial metadata) to dimension players.
    pub fn spawn_mob_in(
        &mut self,
        dim_id: &str,
        mob_kind: MobKind,
        position: Vec3,
    ) -> Option<EntityId> {
        if !self.can_spawn_at(dim_id, position) {
            return None;
        }
        let id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
        let uuid = Uuid::new_v4();
        let mut entity_type_id = 0u32;
        self.entities.with_spawn_builder(id, uuid, |builder| {
            entity_type_id =
                build_mob_entity(builder, id, uuid, dim_id.to_owned(), mob_kind, position);
        });
        let add_pkt = OutboundPacket::new(
            ids::PLAY_CB_ADD_ENTITY,
            encode_add_entity(id, uuid, entity_type_id as i32, position, 0.0, 0.0),
        );
        self.broadcast_in_dimension(dim_id, add_pkt);
        if let Some(main_hand) = self
            .entities
            .get_comp::<HandEquipment>(id)
            .map(|h| h.main_hand.clone())
            && !main_hand.is_empty()
        {
            self.broadcast_in_dimension(
                dim_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_EQUIPMENT,
                    encode_set_equipment(id, &[(0, main_hand)]),
                ),
            );
        }
        if matches!(mob_kind, MobKind::Villager | MobKind::ZombieVillager)
            && let Ok(meta) = encode_set_entity_data(
                id,
                &[(
                    if mob_kind == MobKind::Villager {
                        DATA_VILLAGER_DATA
                    } else {
                        DATA_ZOMBIE_VILLAGER_DATA
                    },
                    EntityDataValue::VillagerData {
                        villager_type: 2, // plains
                        profession: 0,
                        level: 1,
                    },
                )],
            )
        {
            self.broadcast_in_dimension(
                dim_id,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, meta),
            );
        }
        Some(id)
    }

    /// Equips a mob and immediately switches a skeleton between bow and melee behavior.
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
                        r.bow_draw_ticks = 0;
                        r.bow_see_ticks = 0;
                        r.bow_strafe_ticks = 0;
                        r.ranged_cooldown = 0;
                    }
                    nav.repath_cooldown = 0;
                    (ident.dimension.clone(), false, false)
                } else {
                    if let Some(r) = ranged {
                        r.bow_draw_ticks = 0;
                        r.bow_see_ticks = 0;
                        r.bow_strafe_ticks = 0;
                        r.ranged_cooldown = 0;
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
        if needs_insert {
            self.entities.insert_one(
                id,
                HandEquipment {
                    main_hand: stack.clone(),
                    off_hand: ItemStack::empty(),
                },
            );
        }
        self.broadcast_in_dimension(
            &dim,
            OutboundPacket::new(
                ids::PLAY_CB_SET_EQUIPMENT,
                encode_set_equipment(id, &[(0, stack)]),
            ),
        );
        true
    }

    /// Returns whether `player_id` is holding an item that tempts `mob_kind`.
    fn player_holds_tempt_item(&self, player_id: EntityId, mob_kind: MobKind) -> bool {
        self.with_player(player_id, |player| {
            let held = player.inventory.held_item();
            if held.is_empty() {
                return false;
            }
            let Some(name) = GameRegistries::global().items.get_key_by_id(held.item_id) else {
                return false;
            };
            match mob_kind {
                MobKind::Cow | MobKind::Sheep => name.to_string() == "minecraft:wheat",
                MobKind::Pig => matches!(
                    name.to_string().as_str(),
                    "minecraft:carrot" | "minecraft:potato" | "minecraft:beetroot"
                ),
                MobKind::Chicken => matches!(
                    name.to_string().as_str(),
                    "minecraft:wheat_seeds"
                        | "minecraft:melon_seeds"
                        | "minecraft:pumpkin_seeds"
                        | "minecraft:beetroot_seeds"
                ),
                _ => false,
            }
        })
        .unwrap_or(false)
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

        // Distance-attenuated explosion damage to living entities within 2 * radius
        let blast_range = f64::from(radius * 2.0);
        let targets: Vec<(EntityId, f32)> = self
            .entities
            .query::<(&EntityIdentity, &Transform, &LivingStats)>()
            .iter()
            .filter(|(ident, _, living)| {
                ident.dimension == dim_id && Some(ident.id) != source_id && !living.dead
            })
            .filter_map(|(ident, tf, _)| {
                let dist = tf.position.distance_squared(center).sqrt();
                if dist > blast_range {
                    return None;
                }
                let impact = (1.0 - dist / blast_range).max(0.0);
                let dmg = ((impact * impact + impact) * 7.0 * f64::from(radius) + 1.0) as f32;
                Some((ident.id, dmg))
            })
            .collect();

        for (tid, dmg) in targets {
            self.hurt(tid, source_id, DamageKind::Generic, dmg);
        }

        // Broadcast MC 26.3 `ClientboundExplodePacket` (`id = 36`)
        let explosion_particle = GameplayTables::global()
            .particle_type_id("minecraft:explosion_emitter")
            .unwrap_or(29) as i32;
        let explode_body = encode_explode(
            center,
            radius,
            total_destroyed as i32,
            Some(Vec3::new(0.0, 0.4, 0.0)),
            explosion_particle,
            "minecraft:entity.generic.explode",
            true,
        );
        self.broadcast_in_dimension(
            dim_id,
            OutboundPacket::new(ids::PLAY_CB_EXPLODE, explode_body),
        );
        total_destroyed
    }

    /// Ticks multi-dimension modular mob AI (`GoalSelector`), 3D pathfinding, daylight burning,
    /// Creeper swell/explosion, Skeleton arrows, Enderman teleport, and Piglin gold neutrality.
    pub(super) async fn tick_mobs(&mut self) {
        let mut survival_players: Vec<(EntityId, String, Vec3, bool)> = Vec::new();
        let mut survival_grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        // Living non-spectator players (including Creative) for Tempt/Panic goals.
        let mut visible_players: Vec<(EntityId, String, Vec3)> = Vec::new();
        let mut visible_grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();

        for (ident, tf, living, player) in self
            .entities
            .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
            .iter()
        {
            if living.dead || player.game_mode == GameMode::Spectator {
                continue;
            }
            let cell = spatial_cell(tf.position);
            let vis_idx = visible_players.len();
            visible_players.push((ident.id, ident.dimension.clone(), tf.position));
            visible_grid.entry(cell).or_default().push(vis_idx);

            if matches!(player.game_mode, GameMode::Survival | GameMode::Adventure) {
                let surv_idx = survival_players.len();
                survival_players.push((
                    ident.id,
                    ident.dimension.clone(),
                    tf.position,
                    player_wearing_gold_armor_data(player),
                ));
                survival_grid.entry(cell).or_default().push(surv_idx);
            }
        }

        // Species and entity handles are stable until deferred effects run. Spatial 32x32-block
        // cells (searched over 3x3 = >=32 blocks) cover the 16-block target range even after
        // intra-tick strolls while querying live transforms and preserving query-order ties.
        let mut active_mobs: Vec<(EntityId, hecs::Entity)> = Vec::new();
        let mut villagers_grid: HashMap<(i32, i32), Vec<(usize, hecs::Entity)>> = HashMap::new();
        let mut golems_grid: HashMap<(i32, i32), Vec<(usize, hecs::Entity)>> = HashMap::new();
        let mut piglins_grid: HashMap<(i32, i32), Vec<(usize, hecs::Entity)>> = HashMap::new();
        let mut has_active_golem = false;
        for (seq, (handle, ident, tf, act, living, core)) in self
            .entities
            .query::<(
                hecs::Entity,
                &EntityIdentity,
                &Transform,
                &ActivationState,
                &LivingStats,
                &MobCore,
            )>()
            .iter()
            .enumerate()
        {
            if ident.kind == EntityKind::Mob && act.active {
                active_mobs.push((ident.id, handle));
                if core.mob_kind == MobKind::IronGolem {
                    has_active_golem = true;
                }
            }
            if !living.dead {
                match core.mob_kind {
                    MobKind::Villager => {
                        villagers_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    MobKind::IronGolem => {
                        golems_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    MobKind::Piglin => {
                        piglins_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    _ => {}
                }
            }
        }
        let hostile_grid: HashMap<(i32, i32), Vec<(usize, hecs::Entity)>> = if has_active_golem {
            let mut grid: HashMap<(i32, i32), Vec<(usize, hecs::Entity)>> = HashMap::new();
            for (seq, (handle, tf, living, core)) in self
                .entities
                .query::<(hecs::Entity, &Transform, &LivingStats, &MobCore)>()
                .iter()
                .enumerate()
            {
                if !living.dead
                    && core.mob_kind.is_hostile()
                    && !matches!(core.mob_kind, MobKind::Creeper | MobKind::Ghast)
                {
                    grid.entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle));
                }
            }
            grid
        } else {
            HashMap::new()
        };

        self.profile
            .count(crate::server::level::TickPhase::MobAi, active_mobs.len());

        let mut melee_attacks = Vec::new();
        let mut beam_attacks = Vec::new();
        let mut explosions: Vec<(String, EntityId, Vec3, f32)> = Vec::new();
        let mut ranged_shots: Vec<(String, EntityId, Vec3, Vec3, ProjectileKind)> = Vec::new();
        let mut fire_damage: Vec<EntityId> = Vec::new();
        let mut fall_damage: Vec<(EntityId, f32)> = Vec::new();
        let mut metadata_broadcasts: Vec<MetadataBroadcast> = Vec::new();
        let mut particle_broadcasts: Vec<(String, Vec3)> = Vec::new();

        let is_daytime = (0..12_500).contains(&self.day_time.rem_euclid(24_000));

        let mut dim_cache = OwnedDimChunkCache::new(&self.dimensions, &self.chunks);
        let mut cost_cache = HashMap::new();
        let mut heights = HashMap::new();
        let mut path_scratch = PathScratch::default();

        for (mob_id, mob_handle) in active_mobs {
            let (
                mob_kind,
                dim_id,
                mob_pos,
                needs_repath,
                was_burning,
                has_opened_doors,
                hurt_by_target,
                angry_ticks,
                is_sitting,
                owner_uuid,
                leashed_to,
                holds_bow,
                panic_ticks,
                stroll_ready,
                active_waypoint,
            ) = {
                let Some((ident, tf, core, nav, combat, age, ranged, tame, leash, hand)) =
                    self.entities.query_handle_mut::<(
                        &EntityIdentity,
                        &Transform,
                        &mut MobCore,
                        &mut MobNavigation,
                        &mut MobCombatTarget,
                        Option<&mut Ageable>,
                        Option<&mut SkeletonRangedState>,
                        Option<&Tameable>,
                        Option<&Leashable>,
                        Option<&HandEquipment>,
                    )>(mob_handle)
                else {
                    continue;
                };
                nav.repath_cooldown = nav.repath_cooldown.saturating_sub(1);
                core.attack_cooldown = core.attack_cooldown.saturating_sub(1);
                if let Some(ranged) = ranged {
                    ranged.ranged_cooldown = ranged.ranged_cooldown.saturating_sub(1);
                }
                combat.angry_ticks = combat.angry_ticks.saturating_sub(1);
                combat.hurt_by_ticks = combat.hurt_by_ticks.saturating_sub(1);
                if combat.hurt_by_ticks == 0 {
                    combat.hurt_by_target = None;
                }
                let panic_ticks = if let Some(age) = age {
                    age.panic_ticks = age.panic_ticks.saturating_sub(1);
                    age.love_ticks = age.love_ticks.saturating_sub(1);
                    age.panic_ticks
                } else {
                    0
                };
                core.stroll_cooldown = core.stroll_cooldown.saturating_sub(1);
                let burning = core.fire_ticks > 0;
                if core.fire_ticks > 0 {
                    core.fire_ticks = core.fire_ticks.saturating_sub(1);
                }
                (
                    core.mob_kind,
                    ident.dimension.clone(),
                    tf.position,
                    nav.repath_cooldown == 0 || nav.path_index >= nav.path.len(),
                    burning,
                    !nav.opened_doors.is_empty(),
                    (combat.hurt_by_ticks > 0)
                        .then_some(combat.hurt_by_target)
                        .flatten(),
                    combat.angry_ticks,
                    tame.is_some_and(|t| t.sitting),
                    tame.and_then(|t| t.owner_uuid),
                    leash.and_then(|l| l.leashed_to),
                    hand.is_some_and(|h| h.holds_bow()),
                    panic_ticks,
                    core.stroll_cooldown == 0,
                    nav.path.get(nav.path_index).copied(),
                )
            };
            if has_opened_doors {
                self.close_passed_mob_doors(&dim_id, mob_id, mob_kind, mob_pos)
                    .await;
            }

            // 1. Undead daylight burning (Zombie / Skeleton in Overworld open sky during daytime)
            if mob_kind.burns_in_daylight() && dim_id == DIM_OVERWORLD && is_daytime {
                let bp = mob_pos.block_pos();
                let sky_light = dim_cache.get_sky_light_if_dim(&dim_id, bp);
                if sky_light == 15 {
                    if let Some(core) = self.entities.query_handle_mut::<&mut MobCore>(mob_handle) {
                        core.fire_ticks = 160;
                    }
                    if !was_burning {
                        metadata_broadcasts.push((
                            dim_id.clone(),
                            mob_id,
                            vec![(DATA_SHARED_FLAGS, EntityDataValue::Byte(FLAG_ON_FIRE))],
                        ));
                    }
                    if (self.current_tick + mob_id as u64).is_multiple_of(20) {
                        fire_damage.push(mob_id);
                    }
                }
            }

            let goals = goals_for_mob(mob_kind);

            // Enderman water-avoidance teleport (triggers in water even when idle/not aggroed)
            if mob_kind == MobKind::Enderman {
                let feet_state = dim_cache.for_dim(&dim_id).get_block(mob_pos.block_pos());
                if path_block(feet_state) == PathBlock::Water {
                    let tp = Vec3::new(mob_pos.x + 8.0, mob_pos.y + 1.0, mob_pos.z + 8.0);
                    self.entities.set_transform(mob_id, tp, None, None, true);
                    particle_broadcasts.push((dim_id.clone(), tp));
                    continue;
                }
            }

            // Gravity for non-flying mobs
            let nav_kind = navigation_kind(mob_kind);
            if nav_kind == NavigationKind::Ground
                || (mob_kind == MobKind::Drowned
                    && path_block(dim_cache.for_dim(&dim_id).get_block(mob_pos.block_pos()))
                        != PathBlock::Water)
            {
                let below_bp = BlockPos::new(
                    mob_pos.x.floor() as i32,
                    (mob_pos.y - 0.1).floor() as i32,
                    mob_pos.z.floor() as i32,
                );
                let below_state = dim_cache.for_dim(&dim_id).get_block(below_bp);
                if !crate::world::BlockLightTable::global().has_collision(below_state) {
                    let fallen = Vec3::new(mob_pos.x, mob_pos.y - 0.4, mob_pos.z);
                    if let Some(tf) = self.entities.query_handle_mut::<&mut Transform>(mob_handle) {
                        tf.set_transform(fallen, None, None, false);
                    }
                }
            }

            let spider_dark = if mob_kind == MobKind::Spider {
                let sky = self.get_sky_light_in(&dim_id, mob_pos.block_pos()).await;
                effective_sky_light(sky, self.day_time) < 8
            } else {
                false
            };

            let (cell_x, cell_z) = spatial_cell(mob_pos);

            // Nearest survival/adventure player in the SAME dimension within 16 blocks
            let mut nearest =
                if !survival_grid.is_empty() && (mob_kind != MobKind::Spider || spider_dark) {
                    let mut best: Option<(f64, usize, EntityId, Vec3, bool)> = None;
                    for nx in (cell_x - 1)..=(cell_x + 1) {
                        for nz in (cell_z - 1)..=(cell_z + 1) {
                            let Some(bucket) = survival_grid.get(&(nx, nz)) else {
                                continue;
                            };
                            for &idx in bucket {
                                let (pid, ref pdim, ppos, gold) = survival_players[idx];
                                if *pdim != dim_id {
                                    continue;
                                }
                                let d2 = ppos.distance_squared(mob_pos);
                                if d2 <= 256.0
                                    && best.is_none_or(|(bd, bi, _, _, _)| {
                                        d2.total_cmp(&bd).then_with(|| idx.cmp(&bi)).is_lt()
                                    })
                                {
                                    best = Some((d2, idx, pid, ppos, gold));
                                }
                            }
                        }
                    }
                    best.map(|(_, _, pid, ppos, gold)| (pid, ppos, gold))
                } else {
                    None
                };

            // Iron golems defend against nearby monsters, excluding creepers.
            if mob_kind == MobKind::IronGolem {
                let mut best: Option<(f64, usize, EntityId, Vec3)> = None;
                for nx in (cell_x - 1)..=(cell_x + 1) {
                    for nz in (cell_z - 1)..=(cell_z + 1) {
                        let Some(bucket) = hostile_grid.get(&(nx, nz)) else {
                            continue;
                        };
                        for &(seq, handle) in bucket {
                            let mut q = self
                                .entities
                                .query_handle::<(&EntityIdentity, &Transform, &LivingStats)>(
                                    handle,
                                );
                            let Ok((ident, tf, living)) = q.get() else {
                                continue;
                            };
                            if ident.id == mob_id || ident.dimension != dim_id || living.dead {
                                continue;
                            }
                            let d2 = tf.position.distance_squared(mob_pos);
                            if d2 <= 256.0
                                && best.is_none_or(|(bd, bs, _, _)| {
                                    d2.total_cmp(&bd).then_with(|| seq.cmp(&bs)).is_lt()
                                })
                            {
                                best = Some((d2, seq, ident.id, tf.position));
                            }
                        }
                    }
                }
                nearest = best.map(|(_, _, id, pos)| (id, pos, false));
            }

            // Paper target selectors prefer players, then species-specific living targets.
            if mob_kind == MobKind::Drowned && is_daytime {
                nearest = nearest.filter(|(_, target_pos, _)| {
                    path_block(dim_cache.for_dim(&dim_id).get_block(target_pos.block_pos()))
                        == PathBlock::Water
                });
            }
            if nearest.is_none() {
                let target_kinds: &[MobKind] = match mob_kind {
                    MobKind::Zombie | MobKind::ZombieVillager | MobKind::Drowned => {
                        &[MobKind::Villager, MobKind::IronGolem]
                    }
                    MobKind::Skeleton => &[MobKind::IronGolem],
                    MobKind::WitherSkeleton => &[MobKind::IronGolem, MobKind::Piglin],
                    MobKind::Spider if spider_dark => &[MobKind::IronGolem],
                    _ => &[],
                };
                for &target_kind in target_kinds {
                    let grid = match target_kind {
                        MobKind::Villager => &villagers_grid,
                        MobKind::IronGolem => &golems_grid,
                        MobKind::Piglin => &piglins_grid,
                        _ => continue,
                    };
                    if grid.is_empty() {
                        continue;
                    }
                    let mut best: Option<(f64, usize, EntityId, Vec3)> = None;
                    for nx in (cell_x - 1)..=(cell_x + 1) {
                        for nz in (cell_z - 1)..=(cell_z + 1) {
                            let Some(bucket) = grid.get(&(nx, nz)) else {
                                continue;
                            };
                            for &(seq, handle) in bucket {
                                let mut q = self.entities.query_handle::<(
                                    &EntityIdentity,
                                    &Transform,
                                    &LivingStats,
                                )>(handle);
                                let Ok((ident, tf, living)) = q.get() else {
                                    continue;
                                };
                                if ident.id == mob_id || ident.dimension != dim_id || living.dead {
                                    continue;
                                }
                                let d2 = tf.position.distance_squared(mob_pos);
                                if d2 > 256.0 {
                                    continue;
                                }
                                if mob_kind == MobKind::Drowned
                                    && is_daytime
                                    && path_block(
                                        dim_cache
                                            .for_dim(&dim_id)
                                            .get_block(tf.position.block_pos()),
                                    ) != PathBlock::Water
                                {
                                    continue;
                                }
                                if best.is_none_or(|(bd, bs, _, _)| {
                                    d2.total_cmp(&bd).then_with(|| seq.cmp(&bs)).is_lt()
                                }) {
                                    best = Some((d2, seq, ident.id, tf.position));
                                }
                            }
                        }
                    }
                    if let Some((_, _, id, pos)) = best {
                        nearest = Some((id, pos, false));
                        break;
                    }
                }
            }
            if mob_kind == MobKind::Spider && !spider_dark {
                let previous = self.mob_target(mob_id).flatten();
                let abandon =
                    crate::world::noise::coord_hash(self.current_tick as i64, mob_id, 3, 7)
                        .is_multiple_of(100);
                if abandon {
                    if let Some((nav, combat)) = self
                        .entities
                        .query_handle_mut::<(&mut MobNavigation, &mut MobCombatTarget)>(mob_handle)
                    {
                        combat.target_entity = None;
                        nav.path.clear();
                        nav.path_index = 0;
                    }
                } else if let Some((target_id, target_pos)) = previous.and_then(|id| {
                    self.entities
                        .query_one::<(
                            &EntityIdentity,
                            &Transform,
                            &LivingStats,
                            Option<&PlayerState>,
                        )>(id)
                        .get()
                        .ok()
                        .filter(|(ident, _, living, player)| {
                            ident.dimension == dim_id
                                && !living.dead
                                && player.is_none_or(|player| {
                                    matches!(
                                        player.game_mode,
                                        GameMode::Survival | GameMode::Adventure
                                    )
                                })
                        })
                        .map(|(ident, tf, _, _)| (ident.id, tf.position))
                }) {
                    nearest = Some((target_id, target_pos, false));
                }
            }
            if matches!(
                mob_kind,
                MobKind::Zombie
                    | MobKind::ZombieVillager
                    | MobKind::Drowned
                    | MobKind::Skeleton
                    | MobKind::WitherSkeleton
                    | MobKind::Spider
            ) && let Some((attacker_id, attacker_pos)) = hurt_by_target.and_then(|attacker_id| {
                self.entities
                    .query_one::<(&EntityIdentity, &Transform, &LivingStats)>(attacker_id)
                    .get()
                    .ok()
                    .filter(|(ident, tf, living)| {
                        ident.dimension == dim_id
                            && !living.dead
                            && (mob_kind != MobKind::Drowned
                                || !is_daytime
                                || path_block(
                                    dim_cache
                                        .for_dim(&dim_id)
                                        .get_block(tf.position.block_pos()),
                                ) == PathBlock::Water)
                    })
                    .map(|(ident, tf, _)| (ident.id, tf.position))
            }) {
                nearest = Some((attacker_id, attacker_pos, false));
            }
            if mob_kind == MobKind::Spider
                && let Some((nav, combat)) = self
                    .entities
                    .query_handle_mut::<(&mut MobNavigation, &mut MobCombatTarget)>(mob_handle)
            {
                let target = nearest.map(|(id, _, _)| id);
                if combat.target_entity != target {
                    combat.target_entity = target;
                    nav.path.clear();
                    nav.path_index = 0;
                    nav.repath_cooldown = 0;
                }
            }

            // Target rules are evaluated before the goal selector chooses a control owner.
            let should_aggro = match mob_kind {
                MobKind::Pig
                | MobKind::Cow
                | MobKind::Sheep
                | MobKind::Chicken
                | MobKind::Bat
                | MobKind::GlowSquid
                | MobKind::Villager
                | MobKind::Cat => false,
                MobKind::IronGolem => nearest.is_some(),
                MobKind::Wolf => owner_uuid.is_none() && angry_ticks > 0,
                MobKind::Piglin => nearest.is_some_and(|(_, _, gold)| !gold),
                MobKind::ZombifiedPiglin | MobKind::Enderman => angry_ticks > 0,
                MobKind::Spider => nearest.is_some(),
                _ => mob_kind.is_hostile(),
            };

            let skeleton_uses_bow = mob_kind == MobKind::Skeleton && holds_bow;
            let combat_goal = if should_aggro && nearest.is_some() {
                Some(match mob_kind {
                    MobKind::Creeper => MobGoal::CreeperSwell,
                    MobKind::Skeleton if skeleton_uses_bow => MobGoal::RangedBow,
                    MobKind::Blaze | MobKind::Ghast | MobKind::Witch => MobGoal::RangedBow,
                    _ => MobGoal::MeleeChase,
                })
            } else {
                None
            };
            if let Some(goal) = combat_goal
                && let Some((core, nav)) = self
                    .entities
                    .query_handle_mut::<(&mut MobCore, &mut MobNavigation)>(mob_handle)
            {
                let definitions = [GoalDefinition {
                    goal,
                    priority: 2,
                    flags: GOAL_MOVE | GOAL_LOOK,
                    interruptible: true,
                }];
                let changes = core.goal_selector.update(
                    &definitions,
                    |candidate| candidate == goal,
                    |candidate| candidate == goal,
                );
                if !changes.stopped.is_empty() {
                    nav.path.clear();
                    nav.path_index = 0;
                }
            }
            if matches!(
                mob_kind,
                MobKind::Zombie
                    | MobKind::ZombieVillager
                    | MobKind::Drowned
                    | MobKind::Skeleton
                    | MobKind::WitherSkeleton
            ) && let Some(core) = self.entities.query_handle_mut::<&mut MobCore>(mob_handle)
            {
                core.attack_goal_ticks = if combat_goal.is_some() {
                    core.attack_goal_ticks.saturating_add(1)
                } else {
                    0
                };
                let aggressive = match mob_kind {
                    MobKind::Zombie | MobKind::ZombieVillager | MobKind::Drowned => {
                        core.attack_goal_ticks >= 5 && core.attack_cooldown < 10
                    }
                    _ => combat_goal.is_some(),
                };
                if core.aggressive != aggressive {
                    core.aggressive = aggressive;
                    metadata_broadcasts.push((
                        dim_id.clone(),
                        mob_id,
                        vec![(
                            DATA_MOB_FLAGS,
                            EntityDataValue::Byte(if aggressive { 4 } else { 0 }),
                        )],
                    ));
                }
            }

            // 2. CreeperSwellGoal: stop moving < 3 blocks, swell fuse 0..=30, detonate at 30
            if mob_kind == MobKind::Creeper
                && self.tick_creeper_swell(
                    mob_id,
                    &dim_id,
                    mob_pos,
                    nearest.map(|(_, pos, _)| pos),
                    dim_cache.for_dim(&dim_id),
                    &mut metadata_broadcasts,
                    &mut explosions,
                )
            {
                continue;
            }

            // 2b. Sitting pets stay put; leashed mobs follow their holder.
            if is_sitting {
                continue;
            }
            if let Some(holder_id) = leashed_to
                && let Some(hpos) = self.entities.position(holder_id)
            {
                let dsq = mob_pos.distance_squared(hpos);
                if dsq > 16.0 && dsq < 100.0 {
                    let dx = hpos.x - mob_pos.x;
                    let dz = hpos.z - mob_pos.z;
                    let len = dx.hypot(dz).max(1e-6);
                    let next_pos = Vec3::new(
                        mob_pos.x + dx / len * 0.25,
                        mob_pos.y,
                        mob_pos.z + dz / len * 0.25,
                    );
                    if let Some(tf) = self.entities.query_handle_mut::<&mut Transform>(mob_handle) {
                        tf.position = next_pos;
                        tf.dirty = true;
                    }
                    continue;
                }
            }

            if mob_kind == MobKind::Guardian
                && self.tick_guardian_beam(
                    mob_id,
                    &dim_id,
                    mob_pos,
                    nearest.map(|(id, pos, _)| (id, pos)),
                    dim_cache.for_dim(&dim_id),
                    &mut metadata_broadcasts,
                    &mut beam_attacks,
                )
            {
                continue;
            }

            // 3. RangedBowGoal (Skeleton, Blaze, Ghast, Witch)
            if (skeleton_uses_bow
                || matches!(mob_kind, MobKind::Blaze | MobKind::Ghast | MobKind::Witch))
                && self.tick_ranged_attack(
                    mob_id,
                    mob_kind,
                    &dim_id,
                    mob_pos,
                    nearest.map(|(_, pos, _)| pos),
                    dim_cache.for_dim(&dim_id),
                    &mut ranged_shots,
                )
            {
                continue;
            }

            if !should_aggro || nearest.is_none() {
                // Drive idle/passive/neutral goals: Panic > Tempt > RandomStroll (O(1) owner UUID lookup)
                let owner_pos = owner_uuid
                    .and_then(|owner| self.entities.id_by_uuid(owner))
                    .and_then(|owner_id| {
                        self.entities
                            .query_one::<(&EntityIdentity, &Transform)>(owner_id)
                            .get()
                            .ok()
                            .filter(|(ident, _)| {
                                ident.dimension == dim_id && ident.kind == EntityKind::Player
                            })
                            .map(|(_, tf)| tf.position)
                    });
                let nearest_visible = if !visible_grid.is_empty() {
                    let mut best: Option<(f64, usize, EntityId, Vec3)> = None;
                    for nx in (cell_x - 1)..=(cell_x + 1) {
                        for nz in (cell_z - 1)..=(cell_z + 1) {
                            let Some(bucket) = visible_grid.get(&(nx, nz)) else {
                                continue;
                            };
                            for &idx in bucket {
                                let (pid, ref pdim, ppos) = visible_players[idx];
                                if *pdim != dim_id {
                                    continue;
                                }
                                let d2 = ppos.distance_squared(mob_pos);
                                if d2 <= 256.0
                                    && best.is_none_or(|(bd, bi, _, _)| {
                                        d2.total_cmp(&bd).then_with(|| idx.cmp(&bi)).is_lt()
                                    })
                                {
                                    best = Some((d2, idx, pid, ppos));
                                }
                            }
                        }
                    }
                    best.map(|(_, _, pid, ppos)| (pid, ppos))
                } else {
                    None
                };

                let owner_distance_sq = owner_pos.map(|pos| mob_pos.distance_squared(pos));
                let tempt_available = nearest_visible.is_some_and(|(id, pos)| {
                    mob_pos.distance_squared(pos) <= 100.0
                        && mob_pos.distance_squared(pos) > 4.0
                        && self.player_holds_tempt_item(id, mob_kind)
                });
                let panic_available = panic_ticks > 0 && nearest_visible.is_some();
                let idle_definitions = [
                    GoalDefinition {
                        goal: MobGoal::Panic,
                        priority: 1,
                        flags: GOAL_MOVE,
                        interruptible: true,
                    },
                    GoalDefinition {
                        goal: MobGoal::TemptAndBreed,
                        priority: 2,
                        flags: GOAL_MOVE | GOAL_LOOK,
                        interruptible: true,
                    },
                    GoalDefinition {
                        goal: MobGoal::FollowOwner,
                        priority: 6,
                        flags: GOAL_MOVE | GOAL_LOOK,
                        interruptible: true,
                    },
                    GoalDefinition {
                        goal: MobGoal::RandomStroll,
                        priority: 8,
                        flags: GOAL_MOVE,
                        interruptible: true,
                    },
                ];
                let mut active_goal = None;
                if let Some((core, nav)) = self
                    .entities
                    .query_handle_mut::<(&mut MobCore, &mut MobNavigation)>(mob_handle)
                {
                    let changes = core.goal_selector.update(
                        &idle_definitions,
                        |goal| match goal {
                            MobGoal::Panic => goals.contains(&goal) && panic_available,
                            MobGoal::TemptAndBreed => goals.contains(&goal) && tempt_available,
                            MobGoal::FollowOwner => {
                                goals.contains(&goal)
                                    && owner_distance_sq.is_some_and(|d| d > 100.0)
                            }
                            MobGoal::RandomStroll => goals.contains(&goal),
                            _ => false,
                        },
                        |goal| match goal {
                            MobGoal::FollowOwner => owner_distance_sq.is_some_and(|d| d > 4.0),
                            MobGoal::Panic => panic_available,
                            MobGoal::TemptAndBreed => tempt_available,
                            MobGoal::RandomStroll => true,
                            _ => false,
                        },
                    );
                    if !changes.stopped.is_empty() {
                        nav.path.clear();
                        nav.path_index = 0;
                    }
                    active_goal = [
                        MobGoal::Panic,
                        MobGoal::TemptAndBreed,
                        MobGoal::FollowOwner,
                        MobGoal::RandomStroll,
                    ]
                    .into_iter()
                    .find(|goal| core.goal_selector.is_running(*goal));
                }
                let mut desired_step: Option<Vec3> = None;

                if active_goal == Some(MobGoal::FollowOwner)
                    && let Some(owner) = owner_pos
                {
                    let dx = owner.x - mob_pos.x;
                    let dz = owner.z - mob_pos.z;
                    let len = dx.hypot(dz).max(1e-4);
                    let speed = mob_kind.move_speed() * 1.25;
                    desired_step = Some(Vec3::new(
                        mob_pos.x + dx / len * speed,
                        mob_pos.y,
                        mob_pos.z + dz / len * speed,
                    ));
                } else if active_goal == Some(MobGoal::Panic)
                    && let Some((_, ppos)) = nearest_visible
                {
                    let dx = mob_pos.x - ppos.x;
                    let dz = mob_pos.z - ppos.z;
                    let len = dx.hypot(dz).max(1e-4);
                    let speed = mob_kind.move_speed() * 1.4;
                    desired_step = Some(Vec3::new(
                        mob_pos.x + dx / len * speed,
                        mob_pos.y,
                        mob_pos.z + dz / len * speed,
                    ));
                } else if active_goal == Some(MobGoal::TemptAndBreed)
                    && let Some((_, ppos)) = nearest_visible
                {
                    let dx = ppos.x - mob_pos.x;
                    let dz = ppos.z - mob_pos.z;
                    let len = dx.hypot(dz).max(1e-4);
                    let speed = mob_kind.move_speed();
                    desired_step = Some(Vec3::new(
                        mob_pos.x + dx / len * speed,
                        mob_pos.y,
                        mob_pos.z + dz / len * speed,
                    ));
                } else if active_goal == Some(MobGoal::RandomStroll) {
                    let target_wp = if let Some(wp) = active_waypoint {
                        Some(wp)
                    } else if stroll_ready {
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
                        if let Some((core, nav)) = self
                            .entities
                            .query_handle_mut::<(&mut MobCore, &mut MobNavigation)>(mob_handle)
                        {
                            nav.path = vec![wp];
                            nav.path_index = 0;
                            core.stroll_cooldown = 40 + ((h >> 16) & 0x3F) as u16;
                        }
                        Some(wp)
                    } else {
                        None
                    };

                    if let Some(wp) = target_wp {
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
                            let speed = (mob_kind.move_speed() * 0.75).min(dist);
                            desired_step = Some(Vec3::new(
                                mob_pos.x + dx / dist * speed,
                                mob_pos.y + dy / dist * speed,
                                mob_pos.z + dz / dist * speed,
                            ));
                        }
                    }
                }

                if let Some(next_pos) = desired_step {
                    let next_bp = next_pos.block_pos();
                    if mob_can_occupy_feet_cached(
                        dim_cache.for_dim(&dim_id),
                        mob_kind,
                        next_bp,
                        None,
                    )
                    .is_some()
                    {
                        let yaw = (next_pos.z - mob_pos.z)
                            .atan2(next_pos.x - mob_pos.x)
                            .to_degrees() as f32
                            - 90.0;
                        if let Some(tf) =
                            self.entities.query_handle_mut::<&mut Transform>(mob_handle)
                        {
                            tf.set_transform(next_pos, Some(yaw), Some(0.0), true);
                        }
                        self.broadcast_in_dimension(
                            &dim_id,
                            OutboundPacket::new(
                                ids::PLAY_CB_ENTITY_POSITION_SYNC,
                                crate::protocol::packets::encode_entity_position_sync(
                                    mob_id, next_pos, yaw, 0.0, true,
                                ),
                            ),
                        );
                    } else if let Some(nav) = self
                        .entities
                        .query_handle_mut::<&mut MobNavigation>(mob_handle)
                    {
                        // Blocked by obstacle or drop-off: abandon current stroll waypoint.
                        nav.path.clear();
                        nav.path_index = 0;
                    }
                }
                continue;
            }

            let Some((target_id, target_pos, _)) = nearest else {
                continue;
            };

            // Melee attack range
            if mob_pos.distance_squared(target_pos) <= 2.25
                && mob_kind.attack_damage() > 0.0
                && (mob_kind != MobKind::Skeleton || !skeleton_uses_bow)
            {
                if let Some(core) = self.entities.query_handle_mut::<&mut MobCore>(mob_handle)
                    && core.attack_cooldown == 0
                {
                    core.attack_cooldown = 20;
                    melee_attacks.push((mob_id, target_id, mob_kind.attack_damage()));
                }
                continue;
            }

            // 5. Bounded A* through the full target acquisition range. Cache nodes & heights lazily.
            if needs_repath {
                let start_block = if matches!(
                    nav_kind,
                    NavigationKind::Ground | NavigationKind::Amphibious | NavigationKind::Climber
                ) {
                    BlockPos::new(
                        mob_pos.x.floor() as i32,
                        mob_pos.y.ceil() as i32,
                        mob_pos.z.floor() as i32,
                    )
                } else {
                    mob_pos.block_pos()
                };
                let goal_block = if matches!(
                    nav_kind,
                    NavigationKind::Ground | NavigationKind::Amphibious | NavigationKind::Climber
                ) {
                    BlockPos::new(
                        target_pos.x.floor() as i32,
                        target_pos.y.ceil() as i32,
                        target_pos.z.floor() as i32,
                    )
                } else {
                    target_pos.block_pos()
                };
                cost_cache.clear();
                heights.clear();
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
                let vertical_limit = max_fall.max(5) + 2;
                let cache = dim_cache.for_dim(&dim_id);
                let on_rail = [start_block, start_block.offset(0, -1, 0)]
                    .into_iter()
                    .any(|p| {
                        BlockPathTypeTable::global().type_id(cache.get_block(p)) == path_type::RAIL
                    });
                let mut search_ctx = PathSearchCtx {
                    cache,
                    cost_cache: &mut cost_cache,
                    heights: &mut heights,
                };
                let path_start = self.profile.start_path();
                let path = find_path_with_context(
                    start_block,
                    goal_block,
                    512,
                    &mut search_ctx,
                    &mut path_scratch,
                    |ctx, p| {
                        if (p.x - start_block.x).abs() > 18
                            || (p.z - start_block.z).abs() > 18
                            || (p.y - start_block.y).abs() > vertical_limit
                        {
                            return None;
                        }
                        if let Some(&cached) = ctx.cost_cache.get(&p) {
                            return cached;
                        }
                        let cost =
                            mob_path_cost_cached(ctx.cache, mob_kind, p, on_rail, ctx.heights);
                        ctx.cost_cache.insert(p, cost);
                        cost
                    },
                    |ctx, current, out| {
                        nav_kind.neighbors(current, out);
                        if matches!(nav_kind, NavigationKind::Ground | NavigationKind::Climber)
                            && max_fall > 3
                        {
                            for (dx, dz) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
                                for fall in 4..=max_fall {
                                    let next = current.offset(dx, -fall, dz);
                                    if mob_node_y_memoized(ctx.cache, mob_kind, next, ctx.heights)
                                        .is_some()
                                    {
                                        out.push(next);
                                        break;
                                    }
                                }
                            }
                        }
                        if matches!(nav_kind, NavigationKind::Air | NavigationKind::Water) {
                            out.retain(|&next| {
                                mob_transition_clear_cached(
                                    ctx.cache,
                                    mob_kind,
                                    current,
                                    next,
                                    ctx.heights,
                                )
                            });
                        } else if matches!(
                            nav_kind,
                            NavigationKind::Ground | NavigationKind::Climber
                        ) {
                            out.retain(|&next| {
                                mob_ground_edge_clear_cached(
                                    ctx.cache,
                                    mob_kind,
                                    current,
                                    next,
                                    max_fall,
                                    ctx.heights,
                                )
                            });
                        }
                    },
                );
                self.profile.end_path(path_start);
                if let Some(path) = path
                    && let Some((nav, combat)) = self
                        .entities
                        .query_handle_mut::<(&mut MobNavigation, &mut MobCombatTarget)>(mob_handle)
                {
                    if combat.target_entity != Some(target_id) {
                        nav.reset_navigation_progress();
                    }
                    combat.target_entity = Some(target_id);
                    nav.path = path;
                    nav.path_index = 0;
                    nav.repath_cooldown = 10 + (mob_id.unsigned_abs() as u16 % 5);
                } else if let Some(nav) = self
                    .entities
                    .query_handle_mut::<&mut MobNavigation>(mob_handle)
                {
                    nav.path.clear();
                    nav.path_index = 0;
                    nav.repath_cooldown = 10;
                    nav.reset_navigation_progress();
                }
            }

            let next_waypoint = self
                .entities
                .query_handle::<&MobNavigation>(mob_handle)
                .get()
                .ok()
                .and_then(|n| n.path.get(n.path_index).copied());
            let mut waypoint_feet_state = None;
            if let Some(wp) = next_waypoint {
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
                let Some(feet_state) =
                    mob_can_occupy_feet_cached(dim_cache.for_dim(&dim_id), mob_kind, wp, None)
                else {
                    if let Some(nav) = self
                        .entities
                        .query_handle_mut::<&mut MobNavigation>(mob_handle)
                    {
                        nav.path.clear();
                        nav.path_index = 0;
                        nav.repath_cooldown = 0;
                        nav.reset_navigation_progress();
                    }
                    continue;
                };
                waypoint_feet_state = Some(feet_state);
            } else if let Some(nav) = self
                .entities
                .query_handle_mut::<&mut MobNavigation>(mob_handle)
            {
                nav.reset_navigation_progress();
            }
            let waypoint_pos = next_waypoint.and_then(|wp| {
                let cache = dim_cache.for_dim(&dim_id);
                mob_node_y_cached(cache, mob_kind, wp).map(|y| {
                    let mut center = mob_node_center_cached(cache, mob_kind, wp);
                    center.y = y;
                    center
                })
            });
            let water_landing =
                waypoint_feet_state.is_some_and(|st| path_block(st) == PathBlock::Water);
            if let Some(wp) = next_waypoint
                && let Some(nav) = self
                    .entities
                    .query_handle_mut::<&mut MobNavigation>(mob_handle)
                && nav.navigation_stuck(mob_pos, mob_kind.move_speed(), wp)
            {
                continue;
            }
            if let Some((tf, nav)) = self
                .entities
                .query_handle_mut::<(&mut Transform, &mut MobNavigation)>(mob_handle)
                && let Some(wp_pos) = waypoint_pos
            {
                let dx = wp_pos.x - mob_pos.x;
                let dy = wp_pos.y - mob_pos.y;
                let dz = wp_pos.z - mob_pos.z;
                let dist = if nav_kind == NavigationKind::Ground {
                    dx.hypot(dz)
                } else {
                    dx.hypot(dz).hypot(dy)
                };
                let speed = mob_kind.move_speed();
                let (next_pos, yaw) = if dist <= speed {
                    nav.path_index += 1;
                    (wp_pos, (-dx).atan2(dz).to_degrees() as f32)
                } else {
                    let next = Vec3::new(
                        mob_pos.x + dx / dist * speed,
                        if nav_kind == NavigationKind::Ground {
                            wp_pos.y
                        } else {
                            mob_pos.y + dy / dist * speed
                        },
                        mob_pos.z + dz / dist * speed,
                    );
                    (next, (-dx).atan2(dz).to_degrees() as f32)
                };
                let drop = mob_pos.y - next_pos.y;
                if nav_kind == NavigationKind::Ground && !water_landing && drop > 3.0 {
                    fall_damage.push((mob_id, crate::entity::calculate_fall_damage(drop)));
                }
                tf.set_transform(
                    next_pos,
                    Some(yaw),
                    Some(0.0),
                    nav_kind == NavigationKind::Ground,
                );
            }
        }

        // Apply deferred side effects
        for (dim, eid, entries) in metadata_broadcasts {
            if let Ok(body) = encode_set_entity_data(eid, &entries) {
                self.broadcast_in_dimension(
                    &dim,
                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                );
            }
        }
        let portal_particle = GameplayTables::global()
            .particle_type_id("minecraft:portal")
            .unwrap_or(70) as i32;
        for (dim, pos) in particle_broadcasts {
            let body = encode_level_particles(
                false,
                false,
                pos,
                [0.5, 0.8, 0.5],
                0.1,
                16,
                portal_particle,
            );
            self.broadcast_in_dimension(
                &dim,
                OutboundPacket::new(ids::PLAY_CB_LEVEL_PARTICLES, body),
            );
        }
        for (mob_id, target_id, dmg) in melee_attacks {
            let is_wither_skeleton = self.mob_kind(mob_id) == Some(MobKind::WitherSkeleton);
            if self.hurt(target_id, Some(mob_id), DamageKind::Melee, dmg) && is_wither_skeleton {
                self.apply_effect(target_id, "minecraft:wither", 0, 200);
            }
        }
        for (guardian_id, target_id) in beam_attacks {
            self.hurt(target_id, Some(guardian_id), DamageKind::Generic, 7.0);
        }
        for eid in fire_damage {
            self.hurt(eid, None, DamageKind::Generic, 1.0);
        }
        for (eid, damage) in fall_damage {
            self.hurt(eid, None, DamageKind::Fall, damage);
        }
        for (dim, shooter_id, origin, vel, kind) in ranged_shots {
            if let Some(id) = self.spawn_projectile_in(&dim, shooter_id, kind, origin, vel)
                && kind == ProjectileKind::SplashPotion
                && let Some(projectile) = self.entities.query_one_mut::<&mut ProjectileData>(id)
            {
                projectile.potion_name = Some("minecraft:poison".to_owned());
            }
        }
        for (dim, creeper_id, pos, radius) in explosions {
            self.entities.despawn(creeper_id);
            self.broadcast_in_dimension(
                &dim,
                OutboundPacket::new(
                    ids::PLAY_CB_REMOVE_ENTITIES,
                    encode_remove_entities(&[creeper_id]),
                ),
            );
            self.trigger_explosion(&dim, Some(creeper_id), pos, radius, true)
                .await;
        }
    }

    /// Evaluates Creeper swell & fuse countdown via native [`CreeperState`].
    /// Returns `true` when the creeper is swelling or detonating (halting navigation).
    #[allow(clippy::too_many_arguments)]
    fn tick_creeper_swell(
        &mut self,
        mob_id: EntityId,
        dim_id: &str,
        mob_pos: Vec3,
        target_pos: Option<Vec3>,
        cache: &mut OwnedChunkReadCache,
        metadata_broadcasts: &mut Vec<MetadataBroadcast>,
        explosions: &mut Vec<(String, EntityId, Vec3, f32)>,
    ) -> bool {
        let was_swelling = self
            .entities
            .get_comp::<CreeperState>(mob_id)
            .is_some_and(|c| c.swell_dir == 1);
        let can_swell = target_pos.is_some_and(|target_pos| {
            let distance = mob_pos.distance_squared(target_pos);
            distance <= 49.0
                && (distance <= 9.0 || was_swelling)
                && mob_has_line_of_sight_cached(
                    cache,
                    Vec3::new(mob_pos.x, mob_pos.y + 1.4, mob_pos.z),
                    Vec3::new(target_pos.x, target_pos.y + 1.1, target_pos.z),
                )
        });
        let direction = if can_swell { 1 } else { -1 };
        if let Some(creeper) = self.entities.query_one_mut::<&mut CreeperState>(mob_id) {
            if creeper.swell_dir != direction {
                creeper.swell_dir = direction;
                metadata_broadcasts.push((
                    dim_id.to_owned(),
                    mob_id,
                    vec![(DATA_CREEPER_SWELL_DIR, EntityDataValue::VarInt(direction))],
                ));
            }
            if can_swell {
                creeper.fuse = creeper.fuse.saturating_add(1);
                if creeper.fuse >= 30 {
                    explosions.push((
                        dim_id.to_owned(),
                        mob_id,
                        mob_pos,
                        if creeper.powered { 6.0 } else { 3.0 },
                    ));
                    return true;
                }
            } else {
                creeper.fuse = creeper.fuse.saturating_sub(1);
            }
        }
        can_swell
    }

    /// Evaluates Guardian laser beam charge via native [`GuardianState`] and [`MobCombatTarget`].
    /// Returns `true` when the guardian holds position to charge or fire its beam.
    #[allow(clippy::too_many_arguments)]
    fn tick_guardian_beam(
        &mut self,
        mob_id: EntityId,
        dim_id: &str,
        mob_pos: Vec3,
        nearest: Option<(EntityId, Vec3)>,
        cache: &mut OwnedChunkReadCache,
        metadata_broadcasts: &mut Vec<MetadataBroadcast>,
        beam_attacks: &mut Vec<(EntityId, EntityId)>,
    ) -> bool {
        let beam_target = nearest.filter(|(_, pos)| {
            mob_pos.distance_squared(*pos) > 9.0
                && mob_has_line_of_sight_cached(
                    cache,
                    Vec3::new(mob_pos.x, mob_pos.y + 0.5, mob_pos.z),
                    Vec3::new(pos.x, pos.y + 1.0, pos.z),
                )
        });
        let previous = self.mob_target(mob_id).flatten();
        if let Some((target, _)) = beam_target {
            let mut fired = false;
            if let Some((combat, guardian)) = self
                .entities
                .query_one_mut::<(&mut MobCombatTarget, &mut GuardianState)>(mob_id)
            {
                if previous != Some(target) {
                    guardian.beam_ticks = 0;
                    combat.target_entity = Some(target);
                }
                guardian.beam_ticks += 1;
                fired = guardian.beam_ticks >= 80;
                if fired {
                    guardian.beam_ticks = 0;
                    combat.target_entity = None;
                }
            }
            if previous != Some(target) {
                metadata_broadcasts.push((
                    dim_id.to_owned(),
                    mob_id,
                    vec![(DATA_GUARDIAN_ATTACK_TARGET, EntityDataValue::VarInt(target))],
                ));
            }
            if fired {
                beam_attacks.push((mob_id, target));
                metadata_broadcasts.push((
                    dim_id.to_owned(),
                    mob_id,
                    vec![(DATA_GUARDIAN_ATTACK_TARGET, EntityDataValue::VarInt(0))],
                ));
            }
            return true;
        }
        if previous.is_some() {
            if let Some((combat, guardian)) = self
                .entities
                .query_one_mut::<(&mut MobCombatTarget, &mut GuardianState)>(mob_id)
            {
                guardian.beam_ticks = 0;
                combat.target_entity = None;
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
    /// [`SkeletonRangedState`]. Returns `true` when ranged movement replaces A* chase.
    #[allow(clippy::too_many_arguments)]
    fn tick_ranged_attack(
        &mut self,
        mob_id: EntityId,
        mob_kind: MobKind,
        dim_id: &str,
        mob_pos: Vec3,
        target_pos: Option<Vec3>,
        cache: &mut OwnedChunkReadCache,
        ranged_shots: &mut Vec<(String, EntityId, Vec3, Vec3, ProjectileKind)>,
    ) -> bool {
        let Some(target_pos) = target_pos else {
            if mob_kind == MobKind::Skeleton
                && let Some(ranged) = self
                    .entities
                    .query_one_mut::<&mut SkeletonRangedState>(mob_id)
            {
                ranged.bow_see_ticks = 0;
                ranged.bow_draw_ticks = 0;
                ranged.bow_strafe_ticks = 0;
            }
            return false;
        };

        let dist_sq = mob_pos.distance_squared(target_pos);
        let visible = dist_sq <= 225.0
            && mob_has_line_of_sight_cached(
                cache,
                Vec3::new(mob_pos.x, mob_pos.y + 1.5, mob_pos.z),
                Vec3::new(target_pos.x, target_pos.y + 1.1, target_pos.z),
            );
        let hard_difficulty = self.level_data.difficulty == 3;
        let ready = self
            .entities
            .query_one_mut::<&mut SkeletonRangedState>(mob_id)
            .is_some_and(|r| {
                if mob_kind == MobKind::Skeleton {
                    r.bow_see_ticks = if visible {
                        r.bow_see_ticks.saturating_add(1).min(20)
                    } else {
                        r.bow_see_ticks.saturating_sub(1).max(-61)
                    };
                    if r.bow_see_ticks <= -60 {
                        r.bow_draw_ticks = 0;
                    }
                    if !visible {
                        r.bow_strafe_ticks = 0;
                    }
                    if !visible || r.ranged_cooldown != 0 {
                        return false;
                    }
                    r.bow_draw_ticks = r.bow_draw_ticks.saturating_add(1);
                    if r.bow_draw_ticks < 20 {
                        return false;
                    }
                    r.bow_draw_ticks = 0;
                    r.ranged_cooldown = if hard_difficulty { 20 } else { 40 };
                    true
                } else if visible && dist_sq >= 25.0 && r.ranged_cooldown == 0 {
                    r.ranged_cooldown = 40;
                    true
                } else {
                    false
                }
            });
        if ready {
            let origin = Vec3::new(mob_pos.x, mob_pos.y + 1.5, mob_pos.z);
            let h_dist = ((target_pos.x - origin.x).hypot(target_pos.z - origin.z)).max(0.1);
            let flight_ticks = h_dist / 1.4;
            let gravity_comp = 0.5 * 0.05 * flight_ticks * flight_ticks;
            let aim = Vec3::new(
                target_pos.x - origin.x,
                (target_pos.y + 1.1) - origin.y + gravity_comp,
                target_pos.z - origin.z,
            );
            let len = (aim.x * aim.x + aim.y * aim.y + aim.z * aim.z)
                .sqrt()
                .max(1e-6);
            let vel = Vec3::new(aim.x / len * 1.4, aim.y / len * 1.4, aim.z / len * 1.4);
            let proj_kind = match mob_kind {
                MobKind::Blaze => ProjectileKind::SmallFireball,
                MobKind::Ghast => ProjectileKind::LargeFireball,
                MobKind::Witch => ProjectileKind::SplashPotion,
                _ => ProjectileKind::Arrow,
            };
            ranged_shots.push((dim_id.to_owned(), mob_id, origin, vel, proj_kind));
        }
        if visible && mob_kind == MobKind::Skeleton {
            let see_ticks = self
                .entities
                .get_comp::<SkeletonRangedState>(mob_id)
                .map(|r| r.bow_see_ticks)
                .unwrap_or(0);
            if see_ticks >= 20 {
                let strafe_roll =
                    crate::world::noise::coord_hash(self.current_tick as i64, mob_id, 0, 0);
                let back_roll =
                    crate::world::noise::coord_hash(self.current_tick as i64, mob_id, 1, 0);
                let (clockwise, backwards) = self
                    .entities
                    .query_one_mut::<&mut SkeletonRangedState>(mob_id)
                    .map(|r| {
                        r.bow_strafe_ticks = r.bow_strafe_ticks.saturating_add(1);
                        if r.bow_strafe_ticks >= 20 {
                            r.bow_strafe_ticks = 0;
                            if strafe_roll % 10 < 3 {
                                r.bow_strafe_clockwise = !r.bow_strafe_clockwise;
                            }
                            if back_roll % 10 < 3 {
                                r.bow_strafe_backwards = !r.bow_strafe_backwards;
                            }
                        }
                        if dist_sq > 225.0 * 0.75 {
                            r.bow_strafe_backwards = false;
                        }
                        if dist_sq < 225.0 * 0.25 {
                            r.bow_strafe_backwards = true;
                        }
                        (r.bow_strafe_clockwise, r.bow_strafe_backwards)
                    })
                    .unwrap_or((false, false));
                let dx = target_pos.x - mob_pos.x;
                let dz = target_pos.z - mob_pos.z;
                let dist = dx.hypot(dz).max(0.001);
                let forward = if backwards { -0.5 } else { 0.5 };
                let side = if clockwise { 0.5 } else { -0.5 };
                let speed = mob_kind.move_speed();
                let step = Vec3::new(
                    mob_pos.x + (dx / dist * forward - dz / dist * side) * speed,
                    mob_pos.y,
                    mob_pos.z + (dz / dist * forward + dx / dist * side) * speed,
                );
                if mob_can_occupy_feet_cached(cache, mob_kind, step.block_pos(), None).is_some()
                    && mob_body_clear_at_cached(cache, mob_kind, step)
                {
                    self.entities.set_transform(
                        mob_id,
                        step,
                        Some((-dx).atan2(dz).to_degrees() as f32),
                        None,
                        true,
                    );
                }
                return true;
            }
        } else if visible && dist_sq >= 64.0 {
            return true; // Other ranged mobs hold standoff range 8..15 blocks.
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

    /// Marks an Enderman as angry and broadcasts `DATA_ENDERMAN_CREEPY = 17`.
    pub fn anger_enderman(&mut self, mob_id: EntityId) {
        let dim = {
            let Some((ident, core, combat)) =
                self.entities
                    .query_one_mut::<(&EntityIdentity, &MobCore, &mut MobCombatTarget)>(mob_id)
            else {
                return;
            };
            if core.mob_kind != MobKind::Enderman {
                return;
            }
            combat.angry_ticks = 600;
            ident.dimension.clone()
        };
        if let Ok(body) = encode_set_entity_data(
            mob_id,
            &[(DATA_ENDERMAN_CREEPY, EntityDataValue::Boolean(true))],
        ) {
            self.broadcast_in_dimension(
                &dim,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
            );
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
        if let Some((core, age)) = self
            .entities
            .query_one_mut::<(&mut MobCore, Option<&mut Ageable>)>(id)
        {
            core.persistence_required = true;
            if let Some(age) = age {
                age.is_baby = true;
            }
        }
        if let Ok(body) =
            encode_set_entity_data(id, &[(DATA_AGEABLE_BABY, EntityDataValue::Boolean(true))])
        {
            self.broadcast_in_dimension(
                dim_id,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
            );
        }
        Some(id)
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
    fn species_use_distinct_navigation_neighbors() {
        let center = BlockPos::new(0, 64, 0);
        let mut nodes = Vec::new();
        assert_eq!(navigation_kind(MobKind::Zombie), NavigationKind::Ground);
        NavigationKind::Ground.neighbors(center, &mut nodes);
        assert!(!nodes.contains(&center.offset(0, 1, 0)));

        nodes.clear();
        assert_eq!(navigation_kind(MobKind::Guardian), NavigationKind::Water);
        NavigationKind::Water.neighbors(center, &mut nodes);
        assert!(nodes.contains(&center.offset(0, 1, 0)));
        assert!(nodes.contains(&center.offset(1, 1, 1)));

        nodes.clear();
        assert_eq!(navigation_kind(MobKind::Phantom), NavigationKind::Air);
        NavigationKind::Air.neighbors(center, &mut nodes);
        assert!(nodes.contains(&center.offset(1, 1, 1)));

        nodes.clear();
        assert_eq!(
            navigation_kind(MobKind::Drowned),
            NavigationKind::Amphibious
        );
        NavigationKind::Amphibious.neighbors(center, &mut nodes);
        assert!(nodes.contains(&center.offset(0, 1, 0)));
        assert!(!nodes.contains(&center.offset(1, 1, 1)));

        nodes.clear();
        assert_eq!(navigation_kind(MobKind::Spider), NavigationKind::Climber);
        NavigationKind::Climber.neighbors(center, &mut nodes);
        assert!(nodes.contains(&center.offset(0, 1, 0)));
    }
}
