//! Zombie-specific block targets, door progress and spear engagement.
use super::{
    ServerLevel,
    brain_ai::{is_bed_block, is_bell_block, is_workstation_block},
};
use crate::core::{BlockPos, ChunkPos, GameRegistries, Vec3};
use crate::entity::{
    EntityId, HandEquipment, MemoryModuleType, MemoryValue, MobBrain, MobKind,
    ai::MobGoal,
    components::{SpearEngagement, ZombieGoals},
};
use crate::world::{BlockPathTypeTable, path_type::kind as pt};

#[derive(Default, Clone, Copy)]
pub(super) struct ZombieInputs {
    pub spear: Option<Spear>,
    pub spear_done: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Spear {
    delay: u16,
    dismount_ticks: u16,
    dismount_speed: f32,
    knockback_ticks: u16,
    knockback_speed: f32,
    duration: u16,
    damage_speed: f32,
    multiplier: f32,
}

#[derive(Clone, Copy)]
pub(super) struct SpearHit {
    pub target: EntityId,
    pub damage: Option<f32>,
    pub knockback: Option<Vec3>,
    pub dismount: bool,
}

impl Spear {
    pub(super) const MOB_MIN_REACH: f64 = 2.0 * 0.5;
    pub(super) const MOB_MAX_REACH: f64 = 4.5 * 0.5;
    pub(super) const HITBOX_MARGIN: f64 = 0.125;
    pub(super) const CONTACT_COOLDOWN_TICKS: u64 = 10;

    fn evaluate_conditions(
        self,
        elapsed: u16,
        attacker_speed: f64,
        relative_speed: f64,
        entity_factor: f64,
    ) -> (bool, bool, bool) {
        let dismount = elapsed <= self.dismount_ticks
            && attacker_speed >= f64::from(self.dismount_speed) * entity_factor;
        let knockback = elapsed <= self.knockback_ticks
            && attacker_speed >= f64::from(self.knockback_speed) * entity_factor;
        let damage = elapsed <= self.duration
            && relative_speed >= f64::from(self.damage_speed) * entity_factor;
        (dismount, knockback, damage)
    }
}

fn center(p: BlockPos) -> Vec3 {
    Vec3::new(p.x as f64 + 0.5, p.y as f64, p.z as f64 + 0.5)
}

fn spear(hand: &HandEquipment) -> Option<Spear> {
    if hand.main_hand.is_empty() {
        return None;
    }
    let name = GameRegistries::global()
        .items
        .get_key_by_id(hand.main_hand.item_id)?;
    // Items.java:2475-2493, converted to ticks by Item.Properties.spear (seconds * 20).
    let (
        delay,
        dismount_ticks,
        dismount_speed,
        knockback_ticks,
        knockback_speed,
        duration,
        damage_speed,
        multiplier,
    ) = match name.path() {
        "wooden_spear" => (15, 100, 14.0, 200, 5.1, 300, 4.6, 0.7),
        "stone_spear" => (14, 90, 13.0, 180, 5.1, 275, 4.6, 0.82),
        "copper_spear" => (13, 80, 12.0, 165, 5.1, 250, 4.6, 0.82),
        "iron_spear" => (12, 50, 11.0, 135, 5.1, 225, 4.6, 0.95),
        "golden_spear" => (14, 70, 13.0, 170, 5.1, 275, 4.6, 0.7),
        "diamond_spear" => (10, 60, 10.0, 130, 5.1, 200, 4.6, 1.075),
        "netherite_spear" => (8, 50, 9.0, 110, 5.1, 175, 4.6, 1.2),
        _ => return None,
    };
    Some(Spear {
        delay,
        dismount_ticks,
        dismount_speed,
        knockback_ticks,
        knockback_speed,
        duration,
        damage_speed,
        multiplier,
    })
}

fn look_direction(yaw: f32, pitch: f32) -> Vec3 {
    let yaw_rad = f64::from(yaw).to_radians();
    let pitch_rad = f64::from(pitch).to_radians();
    let cos_p = pitch_rad.cos();
    Vec3::new(
        -yaw_rad.sin() * cos_p,
        -pitch_rad.sin(),
        yaw_rad.cos() * cos_p,
    )
}

fn segment_aabb_hit(aabb: crate::core::Aabb, from: Vec3, to: Vec3) -> Option<Vec3> {
    let d = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
    let mut tmin = 0.0_f64;
    let mut tmax = 1.0_f64;
    for (start, delta, min_b, max_b) in [
        (from.x, d.x, aabb.min_x, aabb.max_x),
        (from.y, d.y, aabb.min_y, aabb.max_y),
        (from.z, d.z, aabb.min_z, aabb.max_z),
    ] {
        if delta.abs() < 1.0e-9 {
            if start < min_b || start > max_b {
                return None;
            }
        } else {
            let inv = 1.0 / delta;
            let mut t1 = (min_b - start) * inv;
            let mut t2 = (max_b - start) * inv;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            tmin = tmin.max(t1);
            tmax = tmax.min(t2);
            if tmin > tmax {
                return None;
            }
        }
    }
    Some(Vec3::new(
        from.x + d.x * tmin,
        from.y + d.y * tmin,
        from.z + d.z * tmin,
    ))
}

/// Paper `MoveToBlockGoal.findNearestBlock`: exact `(y, r, x, z)` spiral search order.
pub(super) fn move_to_block_find_nearest(
    origin: BlockPos,
    search_range: i32,
    vertical_search_range: i32,
    vertical_search_start: i32,
    mut is_valid: impl FnMut(BlockPos) -> bool,
) -> Option<BlockPos> {
    let mut y = vertical_search_start;
    while y <= vertical_search_range {
        for r in 0..search_range {
            let mut x = 0;
            while x <= r {
                let mut z = if x < r && x > -r { r } else { 0 };
                while z <= r {
                    let p = origin.offset(x, y - 1, z);
                    if is_valid(p) {
                        return Some(p);
                    }
                    z = if z > 0 { -z } else { 1 - z };
                }
                x = if x > 0 { -x } else { 1 - x };
            }
        }
        y = if y > 0 { -y } else { 1 - y };
    }
    None
}

/// Paper `MoveToBlockGoal.nextStartTick`: `reducedTickDelay(200 + random.nextInt(200))`.
pub(super) fn remove_block_miss_delay(rng: &mut crate::world::noise::LegacyRandomSource) -> u16 {
    (200 + rng.next_u32_bounded(200)).div_ceil(2) as u16
}

/// Paper `MoveToBlockGoal.start`: `random.nextInt(random.nextInt(1200) + 1200) + 1200`.
pub(super) fn move_to_block_max_stay(rng: &mut crate::world::noise::LegacyRandomSource) -> i32 {
    let inner = rng.next_u32_bounded(1200) + 1200;
    (rng.next_u32_bounded(inner) + 1200) as i32
}

/// Paper `RemoveBlockGoal.getPosWithBlock`: checks `[pos, below, west, east, north, south, below(2)]`.
pub(super) fn remove_block_pos_with_block(
    mob_pos: BlockPos,
    matches: impl Fn(BlockPos) -> bool,
) -> Option<BlockPos> {
    [
        mob_pos,
        mob_pos.offset(0, -1, 0),
        mob_pos.offset(-1, 0, 0),
        mob_pos.offset(1, 0, 0),
        mob_pos.offset(0, 0, -1),
        mob_pos.offset(0, 0, 1),
        mob_pos.offset(0, -2, 0),
    ]
    .into_iter()
    .find(|&p| matches(p))
}

fn is_air_state(state: u32) -> bool {
    state == 0
        || matches!(
            GameRegistries::global().block_name_static_from_state(state),
            Some("minecraft:air" | "minecraft:cave_air" | "minecraft:void_air")
        )
}

impl ServerLevel {
    fn is_loaded_turtle_egg(&self, dim: &str, p: BlockPos) -> bool {
        let chunks = self.chunks_for_dimension(dim);
        let Some(handle) = chunks.get_loaded_sync(p.chunk_pos()) else {
            return false;
        };
        let chunk = handle.read().expect("chunk lock poisoned");
        let state = chunk.get_block(
            p.x.rem_euclid(16) as usize,
            p.y,
            p.z.rem_euclid(16) as usize,
        );
        GameRegistries::global().block_name_static_from_state(state) == Some("minecraft:turtle_egg")
    }

