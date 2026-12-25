//! Multi-dimension mob spawning, 3D A* pathfinding, modular `GoalSelector` AI,
//! Creeper explosions, Skeleton ranged arrows, Enderman teleport, Piglin gold neutrality,
//! and undead daylight burning for `ServerLevel`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use crate::api::DamageKind;
use crate::core::{
    Aabb, BlockPos, BlockStateTable, ChunkPos, GameRegistries, GameplayTables, Vec3,
};
use crate::entity::ai::{DoorVisit, find_path_with_neighbors};
use crate::entity::ai::{GOAL_LOOK, GOAL_MOVE, GoalDefinition, MobGoal, goals_for_mob};
use crate::entity::{Entity, EntityId, EntityKind, GameMode, ItemStack, MobKind, ProjectileKind};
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

use super::{OutboundPacket, ServerLevel};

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

/// Blocks whose default Paper path cost is negative.
fn is_hazard_block(state_id: u32) -> bool {
    if state_id == 0 {
        return false;
    }
    let Some(name) = GameRegistries::global().block_name_from_state(state_id) else {
        return false;
    };
    matches!(
        name.as_str(),
        "minecraft:lava" | "minecraft:cactus" | "minecraft:sweet_berry_bush"
    )
}

fn is_burning_block(state_id: u32) -> bool {
    GameRegistries::global()
        .block_name_from_state(state_id)
        .is_some_and(|name| {
            matches!(
                name.as_str(),
                "minecraft:fire" | "minecraft:soul_fire" | "minecraft:magma_block"
            )
        })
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

impl ServerLevel {
    fn mob_ground_edge_clear(
        &self,
        dim: &str,
        kind: MobKind,
        from: BlockPos,
        to: BlockPos,
        max_fall: i32,
    ) -> bool {
        let Some(from_y) = self.mob_node_y(dim, kind, from) else {
            return false;
        };
        let Some(to_y) = self.mob_node_y(dim, kind, to) else {
            return false;
        };
        let rise = to_y - from_y;
        if rise > 1.125 || rise < -f64::from(max_fall) {
            return false;
        }
        if rise < -1.0 {
            for y in (to.y + 1)..=from.y {
                let mut center = self.mob_node_center(dim, kind, BlockPos::new(to.x, y, to.z));
                center.y = f64::from(y);
                if !self.mob_body_clear_at(dim, kind, center) {
                    return false;
                }
            }
        }
        true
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
            .get(&mob_id)
            .and_then(|e| e.mob.as_ref())
            .map(|m| m.opened_doors.clone())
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
            let other_coming = self.entities.iter().any(|(&other_id, entity)| {
                other_id != mob_id
                    && entity.dimension == dim
                    && entity.mob.as_ref().is_some_and(|other| {
                        other.mob_kind == kind
                            && entity.transform.position.distance_squared(center) <= 4.0
                            && (other.path.get(other.path_index) == Some(&visit.pos)
                                || other.path.get(other.path_index.saturating_sub(1))
                                    == Some(&visit.pos))
                    })
            });
            if passed && !other_coming {
                let state = self.get_world_block_sync(dim, visit.pos);
                if BlockPathTypeTable::global().type_id(state) == path_type::DOOR_OPEN {
                    self.set_mob_door_open(dim, visit.pos, false).await;
                }
            }
            if let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut()) {
                mob.opened_doors.retain(|door| door.pos != visit.pos);
            }
        }
    }

    fn mob_node_center(&self, dim: &str, kind: MobKind, pos: BlockPos) -> Vec3 {
        let mut x = f64::from(pos.x) + 0.5;
        let mut z = f64::from(pos.z) + 0.5;
        if navigation_kind(kind) == NavigationKind::Climber {
            let (radius, _) = kind.dimensions();
            let inset = (radius - 0.5 + 0.001).max(0.0);
            let solid = |dx, dz| {
                crate::world::BlockLightTable::global()
                    .has_collision(self.get_world_block_sync(dim, pos.offset(dx, 0, dz)))
            };
            if solid(1, 0) {
                x -= inset;
            }
            if solid(-1, 0) {
                x += inset;
            }
            if solid(0, 1) {
                z -= inset;
            }
            if solid(0, -1) {
                z += inset;
            }
        }
        Vec3::new(x, f64::from(pos.y), z)
    }

    fn mob_body_clear_at(&self, dim: &str, kind: MobKind, center: Vec3) -> bool {
        let (radius, height) = kind.dimensions();
        let body = Aabb::new(
            center.x - radius,
            center.y,
            center.z - radius,
            center.x + radius,
            center.y + height,
            center.z + radius,
        );
        for x in body.min_x.floor() as i32..=(body.max_x - 0.001).floor() as i32 {
            for z in body.min_z.floor() as i32..=(body.max_z - 0.001).floor() as i32 {
                if self
                    .chunks_for_dimension(dim)
                    .get_loaded_sync(BlockPos::new(x, center.y.floor() as i32, z).chunk_pos())
                    .is_none()
                {
                    return false;
                }
                for y in body.min_y.floor() as i32..=(body.max_y - 0.001).floor() as i32 {
                    let block = BlockPos::new(x, y, z);
                    let state = self.get_world_block_sync(dim, block);
                    if BlockCollisionTable::global().intersects(state, block, &body)
                        || is_hazard_block(state)
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn mob_transition_clear(&self, dim: &str, kind: MobKind, from: BlockPos, to: BlockPos) -> bool {
        let Some(from_y) = self.mob_node_y(dim, kind, from) else {
            return false;
        };
        let Some(to_y) = self.mob_node_y(dim, kind, to) else {
            return false;
        };
        for fraction in [0.25, 0.5, 0.75] {
            let center = Vec3::new(
                f64::from(from.x) + 0.5 + f64::from(to.x - from.x) * fraction,
                from_y + (to_y - from_y) * fraction,
                f64::from(from.z) + 0.5 + f64::from(to.z - from.z) * fraction,
            );
            if !self.mob_body_clear_at(dim, kind, center) {
                return false;
            }
        }
        true
    }

    /// Height of the highest supporting surface directly below this ground node.
    fn mob_node_y(&self, dim: &str, kind: MobKind, pos: BlockPos) -> Option<f64> {
        if navigation_kind(kind) == NavigationKind::Climber
            && [(1, 0), (-1, 0), (0, 1), (0, -1)]
                .into_iter()
                .any(|(dx, dz)| {
                    crate::world::BlockLightTable::global()
                        .has_collision(self.get_world_block_sync(dim, pos.offset(dx, 0, dz)))
                })
        {
            return Some(f64::from(pos.y));
        }
        if navigation_kind(kind) != NavigationKind::Ground
            && navigation_kind(kind) != NavigationKind::Climber
            && !(navigation_kind(kind) == NavigationKind::Amphibious
                && GameRegistries::global()
                    .block_name_from_state(self.get_world_block_sync(dim, pos))
                    .as_deref()
                    != Some("minecraft:water"))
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
                let state = self.get_world_block_sync(dim, below);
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

    /// Checks the mob's actual bounding box against every intersecting Paper collision shape.
    fn mob_can_occupy(&self, dim: &str, kind: MobKind, pos: BlockPos) -> bool {
        let (half_width, height) = kind.dimensions();
        let nav = match navigation_kind(kind) {
            NavigationKind::Amphibious
                if GameRegistries::global()
                    .block_name_from_state(self.get_world_block_sync(dim, pos))
                    .as_deref()
                    == Some("minecraft:water") =>
            {
                NavigationKind::Water
            }
            NavigationKind::Amphibious => NavigationKind::Ground,
            other => other,
        };
        let Some(feet_y) = self.mob_node_y(dim, kind, pos) else {
            return false;
        };
        if matches!(nav, NavigationKind::Ground | NavigationKind::Climber) {
            let path_type =
                BlockPathTypeTable::global().type_id(self.get_world_block_sync(dim, pos));
            if matches!(
                path_type,
                path_type::BLOCKED
                    | path_type::FENCE
                    | path_type::POWDER_SNOW
                    | path_type::LAVA
                    | path_type::DAMAGING
                    | path_type::DOOR_IRON_CLOSED
                    | path_type::LEAVES
            ) || (path_type == path_type::DOOR_WOOD_CLOSED && !can_open_wooden_door(kind))
            {
                return false;
            }
        }
        let center = self.mob_node_center(dim, kind, pos);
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
        let regs = GameRegistries::global();
        let min_x = body.min_x.floor() as i32;
        let max_x = (body.max_x - 0.001).floor() as i32;
        let min_z = body.min_z.floor() as i32;
        let max_z = (body.max_z - 0.001).floor() as i32;
        let min_y = body.min_y.floor() as i32;
        let max_y = (body.max_y - 0.001).floor() as i32;
        for x in min_x..=max_x {
            for z in min_z..=max_z {
                if self
                    .chunks_for_dimension(dim)
                    .get_loaded_sync(BlockPos::new(x, pos.y, z).chunk_pos())
                    .is_none()
                {
                    return false;
                }
                for y in min_y..=max_y {
                    let block = BlockPos::new(x, y, z);
                    let state = self.get_world_block_sync(dim, block);
                    let passable_door = can_open_wooden_door(kind)
                        && BlockPathTypeTable::global().type_id(state)
                            == path_type::DOOR_WOOD_CLOSED;
                    if (!passable_door && shapes.intersects(state, block, &body))
                        || is_hazard_block(state)
                    {
                        return false;
                    }
                    if nav == NavigationKind::Water
                        && y == pos.y
                        && regs.block_name_from_state(state).as_deref() != Some("minecraft:water")
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Integer form of the relevant Paper `PathType` malus values.
    fn mob_path_cost(&self, dim: &str, kind: MobKind, pos: BlockPos, on_rail: bool) -> Option<i32> {
        if !self.mob_can_occupy(dim, kind, pos) {
            return None;
        }
        if BlockPathTypeTable::global().type_id(self.get_world_block_sync(dim, pos))
            == path_type::RAIL
            && !on_rail
        {
            return None;
        }
        if navigation_kind(kind) == NavigationKind::Air {
            return Some(1);
        }
        let regs = GameRegistries::global();
        let feet = self.get_world_block_sync(dim, pos);
        let in_water = regs.block_name_from_state(feet).as_deref() == Some("minecraft:water");
        let swims = matches!(
            navigation_kind(kind),
            NavigationKind::Water | NavigationKind::Amphibious
        );
        let mut malus = if in_water && !swims { 8 } else { 0 };
        let ground = self.get_world_block_sync(dim, pos.offset(0, -1, 0));
        if is_burning_block(feet) || is_burning_block(ground) {
            malus = malus.max(16);
        }
        if regs.block_name_from_state(ground).as_deref() == Some("minecraft:honey_block") {
            malus = malus.max(8);
        }
        if !swims {
            for neighbor in [
                pos.offset(1, 0, 0),
                pos.offset(-1, 0, 0),
                pos.offset(0, 0, 1),
                pos.offset(0, 0, -1),
            ] {
                let state = self.get_world_block_sync(dim, neighbor);
                if is_hazard_block(state)
                    || is_burning_block(state)
                    || regs.block_name_from_state(state).as_deref() == Some("minecraft:water")
                {
                    malus = malus.max(8);
                }
            }
        }
        Some(1 + malus)
    }

    fn mob_has_line_of_sight(&self, dim: &str, from: Vec3, to: Vec3) -> bool {
        let delta = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
        let steps = (delta.x.hypot(delta.z).hypot(delta.y) * 4.0).ceil() as u32;
        let mut checked = HashSet::new();
        for step in 1..steps {
            let t = f64::from(step) / f64::from(steps);
            let p = Vec3::new(
                from.x + delta.x * t,
                from.y + delta.y * t,
                from.z + delta.z * t,
            );
            let block = p.block_pos();
            if checked.insert(block)
                && BlockCollisionTable::global().ray_intersects(
                    self.get_world_block_sync(dim, block),
                    block,
                    from,
                    to,
                )
            {
                return false;
            }
        }
        true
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
        let mut mob = Entity::new_mob(id, mob_kind, position);
        mob.dimension = dim_id.to_owned();
        let add_pkt = OutboundPacket::new(
            ids::PLAY_CB_ADD_ENTITY,
            encode_add_entity(id, mob.uuid, mob.entity_type_id as i32, position, 0.0, 0.0),
        );
        self.entities.insert(id, mob);
        self.broadcast_in_dimension(dim_id, add_pkt);
        if let Some(main_hand) = self
            .entities
            .get(&id)
            .and_then(|entity| entity.mob.as_ref())
            .map(|mob| mob.main_hand.clone())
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
        let Some(entity) = self.entities.get_mut(&id) else {
            return false;
        };
        let Some(mob) = entity.mob.as_mut() else {
            return false;
        };
        if mob.main_hand == stack {
            return true;
        }
        mob.main_hand = stack.clone();
        mob.bow_draw_ticks = 0;
        mob.bow_see_ticks = 0;
        mob.bow_strafe_ticks = 0;
        mob.ranged_cooldown = 0;
        mob.repath_cooldown = 0;
        let dim = entity.dimension.clone();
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
        let Some(player) = self
            .entities
            .get(&player_id)
            .and_then(|e| e.player.as_ref())
        else {
            return false;
        };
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
    }

    /// Returns whether `player_id` is wearing at least one piece of golden armor (slots 5..=8).
    pub fn player_wearing_gold_armor(&self, player_id: EntityId) -> bool {
        let Some(player) = self
            .entities
            .get(&player_id)
            .and_then(|e| e.player.as_ref())
        else {
            return false;
        };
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
            .values()
            .filter(|e| {
                e.dimension == dim_id
                    && Some(e.id) != source_id
                    && e.living.is_some_and(|l| !l.dead)
            })
            .filter_map(|e| {
                let dist = e.transform.position.distance_squared(center).sqrt();
                if dist > blast_range {
                    return None;
                }
                let impact = (1.0 - dist / blast_range).max(0.0);
                let dmg = ((impact * impact + impact) * 7.0 * f64::from(radius) + 1.0) as f32;
                Some((e.id, dmg))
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
        let survival_players: Vec<(EntityId, String, Vec3, bool)> = self
            .entities
            .values()
            .filter(|e| {
                e.player.as_ref().is_some_and(|p| {
                    matches!(p.game_mode, GameMode::Survival | GameMode::Adventure)
                }) && e.living.is_some_and(|l| !l.dead)
            })
            .map(|e| {
                (
                    e.id,
                    e.dimension.clone(),
                    e.transform.position,
                    self.player_wearing_gold_armor(e.id),
                )
            })
            .collect();

        // Living non-spectator players (including Creative) for Tempt/Panic goals.
        let visible_players: Vec<(EntityId, String, Vec3)> = self
            .entities
            .values()
            .filter(|e| {
                e.player
                    .as_ref()
                    .is_some_and(|p| p.game_mode != GameMode::Spectator)
                    && e.living.is_some_and(|l| !l.dead)
            })
            .map(|e| (e.id, e.dimension.clone(), e.transform.position))
            .collect();

        let mob_ids: Vec<EntityId> = self
            .entities
            .values()
            .filter(|e| e.kind == EntityKind::Mob && e.active)
            .map(|e| e.id)
            .collect();

        let mut melee_attacks = Vec::new();
        let mut beam_attacks = Vec::new();
        let mut explosions: Vec<(String, EntityId, Vec3, f32)> = Vec::new();
        let mut ranged_shots: Vec<(String, EntityId, Vec3, Vec3, ProjectileKind)> = Vec::new();
        let mut fire_damage: Vec<EntityId> = Vec::new();
        let mut fall_damage: Vec<(EntityId, f32)> = Vec::new();
        type MetadataBroadcast = (String, EntityId, Vec<(u8, EntityDataValue)>);
        let mut metadata_broadcasts: Vec<MetadataBroadcast> = Vec::new();
        let mut particle_broadcasts: Vec<(String, Vec3)> = Vec::new();

        let is_daytime = (0..12_500).contains(&self.day_time.rem_euclid(24_000));

        for mob_id in mob_ids {
            let (mob_kind, dim_id, mob_pos, needs_repath, was_burning) = {
                let Some(entity) = self.entities.get_mut(&mob_id) else {
                    continue;
                };
                let Some(mob) = entity.mob.as_mut() else {
                    continue;
                };
                mob.repath_cooldown = mob.repath_cooldown.saturating_sub(1);
                mob.attack_cooldown = mob.attack_cooldown.saturating_sub(1);
                mob.ranged_cooldown = mob.ranged_cooldown.saturating_sub(1);
                mob.angry_ticks = mob.angry_ticks.saturating_sub(1);
                mob.hurt_by_ticks = mob.hurt_by_ticks.saturating_sub(1);
                if mob.hurt_by_ticks == 0 {
                    mob.hurt_by_target = None;
                }
                mob.panic_ticks = mob.panic_ticks.saturating_sub(1);
                mob.love_ticks = mob.love_ticks.saturating_sub(1);
                mob.stroll_cooldown = mob.stroll_cooldown.saturating_sub(1);
                let burning = mob.fire_ticks > 0;
                if mob.fire_ticks > 0 {
                    mob.fire_ticks = mob.fire_ticks.saturating_sub(1);
                }
                (
                    mob.mob_kind,
                    entity.dimension.clone(),
                    entity.transform.position,
                    mob.repath_cooldown == 0 || mob.path_index >= mob.path.len(),
                    burning,
                )
            };
            self.close_passed_mob_doors(&dim_id, mob_id, mob_kind, mob_pos)
                .await;

            // 1. Undead daylight burning (Zombie / Skeleton in Overworld open sky during daytime)
            if mob_kind.burns_in_daylight() && dim_id == DIM_OVERWORLD && is_daytime {
                let bp = mob_pos.block_pos();
                let sky_light = self.get_sky_light_sync(&dim_id, bp);
                if sky_light == 15 {
                    if let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut()) {
                        mob.fire_ticks = 160;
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
                let feet_state = self.get_world_block_sync(&dim_id, mob_pos.block_pos());
                if GameRegistries::global()
                    .block_name_from_state(feet_state)
                    .is_some_and(|n| n == "minecraft:water")
                {
                    let tp = Vec3::new(mob_pos.x + 8.0, mob_pos.y + 1.0, mob_pos.z + 8.0);
                    if let Some(e) = self.entities.get_mut(&mob_id) {
                        e.set_transform(tp, None, None, true);
                    }
                    particle_broadcasts.push((dim_id.clone(), tp));
                    continue;
                }
            }

            // Gravity for non-flying mobs
            if navigation_kind(mob_kind) == NavigationKind::Ground
                || (mob_kind == MobKind::Drowned
                    && GameRegistries::global()
                        .block_name_from_state(
                            self.get_world_block_sync(&dim_id, mob_pos.block_pos()),
                        )
                        .as_deref()
                        != Some("minecraft:water"))
            {
                let below_bp = BlockPos::new(
                    mob_pos.x.floor() as i32,
                    (mob_pos.y - 0.1).floor() as i32,
                    mob_pos.z.floor() as i32,
                );
                let below_state = self.get_world_block_sync(&dim_id, below_bp);
                if !crate::world::BlockLightTable::global().has_collision(below_state) {
                    let fallen = Vec3::new(mob_pos.x, mob_pos.y - 0.4, mob_pos.z);
                    if let Some(e) = self.entities.get_mut(&mob_id) {
                        e.set_transform(fallen, None, None, false);
                    }
                }
            }

            let spider_dark = if mob_kind == MobKind::Spider {
                let sky = self.get_sky_light_in(&dim_id, mob_pos.block_pos()).await;
                effective_sky_light(sky, self.day_time) < 8
            } else {
                false
            };

            // Nearest survival/adventure player in the SAME dimension within 16 blocks
            let mut nearest = survival_players
                .iter()
                .filter(|(_, pdim, ppos, _)| {
                    *pdim == dim_id
                        && ppos.distance_squared(mob_pos) <= 256.0
                        && (mob_kind != MobKind::Spider || spider_dark)
                })
                .min_by(|(_, _, a, _), (_, _, b, _)| {
                    a.distance_squared(mob_pos)
                        .total_cmp(&b.distance_squared(mob_pos))
                })
                .map(|(pid, _, ppos, gold)| (*pid, *ppos, *gold));

            // Iron golems defend against nearby monsters, excluding creepers.
            if mob_kind == MobKind::IronGolem {
                nearest = self
                    .entities
                    .values()
                    .filter(|e| {
                        e.id != mob_id
                            && e.dimension == dim_id
                            && e.living.is_some_and(|l| !l.dead)
                            && e.mob.as_ref().is_some_and(|m| {
                                m.mob_kind.is_hostile()
                                    && !matches!(m.mob_kind, MobKind::Creeper | MobKind::Ghast)
                            })
                            && e.transform.position.distance_squared(mob_pos) <= 256.0
                    })
                    .min_by(|a, b| {
                        a.transform
                            .position
                            .distance_squared(mob_pos)
                            .total_cmp(&b.transform.position.distance_squared(mob_pos))
                    })
                    .map(|e| (e.id, e.transform.position, false));
            }

            // Paper target selectors prefer players, then species-specific living targets.
            if mob_kind == MobKind::Drowned && is_daytime {
                nearest = nearest.filter(|(_, target_pos, _)| {
                    GameRegistries::global()
                        .block_name_from_state(
                            self.get_world_block_sync(&dim_id, target_pos.block_pos()),
                        )
                        .as_deref()
                        == Some("minecraft:water")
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
                    nearest = self
                        .entities
                        .values()
                        .filter(|entity| {
                            entity.id != mob_id
                                && entity.dimension == dim_id
                                && entity
                                    .mob
                                    .as_ref()
                                    .is_some_and(|mob| mob.mob_kind == target_kind)
                                && entity.living.is_some_and(|living| !living.dead)
                                && entity.transform.position.distance_squared(mob_pos) <= 256.0
                                && (mob_kind != MobKind::Drowned
                                    || !is_daytime
                                    || GameRegistries::global()
                                        .block_name_from_state(self.get_world_block_sync(
                                            &dim_id,
                                            entity.transform.position.block_pos(),
                                        ))
                                        .as_deref()
                                        == Some("minecraft:water"))
                        })
                        .min_by(|a, b| {
                            a.transform
                                .position
                                .distance_squared(mob_pos)
                                .total_cmp(&b.transform.position.distance_squared(mob_pos))
                        })
                        .map(|entity| (entity.id, entity.transform.position, false));
                    if nearest.is_some() {
                        break;
                    }
                }
            }
            if mob_kind == MobKind::Spider && !spider_dark {
                let previous = self
                    .entities
                    .get(&mob_id)
                    .and_then(|e| e.mob.as_ref())
                    .and_then(|mob| mob.target_entity);
                let abandon =
                    crate::world::noise::coord_hash(self.current_tick as i64, mob_id, 3, 7)
                        .is_multiple_of(100);
                if abandon {
                    if let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut()) {
                        mob.target_entity = None;
                        mob.path.clear();
                        mob.path_index = 0;
                    }
                } else if let Some(target) = previous
                    .and_then(|id| self.entities.get(&id))
                    .filter(|e| {
                        e.dimension == dim_id && e.living.is_some_and(|living| !living.dead)
                    })
                    .filter(|e| {
                        e.player.as_ref().is_none_or(|player| {
                            matches!(player.game_mode, GameMode::Survival | GameMode::Adventure)
                        })
                    })
                {
                    nearest = Some((target.id, target.transform.position, false));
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
            ) && let Some(attacker) = self
                .entities
                .get(&mob_id)
                .and_then(|entity| entity.mob.as_ref())
                .filter(|mob| mob.hurt_by_ticks > 0)
                .and_then(|mob| mob.hurt_by_target)
                .and_then(|attacker_id| self.entities.get(&attacker_id))
                .filter(|attacker| {
                    attacker.dimension == dim_id
                        && attacker.living.is_some_and(|living| !living.dead)
                })
                .filter(|attacker| {
                    mob_kind != MobKind::Drowned
                        || !is_daytime
                        || GameRegistries::global()
                            .block_name_from_state(self.get_world_block_sync(
                                &dim_id,
                                attacker.transform.position.block_pos(),
                            ))
                            .as_deref()
                            == Some("minecraft:water")
                })
            {
                nearest = Some((attacker.id, attacker.transform.position, false));
            }
            if mob_kind == MobKind::Spider
                && let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
            {
                let target = nearest.map(|(id, _, _)| id);
                if mob.target_entity != target {
                    mob.target_entity = target;
                    mob.path.clear();
                    mob.path_index = 0;
                    mob.repath_cooldown = 0;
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
                MobKind::Wolf => self
                    .entities
                    .get(&mob_id)
                    .and_then(|e| e.mob.as_ref())
                    .is_some_and(|m| m.owner_uuid.is_none() && m.angry_ticks > 0),
                MobKind::Piglin => nearest.is_some_and(|(_, _, gold)| !gold),
                MobKind::ZombifiedPiglin | MobKind::Enderman => self
                    .entities
                    .get(&mob_id)
                    .and_then(|e| e.mob.as_ref())
                    .is_some_and(|m| m.angry_ticks > 0),
                MobKind::Spider => nearest.is_some(),
                _ => mob_kind.is_hostile(),
            };

            let skeleton_uses_bow = mob_kind == MobKind::Skeleton
                && self
                    .entities
                    .get(&mob_id)
                    .and_then(|entity| entity.mob.as_ref())
                    .is_some_and(|mob| mob.holds_bow());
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
                && let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
            {
                let definitions = [GoalDefinition {
                    goal,
                    priority: 2,
                    flags: GOAL_MOVE | GOAL_LOOK,
                    interruptible: true,
                }];
                let changes = mob.goal_selector.update(
                    &definitions,
                    |candidate| candidate == goal,
                    |candidate| candidate == goal,
                );
                if !changes.stopped.is_empty() {
                    mob.path.clear();
                    mob.path_index = 0;
                }
            }
            if matches!(
                mob_kind,
                MobKind::Zombie
                    | MobKind::ZombieVillager
                    | MobKind::Drowned
                    | MobKind::Skeleton
                    | MobKind::WitherSkeleton
            ) && let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
            {
                mob.attack_goal_ticks = if combat_goal.is_some() {
                    mob.attack_goal_ticks.saturating_add(1)
                } else {
                    0
                };
                let aggressive = match mob_kind {
                    MobKind::Zombie | MobKind::ZombieVillager | MobKind::Drowned => {
                        mob.attack_goal_ticks >= 5 && mob.attack_cooldown < 10
                    }
                    _ => combat_goal.is_some(),
                };
                if mob.aggressive != aggressive {
                    mob.aggressive = aggressive;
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
            if mob_kind == MobKind::Creeper {
                let dist_sq = nearest.map(|(_, pos, _)| mob_pos.distance_squared(pos));
                let was_swelling = self
                    .entities
                    .get(&mob_id)
                    .and_then(|e| e.mob.as_ref())
                    .is_some_and(|mob| mob.creeper_swell_dir == 1);
                let can_swell = nearest.is_some_and(|(_, target_pos, _)| {
                    dist_sq.is_some_and(|distance| {
                        distance <= 49.0 && (distance <= 9.0 || was_swelling)
                    }) && self.mob_has_line_of_sight(
                        &dim_id,
                        Vec3::new(mob_pos.x, mob_pos.y + 1.4, mob_pos.z),
                        Vec3::new(target_pos.x, target_pos.y + 1.1, target_pos.z),
                    )
                });
                let direction = if can_swell { 1 } else { -1 };
                if let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut()) {
                    if mob.creeper_swell_dir != direction {
                        mob.creeper_swell_dir = direction;
                        metadata_broadcasts.push((
                            dim_id.clone(),
                            mob_id,
                            vec![(DATA_CREEPER_SWELL_DIR, EntityDataValue::VarInt(direction))],
                        ));
                    }
                    if can_swell {
                        mob.creeper_fuse = mob.creeper_fuse.saturating_add(1);
                        if mob.creeper_fuse >= 30 {
                            explosions.push((
                                dim_id.clone(),
                                mob_id,
                                mob_pos,
                                if mob.creeper_powered { 6.0 } else { 3.0 },
                            ));
                            continue;
                        }
                    } else {
                        mob.creeper_fuse = mob.creeper_fuse.saturating_sub(1);
                    }
                }
                if can_swell {
                    continue; // CreeperSwellGoal stops navigation until it loses the target.
                }
            }

            // 2b. Sitting pets stay put; leashed mobs follow their holder.
            let (is_sitting, leashed_to) = self
                .entities
                .get(&mob_id)
                .and_then(|e| e.mob.as_ref())
                .map(|m| (m.sitting, m.leashed_to))
                .unwrap_or((false, None));
            if is_sitting {
                continue;
            }
            if let Some(holder_id) = leashed_to
                && let Some(hpos) = self.entities.get(&holder_id).map(|e| e.transform.position)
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
                    if let Some(e) = self.entities.get_mut(&mob_id) {
                        e.transform.position = next_pos;
                        e.dirty_transform = true;
                    }
                    continue;
                }
            }

            if mob_kind == MobKind::Guardian {
                let beam_target = nearest.filter(|(_, pos, _)| {
                    mob_pos.distance_squared(*pos) > 9.0
                        && self.mob_has_line_of_sight(
                            &dim_id,
                            Vec3::new(mob_pos.x, mob_pos.y + 0.5, mob_pos.z),
                            Vec3::new(pos.x, pos.y + 1.0, pos.z),
                        )
                });
                let previous = self
                    .entities
                    .get(&mob_id)
                    .and_then(|e| e.mob.as_ref())
                    .and_then(|m| m.target_entity);
                if let Some((target, _, _)) = beam_target {
                    let mut fired = false;
                    if let Some(m) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut()) {
                        if previous != Some(target) {
                            m.guardian_beam_ticks = 0;
                            m.target_entity = Some(target);
                        }
                        m.guardian_beam_ticks += 1;
                        fired = m.guardian_beam_ticks >= 80;
                        if fired {
                            m.guardian_beam_ticks = 0;
                            m.target_entity = None;
                        }
                    }
                    if previous != Some(target) {
                        metadata_broadcasts.push((
                            dim_id.clone(),
                            mob_id,
                            vec![(DATA_GUARDIAN_ATTACK_TARGET, EntityDataValue::VarInt(target))],
                        ));
                    }
                    if fired {
                        beam_attacks.push((mob_id, target));
                        metadata_broadcasts.push((
                            dim_id.clone(),
                            mob_id,
                            vec![(DATA_GUARDIAN_ATTACK_TARGET, EntityDataValue::VarInt(0))],
                        ));
                    }
                    continue;
                }
                if previous.is_some() {
                    if let Some(m) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut()) {
                        m.guardian_beam_ticks = 0;
                        m.target_entity = None;
                    }
                    metadata_broadcasts.push((
                        dim_id.clone(),
                        mob_id,
                        vec![(DATA_GUARDIAN_ATTACK_TARGET, EntityDataValue::VarInt(0))],
                    ));
                }
            }

            // 3. RangedBowGoal (Skeleton, Blaze, Ghast, Witch)
            if skeleton_uses_bow
                || matches!(mob_kind, MobKind::Blaze | MobKind::Ghast | MobKind::Witch)
            {
                if let Some((_, target_pos, _)) = nearest {
                    let dist_sq = mob_pos.distance_squared(target_pos);
                    let visible = dist_sq <= 225.0
                        && self.mob_has_line_of_sight(
                            &dim_id,
                            Vec3::new(mob_pos.x, mob_pos.y + 1.5, mob_pos.z),
                            Vec3::new(target_pos.x, target_pos.y + 1.1, target_pos.z),
                        );
                    let hard_difficulty = self.level_data.difficulty == 3;
                    let ready = self
                        .entities
                        .get_mut(&mob_id)
                        .and_then(|e| e.mob.as_mut())
                        .is_some_and(|m| {
                            if mob_kind == MobKind::Skeleton {
                                m.bow_see_ticks = if visible {
                                    m.bow_see_ticks.saturating_add(1).min(20)
                                } else {
                                    m.bow_see_ticks.saturating_sub(1).max(-61)
                                };
                                if m.bow_see_ticks <= -60 {
                                    m.bow_draw_ticks = 0;
                                }
                                if !visible {
                                    m.bow_strafe_ticks = 0;
                                }
                                if !visible || m.ranged_cooldown != 0 {
                                    return false;
                                }
                                m.bow_draw_ticks = m.bow_draw_ticks.saturating_add(1);
                                if m.bow_draw_ticks < 20 {
                                    return false;
                                }
                                m.bow_draw_ticks = 0;
                                m.ranged_cooldown = if hard_difficulty { 20 } else { 40 };
                                true
                            } else if visible && dist_sq >= 25.0 && m.ranged_cooldown == 0 {
                                m.ranged_cooldown = 40;
                                true
                            } else {
                                false
                            }
                        });
                    if ready {
                        let origin = Vec3::new(mob_pos.x, mob_pos.y + 1.5, mob_pos.z);
                        let h_dist =
                            ((target_pos.x - origin.x).hypot(target_pos.z - origin.z)).max(0.1);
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
                        let vel =
                            Vec3::new(aim.x / len * 1.4, aim.y / len * 1.4, aim.z / len * 1.4);
                        let proj_kind = match mob_kind {
                            MobKind::Blaze => ProjectileKind::SmallFireball,
                            MobKind::Ghast => ProjectileKind::LargeFireball,
                            MobKind::Witch => ProjectileKind::SplashPotion,
                            _ => ProjectileKind::Arrow,
                        };
                        ranged_shots.push((dim_id.clone(), mob_id, origin, vel, proj_kind));
                    }
                    if visible && mob_kind == MobKind::Skeleton {
                        let see_ticks = self
                            .entities
                            .get(&mob_id)
                            .and_then(|e| e.mob.as_ref())
                            .map_or(0, |m| m.bow_see_ticks);
                        if see_ticks >= 20 {
                            let strafe_roll = crate::world::noise::coord_hash(
                                self.current_tick as i64,
                                mob_id,
                                0,
                                0,
                            );
                            let back_roll = crate::world::noise::coord_hash(
                                self.current_tick as i64,
                                mob_id,
                                1,
                                0,
                            );
                            let (clockwise, backwards) = self
                                .entities
                                .get_mut(&mob_id)
                                .and_then(|e| e.mob.as_mut())
                                .map(|mob| {
                                    mob.bow_strafe_ticks = mob.bow_strafe_ticks.saturating_add(1);
                                    if mob.bow_strafe_ticks >= 20 {
                                        mob.bow_strafe_ticks = 0;
                                        if strafe_roll % 10 < 3 {
                                            mob.bow_strafe_clockwise = !mob.bow_strafe_clockwise;
                                        }
                                        if back_roll % 10 < 3 {
                                            mob.bow_strafe_backwards = !mob.bow_strafe_backwards;
                                        }
                                    }
                                    if dist_sq > 225.0 * 0.75 {
                                        mob.bow_strafe_backwards = false;
                                    }
                                    if dist_sq < 225.0 * 0.25 {
                                        mob.bow_strafe_backwards = true;
                                    }
                                    (mob.bow_strafe_clockwise, mob.bow_strafe_backwards)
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
                            if self.mob_can_occupy(&dim_id, mob_kind, step.block_pos())
                                && self.mob_body_clear_at(&dim_id, mob_kind, step)
                                && let Some(entity) = self.entities.get_mut(&mob_id)
                            {
                                entity.set_transform(
                                    step,
                                    Some((-dx).atan2(dz).to_degrees() as f32),
                                    None,
                                    true,
                                );
                            }
                            continue;
                        }
                    } else if visible && dist_sq >= 64.0 {
                        continue; // Other ranged mobs hold standoff range 8..15 blocks.
                    }
                } else if mob_kind == MobKind::Skeleton
                    && let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                {
                    mob.bow_see_ticks = 0;
                    mob.bow_draw_ticks = 0;
                    mob.bow_strafe_ticks = 0;
                }
            }

            if !should_aggro || nearest.is_none() {
                // Drive idle/passive/neutral goals: Panic > Tempt > RandomStroll
                let owner_pos = self
                    .entities
                    .get(&mob_id)
                    .and_then(|e| e.mob.as_ref())
                    .and_then(|m| m.owner_uuid)
                    .and_then(|owner| {
                        self.entities.values().find(|e| {
                            e.uuid == owner && e.dimension == dim_id && e.player.is_some()
                        })
                    })
                    .map(|e| e.transform.position);
                let nearest_visible = visible_players
                    .iter()
                    .filter(|(_, pdim, ppos)| {
                        *pdim == dim_id && ppos.distance_squared(mob_pos) <= 256.0
                    })
                    .min_by(|(_, _, a), (_, _, b)| {
                        a.distance_squared(mob_pos)
                            .total_cmp(&b.distance_squared(mob_pos))
                    })
                    .map(|(pid, _, ppos)| (*pid, *ppos));

                let (panic_ticks, stroll_ready, active_waypoint) = self
                    .entities
                    .get(&mob_id)
                    .and_then(|e| e.mob.as_ref())
                    .map(|m| {
                        let wp = m.path.get(m.path_index).copied();
                        (m.panic_ticks, m.stroll_cooldown == 0, wp)
                    })
                    .unwrap_or((0, false, None));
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
                if let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut()) {
                    let changes = mob.goal_selector.update(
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
                        mob.path.clear();
                        mob.path_index = 0;
                    }
                    active_goal = [
                        MobGoal::Panic,
                        MobGoal::TemptAndBreed,
                        MobGoal::FollowOwner,
                        MobGoal::RandomStroll,
                    ]
                    .into_iter()
                    .find(|goal| mob.goal_selector.is_running(*goal));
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
                                + if navigation_kind(mob_kind) == NavigationKind::Ground {
                                    0
                                } else {
                                    ((h >> 24) & 3) as i32 - 1
                                },
                            (mob_pos.z + angle.sin() * dist).floor() as i32,
                        );
                        if let Some(m) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                        {
                            m.path = vec![wp];
                            m.path_index = 0;
                            m.stroll_cooldown = 40 + ((h >> 16) & 0x3F) as u16;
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
                        let dy = if navigation_kind(mob_kind) == NavigationKind::Ground {
                            0.0
                        } else {
                            f64::from(wp.y) - mob_pos.y
                        };
                        let dist = dx.hypot(dz).hypot(dy);
                        if dist <= 0.4 {
                            if let Some(m) =
                                self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                            {
                                m.path.clear();
                                m.path_index = 0;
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
                    if self.mob_can_occupy(&dim_id, mob_kind, next_bp) {
                        let yaw = (next_pos.z - mob_pos.z)
                            .atan2(next_pos.x - mob_pos.x)
                            .to_degrees() as f32
                            - 90.0;
                        if let Some(entity) = self.entities.get_mut(&mob_id) {
                            entity.set_transform(next_pos, Some(yaw), Some(0.0), true);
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
                    } else if let Some(m) =
                        self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                    {
                        // Blocked by obstacle or drop-off: abandon current stroll waypoint.
                        m.path.clear();
                        m.path_index = 0;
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
                if let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                    && mob.attack_cooldown == 0
                {
                    mob.attack_cooldown = 20;
                    melee_attacks.push((mob_id, target_id, mob_kind.attack_damage()));
                }
                continue;
            }

            // 5. Bounded A* through the full target acquisition range. Cache nodes lazily.
            if needs_repath {
                let nav = navigation_kind(mob_kind);
                let start_block = if matches!(
                    nav,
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
                    nav,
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
                let mut cost_cache = HashMap::new();
                let max_fall = self
                    .entities
                    .get(&mob_id)
                    .and_then(|entity| entity.living)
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
                let on_rail = [start_block, start_block.offset(0, -1, 0)]
                    .into_iter()
                    .any(|p| {
                        BlockPathTypeTable::global().type_id(self.get_world_block_sync(&dim_id, p))
                            == path_type::RAIL
                    });
                let path = find_path_with_neighbors(
                    start_block,
                    goal_block,
                    512,
                    |p| {
                        if (p.x - start_block.x).abs() > 18
                            || (p.z - start_block.z).abs() > 18
                            || (p.y - start_block.y).abs() > vertical_limit
                        {
                            return None;
                        }
                        *cost_cache
                            .entry(p)
                            .or_insert_with(|| self.mob_path_cost(&dim_id, mob_kind, p, on_rail))
                    },
                    |current, out| {
                        nav.neighbors(current, out);
                        if matches!(nav, NavigationKind::Ground | NavigationKind::Climber)
                            && max_fall > 3
                        {
                            for (dx, dz) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
                                for fall in 4..=max_fall {
                                    let next = current.offset(dx, -fall, dz);
                                    if self.mob_node_y(&dim_id, mob_kind, next).is_some() {
                                        out.push(next);
                                        break;
                                    }
                                }
                            }
                        }
                        if matches!(nav, NavigationKind::Air | NavigationKind::Water) {
                            out.retain(|&next| {
                                self.mob_transition_clear(&dim_id, mob_kind, current, next)
                            });
                        } else if matches!(nav, NavigationKind::Ground | NavigationKind::Climber) {
                            out.retain(|&next| {
                                self.mob_ground_edge_clear(
                                    &dim_id, mob_kind, current, next, max_fall,
                                )
                            });
                        }
                    },
                );
                if let Some(path) = path
                    && let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                {
                    if mob.target_entity != Some(target_id) {
                        mob.reset_navigation_progress();
                    }
                    mob.target_entity = Some(target_id);
                    mob.path = path;
                    mob.path_index = 0;
                    mob.repath_cooldown = 10 + (mob_id.unsigned_abs() as u16 % 5);
                } else if let Some(mob) =
                    self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                {
                    mob.path.clear();
                    mob.path_index = 0;
                    mob.repath_cooldown = 10;
                    mob.reset_navigation_progress();
                }
            }

            let next_waypoint = self
                .entities
                .get(&mob_id)
                .and_then(|e| e.mob.as_ref())
                .and_then(|m| m.path.get(m.path_index))
                .copied();
            if let Some(wp) = next_waypoint {
                if mob_pos.distance_squared(Vec3::new(
                    f64::from(wp.x) + 0.5,
                    f64::from(wp.y),
                    f64::from(wp.z) + 0.5,
                )) <= 4.0
                {
                    if let Some(door) = self.open_mob_door(&dim_id, mob_kind, wp).await
                        && let Some(mob) =
                            self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                        && !mob.opened_doors.iter().any(|visit| visit.pos == door)
                    {
                        mob.opened_doors.push(DoorVisit {
                            pos: door,
                            approach: mob_pos,
                        });
                    }
                }
                if !self.mob_can_occupy(&dim_id, mob_kind, wp) {
                    if let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut()) {
                        mob.path.clear();
                        mob.path_index = 0;
                        mob.repath_cooldown = 0;
                        mob.reset_navigation_progress();
                    }
                    continue;
                }
            } else if let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut()) {
                mob.reset_navigation_progress();
            }
            let waypoint_pos = next_waypoint.and_then(|wp| {
                self.mob_node_y(&dim_id, mob_kind, wp).map(|y| {
                    let mut center = self.mob_node_center(&dim_id, mob_kind, wp);
                    center.y = y;
                    center
                })
            });
            let water_landing = next_waypoint.is_some_and(|wp| {
                GameRegistries::global()
                    .block_name_from_state(self.get_world_block_sync(&dim_id, wp))
                    .as_deref()
                    == Some("minecraft:water")
            });
            if let Some(wp) = next_waypoint
                && let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                && mob.navigation_stuck(mob_pos, mob_kind.move_speed(), wp)
            {
                continue;
            }
            if let Some(entity) = self.entities.get_mut(&mob_id)
                && let Some(mob) = entity.mob.as_mut()
                && let Some(wp_pos) = waypoint_pos
            {
                let dx = wp_pos.x - mob_pos.x;
                let dy = wp_pos.y - mob_pos.y;
                let dz = wp_pos.z - mob_pos.z;
                let dist = if navigation_kind(mob_kind) == NavigationKind::Ground {
                    dx.hypot(dz)
                } else {
                    dx.hypot(dz).hypot(dy)
                };
                let speed = mob_kind.move_speed();
                let (next_pos, yaw) = if dist <= speed {
                    mob.path_index += 1;
                    (wp_pos, (-dx).atan2(dz).to_degrees() as f32)
                } else {
                    let next = Vec3::new(
                        mob_pos.x + dx / dist * speed,
                        if navigation_kind(mob_kind) == NavigationKind::Ground {
                            wp_pos.y
                        } else {
                            mob_pos.y + dy / dist * speed
                        },
                        mob_pos.z + dz / dist * speed,
                    );
                    (next, (-dx).atan2(dz).to_degrees() as f32)
                };
                let drop = mob_pos.y - next_pos.y;
                if navigation_kind(mob_kind) == NavigationKind::Ground
                    && !water_landing
                    && drop > 3.0
                {
                    fall_damage.push((mob_id, crate::entity::calculate_fall_damage(drop)));
                }
                entity.set_transform(
                    next_pos,
                    Some(yaw),
                    Some(0.0),
                    navigation_kind(mob_kind) == NavigationKind::Ground,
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
            let is_wither_skeleton = self
                .entities
                .get(&mob_id)
                .and_then(|e| e.mob.as_ref())
                .is_some_and(|m| m.mob_kind == MobKind::WitherSkeleton);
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
                && let Some(projectile) = self
                    .entities
                    .get_mut(&id)
                    .and_then(|e| e.projectile.as_mut())
            {
                projectile.potion_name = Some("minecraft:poison".to_owned());
            }
        }
        for (dim, creeper_id, pos, radius) in explosions {
            self.entities.remove(&creeper_id);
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

    /// Synchronously reads cached sky light at `pos` in `dim_id` (0 if unloaded or skylight-less).
    pub(super) fn get_sky_light_sync(&self, dim_id: &str, pos: BlockPos) -> u8 {
        let Some(dim) = self.dimensions.get(dim_id) else {
            return 0;
        };
        let Some(handle) = dim.chunks.get_loaded_sync(pos.chunk_pos()) else {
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
            let Some(e) = self.entities.get_mut(&mob_id) else {
                return;
            };
            let Some(m) = e.mob.as_mut() else {
                return;
            };
            if m.mob_kind != MobKind::Enderman {
                return;
            }
            m.angry_ticks = 600;
            e.dimension.clone()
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
        if let Some(mob) = self.entities.get_mut(&id).and_then(|e| e.mob.as_mut()) {
            mob.is_baby = true;
            mob.persistence_required = true;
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
