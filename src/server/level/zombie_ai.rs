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
    pub egg: Option<BlockPos>,
    pub home: Option<BlockPos>,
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

impl ServerLevel {
    fn egg_clear(&self, dim: &str, p: BlockPos) -> bool {
        GameRegistries::global().block_name_static_from_state(self.get_world_block_sync(dim, p))
            == Some("minecraft:turtle_egg")
            && (1..=2).all(|dy| self.get_world_block_sync(dim, p.offset(0, dy, 0)) == 0)
    }

    // Skip sections without egg states and never generate chunks for AI.
    fn nearest_egg(&self, dim: &str, origin: BlockPos) -> Option<BlockPos> {
        let (start, count, _) =
            GameRegistries::global().block_state_range("minecraft:turtle_egg")?;
        let eggs = start..start + count;
        let chunks = self.chunks_for_dimension(dim);
        let mut best = None;
        let mut dist = i32::MAX;
        for cx in (origin.x - 23) >> 4..=(origin.x + 23) >> 4 {
            for cz in (origin.z - 23) >> 4..=(origin.z + 23) >> 4 {
                let Some(handle) = chunks.get_loaded_sync(ChunkPos::new(cx, cz)) else {
                    continue;
                };
                let chunk = handle.read().expect("chunk lock poisoned");
                for (i, section) in chunk.sections().iter().enumerate() {
                    let base = chunk.min_y() + 16 * i as i32;
                    if base > origin.y + 2
                        || base + 15 < origin.y - 3
                        || !section.blocks().maybe_has(|v| eggs.contains(&v))
                    {
                        continue;
                    }
                    for y in (origin.y - 3).max(base)..=(origin.y + 2).min(base + 15) {
                        for x in 0..16 {
                            for z in 0..16 {
                                if !eggs.contains(&section.get_block(x, (y - base) as usize, z)) {
                                    continue;
                                }
                                let p = BlockPos::new(cx * 16 + x as i32, y, cz * 16 + z as i32);
                                let dx = (origin.x - p.x).abs();
                                let dz = (origin.z - p.z).abs();
                                let d = dx * dx + dz * dz + (origin.y - y).pow(2);
                                if dx < 24
                                    && dz < 24
                                    && d < dist
                                    && (1..=2).all(|dy| chunk.get_block(x, y + dy, z) == 0)
                                {
                                    best = Some(p);
                                    dist = d;
                                }
                            }
                        }
                    }
                }
            }
        }
        best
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

    pub(super) fn door_goal_enabled(nav: &crate::entity::MobNavigation) -> bool {
        crate::entity::ai::mob_goal_definitions(MobKind::Zombie)
            .iter()
            .any(|def| {
                def.goal == MobGoal::BreakDoor && nav.removed_goal_slots & (1u16 << def.slot) == 0
            })
    }

    pub(super) fn zombie_can_plan_doors(&self, id: EntityId, _dim: &str) -> bool {
        self.entities
            .get_comp::<ZombieGoals>(id)
            .is_some_and(|z| z.can_break_doors)
            && self
                .entities
                .get_comp::<crate::entity::MobNavigation>(id)
                .is_some_and(|nav| Self::door_goal_enabled(&nav))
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

    pub(super) fn zombie_inputs(
        &self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        target: Option<Vec3>,
        night: bool,
        full: bool,
    ) -> ZombieInputs {
        let Some(mut z) = self.entities.get_comp_mut::<ZombieGoals>(id) else {
            return ZombieInputs::default();
        };
        let mut out = ZombieInputs {
            egg: z.egg,
            home: z.home,
            spear_done: z.spear.done,
            spear: self
                .entities
                .get_comp::<HandEquipment>(id)
                .and_then(|h| spear(&h)),
        };
        if !full {
            return out;
        }
        let rules = self.dimensions.get(dim).map(|d| &d.runtime);
        let bp = pos.block_pos();
        out.egg = None;
        if target.is_none()
            && self.level_data.mob_griefing
            && rules
                .and_then(|r| r.zombies_target_turtle_eggs)
                .unwrap_or(true)
        {
            out.egg = z.egg.filter(|&p| self.egg_clear(dim, p));
            if out.egg.is_none() {
                if z.scan_delay == 0 {
                    out.egg = self.nearest_egg(dim, bp);
                    z.scan_delay = if out.egg.is_some() {
                        10
                    } else {
                        100 + (id as u16 % 100)
                    };
                } else {
                    z.scan_delay -= 1;
                }
            }
        }
        out.home = None;
        if night && target.is_none() && out.egg.is_none() {
            if let Some(p) = z.home
                && pos.distance_squared(center(p)) <= 16.
            {
                z.visited.rotate_right(1);
                z.visited[0] = Some(p);
            }
            let mut residents = self.entities.query::<(
                &crate::entity::EntityIdentity,
                &crate::entity::MobCore,
                &crate::entity::LivingStats,
                &MobBrain,
            )>();
            out.home = residents
                .iter()
                .filter(|(ident, core, living, _)| {
                    ident.dimension == dim && core.mob_kind == MobKind::Villager && !living.dead
                })
                .flat_map(|(_, _, _, brain)| {
                    [
                        MemoryModuleType::Home,
                        MemoryModuleType::JobSite,
                        MemoryModuleType::MeetingPoint,
                    ]
                    .into_iter()
                    .filter_map(move |key| {
                        let MemoryValue::GlobalPos(poi) = brain.get_memory(key)? else {
                            return None;
                        };
                        (poi.dimension == dim).then_some((key, poi.pos))
                    })
                })
                .filter_map(|(key, p)| {
                    let d = pos.distance_squared(center(p));
                    if d <= 16. || d > 32. * 32. || z.visited.contains(&Some(p)) {
                        return None;
                    }
                    let block = self.get_world_block_sync(dim, p);
                    let valid = match key {
                        MemoryModuleType::Home => is_bed_block(block),
                        MemoryModuleType::JobSite => is_workstation_block(block),
                        MemoryModuleType::MeetingPoint => is_bell_block(block),
                        _ => false,
                    };
                    valid.then_some((p, d))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|e| e.0);
        }
        out
    }

    pub(super) async fn zombie_blocks(
        &mut self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        input: ZombieInputs,
        rng: &mut crate::world::noise::LegacyRandomSource,
    ) -> Option<(BlockPos, i32)> {
        let egg = input
            .egg
            .filter(|_| self.mob_is_goal_running(id, MobGoal::AttackTurtleEgg));
        let home = input
            .home
            .filter(|_| self.mob_is_goal_running(id, MobGoal::MoveThroughVillage));
        let old = self.entities.get_comp::<ZombieGoals>(id).map(|z| *z)?;
        let mut eat = if old.egg == egg { old.egg_ticks } else { 0 };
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
        // MoveToBlockGoal accepts within 1.14 blocks; zcraft path reach stops adjacent
        // to the egg, so measure from the egg's own column at feet height.
        let mut destination = egg.map(|p| (p.offset(0, 1, 0), 1)).or(home.map(|p| (p, 0)));
        if let Some(p) = egg
            && pos.distance_squared(Vec3::new(p.x as f64 + 0.5, p.y as f64, p.z as f64 + 0.5))
                < 1.14 * 1.14
            && self.egg_clear(dim, p)
            && self.level_data.mob_griefing
        {
            destination = None;
            if eat > 60 {
                self.set_world_block_in(dim, p, 0).await;
            } else if let Some(v) = self
                .entities
                .query_one_mut::<&mut crate::entity::Velocity>(id)
            {
                v.y = if eat.is_multiple_of(2) { -0.3 } else { 0.3 };
            }
            eat += 1;
        }
        let z = self.entities.query_one_mut::<&mut ZombieGoals>(id)?;
        z.egg = egg;
        z.egg_ticks = eat;
        z.home = home;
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
                    let dmg = damage.then(|| {
                        MobKind::Zombie.attack_damage()
                            + (rel_speed * f64::from(weapon.multiplier)).floor() as f32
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
        let (tf, vel, baby, hand, persistent, aware) = {
            let mut q = self.entities.query_one::<(
                &Transform,
                &Velocity,
                &Ageable,
                Option<&HandEquipment>,
                &MobCore,
                &LivingStats,
            )>(id);
            let Ok((tf, vel, age, hand, core, living)) = q.get() else {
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
            )
        };
        let head = self
            .entities
            .get_comp::<crate::entity::components::HeadEquipment>(id)
            .map(|h| (*h).clone());
        self.entities.despawn(id);
        self.untrack_and_notify_removed(dim, &[id]);
        self.insert_mob(dim, MobKind::Drowned, tf.position, |builder| {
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
            builder.add(Collider::for_mob(MobKind::Drowned, baby));
            if let Some(core) = builder.get_mut::<&mut MobCore>() {
                core.persistence_required = persistent;
                core.aware = aware;
            }
        });
        self.broadcast_chunk_in_dimension(
            dim,
            tf.position.block_pos().chunk_pos(),
            super::OutboundPacket::new(
                crate::protocol::packets::ids::PLAY_CB_LEVEL_EVENT,
                crate::protocol::packets::encode_level_event(
                    1040,
                    tf.position.block_pos(),
                    0,
                    false,
                ),
            ),
        );
        true
    }
}