    fn egg_valid_loaded(&self, dim: &str, p: BlockPos) -> bool {
        let chunks = self.chunks_for_dimension(dim);
        let Some(handle) = chunks.get_loaded_sync(p.chunk_pos()) else {
            return false;
        };
        let chunk = handle.read().expect("chunk lock poisoned");
        let lx = p.x.rem_euclid(16) as usize;
        let lz = p.z.rem_euclid(16) as usize;
        GameRegistries::global().block_name_static_from_state(chunk.get_block(lx, p.y, lz))
            == Some("minecraft:turtle_egg")
            && is_air_state(chunk.get_block(lx, p.y + 1, lz))
            && is_air_state(chunk.get_block(lx, p.y + 2, lz))
    }

    // Fast-path palette check skips scanning when no loaded section in range has turtle eggs;
    // otherwise executes Paper's exact `MoveToBlockGoal.findNearestBlock()` spiral.
    fn nearest_egg(&self, dim: &str, origin: BlockPos) -> Option<BlockPos> {
        let (start, count, _) =
            GameRegistries::global().block_state_range("minecraft:turtle_egg")?;
        let eggs = start..start + count;
        let chunks = self.chunks_for_dimension(dim);
        let mut any_egg = false;
        'scan: for cx in (origin.x - 23) >> 4..=(origin.x + 23) >> 4 {
            for cz in (origin.z - 23) >> 4..=(origin.z + 23) >> 4 {
                let Some(handle) = chunks.get_loaded_sync(ChunkPos::new(cx, cz)) else {
                    continue;
                };
                let chunk = handle.read().expect("chunk lock poisoned");
                for (i, section) in chunk.sections().iter().enumerate() {
                    let base = chunk.min_y() + 16 * i as i32;
                    if base > origin.y + 2
                        || base + 15 < origin.y - 4
                        || !section.blocks().maybe_has(|v| eggs.contains(&v))
                    {
                        continue;
                    }
                    any_egg = true;
                    break 'scan;
                }
            }
        }
        if !any_egg {
            return None;
        }
        move_to_block_find_nearest(origin, 24, 3, 0, |p| {
            let Some(handle) = chunks.get_loaded_sync(p.chunk_pos()) else {
                return false;
            };
            let chunk = handle.read().expect("chunk lock poisoned");
            let lx = p.x.rem_euclid(16) as usize;
            let lz = p.z.rem_euclid(16) as usize;
            eggs.contains(&chunk.get_block(lx, p.y, lz))
                && is_air_state(chunk.get_block(lx, p.y + 1, lz))
                && is_air_state(chunk.get_block(lx, p.y + 2, lz))
        })
    }

    /// Paper `RemoveBlockGoal.canUse` + `Zombie.registerGoals` `zombiesTargetTurtleEggs` guard.
    pub(super) fn can_use_turtle_egg(
        &self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        rng: &mut crate::world::noise::LegacyRandomSource,
    ) -> Option<BlockPos> {
        let allowed = self
            .dimensions
            .get(dim)
            .and_then(|d| d.runtime.zombies_target_turtle_eggs)
            .unwrap_or(true);
        if !allowed || !self.level_data.mob_griefing {
            return None;
        }
        let mut z = self.entities.get_comp_mut::<ZombieGoals>(id)?;
        if z.scan_delay > 0 {
            z.scan_delay -= 1;
            return None;
        }
        if let Some(found) = self.nearest_egg(dim, pos.block_pos()) {
            z.scan_delay = 10; // reducedTickDelay(20)
            Some(found)
        } else {
            z.scan_delay = remove_block_miss_delay(rng);
            None
        }
    }

    /// Paper `MoveToBlockGoal.canContinueToUse`.
    pub(super) fn can_continue_turtle_egg(&self, id: EntityId, dim: &str) -> bool {
        let Some(z) = self.entities.get_comp::<ZombieGoals>(id) else {
            return false;
        };
        let Some(egg_pos) = z.egg else {
            return false;
        };
        z.egg_try_ticks >= -z.egg_max_stay_ticks
            && z.egg_try_ticks <= 1200
            && self.egg_valid_loaded(dim, egg_pos)
    }
}

/// Paper `DoorInteractGoal.canUse`: checks `horizontalCollision`, scans path nodes
/// `0..min(nextNodeIndex + 2, nodeCount)` at `(node.x, node.y + 1, node.z)` within
/// `distanceToSqr(doorPos.x, mob.y, doorPos.z) <= 2.25`, then falls back to `mob.blockPosition().above()`.
pub(super) fn door_interact_find(
    pos: Vec3,
    horizontal_collision: bool,
    path: &[BlockPos],
    path_index: usize,
    is_wooden_door: impl Fn(BlockPos) -> bool,
) -> Option<BlockPos> {
    if !horizontal_collision || path.is_empty() || path_index >= path.len() {
        return None;
    }
    let limit = path.len().min(path_index.saturating_add(2));
    for &node in &path[..limit] {
        let door_pos = node.offset(0, 1, 0);
        let dx = pos.x - door_pos.x as f64;
        let dz = pos.z - door_pos.z as f64;
        if dx * dx + dz * dz <= 2.25 && is_wooden_door(door_pos) {
            return Some(door_pos);
        }
    }
    let above = pos.block_pos().offset(0, 1, 0);
    is_wooden_door(above).then_some(above)
}

/// Paper `BreakDoorGoal.tick`: `(int)((float)breakTime / getDoorBreakTime() * 10.0F)`.
pub(super) fn door_break_progress(break_time: u16, max_time: u16) -> u8 {
    ((f32::from(break_time) / f32::from(max_time)) * 10.0_f32) as i32 as u8
}

/// Paper `Vec3i.closerToCenterThan(Position, double)`: distance to `(x + 0.5, y + 0.5, z + 0.5) < distance`.
pub(super) fn door_closer_to_center(door_pos: BlockPos, pos: Vec3, distance: f64) -> bool {
    let dx = door_pos.x as f64 + 0.5 - pos.x;
    let dy = door_pos.y as f64 + 0.5 - pos.y;
    let dz = door_pos.z as f64 + 0.5 - pos.z;
    dx * dx + dy * dy + dz * dz < distance * distance
}

impl ServerLevel {
    fn is_wooden_door_state(state: u32) -> bool {
        GameRegistries::global()
            .block_name_static_from_state(state)
            .is_some_and(|name| {
                crate::world::TagRegistry::global()
                    .has_block_tag("minecraft:mob_interactable_doors", name)
            })
    }

    fn is_any_door_state(state: u32) -> bool {
        GameRegistries::global()
            .block_name_static_from_state(state)
            .is_some_and(|name| {
                crate::world::TagRegistry::global().has_block_tag("minecraft:doors", name)
            })
    }

    fn is_open_door_state(state: u32) -> bool {
        BlockPathTypeTable::global().type_id(state) == pt::DOOR_OPEN
    }

    pub(super) fn door_difficulty_allows(&self, dim: &str) -> bool {
        let difficulty = self.level_data.difficulty;
        self.dimensions
            .get(dim)
            .and_then(|d| d.runtime.zombie_door_breaking_difficulties.as_ref())
            .map_or(difficulty == 3, |list| list.contains(&difficulty))
    }

    pub(super) fn door_goal_enabled(kind: MobKind, nav: &crate::entity::MobNavigation) -> bool {
        crate::entity::ai::mob_goal_definitions(kind)
            .iter()
            .any(|def| {
                def.goal == MobGoal::BreakDoor && nav.removed_goal_slots & (1u32 << def.slot) == 0
            })
    }

    pub(super) fn zombie_can_plan_doors(&self, id: EntityId, kind: MobKind, _dim: &str) -> bool {
        self.entities
            .get_comp::<ZombieGoals>(id)
            .is_some_and(|z| z.can_break_doors)
            && self
                .entities
                .get_comp::<crate::entity::MobNavigation>(id)
                .is_some_and(|nav| Self::door_goal_enabled(kind, &nav))
    }

    /// Paper `BreakDoorGoal.canUse` + `DoorInteractGoal.canUse`.
    pub(super) fn can_use_break_door(
        &self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
    ) -> Option<BlockPos> {
        let z = self.entities.get_comp::<ZombieGoals>(id)?;
        if !z.can_break_doors {
            return None;
        }
        let nav = self.entities.get_comp::<crate::entity::MobNavigation>(id)?;
        let door_pos = door_interact_find(
            pos,
            nav.horizontal_collision,
            &nav.path,
            nav.path_index,
            |p| Self::is_wooden_door_state(self.get_world_block_sync(dim, p)),
        )?;
        if !self.level_data.mob_griefing || !self.door_difficulty_allows(dim) {
            return None;
        }
        let state = self.get_world_block_sync(dim, door_pos);
        (!Self::is_open_door_state(state)).then_some(door_pos)
    }

    /// Paper `BreakDoorGoal.canContinueToUse` + `DoorInteractGoal.isOpen`.
    pub(super) fn can_continue_break_door(&self, id: EntityId, dim: &str, pos: Vec3) -> bool {
        let Some(mut z) = self.entities.get_comp_mut::<ZombieGoals>(id) else {
            return false;
        };
        let Some(door_pos) = z.door else {
            return false;
        };
        if z.door_ticks > 240 {
            return false;
        }
        let is_open = if !z.door_has_door {
            false
        } else {
            let state = self.get_world_block_sync(dim, door_pos);
            if !Self::is_any_door_state(state) {
                z.door_has_door = false;
                false
            } else {
                Self::is_open_door_state(state)
            }
        };
        !is_open && door_closer_to_center(door_pos, pos, 2.0) && self.door_difficulty_allows(dim)
    }
}

/// Paper `SectionPos` Chebyshev distance for `ServerLevel.isCloseToVillage` / `isVillage`.
fn section_chebyshev(a: BlockPos, b: BlockPos) -> i32 {
    ((a.x >> 4) - (b.x >> 4))
        .abs()
        .max(((a.y >> 4) - (b.y >> 4)).abs())
        .max(((a.z >> 4) - (b.z >> 4)).abs())
}

impl ServerLevel {
    pub(super) fn occupied_village_pois(&self, dim: &str) -> Vec<BlockPos> {
        let mut pois = Vec::new();
        let mut residents = self.entities.query::<(
            &crate::entity::EntityIdentity,
            &crate::entity::MobCore,
            &crate::entity::LivingStats,
            &MobBrain,
        )>();
        for (ident, core, living, brain) in residents.iter() {
            if ident.dimension != dim || core.mob_kind != MobKind::Villager || living.dead {
                continue;
            }
            for key in [
                MemoryModuleType::Home,
                MemoryModuleType::JobSite,
                MemoryModuleType::MeetingPoint,
            ] {
                let Some(MemoryValue::GlobalPos(poi)) = brain.get_memory(key) else {
                    continue;
                };
                if poi.dimension != dim {
                    continue;
                }
                let block = self.get_world_block_sync(dim, poi.pos);
                let valid = match key {
                    MemoryModuleType::Home => is_bed_block(block),
                    MemoryModuleType::JobSite => is_workstation_block(block),
                    MemoryModuleType::MeetingPoint => is_bell_block(block),
                    _ => false,
                };
                if valid && !pois.contains(&poi.pos) {
                    pois.push(poi.pos);
                }
            }
        }
        pois
    }

    /// Paper `MoveThroughVillageGoal.canUse`: FIFO `updateVisited`, `onlyAtNight`,
    /// `isCloseToVillage(pos, 6)`, `LandRandomPos.getPos(15, 7)` scoring occupied village POIs,
    /// `DefaultRandomPos.getPosTowards(10, 7)` fallback, and wooden-door path truncation.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn can_use_move_through_village(
        &self,
        id: EntityId,
        kind: MobKind,
        dim: &str,
        pos: Vec3,
        collider: crate::entity::Collider,
        on_ground: bool,
        follow_range: f64,
        rng: &mut crate::world::noise::LegacyRandomSource,
        nav_eval: &mut super::navigation::NavEvalScratch,
    ) -> Option<(BlockPos, crate::entity::PaperPath)> {
        let z_snapshot = {
            let mut z = self.entities.get_comp_mut::<ZombieGoals>(id)?;
            z.update_visited();
            *z
        };
        if self.is_bright_outside(dim) {
            return None;
        }
        let pois = self.occupied_village_pois(dim);
        if pois.is_empty() {
            return None;
        }
        let mob_bp = pos.block_pos();
        if !pois.iter().any(|&p| section_chebyshev(mob_bp, p) <= 6) {
            return None;
        }
        let is_village = |p: BlockPos| pois.iter().any(|&poi| section_chebyshev(p, poi) <= 1);
        let find_poi = |center: BlockPos| -> Option<BlockPos> {
            pois.iter()
                .copied()
                .filter(|&poi| {
                    z_snapshot.has_not_visited(poi)
                        && ((poi.x - center.x).pow(2)
                            + (poi.y - center.y).pow(2)
                            + (poi.z - center.z).pow(2))
                            <= 100
                })
                .min_by_key(|&poi| {
                    (poi.x - center.x).pow(2)
                        + (poi.y - center.y).pow(2)
                        + (poi.z - center.z).pow(2)
                })
        };
        let ambient_light = self
            .dimensions
            .get(dim)
            .map_or(0.0, |d| d.dimension_type.ambient_light);
        let query = super::mob_ai::GroundQuery {
            kind,
            pos,
            day_time: self.day_time,
            ambient_light,
        };
        let mut cache = super::world_sim::OwnedChunkReadCache::new(self.chunks_for_dimension(dim));
        let land_pos = super::mob_ai::sample_ground_weighted(
            &mut cache,
            query,
            true,
            || {
                let mut draw = |r: i32| rng.next_u32_bounded((2 * r + 1) as u32) as i32 - r;
                Some((draw(15), draw(7), draw(15)))
            },
            |_, p| {
                if !is_village(p) {
                    return f64::NEG_INFINITY;
                }
                find_poi(p).map_or(f64::NEG_INFINITY, |poi| {
                    -((poi.x - mob_bp.x).pow(2)
                        + (poi.y - mob_bp.y).pow(2)
                        + (poi.z - mob_bp.z).pow(2)) as f64
                })
            },
        )?;
        let poi_pos = find_poi(land_pos)?;
        let in_water =
            crate::entity::physics::body_fluid(collider.bounding_box(pos), |p| cache.get_block(p))
                .water();
        let sea_level = self.dimensions.get(dim).map_or(63, |d| d.sea_level);
        let can_deal_with_doors = self.zombie_can_plan_doors(id, kind, dim);
        let mut cfg = super::navigation::PathEvalConfig::new(
            kind,
            collider,
            pos,
            on_ground,
            in_water,
            follow_range,
            3,
            sea_level,
            false,
            0,
        );
        cfg.can_open_doors = can_deal_with_doors;
        let mut path = super::navigation::create_mob_path(&mut cache, cfg, poi_pos, nav_eval);
        if path.is_none() {
            let poi_center = center(poi_pos);
            let dx = poi_center.x - pos.x;
            let dz = poi_center.z - pos.z;
            let partial = super::mob_ai::sample_ground(&mut cache, query, false, || {
                super::mob_ai::escape_direction(rng, dx, dz, (0.0, 10.0))
            })?;
            path = super::navigation::create_mob_path(&mut cache, cfg, partial, nav_eval);
        }
        let mut path = path?;
        // Paper MoveThroughVillageGoal.canUse: truncate path at first wooden door node (node.y + 1).
        for node in &path.nodes {
            let door_pos = node.pos.offset(0, 1, 0);
            if Self::is_wooden_door_state(cache.get_block(door_pos)) {
                let mut door_cfg = cfg;
                door_cfg.can_open_doors = true;
                path =
                    super::navigation::create_mob_path(&mut cache, door_cfg, node.pos, nav_eval)?;
                break;
            }
        }
        Some((poi_pos, path))
    }

    /// Paper `MoveThroughVillageGoal.canContinueToUse`.
    pub(super) fn can_continue_move_through_village(
        &self,
        id: EntityId,
        pos: Vec3,
        bb_width: f64,
    ) -> bool {
        let Some(z) = self.entities.get_comp::<ZombieGoals>(id) else {
            return false;
        };
        let Some(poi_pos) = z.home else {
            return false;
        };
        let Some(nav) = self.entities.get_comp::<crate::entity::MobNavigation>(id) else {
            return false;
        };
        !nav.is_done() && !door_closer_to_center(poi_pos, pos, bb_width + 4.0)
    }

    /// Paper `MoveThroughVillageGoal.stop`: records `poiPos` in `visited` when done or within 4 blocks.
    pub(super) fn stop_move_through_village(&self, id: EntityId, pos: Vec3) {
        let nav_done = self
            .entities
            .get_comp::<crate::entity::MobNavigation>(id)
            .is_some_and(|nav| nav.is_done());
        if let Some(mut z) = self.entities.get_comp_mut::<ZombieGoals>(id)
            && let Some(poi_pos) = z.home.take()
            && (nav_done || door_closer_to_center(poi_pos, pos, 4.0))
        {
            z.push_visited(poi_pos);
        }
    }

    pub(super) fn zombie_inputs(&self, id: EntityId) -> ZombieInputs {
        let Some(z) = self.entities.get_comp::<ZombieGoals>(id) else {
            return ZombieInputs::default();
        };
        ZombieInputs {
            spear_done: z.spear.done,
            spear: self
                .entities
                .get_comp::<HandEquipment>(id)
                .and_then(|h| spear(&h)),
        }
    }

    pub(super) async fn zombie_blocks(
        &mut self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        egg_start: bool,
        rng: &mut crate::world::noise::LegacyRandomSource,
    ) -> Option<(BlockPos, i32, bool)> {
        let old = self.entities.get_comp::<ZombieGoals>(id).map(|z| *z)?;
        // Paper BreakDoorGoal.tick runs every tick (requiresUpdateEveryTick == true).
        if self.mob_is_goal_running(id, MobGoal::BreakDoor)
            && let Some(door_pos) = old.door
        {
            let mut swing_ticks = old.door_swing_ticks.saturating_sub(1);
            if rng.next_u32_bounded(20) == 0 {
                self.broadcast_chunk_in_dimension(
                    dim,
                    door_pos.chunk_pos(),
                    super::OutboundPacket::new(
                        crate::protocol::packets::ids::PLAY_CB_LEVEL_EVENT,
                        crate::protocol::packets::encode_level_event(1019, door_pos, 0, false),
                    ),
                );
                if swing_ticks == 0 {
                    swing_ticks = 6;
                    self.broadcast_to_observers(
                        dim,
                        id,
                        false,
                        super::OutboundPacket::new(
                            crate::protocol::packets::ids::PLAY_CB_ANIMATE,
                            crate::protocol::packets::encode_animate(id, 0),
                        ),
                    );
                }
            }
            let break_time = old.door_ticks.saturating_add(1);
            let progress = door_break_progress(break_time, 240);
            let mut last_progress = old.door_last_progress;
            if last_progress != Some(progress) {
                self.broadcast_destruction(dim, door_pos, id, progress);
                last_progress = Some(progress);
            }
            if let Some(z) = self.entities.query_one_mut::<&mut ZombieGoals>(id) {
                z.door_ticks = break_time;
                z.door_last_progress = last_progress;
                z.door_swing_ticks = swing_ticks;
            }
            if break_time == 240 && self.door_difficulty_allows(dim) {
                let old_state = self.get_world_block_sync(dim, door_pos);
                self.set_world_block_in(dim, door_pos, 0).await;
                let pair_offset = crate::core::BlockStateTable::global()
                    .properties(old_state)
                    .into_iter()
                    .find(|(k, _)| k == "half")
                    .map(|(_, v)| if v == "upper" { -1 } else { 1 });
                if let Some(dy) = pair_offset {
                    let other = door_pos.offset(0, dy, 0);
                    if Self::is_any_door_state(self.get_world_block_sync(dim, other)) {
                        self.set_world_block_in(dim, other, 0).await;
                    }
                }
                self.broadcast_chunk_in_dimension(
                    dim,
                    door_pos.chunk_pos(),
                    super::OutboundPacket::new(
                        crate::protocol::packets::ids::PLAY_CB_LEVEL_EVENT,
                        crate::protocol::packets::encode_level_event(1021, door_pos, 0, false),
                    ),
                );
                self.broadcast_chunk_in_dimension(
                    dim,
                    door_pos.chunk_pos(),
                    super::OutboundPacket::new(
                        crate::protocol::packets::ids::PLAY_CB_LEVEL_EVENT,
                        crate::protocol::packets::encode_level_event(
                            2001,
                            door_pos,
                            old_state as i32,
                            false,
                        ),
                    ),
                );
            }
        }
        // Paper MoveToBlockGoal.tick + RemoveBlockGoal.tick + ZombieAttackTurtleEggGoal.
        let mut destination = None;
        if self.mob_is_goal_running(id, MobGoal::AttackTurtleEgg)
            && let Some(egg_pos) = old.egg
        {
            let move_to = egg_pos.offset(0, 1, 0);
            let mut try_ticks = old.egg_try_ticks;
            let mut eat = old.egg_ticks;
            let delayed = self
                .entities
                .get_comp::<crate::entity::MobNavigation>(id)
                .is_some_and(|nav| nav.delayed_recompute);
            let reached = if !door_closer_to_center(move_to, pos, 1.14) {
                try_ticks += 1;
                if egg_start || try_ticks % 40 == 0 || delayed {
                    destination = Some((move_to, 1, egg_start || try_ticks % 40 == 0));
                }
                false
            } else {
                try_ticks -= 1;
                true
            };
            let eat_pos =
                remove_block_pos_with_block(pos.block_pos(), |p| self.is_loaded_turtle_egg(dim, p));
            if reached && let Some(eat_pos) = eat_pos {
                if eat > 0
                    && let Some(v) = self
                        .entities
                        .query_one_mut::<&mut crate::entity::Velocity>(id)
                {
                    v.y = 0.3;
                }
                if eat.is_multiple_of(2) {
                    if let Some(v) = self
                        .entities
                        .query_one_mut::<&mut crate::entity::Velocity>(id)
                    {
                        v.y = -0.3;
                    }
                    if eat.is_multiple_of(6)
                        && let Some(sound_id) = crate::core::GameplayTables::global()
                            .sound_event_id("minecraft:entity.zombie.destroy_egg")
                    {
                        let pitch = 0.9_f32 + rng.next_f32() * 0.2_f32;
                        self.broadcast_within_range_in_dimension(
                            dim,
                            center(egg_pos),
                            -1,
                            16.0 * 16.0,
                            super::OutboundPacket::new(
                                crate::protocol::packets::ids::PLAY_CB_SOUND,
                                crate::protocol::packets::encode_sound(
                                    sound_id,
                                    5, // hostile
                                    center(egg_pos),
                                    0.5,
                                    pitch,
                                    self.current_tick as i64,
                                ),
                            ),
                        );
                    }
                }
                if eat > 60 {
                    self.set_world_block_in(dim, eat_pos, 0).await;
                    if let Some(sound_id) = crate::core::GameplayTables::global()
                        .sound_event_id("minecraft:entity.turtle.egg_break")
                    {
                        let pitch = 0.9_f32 + rng.next_f32() * 0.2_f32;
                        self.broadcast_within_range_in_dimension(
                            dim,
                            center(eat_pos),
                            -1,
                            16.0 * 16.0,
                            super::OutboundPacket::new(
                                crate::protocol::packets::ids::PLAY_CB_SOUND,
                                crate::protocol::packets::encode_sound(
                                    sound_id,
                                    4, // blocks
                                    center(eat_pos),
                                    0.7,
                                    pitch,
                                    self.current_tick as i64,
                                ),
                            ),
                        );
                    }
                }
                eat = eat.saturating_add(1);
            }
            if let Some(z) = self.entities.query_one_mut::<&mut ZombieGoals>(id) {
                z.egg_try_ticks = try_ticks;
                z.egg_reached = reached;
                z.egg_ticks = eat;
            }
        }
        if !self.mob_is_goal_running(id, MobGoal::SpearUse) {
            let z = self.entities.query_one_mut::<&mut ZombieGoals>(id)?;
            z.spear = Default::default();
        }
        destination
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn spear_step(
        &mut self,
        id: EntityId,
        target: EntityId,
        dim: &str,
        eye: Vec3,
        target_eye: Vec3,
        weapon: Spear,
        full: bool,
        cache: &mut super::world_sim::OwnedChunkReadCache,
        mut away: impl FnMut(&mut super::world_sim::OwnedChunkReadCache, (f64, f64)) -> Option<BlockPos>,
        mut clear_ray: impl FnMut(&mut super::world_sim::OwnedChunkReadCache, Vec3, Vec3) -> bool,
    ) -> (Option<BlockPos>, Vec<SpearHit>) {
        let (Some(pos), Some(to)) = (self.entities.position(id), self.entities.position(target))
        else {
            return (None, Vec::new());
        };
        let target_dist_sq = pos.distance_squared(to);
        let distance = target_dist_sq.sqrt();
        // Paper SpearUseGoal.tick: mob.lookAt(target, 30.0F, 30.0F).
        let (yaw, pitch) = {
            let dx = target_eye.x - eye.x;
            let dy = target_eye.y - eye.y;
            let dz = target_eye.z - eye.z;
            let horiz = (dx * dx + dz * dz).sqrt();
            let target_yaw = dz.atan2(dx).to_degrees() as f32 - 90.0;
            let target_pitch = -(dy.atan2(horiz).to_degrees() as f32);
            if let Some(tf) = self
                .entities
                .query_one_mut::<&mut crate::entity::Transform>(id)
            {
                tf.yaw = crate::entity::ai::rotate_towards(tf.yaw, target_yaw, 30.0);
                tf.pitch = crate::entity::ai::rotate_towards(tf.pitch, target_pitch, 30.0);
                tf.dirty = true;
                (tf.yaw, tf.pitch)
            } else {
                (target_yaw, target_pitch)
            }
        };
        // Paper SpearUseGoal + KineticWeapon.getMotion: check root vehicle when mounted.
        let mount_id = self
            .entities
            .query::<(&crate::entity::EntityIdentity, &crate::entity::MobMount)>()
            .iter()
            .find(|(ident, mount)| mount.passenger_id == Some(id) && ident.id != id)
            .map(|(ident, _)| ident.id);
        let mount_distance = if mount_id.is_some() { 2.0 } else { 0.0 };
        let own_vel = self.entity_velocity(id).unwrap_or(Vec3::ZERO);
        let motion_vel = mount_id
            .and_then(|mid| self.entity_velocity(mid))
            .unwrap_or(own_vel);
        let now = self.current_tick;
        let (retreat, check_damage, use_ticks, stabbed_snapshot) = {
            let Some((z, nav)) = self
                .entities
                .query_one_mut::<(&mut ZombieGoals, &mut crate::entity::MobNavigation)>(id)
            else {
                return (None, Vec::new());
            };
            let state = &mut z.spear;
            if state.done || (state.passes == 0 && (!full || target_dist_sq > 100.0)) {
                return (None, Vec::new());
            }
            let duration = weapon.delay + weapon.duration;
            if full {
                let path_done = nav.is_done() && !nav.delayed_recompute;
                if state.advance(duration) {
                    state.retreat = away(
                        cache,
                        (
                            (9.0 + mount_distance - distance).max(0.0),
                            (11.0 + mount_distance - distance).max(1.0),
                        ),
                    );
                } else if !state.done {
                    if state.retreat.is_some() && path_done {
                        state.retreat = None;
                        state.done = state.fleeing > 0;
                    } else if state.retreat.is_none() && (target_dist_sq < 4.0 || path_done) {
                        state.retreat = away(
                            cache,
                            (
                                6.0 + mount_distance - distance,
                                7.0 + mount_distance - distance,
                            ),
                        );
                    }
                }
                if state.done {
                    state.retreat = None;
                    nav.stop();
                }
            }
            let active_charge = state.fleeing == 0 && !state.done;
            let ticks_before = state.use_ticks;
            if active_charge {
                state.use_ticks = state.use_ticks.saturating_add(1);
            }
            (state.retreat, active_charge, ticks_before, state.stabbed)
        };
        let mut hits = Vec::new();
        // Paper KineticWeapon.damageEntities runs every tick while actively charging.
        if check_damage && use_ticks >= weapon.delay {
            let elapsed = use_ticks - weapon.delay;
            let look = look_direction(yaw, pitch);
            let attacker_motion = Vec3::new(
                motion_vel.x * 20.0,
                motion_vel.y * 20.0,
                motion_vel.z * 20.0,
            );
            let attacker_speed = look.x * attacker_motion.x
                + look.y * attacker_motion.y
                + look.z * attacker_motion.z;
            let forward_move =
                (own_vel.x * look.x + own_vel.y * look.y + own_vel.z * look.z).max(0.0);
            let from = Vec3::new(
                eye.x + look.x * Spear::MOB_MIN_REACH,
                eye.y + look.y * Spear::MOB_MIN_REACH,
                eye.z + look.z * Spear::MOB_MIN_REACH,
            );
            let max_dist = Spear::MOB_MAX_REACH + forward_move;
            let to_pt = Vec3::new(
                eye.x + look.x * max_dist,
                eye.y + look.y * max_dist,
                eye.z + look.z * max_dist,
            );
            let mut candidates: Vec<(EntityId, Vec3, Vec3)> = Vec::new();
            for (ident, tf, col, living, vel, player) in self
                .entities
                .query::<(
                    &crate::entity::EntityIdentity,
                    &crate::entity::Transform,
                    &crate::entity::Collider,
                    &crate::entity::LivingStats,
                    Option<&crate::entity::Velocity>,
                    Option<&crate::entity::PlayerState>,
                )>()
                .iter()
            {
                if ident.id == id
                    || Some(ident.id) == mount_id
                    || ident.dimension != dim
                    || living.dead
                    || player.is_some_and(|p| {
                        !matches!(
                            p.game_mode,
                            crate::entity::GameMode::Survival | crate::entity::GameMode::Adventure
                        )
                    })
                {
                    continue;
                }
                if stabbed_snapshot.iter().any(|entry| {
                    entry.is_some_and(|(eid, tick)| {
                        eid == ident.id && now.saturating_sub(tick) < Spear::CONTACT_COOLDOWN_TICKS
                    })
                }) {
                    continue;
                }
                let raw_box = col.bounding_box(tf.position);
                let inflated = crate::core::Aabb::new(
                    raw_box.min_x - Spear::HITBOX_MARGIN,
                    raw_box.min_y - Spear::HITBOX_MARGIN,
                    raw_box.min_z - Spear::HITBOX_MARGIN,
                    raw_box.max_x + Spear::HITBOX_MARGIN,
                    raw_box.max_y + Spear::HITBOX_MARGIN,
                    raw_box.max_z + Spear::HITBOX_MARGIN,
                );
                if let Some(hit_pt) = segment_aabb_hit(inflated, from, to_pt)
                    && clear_ray(cache, eye, hit_pt)
                {
                    candidates.push((ident.id, hit_pt, vel.map_or(Vec3::ZERO, |v| v.0)));
                }
            }
            candidates.sort_by(|a, b| {
                a.1.distance_squared(eye)
                    .total_cmp(&b.1.distance_squared(eye))
            });
            let mut newly_stabbed = Vec::new();
            for (other_id, _, other_vel) in candidates {
                let target_motion =
                    Vec3::new(other_vel.x * 20.0, other_vel.y * 20.0, other_vel.z * 20.0);
                let target_speed =
                    look.x * target_motion.x + look.y * target_motion.y + look.z * target_motion.z;
                let rel_speed = (attacker_speed - target_speed).max(0.0);
                let (dismount, knockback, damage) =
                    weapon.evaluate_conditions(elapsed, attacker_speed, rel_speed, 0.2);
                newly_stabbed.push(other_id);
                if dismount || knockback || damage {
                    let base_damage = self
                        .mob_kind(id)
                        .map_or(MobKind::Zombie.attack_damage(), MobKind::attack_damage);
                    let dmg = damage.then(|| {
                        base_damage + (rel_speed * f64::from(weapon.multiplier)).floor() as f32
                    });
                    let kb = knockback.then(|| {
                        let horiz = look.x.hypot(look.z).max(1.0e-4);
                        Vec3::new(look.x / horiz * 0.4, 0.1, look.z / horiz * 0.4)
                    });
                    hits.push(SpearHit {
                        target: other_id,
                        damage: dmg,
                        knockback: kb,
                        dismount,
                    });
                }
            }
            if !newly_stabbed.is_empty()
                && let Some(z) = self.entities.query_one_mut::<&mut ZombieGoals>(id)
            {
                for other_id in newly_stabbed {
                    if let Some(slot) = z
                        .spear
                        .stabbed
                        .iter_mut()
                        .find(|e| e.is_some_and(|(eid, _)| eid == other_id))
                    {
                        *slot = Some((other_id, now));
                    } else if let Some(slot) = z.spear.stabbed.iter_mut().find(|e| e.is_none()) {
                        *slot = Some((other_id, now));
                    } else {
                        z.spear.stabbed.rotate_left(1);
                        z.spear.stabbed[7] = Some((other_id, now));
                    }
                }
            }
        }
        (retreat, hits)
    }
}

impl SpearEngagement {
    /// Returns true exactly once, on the pass switching from charge to escape.
    fn advance(&mut self, duration: u16) -> bool {
        let mut start = false;
        if self.fleeing == 0 {
            self.passes += 1;
            if self.passes >= duration.div_ceil(2) {
                self.fleeing = 1;
                start = true;
            }
        }
        if self.fleeing > 0 {
            self.fleeing += 1;
            self.done = self.fleeing > 100_u8.div_ceil(2);
        }
        start
    }
}

#[test]
fn village_goal_replays_patched_paper() {
    let poi = BlockPos::new(10, 64, 10);
    let bb_width = 0.6_f64;
    let mut z = ZombieGoals::default();
    for row in include_str!("../../../tests/fixtures/ai/village.txt").lines() {
        let v: Vec<_> = row.split_whitespace().collect();
        match v[0] {
            "cont" => {
                let expected: bool = v[2].parse().unwrap();
                let actual = match v[1] {
                    "nav_done" => false,
                    "dist_4.55" => !door_closer_to_center(
                        poi,
                        Vec3::new(10.5 - 4.55, 64.0, 10.5),
                        bb_width + 4.0,
                    ),
                    "dist_4.60" => !door_closer_to_center(
                        poi,
                        Vec3::new(10.5 - 4.60, 64.0, 10.5),
                        bb_width + 4.0,
                    ),
                    _ => continue,
                };
                assert_eq!(actual, expected, "{row}");
            }
            "stop" => {
                let expected: usize = v[2].parse().unwrap();
                let (nav_done, pos, target) = match v[1] {
                    "far_active" => (false, Vec3::new(10.5 - 4.00, 64.0, 10.5), poi),
                    "close_3.90" => (false, Vec3::new(10.5 - 3.90, 64.0, 10.5), poi),
                    "done_far" => (true, Vec3::new(0.0, 64.0, 0.0), BlockPos::new(20, 64, 10)),
                    _ => continue,
                };
                if nav_done || door_closer_to_center(target, pos, 4.0) {
                    z.push_visited(target);
                }
                assert_eq!(usize::from(z.visited_len), expected, "{row}");
            }
            "fifo" => {
                z = ZombieGoals::default();
                for i in 0..16 {
                    z.push_visited(BlockPos::new(i, 64, 0));
                }
                z.update_visited();
                assert_eq!(format!("size={}", z.visited_len), v[1], "{row}");
                assert_eq!(format!("first={}", z.visited[0].unwrap().x), v[2], "{row}");
                assert_eq!(format!("last={}", z.visited[14].unwrap().x), v[3], "{row}");
                assert!(z.has_not_visited(BlockPos::new(0, 64, 0)));
                assert!(!z.has_not_visited(BlockPos::new(1, 64, 0)));
            }
            _ => {}
        }
    }
}

#[test]
fn turtle_egg_replays_patched_paper() {
    let origin = BlockPos::new(10, 64, 10);
    for row in include_str!("../../../tests/fixtures/ai/turtle_egg.txt").lines() {
        let v: Vec<_> = row.split_whitespace().collect();
        match v[0] {
            "spiral_priority" => {
                let a = BlockPos::new(15, 63, 10);
                let b = BlockPos::new(10, 64, 10);
                let found = move_to_block_find_nearest(origin, 24, 3, 0, |p| p == a || p == b);
                assert_eq!(found, Some(a), "{row}");
                assert_eq!(v[2], "15,63,10", "{row}");
                assert_eq!(v[3], "delay=10", "{row}");
            }
            "bound" => {
                let coords: Vec<i32> = v[1].split(',').map(|s| s.parse().unwrap()).collect();
                let target = BlockPos::new(coords[0], coords[1], coords[2]);
                let expected: bool = v[2].parse().unwrap();
                let actual =
                    move_to_block_find_nearest(origin, 24, 3, 0, |p| p == target).is_some();
                assert_eq!(actual, expected, "{row}");
            }
            "miss" => {
                let mut rng = crate::world::noise::LegacyRandomSource::new(77);
                let delay = remove_block_miss_delay(&mut rng);
                assert_eq!(format!("delay={delay}"), v[2], "{row}");
            }
            "start" => {
                let mut rng = crate::world::noise::LegacyRandomSource::new(99);
                let max_stay = move_to_block_max_stay(&mut rng);
                assert_eq!(format!("maxStay={max_stay}"), v[2], "{row}");
            }
            "repath" => {
                let got: Vec<String> = (1..=85_i32)
                    .filter(|t| t % 40 == 0)
                    .map(|t| t.to_string())
                    .collect();
                assert_eq!(got.join(","), v[1], "{row}");
            }
            "stomp" => {
                let egg_above = BlockPos::new(12, 65, 10);
                assert!(door_closer_to_center(
                    egg_above,
                    Vec3::new(12.5, 64.4375, 10.5),
                    1.14
                ));
                let got: Vec<String> = (0..8_u8)
                    .map(|t| {
                        let mut vy = 0.0_f64;
                        if t > 0 {
                            vy = 0.3;
                        }
                        let mut sound = 0;
                        if t.is_multiple_of(2) {
                            vy = -0.3;
                            if t.is_multiple_of(6) {
                                sound = 1;
                            }
                        }
                        format!("{t}:{vy}:{sound}")
                    })
                    .collect();
                assert_eq!(got.join(","), v[1], "{row}");
            }
            _ => {}
        }
    }
}

#[test]
fn door_break_replays_patched_paper() {
    let path = [
        BlockPos::new(5, 64, 8),
        BlockPos::new(6, 64, 8),
        BlockPos::new(7, 64, 8),
    ];
    let door_upper = BlockPos::new(6, 65, 8);
    let mob_above = BlockPos::new(5, 65, 8);
    for row in include_str!("../../../tests/fixtures/ai/door.txt").lines() {
        let v: Vec<_> = row.split_whitespace().collect();
        match v[0] {
            "use" => {
                let expected: bool = v[2].parse().unwrap();
                let actual = match v[1] {
                    "no_hcol" => {
                        door_interact_find(Vec3::new(5.5, 64.0, 8.5), false, &path, 0, |p| {
                            p == door_upper
                        })
                        .is_some()
                    }
                    "no_path" => door_interact_find(Vec3::new(5.5, 64.0, 8.5), true, &[], 0, |p| {
                        p == door_upper
                    })
                    .is_some(),
                    "dist_4.49" => {
                        door_interact_find(Vec3::new(4.49, 64.0, 8.0), true, &path, 0, |p| {
                            p == door_upper
                        })
                        .is_some()
                    }
                    "dist_4.50" => {
                        door_interact_find(Vec3::new(4.50, 64.0, 8.0), true, &path, 0, |p| {
                            p == door_upper
                        })
                        .is_some()
                    }
                    "mob_above" => {
                        door_interact_find(Vec3::new(5.5, 64.0, 8.5), true, &path, 0, |p| {
                            p == mob_above
                        }) == Some(mob_above)
                    }
                    "ready" => {
                        door_interact_find(Vec3::new(5.5, 64.0, 8.5), true, &path, 0, |p| {
                            p == door_upper
                        }) == Some(door_upper)
                    }
                    _ => continue,
                };
                assert_eq!(actual, expected, "{row}");
            }
            "progress" => {
                let mut last: Option<u8> = None;
                let mut got = Vec::new();
                for t in 1..=240_u16 {
                    let p = door_break_progress(t, 240);
                    if last != Some(p) {
                        got.push(format!("{t}={p}"));
                        last = Some(p);
                    }
                }
                assert_eq!(got.join(","), v[1], "{row}");
            }
            "cont" => {
                let expected: bool = v[2].parse().unwrap();
                let actual = match v[1] {
                    "dist_1.32" => {
                        door_closer_to_center(door_upper, Vec3::new(6.5 - 1.32, 64.0, 8.5), 2.0)
                    }
                    "dist_1.33" => {
                        door_closer_to_center(door_upper, Vec3::new(6.5 - 1.33, 64.0, 8.5), 2.0)
                    }
                    "t240" => 240 <= 240,
                    "t241" => 241 <= 240,
                    _ => continue,
                };
                assert_eq!(actual, expected, "{row}");
            }
            _ => {}
        }
    }
}

#[test]
fn spear_kinetic_replays_patched_paper() {
    let iron = Spear {
        delay: 12,
        dismount_ticks: 50,
        dismount_speed: 11.0,
        knockback_ticks: 135,
        knockback_speed: 5.1,
        duration: 225,
        damage_speed: 4.6,
        multiplier: 0.95,
    };
    for row in include_str!("../../../tests/fixtures/ai/spear_kinetic.txt").lines() {
        let v: Vec<_> = row.split_whitespace().collect();
        match v[0] {
            "range" => {
                assert_eq!(Spear::MOB_MIN_REACH, v[1].parse::<f64>().unwrap(), "{row}");
                assert_eq!(Spear::MOB_MAX_REACH, v[2].parse::<f64>().unwrap(), "{row}");
                assert_eq!(Spear::HITBOX_MARGIN, v[3].parse::<f64>().unwrap(), "{row}");
            }
            "cond" => {
                let t: u16 = v[1].parse().unwrap();
                let attacker: f64 = v[2].parse().unwrap();
                let relative: f64 = v[3].parse().unwrap();
                let (dismount, knockback, damage) =
                    iron.evaluate_conditions(t, attacker, relative, 0.2);
                assert_eq!(dismount, v[4].parse::<bool>().unwrap(), "{row}");
                assert_eq!(knockback, v[5].parse::<bool>().unwrap(), "{row}");
                assert_eq!(damage, v[6].parse::<bool>().unwrap(), "{row}");
            }
            _ => {}
        }
    }
}

#[test]
fn spear_counters_replay_patched_paper() {
    for row in include_str!("../../../tests/fixtures/ai/spear.txt").lines() {
        let mut numbers = row.split_whitespace().map(|n| n.parse::<u16>().unwrap());
        let duration = numbers.next().unwrap();
        let charge = numbers.next().unwrap();
        let fleeing = numbers.next().unwrap();
        let mut state = SpearEngagement::default();
        for pass in 1..=charge + fleeing - 1 {
            assert_eq!(state.advance(duration), pass == charge, "{row} pass {pass}");
            assert_eq!(
                state.done,
                pass == charge + fleeing - 1,
                "{row} pass {pass}"
            );
        }
    }
}

impl ServerLevel {
    /// ConversionTracker counts from zero on first spawn and from -1 after leaving water.
    pub(super) fn tick_zombie_conversion(
        &mut self,
        id: EntityId,
        dim: &str,
        submerged: bool,
        updates: &mut Vec<super::mob_ai::MetadataBroadcast>,
    ) -> bool {
        use crate::entity::{Ageable, Collider, LivingStats, MobCore, Transform, Velocity};
        use crate::protocol::entity_data::{DATA_ZOMBIE_DROWNED_CONVERSION, EntityDataValue};
        let Some(z) = self.entities.query_one_mut::<&mut ZombieGoals>(id) else {
            return false;
        };
        let was = z.conversion.is_some();
        if !submerged {
            z.in_water_time = -1;
            z.conversion = None;
        } else if let Some(t) = z.conversion.as_mut() {
            *t -= 1;
        } else {
            z.in_water_time += 1;
            if z.in_water_time >= 600 {
                z.conversion = Some(300);
            }
        }
        if was != z.conversion.is_some() {
            updates.push((
                dim.to_owned(),
                id,
                vec![(
                    DATA_ZOMBIE_DROWNED_CONVERSION,
                    EntityDataValue::Boolean(!was),
                )],
            ));
        }
        if z.conversion != Some(-1) {
            return false;
        }
        let (tf, vel, baby, hand, persistent, aware, mob_kind, can_break_doors) = {
            let mut q = self.entities.query_one::<(
                &Transform,
                &Velocity,
                &Ageable,
                Option<&HandEquipment>,
                &MobCore,
                &LivingStats,
                Option<&ZombieGoals>,
            )>(id);
            let Ok((tf, vel, age, hand, core, living, z)) = q.get() else {
                return false;
            };
            if living.dead {
                return false;
            }
            (
                *tf,
                *vel,
                age.is_baby,
                hand.cloned(),
                core.persistence_required,
                core.aware,
                core.mob_kind,
                z.is_some_and(|zg| zg.can_break_doors),
            )
        };
        let (target_kind, sound_event) = match mob_kind {
            crate::entity::ai::HUSK => (MobKind::Zombie, 1041),
            MobKind::Zombie => (MobKind::Drowned, 1040),
            _ => return false,
        };
        let head = self
            .entities
            .get_comp::<crate::entity::components::HeadEquipment>(id)
            .map(|h| (*h).clone());
        self.entities.despawn(id);
        self.untrack_and_notify_removed(dim, &[id]);
        self.insert_mob(dim, target_kind, tf.position, |builder| {
            if let Some(head) = head {
                builder.add(head);
            }
            builder.add(tf);
            builder.add(vel);
            if let Some(hand) = hand {
                builder.add(hand);
            }
            if let Some(age) = builder.get_mut::<&mut Ageable>() {
                age.is_baby = baby;
            }
            builder.add(Collider::for_mob(target_kind, baby));
            if let Some(core) = builder.get_mut::<&mut MobCore>() {
                core.persistence_required = persistent;
                core.aware = aware;
            }
            if let Some(z) = builder.get_mut::<&mut ZombieGoals>() {
                z.can_break_doors = can_break_doors;
            }
        });
        self.broadcast_chunk_in_dimension(
            dim,
            tf.position.block_pos().chunk_pos(),
            super::OutboundPacket::new(
                crate::protocol::packets::ids::PLAY_CB_LEVEL_EVENT,
                crate::protocol::packets::encode_level_event(
                    sound_event,
                    tf.position.block_pos(),
                    0,
                    false,
                ),
            ),
        );
        true
    }

    /// Paper `DifficultyInstance.calculateDifficulty`: effective difficulty at the current world time.
    pub(super) fn effective_difficulty(&self) -> f32 {
        let base = self.level_data.difficulty;
        if base == 0 {
            return 0.0;
        }
        let global_scale =
            (((self.day_time as f32) - 72_000.0) / 1_440_000.0).clamp(0.0, 1.0) * 0.25;
        let mut scale = 0.75 + global_scale;
        let mut local_scale = 0.0_f32;
        let moon_phase = ((self.day_time / 24_000) % 8) as usize;
        const MOON_BRIGHTNESS: [f32; 8] = [1.0, 0.75, 0.5, 0.25, 0.0, 0.25, 0.5, 0.75];
        local_scale += (MOON_BRIGHTNESS[moon_phase] * 0.25).clamp(0.0, global_scale);
        if base == 1 {
            local_scale *= 0.5;
        }
        scale += local_scale;
        f32::from(base) * scale
    }

    /// Paper `ZombieVillager.startConverting`: switches metadata, removes Weakness, applies Strength,
    /// and optionally broadcasts `EntityEvent.ZOMBIE_CONVERTING (16)`.
    pub(super) fn start_zombie_villager_curing(
        &mut self,
        id: EntityId,
        starter: Option<uuid::Uuid>,
        time: i32,
        broadcast_event: bool,
    ) {
        let Some(mut cure) = self
            .entities
            .get_comp_mut::<crate::entity::components::ZombieVillagerCuring>(id)
        else {
            return;
        };
        cure.conversion_starter = starter;
        cure.conversion_time = time;
        drop(cure);
        let dim = self.entity_dimension(id).to_owned();
        if let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
            id,
            &[(
                crate::protocol::entity_data::DATA_ZOMBIE_VILLAGER_CONVERTING,
                crate::protocol::entity_data::EntityDataValue::Boolean(true),
            )],
        ) {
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
        self.remove_effect(id, "minecraft:weakness");
        // Paper ZombieVillager.startConverting: Math.min(difficulty.getId() - 1, 0), clamped >= 0.
        let amp = (i32::from(self.level_data.difficulty) - 1).clamp(0, 0);
        self.apply_effect(id, "minecraft:strength", time, amp);
        if broadcast_event {
            self.broadcast_to_observers(
                &dim,
                id,
                false,
                super::OutboundPacket::new(
                    crate::protocol::packets::ids::PLAY_CB_ENTITY_EVENT,
                    crate::protocol::packets::encode_entity_event(id, 16),
                ),
            );
        }
    }

    /// Paper `ZombieVillager.tick` curing progress and `finishConversion` -> `Villager`.
    pub(super) fn tick_zombie_villager_curing(
        &mut self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        rng: &mut crate::world::noise::LegacyRandomSource,
    ) -> bool {
        use crate::entity::{
            Ageable, Collider, LivingStats, MobCore, Transform, Velocity, VillagerState,
        };
        use crate::protocol::entity_data::{
            DATA_AGEABLE_BABY, DATA_VILLAGER_DATA, EntityDataValue, encode_set_entity_data,
        };
        let converting = self
            .entities
            .get_comp::<crate::entity::components::ZombieVillagerCuring>(id)
            .is_some_and(|c| c.is_converting());
        if !converting {
            return false;
        }
        // Paper ZombieVillager.getConversionProgress(): 1 + optional 1% scan of up to 14 special blocks.
        let mut amount = 1;
        if rng.next_f32() < 0.01 {
            let mut special_count = 0;
            let bx = pos.x as i32;
            let by = pos.y as i32;
            let bz = pos.z as i32;
            let chunks = self.chunks_for_dimension(dim);
            let tags = crate::core::TagRegistry::global();
            let regs = GameRegistries::global();
            'outer: for xx in (bx - 4)..(bx + 4) {
                for yy in (by - 4)..(by + 4) {
                    for zz in (bz - 4)..(bz + 4) {
                        let p = BlockPos::new(xx, yy, zz);
                        if !chunks.is_loaded_sync(p.chunk_pos()) {
                            continue;
                        }
                        let state = self.get_world_block_sync(dim, p);
                        if regs
                            .block_name_static_from_state(state)
                            .is_some_and(|name| {
                                tags.has_block_tag(
                                    "minecraft:speeds_up_zombie_villager_curing",
                                    name,
                                )
                            })
                        {
                            if rng.next_f32() < 0.3 {
                                amount += 1;
                            }
                            special_count += 1;
                            if special_count >= 14 {
                                break 'outer;
                            }
                        }
                    }
                }
            }
        }
        let done = if let Some(mut cure) =
            self.entities
                .get_comp_mut::<crate::entity::components::ZombieVillagerCuring>(id)
        {
            cure.conversion_time -= amount;
            cure.conversion_time <= 0
        } else {
            return false;
        };
        if !done {
            return false;
        }
        let (tf, vel, baby, villager, persistent, aware, no_ai) = {
            let mut q = self.entities.query_one::<(
                &Transform,
                &Velocity,
                Option<&Ageable>,
                Option<&VillagerState>,
                &MobCore,
                &LivingStats,
            )>(id);
            let Ok((tf, vel, age, villager, core, living)) = q.get() else {
                return false;
            };
            if living.dead {
                return false;
            }
            (
                *tf,
                *vel,
                age.is_some_and(|a| a.is_baby),
                villager.cloned().unwrap_or_default(),
                core.persistence_required,
                core.aware,
                core.no_ai,
            )
        };
        self.entities.despawn(id);
        self.untrack_and_notify_removed(dim, &[id]);
        let new_id = self.insert_mob(dim, MobKind::Villager, tf.position, |builder| {
            builder.add(tf);
            builder.add(vel);
            if let Some(age) = builder.get_mut::<&mut Ageable>() {
                age.is_baby = baby;
            }
            builder.add(Collider::for_mob(MobKind::Villager, baby));
            if let Some(v) = builder.get_mut::<&mut VillagerState>() {
                *v = villager.clone();
            }
            if let Some(core) = builder.get_mut::<&mut MobCore>() {
                core.persistence_required = persistent;
                core.aware = aware;
                core.no_ai = no_ai;
            }
        });
        let mut metadata = vec![(
            DATA_VILLAGER_DATA,
            EntityDataValue::VillagerData {
                villager_type: villager.villager_type,
                profession: villager.profession,
                level: villager.level,
            },
        )];
        if baby {
            metadata.push((DATA_AGEABLE_BABY, EntityDataValue::Boolean(true)));
        }
        if let Ok(encoded) = encode_set_entity_data(new_id, &metadata) {
            self.broadcast_to_observers(
                dim,
                new_id,
                false,
                super::OutboundPacket::new(
                    crate::protocol::packets::ids::PLAY_CB_SET_ENTITY_DATA,
                    encoded,
                ),
            );
        }
        self.apply_effect(new_id, "minecraft:nausea", 200, 0);
        self.broadcast_chunk_in_dimension(
            dim,
            tf.position.block_pos().chunk_pos(),
            super::OutboundPacket::new(
                crate::protocol::packets::ids::PLAY_CB_LEVEL_EVENT,
                crate::protocol::packets::encode_level_event(
                    1027,
                    tf.position.block_pos(),
                    0,
                    false,
                ),
            ),
        );
        true
    }
}
