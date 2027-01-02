//! Server-side Paper 26.3 `Brain` runtime (`BrainExecutor`): sensors, shared behaviors,
//! Frog AI (`TONGUE > LAY_SPAWN > LONG_JUMP > SWIM > IDLE`), and Villager schedules/POIs.

mod allay;
mod armadillo;
mod camel;
mod copper;
mod goat;
mod happy_ghast;
mod hoglin;
mod piglin;
mod sniffer;
use uuid::Uuid;

use crate::core::{BlockPos, GameRegistries, TagRegistry, Vec3};
use crate::entity::aquatic::AquaticMob;
use crate::entity::brain::{
    Activity, BehaviorKind, BrainExecutor, BrainPositionTarget, BrainWalkTarget, MemoryModuleType,
    MemoryValue, MobBrain, SensorType, TonguePhase,
};
use crate::entity::components::CubeSize;
use crate::entity::{
    Ageable, Collider, EntityId, EntityIdentity, GameMode, ItemEntityData, LivingStats,
    MobCombatTarget, MobControls, MobCore, MobKind, MobNavigation, MobSensing, PlayerState,
    Transform,
};
use crate::protocol::entity_data::{DATA_POSE, EntityDataValue};
use crate::world::noise::LegacyRandomSource;
use crate::world::path_type::kind as pt;
use crate::world::{BlockCollisionTable, BlockPathTypeTable, DIM_OVERWORLD};

use super::ServerLevel;
use super::ai_budget::RequestKey;
use super::mob_ai::{MetadataBroadcast, mob_has_line_of_sight_cached, navigation_node};
use super::navigation::{
    NavEvalScratch, PathEvalConfig, create_mob_path, max_mob_fall_distance, mob_avoids_sun,
    navigation_kind,
};
use super::world_sim::OwnedChunkReadCache;

/// Paper `Frog` entity data accessor index for `DATA_TONGUE_TARGET_ID` (`OptionalUnsignedInt`).
pub(super) const DATA_FROG_TONGUE_TARGET_ID: u8 = 19;
/// Paper `Pose` enum ordinals synced over `DATA_POSE`.
pub(super) const POSE_STANDING: u8 = 0;
pub(super) const POSE_LONG_JUMPING: u8 = 6;
pub(super) const POSE_CROAKING: u8 = 8;
pub(super) const POSE_USING_TONGUE: u8 = 9;

/// Paper `FrogAi.updateActivity` exact activity competition priority order.
pub(super) const FROG_ACTIVITY_ORDER: [Activity; 5] = [
    Activity::Tongue,
    Activity::LaySpawn,
    Activity::LongJump,
    Activity::Swim,
    Activity::Idle,
];

/// Deferred async/world side effects accumulated during a synchronous `Brain.tick()`.
#[derive(Default)]
pub(super) struct BrainSideEffects {
    pub copper_chests: Vec<(String, BlockPos)>,
    pub statues: Vec<(EntityId, String, BlockPos)>,
    pub camel_poses: Vec<(EntityId, bool)>,
    pub camel_instant_stands: Vec<EntityId>,
    pub piglin_barter_finish: Vec<(EntityId, String, Vec3)>,
    pub piglin_pickups: Vec<(EntityId, EntityId)>,
    pub ranged_shots: Vec<(String, EntityId, Vec3, Vec3, crate::entity::ProjectileKind)>,
    pub block_placements: Vec<(String, BlockPos, u32)>,
    pub sounds: Vec<(String, Vec3, &'static str, f32)>,
}

/// Paper `VillagerHostilesSensor.ACCEPTABLE_DISTANCE_FROM_HOSTILES` (blocks).
fn villager_hostile_distance(kind: MobKind) -> Option<f64> {
    match kind {
        MobKind::Zombie | MobKind::Drowned | MobKind::ZombieVillager => Some(8.0),
        MobKind::Illusioner => Some(12.0),
        MobKind::Generic(_) => match kind.entity_type_name() {
            "minecraft:husk" | "minecraft:zoglin" => Some(8.0),
            "minecraft:vindicator" => Some(10.0),
            "minecraft:evoker" | "minecraft:vex" => Some(12.0),
            "minecraft:pillager" | "minecraft:ravager" => Some(15.0),
            _ => None,
        },
        _ => None,
    }
}

/// Paper `Frog.canEat(LivingEntity)`: small (size 1) entity tagged `minecraft:frog_food`.
fn frog_can_eat(level: &ServerLevel, target_id: EntityId) -> bool {
    let Some(core) = level.entities.get_comp::<MobCore>(target_id) else {
        return false;
    };
    if !TagRegistry::global()
        .has_entity_tag("minecraft:frog_food", core.mob_kind.entity_type_name())
    {
        return false;
    }
    level
        .entities
        .get_comp::<CubeSize>(target_id)
        .is_none_or(|s| s.0 == 1)
}

pub(super) fn is_bed_block(state: u32) -> bool {
    GameRegistries::global()
        .block_name_static_from_state(state)
        .is_some_and(|n| n.ends_with("_bed"))
}

pub(super) fn is_workstation_block(state: u32) -> bool {
    matches!(
        GameRegistries::global().block_name_static_from_state(state),
        Some(
            "minecraft:composter"
                | "minecraft:lectern"
                | "minecraft:barrel"
                | "minecraft:blast_furnace"
                | "minecraft:smoker"
                | "minecraft:cartography_table"
                | "minecraft:fletching_table"
                | "minecraft:grindstone"
                | "minecraft:loom"
                | "minecraft:smithing_table"
                | "minecraft:stonecutter"
                | "minecraft:brewing_stand"
                | "minecraft:cauldron"
                | "minecraft:water_cauldron"
                | "minecraft:lava_cauldron"
                | "minecraft:powder_snow_cauldron"
        )
    )
}

pub(super) fn is_bell_block(state: u32) -> bool {
    GameRegistries::global().block_name_static_from_state(state) == Some("minecraft:bell")
}

fn is_frog_preferred_jump_block(state: u32) -> bool {
    matches!(
        GameRegistries::global().block_name_static_from_state(state),
        Some("minecraft:lily_pad" | "minecraft:big_dripleaf")
    )
}

/// A deferred search has no path result yet and must not mark a target unreachable.
struct Deferred;

struct BrainTickContext<'a> {
    path_deferred: bool,
    level: &'a mut ServerLevel,
    mob_id: EntityId,
    mob_handle: hecs::Entity,
    mob_kind: MobKind,
    dim_id: String,
    collider: Collider,
    follow_range: f64,
    is_daytime: bool,
    cache: &'a mut OwnedChunkReadCache,
    nav_eval: &'a mut NavEvalScratch,
    sensing: &'a mut MobSensing,
    melee_attacks: &'a mut Vec<(EntityId, EntityId, f32)>,
    metadata_broadcasts: &'a mut Vec<MetadataBroadcast>,
    side_effects: &'a mut BrainSideEffects,
}

impl<'a> BrainTickContext<'a> {
    fn update_axolotl(&mut self, brain: &mut MobBrain) {
        use MemoryModuleType as Mem;
        let id = self.mob_id;
        let pos = self.mob_pos();
        let wet = self.is_in_water();
        let breeding = self
            .level
            .entities
            .get_comp::<Ageable>(id)
            .is_some_and(|a| a.love_ticks > 0);
        let Some(fish) = self.level.entities.query_one_mut::<&mut AquaticMob>(id) else {
            return;
        };
        let was_dead = fish.play_dead > 0;
        if was_dead {
            fish.play_dead = if wet && !breeding {
                fish.play_dead - 1
            } else {
                0
            };
        }
        let ticks = fish.play_dead;
        let dead = ticks > 0;
        let cooldown = fish.hunting_cooldown;
        if dead {
            brain.set_memory(Mem::PlayDeadTicks, MemoryValue::Int(i32::from(ticks)));
        } else {
            brain.erase_memory(Mem::PlayDeadTicks);
            if was_dead {
                brain.erase_memory(Mem::HurtByEntity);
                self.level.sync_play_dead(id, &self.dim_id, false);
            }
        }
        if cooldown > 0 {
            brain.set_memory_with_expiry(
                Mem::HasHuntingCooldown,
                MemoryValue::Bool(true),
                cooldown,
            );
        } else {
            brain.erase_memory(Mem::HasHuntingCooldown);
        }
        if dead || breeding {
            brain.erase_memory(Mem::NearestAttackable);
        }
        let prey = match brain.get_memory(Mem::NearestAttackable) {
            Some(MemoryValue::Entity(target))
                if self.level.valid_mob_attack(id, *target)
                    && self.level.entities.transform(*target).is_some_and(|t| {
                        pos.distance_squared(t.position) <= 64.
                            && self.level.entity_in_water(*target, t.position, self.cache)
                            && mob_has_line_of_sight_cached(self.cache, pos, t.position)
                    }) =>
            {
                Some(*target)
            }
            _ => None,
        };
        if let Some(target) = prey {
            brain.set_memory(Mem::AttackTarget, MemoryValue::Entity(target));
        } else {
            brain.erase_memory(Mem::AttackTarget);
            brain.erase_memory(Mem::NearestAttackable);
        }
        let fighting = brain.is_active(Activity::Fight);
        brain.set_active_activity_to_first_valid(&[
            Activity::PlayDead,
            Activity::Fight,
            Activity::Idle,
        ]);
        self.set_combat_target_mirror(prey);
        if fighting && prey.is_none() {
            if let Some(mut f) = self.level.entities.get_comp_mut::<AquaticMob>(id) {
                f.hunting_cooldown = 2400;
            }
            brain.set_memory_with_expiry(Mem::HasHuntingCooldown, MemoryValue::Bool(true), 2400);
        }
        if dead || (fighting && prey.is_none()) {
            brain.erase_memory(Mem::WalkTarget);
            brain.erase_memory(Mem::LookTarget);
            self.stop_navigation();
        }
        if !dead && !breeding && prey.is_none() && !brain.has_memory_value(Mem::TemptingPlayer) {
            if self.level.mob_is_baby(id) == Some(true)
                && let Some(&MemoryValue::Entity(adult)) =
                    brain.get_memory(Mem::NearestVisibleAdult)
                && let Some(to) = self.level.entity_position(adult)
                && (25.0..=256.).contains(&pos.distance_squared(to))
            {
                brain.set_memory(
                    Mem::WalkTarget,
                    MemoryValue::WalkTarget(BrainWalkTarget {
                        target: BrainPositionTarget::Entity {
                            id: adult,
                            track_eye: false,
                        },
                        speed_modifier: if wet { 0.6 } else { 0.15 },
                        close_enough_dist: 4,
                    }),
                );
            } else if !wet
                && self.level.current_tick.is_multiple_of(20)
                && let Some(water) = super::mob_ai::panic_water_range(pos.block_pos(), 6, |p| {
                    self.cache.is_loaded(p.chunk_pos())
                        && BlockPathTypeTable::global().type_id(self.cache.get_block(p))
                            == pt::WATER
                })
            {
                brain.set_memory(
                    Mem::WalkTarget,
                    MemoryValue::WalkTarget(BrainWalkTarget {
                        target: BrainPositionTarget::Block(water),
                        speed_modifier: 0.15,
                        close_enough_dist: 0,
                    }),
                );
            }
        }
        if let Some(target) = prey
            && let Some(to) = self.level.entities.transform(target).map(|t| t.position)
        {
            brain.set_memory(
                Mem::LookTarget,
                MemoryValue::LookTarget(BrainPositionTarget::Entity {
                    id: target,
                    track_eye: true,
                }),
            );
            if pos.distance_squared(to) <= 2.25 {
                if !fighting {
                    return;
                }
                brain.erase_memory(Mem::WalkTarget);
                if let Some(mut core) = self.level.entities.get_comp_mut::<MobCore>(id)
                    && core.attack_cooldown == 0
                {
                    core.attack_cooldown = 20;
                    self.melee_attacks.push((id, target, 2.));
                }
            } else {
                brain.set_memory(
                    Mem::WalkTarget,
                    MemoryValue::WalkTarget(BrainWalkTarget {
                        target: BrainPositionTarget::Entity {
                            id: target,
                            track_eye: false,
                        },
                        speed_modifier: if wet { 0.6 } else { 0.15 },
                        close_enough_dist: 1,
                    }),
                );
            }
        }
    }

    fn mob_pos(&self) -> Vec3 {
        self.level
            .entities
            .query_handle::<&Transform>(self.mob_handle)
            .get()
            .map_or(Vec3::ZERO, |tf| tf.position)
    }

    fn mob_on_ground(&self) -> bool {
        self.level
            .entities
            .query_handle::<&Transform>(self.mob_handle)
            .get()
            .is_ok_and(|tf| tf.on_ground)
    }

    fn mob_eye(&self) -> Vec3 {
        let pos = self.mob_pos();
        Vec3::new(pos.x, pos.y + self.mob_kind.eye_height(), pos.z)
    }

    fn is_in_water(&mut self) -> bool {
        let bb = self.collider.bounding_box(self.mob_pos());
        crate::entity::physics::body_fluid(bb, |p| self.cache.get_block(p)).water()
    }

    fn face_and_follow_mate(&self, brain: &mut MobBrain, partner: EntityId) {
        let follow = |brain: &mut MobBrain, id| {
            brain.set_memory(
                MemoryModuleType::LookTarget,
                MemoryValue::LookTarget(BrainPositionTarget::Entity {
                    id,
                    track_eye: true,
                }),
            );
            brain.set_memory(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(BrainWalkTarget {
                    target: BrainPositionTarget::Entity {
                        id,
                        track_eye: false,
                    },
                    speed_modifier: match self.mob_kind {
                        crate::entity::ai::NAUTILUS => 0.4,
                        crate::entity::ai::AXOLOTL => 0.2,
                        _ => 1.,
                    },
                    close_enough_dist: 2,
                }),
            );
        };
        follow(brain, partner);
        if let Some(mut other) = self.level.entities.get_comp_mut::<MobBrain>(partner) {
            follow(&mut other, self.mob_id);
        }
    }

    fn breeding_partner(&self, brain: &MobBrain, existing: Option<EntityId>) -> Option<EntityId> {
        use MemoryModuleType as Mem;
        let ready = |id| {
            self.level
                .entities
                .get_comp::<Ageable>(id)
                .is_some_and(|a| a.love_ticks > 0 && a.age_ticks == 0 && !a.is_baby)
        };
        if !ready(self.mob_id)
            || brain.has_memory_value(Mem::IsPanicking)
            || brain.has_memory_value(Mem::IsPregnant)
        {
            return None;
        }
        let MemoryValue::EntityList(visible) =
            brain.get_memory(Mem::NearestVisibleLivingEntities)?
        else {
            return None;
        };
        visible.iter().copied().find(|&id| {
            existing.is_none_or(|p| p == id)
                && self.is_entity_alive_in_dim(id)
                && self.level.mob_kind(id) == Some(self.mob_kind)
                && ready(id)
                && self
                    .level
                    .entities
                    .get_comp::<MobBrain>(id)
                    .is_some_and(|other| {
                        !other.has_memory_value(Mem::IsPanicking)
                            && !other.has_memory_value(Mem::IsPregnant)
                            && if existing.is_some() {
                                other.get_memory(Mem::BreedTarget)
                                    == Some(&MemoryValue::Entity(self.mob_id))
                            } else {
                                !other.has_memory_value(Mem::BreedTarget)
                            }
                    })
        })
    }
    fn is_entity_alive_in_dim(&self, id: EntityId) -> bool {
        let Some(ident) = self.level.entities.get_comp::<EntityIdentity>(id) else {
            return false;
        };
        if ident.dimension != self.dim_id {
            return false;
        }
        self.level
            .entities
            .get_comp::<LivingStats>(id)
            .is_some_and(|l| !l.dead)
    }

    fn resolve_target_pos(&self, target: BrainPositionTarget) -> Option<Vec3> {
        match target {
            BrainPositionTarget::Block(bp) => Some(Vec3::new(
                f64::from(bp.x) + 0.5,
                f64::from(bp.y),
                f64::from(bp.z) + 0.5,
            )),
            BrainPositionTarget::Pos(v) => Some(v),
            BrainPositionTarget::Entity { id, track_eye } => {
                if !self.is_entity_alive_in_dim(id) {
                    return None;
                }
                let tf = self.level.entities.get_comp::<Transform>(id)?;
                if track_eye {
                    Some(self.level.target_eye(id, tf.position))
                } else {
                    Some(tf.position)
                }
            }
        }
    }

    fn resolve_target_block(&self, target: BrainPositionTarget) -> Option<BlockPos> {
        match target {
            BrainPositionTarget::Block(bp) => Some(bp),
            BrainPositionTarget::Pos(v) => Some(v.block_pos()),
            BrainPositionTarget::Entity { id, .. } => {
                if !self.is_entity_alive_in_dim(id) {
                    return None;
                }
                self.level
                    .entities
                    .get_comp::<Transform>(id)
                    .map(|tf| tf.position.block_pos())
            }
        }
    }

    fn walk_request(target: BrainPositionTarget, goal_block: BlockPos) -> RequestKey {
        match target {
            BrainPositionTarget::Entity { id, .. } => RequestKey::WalkEntity(id),
            _ => RequestKey::WalkBlock(goal_block),
        }
    }

    fn compute_path_to(
        &mut self,
        goal_block: BlockPos,
        key: RequestKey,
    ) -> Result<Option<crate::entity::PaperPath>, Deferred> {
        if self.path_deferred
            || !self
                .nav_eval
                .path_queue
                .admit(self.mob_handle, &self.dim_id, key)
        {
            self.path_deferred = true;
            return Err(Deferred);
        }
        let mob_pos = self.mob_pos();
        let on_ground = self.mob_on_ground();
        let in_water = self.is_in_water();
        let max_fall = self
            .level
            .entities
            .query_handle::<&LivingStats>(self.mob_handle)
            .get()
            .ok()
            .map(|living| {
                max_mob_fall_distance(
                    self.mob_kind,
                    living.health,
                    living.max_health,
                    self.level.level_data.difficulty,
                    false,
                )
            })
            .unwrap_or(3);
        let sea_level = self
            .level
            .dimensions
            .get(&self.dim_id)
            .map_or(63, |d| d.sea_level);
        let avoid_sun = mob_avoids_sun(self.mob_kind)
            && self.is_daytime
            && !self.level.level_data.raining
            && self.dim_id == DIM_OVERWORLD;
        let eval_cfg = PathEvalConfig::new(
            self.mob_kind,
            self.collider,
            mob_pos,
            on_ground,
            in_water,
            self.follow_range,
            max_fall,
            sea_level,
            avoid_sun,
            0,
        );
        Ok(create_mob_path(
            self.cache,
            eval_cfg,
            goal_block,
            self.nav_eval,
        ))
    }

    fn install_path(&mut self, paper_path: &crate::entity::PaperPath, speed_modifier: f32) {
        let mob_pos = self.mob_pos();
        let nav_kind = navigation_kind(self.mob_kind);
        let skip_first = usize::from(
            paper_path.nodes.len() > 1
                || paper_path.nodes.first().is_some_and(|n| {
                    n.pos == navigation_node(mob_pos, nav_kind) || n.pos == mob_pos.block_pos()
                }),
        );
        if let Some(nav) = self
            .level
            .entities
            .query_handle_mut::<&mut MobNavigation>(self.mob_handle)
        {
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
            nav.last_recompute_tick = self.level.current_tick;
            nav.reset_navigation_progress();
            // Only navigation.tick() steers the mob, starting on the next tick.
            nav.path_speed_modifier = Some(speed_modifier);
        }
    }

    fn stop_navigation(&mut self) {
        if let Some(nav) = self
            .level
            .entities
            .query_handle_mut::<&mut MobNavigation>(self.mob_handle)
        {
            nav.stop();
        }
        if let Some(controls) = self
            .level
            .entities
            .query_handle_mut::<&mut MobControls>(self.mob_handle)
        {
            controls.move_control.set_wait();
        }
    }

    fn set_pose_and_tongue(&mut self, pose: Option<u8>, tongue: Option<Option<EntityId>>) {
        let mut entries = Vec::new();
        if let Some(pose) = pose
            && let Some(mut g) = self
                .level
                .entities
                .get_comp_mut::<crate::entity::components::GoatState>(self.mob_id)
            && g.pose != pose
        {
            g.pose = pose;
            entries.push((DATA_POSE, EntityDataValue::Pose(pose)));
        }
        if let Some(fish) = self
            .level
            .entities
            .query_handle_mut::<&mut AquaticMob>(self.mob_handle)
        {
            if let Some(new_pose) = pose
                && fish.pose != new_pose
            {
                fish.pose = new_pose;
                entries.push((DATA_POSE, EntityDataValue::Pose(new_pose)));
            }
            if let Some(new_tongue) = tongue
                && fish.tongue_target != new_tongue
            {
                fish.tongue_target = new_tongue;
                entries.push((
                    DATA_FROG_TONGUE_TARGET_ID,
                    EntityDataValue::OptionalUnsignedInt(new_tongue),
                ));
            }
        }
        if !entries.is_empty() {
            self.metadata_broadcasts
                .push((self.dim_id.clone(), self.mob_id, entries));
        }
    }

    fn frog_pose(&self) -> u8 {
        self.level
            .entities
            .query_handle::<&AquaticMob>(self.mob_handle)
            .get()
            .map_or(POSE_STANDING, |f| f.pose)
    }

    fn set_combat_target_mirror(&mut self, target: Option<EntityId>) {
        if let Some(combat) = self
            .level
            .entities
            .query_handle_mut::<&mut MobCombatTarget>(self.mob_handle)
        {
            combat.target_entity = target;
        }
    }

    fn find_random_stroll_block(
        &mut self,
        rng: &mut LegacyRandomSource,
        swim: bool,
        center: BlockPos,
        radius: i32,
    ) -> Option<BlockPos> {
        let types = BlockPathTypeTable::global();
        for _ in 0..10 {
            let dx = rng.next_u32_bounded((radius * 2 + 1) as u32) as i32 - radius;
            let dy = rng.next_u32_bounded(5) as i32 - 2;
            let dz = rng.next_u32_bounded((radius * 2 + 1) as u32) as i32 - radius;
            if dx == 0 && dz == 0 {
                continue;
            }
            let cand = center.offset(dx, dy, dz);
            if !self.cache.is_loaded(cand.chunk_pos()) {
                continue;
            }
            let state = self.cache.get_block(cand);
            let below = self.cache.get_block(cand.offset(0, -1, 0));
            if swim {
                if types.type_id(state) == pt::WATER {
                    return Some(cand);
                }
            } else if types.type_id(state) == pt::OPEN
                && !BlockCollisionTable::global().boxes(below).is_empty()
            {
                return Some(cand);
            }
        }
        None
    }

    fn find_land_block(&mut self, range: i32, near_water: bool) -> Option<BlockPos> {
        let origin = self.mob_pos().block_pos();
        let types = BlockPathTypeTable::global();
        let shapes = BlockCollisionTable::global();
        let mut best: Option<(i32, BlockPos)> = None;
        for dx in -range..=range {
            for dz in -range..=range {
                for dy in -2..=2 {
                    let cand = origin.offset(dx, dy, dz);
                    if !self.cache.is_loaded(cand.chunk_pos()) {
                        continue;
                    }
                    let state = self.cache.get_block(cand);
                    let below = self.cache.get_block(cand.offset(0, -1, 0));
                    if types.type_id(state) != pt::OPEN || shapes.boxes(below).is_empty() {
                        continue;
                    }
                    if near_water {
                        let touches_water =
                            [(1, 0), (-1, 0), (0, 1), (0, -1)]
                                .into_iter()
                                .any(|(ox, oz)| {
                                    let w = cand.offset(ox, -1, oz);
                                    types.type_id(self.cache.get_block(w)) == pt::WATER
                                        && self.cache.get_block(w.offset(0, 1, 0)) == 0
                                });
                        if !touches_water {
                            continue;
                        }
                    }
                    let d2 = dx * dx + dy * dy + dz * dz;
                    if best.is_none_or(|(bd, _)| d2 < bd) {
                        best = Some((d2, cand));
                    }
                }
            }
        }
        best.map(|(_, bp)| bp)
    }

    fn add_unreachable_tongue_target(&self, brain: &mut MobBrain, target_id: EntityId) {
        let Some(uuid) = self.level.entity_uuid(target_id) else {
            return;
        };
        let mut list: Vec<Uuid> = match brain.get_memory(MemoryModuleType::UnreachableTongueTargets)
        {
            Some(MemoryValue::UuidList(existing)) => existing.clone(),
            _ => Vec::new(),
        };
        if !list.contains(&uuid) {
            if list.len() >= 5 {
                list.remove(0);
            }
            list.push(uuid);
        }
        brain.set_memory_with_expiry(
            MemoryModuleType::UnreachableTongueTargets,
            MemoryValue::UuidList(list),
            100,
        );
    }
}

impl<'a> BrainExecutor for BrainTickContext<'a> {
    fn run_sensor(&mut self, brain: &mut MobBrain, sensor: SensorType, _game_time: i64) {
        let mob_pos = self.mob_pos();
        let mob_eye = self.mob_eye();
        match sensor {
            SensorType::ArmadilloScareDetected => self.sense_danger(brain),
            SensorType::NearestAdult => {
                let adult = match brain.get_memory(MemoryModuleType::NearestVisibleLivingEntities) {
                    Some(MemoryValue::EntityList(near)) => near.iter().copied().find(|&id| {
                        self.level.mob_kind(id) == Some(self.mob_kind)
                            && self.level.mob_is_baby(id) == Some(false)
                    }),
                    _ => None,
                };
                if let Some(id) = adult {
                    brain.set_memory(
                        MemoryModuleType::NearestVisibleAdult,
                        MemoryValue::Entity(id),
                    );
                } else {
                    brain.erase_memory(MemoryModuleType::NearestVisibleAdult);
                }
            }
            SensorType::AxolotlAttackables => {
                use MemoryModuleType as Mem;
                let tags = TagRegistry::global();
                let hunt = !brain.has_memory_value(Mem::HasHuntingCooldown)
                    && self
                        .level
                        .entities
                        .get_comp::<AquaticMob>(self.mob_id)
                        .is_some_and(|f| f.hunting_cooldown == 0);
                let mut nearest = None;
                let mut best = 64.;
                for (ident, tf, col, core, living) in self
                    .level
                    .entities
                    .query::<(
                        &EntityIdentity,
                        &Transform,
                        &Collider,
                        &MobCore,
                        &LivingStats,
                    )>()
                    .iter()
                {
                    let d = mob_pos.distance_squared(tf.position);
                    if ident.dimension != self.dim_id || living.dead || d > best {
                        continue;
                    }
                    let name = core.mob_kind.entity_type_name();
                    if (tags.has_entity_tag("minecraft:axolotl_always_hostiles", name)
                        || hunt && tags.has_entity_tag("minecraft:axolotl_hunt_targets", name))
                        && crate::entity::physics::body_fluid(col.bounding_box(tf.position), |b| {
                            self.cache.get_block(b)
                        })
                        .water()
                        && mob_has_line_of_sight_cached(self.cache, mob_pos, tf.position)
                    {
                        best = d;
                        nearest = Some(ident.id);
                    }
                }
                if let Some(id) = nearest {
                    brain.set_memory(Mem::NearestAttackable, MemoryValue::Entity(id));
                } else {
                    brain.erase_memory(Mem::NearestAttackable);
                }
            }
            SensorType::NearestLivingEntities => {
                let mut near: Vec<(f64, EntityId, Vec3)> = Vec::new();
                for (ident, tf, living, player) in self
                    .level
                    .entities
                    .query::<(
                        &EntityIdentity,
                        &Transform,
                        &LivingStats,
                        Option<&PlayerState>,
                    )>()
                    .iter()
                {
                    if ident.id == self.mob_id || ident.dimension != self.dim_id || living.dead {
                        continue;
                    }
                    if player.is_some_and(|p| p.game_mode == GameMode::Spectator) {
                        continue;
                    }
                    let dx = tf.position.x - mob_pos.x;
                    let dy = tf.position.y - mob_pos.y;
                    let dz = tf.position.z - mob_pos.z;
                    if dx.abs() <= 16.0 && dy.abs() <= 16.0 && dz.abs() <= 16.0 {
                        near.push((dx * dx + dy * dy + dz * dz, ident.id, tf.position));
                    }
                }
                near.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let all_ids: Vec<EntityId> = near.iter().map(|&(_, id, _)| id).collect();
                let mut visible_ids = Vec::with_capacity(all_ids.len());
                for &(_, id, pos) in &near {
                    let target_eye = self.level.target_eye(id, pos);
                    let cache = &mut *self.cache;
                    if self.sensing.has_line_of_sight(id, || {
                        mob_has_line_of_sight_cached(cache, mob_eye, target_eye)
                    }) {
                        visible_ids.push(id);
                    }
                }
                brain.set_memory(
                    MemoryModuleType::NearestLivingEntities,
                    MemoryValue::EntityList(all_ids),
                );
                brain.set_memory(
                    MemoryModuleType::NearestVisibleLivingEntities,
                    MemoryValue::EntityList(visible_ids),
                );
            }
            SensorType::HurtBy => {
                let (hurt_ticks, attacker) = self
                    .level
                    .entities
                    .query_handle::<&MobCombatTarget>(self.mob_handle)
                    .get()
                    .map_or((0, None), |c| (c.hurt_by_ticks, c.hurt_by_target));
                if hurt_ticks > 0 {
                    brain.set_memory(MemoryModuleType::HurtBy, MemoryValue::Bool(true));
                    if let Some(aid) = attacker
                        && self.is_entity_alive_in_dim(aid)
                    {
                        brain.set_memory(MemoryModuleType::HurtByEntity, MemoryValue::Entity(aid));
                    } else {
                        brain.erase_memory(MemoryModuleType::HurtByEntity);
                    }
                } else {
                    brain.erase_memory(MemoryModuleType::HurtBy);
                    brain.erase_memory(MemoryModuleType::HurtByEntity);
                }
            }
            SensorType::IsInWater => {
                if self.is_in_water() {
                    brain.set_memory(MemoryModuleType::IsInWater, MemoryValue::Unit);
                } else {
                    brain.erase_memory(MemoryModuleType::IsInWater);
                }
            }
            SensorType::FrogAttackables => {
                let unreachable: Vec<Uuid> =
                    match brain.get_memory(MemoryModuleType::UnreachableTongueTargets) {
                        Some(MemoryValue::UuidList(u)) => u.clone(),
                        _ => Vec::new(),
                    };
                let visible: Vec<EntityId> =
                    match brain.get_memory(MemoryModuleType::NearestVisibleLivingEntities) {
                        Some(MemoryValue::EntityList(ids)) => ids.clone(),
                        _ => Vec::new(),
                    };
                let mut found = None;
                for id in visible {
                    if !self.is_entity_alive_in_dim(id) || !frog_can_eat(self.level, id) {
                        continue;
                    }
                    if let Some(uuid) = self.level.entity_uuid(id)
                        && unreachable.contains(&uuid)
                    {
                        continue;
                    }
                    if let Some(tf) = self.level.entities.get_comp::<Transform>(id)
                        && mob_pos.distance_squared(tf.position) < 100.0
                    {
                        found = Some(id);
                        break;
                    }
                }
                if let Some(prey) = found {
                    brain.set_memory(
                        MemoryModuleType::NearestAttackable,
                        MemoryValue::Entity(prey),
                    );
                } else {
                    brain.erase_memory(MemoryModuleType::NearestAttackable);
                }
            }
            SensorType::FoodTemptations
            | SensorType::NautilusTemptations
            | SensorType::FrogTemptations => {
                let food = match sensor {
                    SensorType::FoodTemptations
                        if self.mob_kind == crate::entity::ai::ARMADILLO =>
                    {
                        "minecraft:armadillo_food"
                    }
                    SensorType::FoodTemptations if self.mob_kind == crate::entity::ai::SNIFFER => {
                        "minecraft:sniffer_food"
                    }
                    SensorType::FoodTemptations if self.mob_kind == crate::entity::ai::GOAT => {
                        "minecraft:goat_food"
                    }
                    SensorType::FoodTemptations if self.mob_kind == crate::entity::ai::CAMEL => {
                        "minecraft:camel_food"
                    }
                    SensorType::FoodTemptations
                        if self.mob_kind == crate::entity::ai::CAMEL_HUSK =>
                    {
                        "minecraft:camel_husk_food"
                    }
                    SensorType::FoodTemptations
                        if self.mob_kind == crate::entity::ai::HAPPY_GHAST =>
                    {
                        "minecraft:happy_ghast_food"
                    }
                    SensorType::FoodTemptations => "minecraft:axolotl_food",
                    SensorType::NautilusTemptations => "minecraft:nautilus_food",
                    _ => "minecraft:frog_food",
                };
                let tags = TagRegistry::global();
                let regs = GameRegistries::global();
                let mut best: Option<(f64, EntityId)> = None;
                for (ident, tf, living, player) in self
                    .level
                    .entities
                    .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
                    .iter()
                {
                    if ident.dimension != self.dim_id
                        || living.dead
                        || player.game_mode == GameMode::Spectator
                    {
                        continue;
                    }
                    let d2 = mob_pos.distance_squared(tf.position);
                    if d2 > 100.0 {
                        continue;
                    }
                    let holding = [
                        player.inventory.held_item(),
                        player.inventory.get(crate::entity::OFFHAND_SLOT),
                    ]
                    .into_iter()
                    .any(|stack| {
                        !stack.is_empty()
                            && regs
                                .items
                                .get_key_by_id(stack.item_id)
                                .is_some_and(|n| tags.has_item_tag(food, &n.to_string()))
                    });
                    if holding && best.is_none_or(|(bd, _)| d2 < bd) {
                        best = Some((d2, ident.id));
                    }
                }
                if let Some((_, pid)) = best {
                    brain.set_memory(MemoryModuleType::TemptingPlayer, MemoryValue::Entity(pid));
                } else {
                    brain.erase_memory(MemoryModuleType::TemptingPlayer);
                }
            }
            SensorType::NearestPlayers => {
                let mut players: Vec<(f64, EntityId, Vec3, bool)> = Vec::new();
                for (ident, tf, living, player) in self
                    .level
                    .entities
                    .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
                    .iter()
                {
                    if ident.dimension != self.dim_id
                        || living.dead
                        || player.game_mode == GameMode::Spectator
                    {
                        continue;
                    }
                    let d2 = mob_pos.distance_squared(tf.position);
                    if d2 <= 256.0 {
                        let attackable =
                            matches!(player.game_mode, GameMode::Survival | GameMode::Adventure);
                        players.push((d2, ident.id, tf.position, attackable));
                    }
                }
                players.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let all: Vec<EntityId> = players.iter().map(|p| p.1).collect();
                let mut first_vis = None;
                let mut vis_attackable = Vec::new();
                for &(_, pid, pos, attackable) in &players {
                    let target_eye = self.level.target_eye(pid, pos);
                    let cache = &mut *self.cache;
                    if self.sensing.has_line_of_sight(pid, || {
                        mob_has_line_of_sight_cached(cache, mob_eye, target_eye)
                    }) {
                        if first_vis.is_none() {
                            first_vis = Some(pid);
                        }
                        if attackable {
                            vis_attackable.push(pid);
                        }
                    }
                }
                brain.set_memory(
                    MemoryModuleType::NearestPlayers,
                    MemoryValue::EntityList(all),
                );
                if let Some(p) = first_vis {
                    brain.set_memory(
                        MemoryModuleType::NearestVisiblePlayer,
                        MemoryValue::Entity(p),
                    );
                } else {
                    brain.erase_memory(MemoryModuleType::NearestVisiblePlayer);
                }
                if let Some(&p) = vis_attackable.first() {
                    brain.set_memory(
                        MemoryModuleType::NearestVisibleAttackablePlayer,
                        MemoryValue::Entity(p),
                    );
                } else {
                    brain.erase_memory(MemoryModuleType::NearestVisibleAttackablePlayer);
                }
                brain.set_memory(
                    MemoryModuleType::NearestVisibleAttackablePlayers,
                    MemoryValue::EntityList(vis_attackable),
                );
            }
            SensorType::VillagerHostiles => {
                let visible: Vec<EntityId> =
                    match brain.get_memory(MemoryModuleType::NearestVisibleLivingEntities) {
                        Some(MemoryValue::EntityList(ids)) => ids.clone(),
                        _ => Vec::new(),
                    };
                let mut found = None;
                for id in visible {
                    if let Some(core) = self.level.entities.get_comp::<MobCore>(id)
                        && let Some(max_d) = villager_hostile_distance(core.mob_kind)
                        && let Some(tf) = self.level.entities.get_comp::<Transform>(id)
                        && mob_pos.distance_squared(tf.position) <= max_d * max_d
                    {
                        found = Some(id);
                        break;
                    }
                }
                if let Some(h) = found {
                    brain.set_memory(MemoryModuleType::NearestHostile, MemoryValue::Entity(h));
                } else {
                    brain.erase_memory(MemoryModuleType::NearestHostile);
                }
            }
            SensorType::VillagerBabies => {
                let visible: Vec<EntityId> =
                    match brain.get_memory(MemoryModuleType::NearestVisibleLivingEntities) {
                        Some(MemoryValue::EntityList(ids)) => ids.clone(),
                        _ => Vec::new(),
                    };
                let babies: Vec<EntityId> = visible
                    .into_iter()
                    .filter(|&id| {
                        self.level
                            .entities
                            .get_comp::<MobCore>(id)
                            .is_some_and(|c| c.mob_kind == MobKind::Villager)
                            && self
                                .level
                                .entities
                                .get_comp::<Ageable>(id)
                                .is_some_and(|a| a.is_baby)
                    })
                    .collect();
                brain.set_memory(
                    MemoryModuleType::VisibleVillagerBabies,
                    MemoryValue::EntityList(babies),
                );
            }
            SensorType::GolemDetected => {
                let has_golem = match brain.get_memory(MemoryModuleType::NearestLivingEntities) {
                    Some(MemoryValue::EntityList(ids)) => ids.iter().any(|&id| {
                        self.level
                            .entities
                            .get_comp::<MobCore>(id)
                            .is_some_and(|c| c.mob_kind == MobKind::IronGolem)
                    }),
                    _ => false,
                };
                if has_golem {
                    brain.set_memory_with_expiry(
                        MemoryModuleType::GolemDetectedRecently,
                        MemoryValue::Bool(true),
                        599,
                    );
                }
            }
            SensorType::NearestBed => {
                let origin = mob_pos.block_pos();
                let mut nearest = None;
                for dx in -8..=8 {
                    for dz in -8..=8 {
                        for dy in -2..=2 {
                            let bp = origin.offset(dx, dy, dz);
                            if self.cache.is_loaded(bp.chunk_pos())
                                && is_bed_block(self.cache.get_block(bp))
                            {
                                let d2 = dx * dx + dy * dy + dz * dz;
                                if nearest.is_none_or(|(bd, _)| d2 < bd) {
                                    nearest = Some((d2, bp));
                                }
                            }
                        }
                    }
                }
                if let Some((_, bp)) = nearest {
                    brain.set_memory(MemoryModuleType::NearestBed, MemoryValue::BlockPos(bp));
                } else {
                    brain.erase_memory(MemoryModuleType::NearestBed);
                }
            }
            SensorType::PiglinSpecificSensor => {
                self.sense_piglin_specific(brain, false);
            }
            SensorType::PiglinBruteSpecificSensor => {
                self.sense_piglin_specific(brain, true);
            }
            SensorType::HoglinSpecificSensor => {
                self.sense_hoglin_specific(brain);
            }
            SensorType::NearestItems if self.mob_kind == crate::entity::ai::ALLAY => {
                self.sense_allay_item(brain)
            }
            SensorType::NearestItems => {
                let mut nearest: Option<(f64, EntityId)> = None;
                let eye = self.mob_eye();
                for (ident, tf, item) in self
                    .level
                    .entities
                    .query::<(&EntityIdentity, &Transform, &ItemEntityData)>()
                    .iter()
                {
                    if ident.dimension != self.dim_id {
                        continue;
                    }
                    let d2 = mob_pos.distance_squared(tf.position);
                    if d2 <= 256.0
                        && nearest.is_none_or(|(bd, _)| d2 < bd)
                        && (self.mob_kind != MobKind::Piglin
                            || (piglin::is_loved_item(&item.stack)
                                && mob_has_line_of_sight_cached(self.cache, eye, tf.position)))
                    {
                        nearest = Some((d2, ident.id));
                    }
                }
                if let Some((_, item_id)) = nearest {
                    brain.set_memory(
                        MemoryModuleType::NearestVisibleWantedItem,
                        MemoryValue::Entity(item_id),
                    );
                } else {
                    brain.erase_memory(MemoryModuleType::NearestVisibleWantedItem);
                }
            }
            _ => {}
        }
    }

    fn check_extra_start_conditions(
        &mut self,
        brain: &mut MobBrain,
        kind: &mut BehaviorKind,
        _game_time: i64,
    ) -> bool {
        match kind {
            BehaviorKind::Swim { .. } => self.is_in_water(),
            BehaviorKind::AnimalPanic { .. } => {
                !self.level.camel_is_mob_controlled(self.mob_id)
                    && ((self.mob_kind != crate::entity::ai::ARMADILLO
                        && brain.has_memory_value(MemoryModuleType::HurtBy))
                        || brain.has_memory_value(MemoryModuleType::IsPanicking))
            }
            BehaviorKind::LookAtTargetSink => {
                matches!(
                    brain.get_memory(MemoryModuleType::LookTarget),
                    Some(MemoryValue::LookTarget(target)) if self.resolve_target_pos(*target).is_some()
                )
            }
            BehaviorKind::MoveToTargetSink {
                remaining_cooldown,
                last_target,
                speed_modifier,
            } => {
                if *remaining_cooldown > 0 {
                    *remaining_cooldown -= 1;
                    return false;
                }
                let Some(MemoryValue::WalkTarget(wt)) =
                    brain.get_memory(MemoryModuleType::WalkTarget).cloned()
                else {
                    return false;
                };
                let Some(goal_block) = self.resolve_target_block(wt.target) else {
                    brain.erase_memory(MemoryModuleType::WalkTarget);
                    return false;
                };
                let mob_bp = self.mob_pos().block_pos();
                let dist_manh = (goal_block.x - mob_bp.x).abs()
                    + (goal_block.y - mob_bp.y).abs()
                    + (goal_block.z - mob_bp.z).abs();
                if dist_manh <= wt.close_enough_dist {
                    brain.erase_memory(MemoryModuleType::WalkTarget);
                    brain.erase_memory(MemoryModuleType::CantReachWalkTargetSince);
                    return false;
                }
                let Ok(path) =
                    self.compute_path_to(goal_block, Self::walk_request(wt.target, goal_block))
                else {
                    return false;
                };
                if let Some(paper_path) = path {
                    if paper_path.reached {
                        brain.erase_memory(MemoryModuleType::CantReachWalkTargetSince);
                    } else if !brain.has_memory_value(MemoryModuleType::CantReachWalkTargetSince) {
                        brain.set_memory(
                            MemoryModuleType::CantReachWalkTargetSince,
                            MemoryValue::Long(self.level.current_tick as i64),
                        );
                    }
                    *speed_modifier = wt.speed_modifier;
                    *last_target = Some(goal_block);
                    self.install_path(&paper_path, wt.speed_modifier);
                    true
                } else {
                    if !brain.has_memory_value(MemoryModuleType::CantReachWalkTargetSince) {
                        brain.set_memory(
                            MemoryModuleType::CantReachWalkTargetSince,
                            MemoryValue::Long(self.level.current_tick as i64),
                        );
                    }
                    brain.erase_memory(MemoryModuleType::WalkTarget);
                    false
                }
            }
            BehaviorKind::CountDownCooldownTicks { memory } => {
                matches!(brain.get_memory(*memory), Some(MemoryValue::Int(t)) if *t > 0)
            }
            BehaviorKind::FollowTemptation { .. } => {
                matches!(
                    brain.get_memory(MemoryModuleType::TemptingPlayer),
                    Some(MemoryValue::Entity(pid)) if self.is_entity_alive_in_dim(*pid)
                )
            }
            BehaviorKind::ShootTongue { .. } => {
                let Some(MemoryValue::Entity(target_id)) =
                    brain.get_memory(MemoryModuleType::AttackTarget).cloned()
                else {
                    return false;
                };
                if !self.is_entity_alive_in_dim(target_id) || !frog_can_eat(self.level, target_id) {
                    brain.erase_memory(MemoryModuleType::AttackTarget);
                    self.set_combat_target_mirror(None);
                    return false;
                }
                let Some(target_pos) = self
                    .level
                    .entities
                    .get_comp::<Transform>(target_id)
                    .map(|tf| tf.position)
                else {
                    return false;
                };
                let Ok(path) =
                    self.compute_path_to(target_pos.block_pos(), RequestKey::Tongue(target_id))
                else {
                    return false;
                };
                let can_path = path.is_some_and(|p| p.dist_to_target < 1.75);
                if !can_path {
                    brain.erase_memory(MemoryModuleType::AttackTarget);
                    self.set_combat_target_mirror(None);
                    self.add_unreachable_tongue_target(brain, target_id);
                    return false;
                }
                self.frog_pose() != POSE_CROAKING
            }
            BehaviorKind::Croak { .. } => !self.is_in_water() && self.mob_on_ground(),
            BehaviorKind::GoatLongJump(_) | BehaviorKind::LongJumpToPreferredBlock { .. } => {
                !self.is_in_water()
                    && self.mob_on_ground()
                    && !brain.has_memory_value(MemoryModuleType::LongJumpMidJump)
            }
            BehaviorKind::LongJumpMidJump { .. } => {
                brain.has_memory_value(MemoryModuleType::LongJumpMidJump)
            }
            BehaviorKind::AnimalMakeLove { .. } => {
                !brain.has_memory_value(MemoryModuleType::BreedTarget)
                    && self.breeding_partner(brain, None).is_some()
            }
            BehaviorKind::VillagerPanicTrigger => {
                brain.has_memory_value(MemoryModuleType::HurtBy)
                    || brain.has_memory_value(MemoryModuleType::NearestHostile)
            }
            BehaviorKind::WorkAtPoi => {
                let Some(MemoryValue::GlobalPos(gp)) = brain.get_memory(MemoryModuleType::JobSite)
                else {
                    return false;
                };
                gp.dimension == self.dim_id
                    && self.mob_pos().distance_squared(Vec3::new(
                        f64::from(gp.pos.x) + 0.5,
                        f64::from(gp.pos.y),
                        f64::from(gp.pos.z) + 0.5,
                    )) <= 4.0
            }
            BehaviorKind::SleepInBed => {
                let Some(MemoryValue::GlobalPos(gp)) = brain.get_memory(MemoryModuleType::Home)
                else {
                    return false;
                };
                gp.dimension == self.dim_id
                    && self.mob_pos().distance_squared(Vec3::new(
                        f64::from(gp.pos.x) + 0.5,
                        f64::from(gp.pos.y),
                        f64::from(gp.pos.z) + 0.5,
                    )) <= 4.0
            }
            BehaviorKind::DoNothing => true,
            _ => true,
        }
    }

    fn start_behavior(
        &mut self,
        brain: &mut MobBrain,
        kind: &mut BehaviorKind,
        game_time: i64,
        rng: &mut LegacyRandomSource,
    ) {
        match kind {
            BehaviorKind::AnimalPanic { speed_multiplier } => {
                if self.mob_kind.is_camel() {
                    self.side_effects.camel_instant_stands.push(self.mob_id);
                }
                brain.set_memory(MemoryModuleType::IsPanicking, MemoryValue::Bool(true));
                brain.erase_memory(MemoryModuleType::WalkTarget);
                if let Some(dest) = self.find_random_stroll_block(
                    rng,
                    self.mob_kind == crate::entity::ai::TADPOLE || self.mob_kind.is_nautilus(),
                    self.mob_pos().block_pos(),
                    5,
                ) {
                    brain.set_memory(
                        MemoryModuleType::WalkTarget,
                        MemoryValue::WalkTarget(BrainWalkTarget {
                            target: BrainPositionTarget::Block(dest),
                            speed_modifier: *speed_multiplier,
                            close_enough_dist: 0,
                        }),
                    );
                }
            }
            BehaviorKind::MoveToTargetSink { .. } => {
                brain.set_memory(MemoryModuleType::Path, MemoryValue::PathPresent);
            }
            BehaviorKind::ShootTongue {
                phase,
                eat_timer,
                calc_path_counter,
            } => {
                if let Some(MemoryValue::Entity(target_id)) =
                    brain.get_memory(MemoryModuleType::AttackTarget).cloned()
                {
                    brain.set_memory(
                        MemoryModuleType::LookTarget,
                        MemoryValue::LookTarget(BrainPositionTarget::Entity {
                            id: target_id,
                            track_eye: true,
                        }),
                    );
                    brain.set_memory(
                        MemoryModuleType::WalkTarget,
                        MemoryValue::WalkTarget(BrainWalkTarget {
                            target: BrainPositionTarget::Entity {
                                id: target_id,
                                track_eye: false,
                            },
                            speed_modifier: 2.0,
                            close_enough_dist: 0,
                        }),
                    );
                    self.set_combat_target_mirror(Some(target_id));
                    self.set_pose_and_tongue(None, Some(Some(target_id)));
                    *calc_path_counter = 10;
                    *eat_timer = 0;
                    *phase = TonguePhase::MoveToTarget;
                }
            }
            BehaviorKind::Croak { croak_counter } => {
                *croak_counter = 0;
                self.set_pose_and_tongue(Some(POSE_CROAKING), None);
                self.side_effects.sounds.push((
                    self.dim_id.clone(),
                    self.mob_pos(),
                    "minecraft:entity.frog.ambient",
                    1.0,
                ));
            }
            BehaviorKind::GoatLongJump(jump) => self.begin_goat_jump(jump),
            BehaviorKind::LongJumpToPreferredBlock {
                min_cooldown,
                max_cooldown,
                max_height,
                max_width,
                ..
            } => {
                let origin = self.mob_pos().block_pos();
                let shapes = BlockCollisionTable::global();
                let types = BlockPathTypeTable::global();
                let mut preferred = Vec::new();
                let mut fallback = Vec::new();
                for dx in -*max_width..=*max_width {
                    for dz in -*max_width..=*max_width {
                        if dx * dx + dz * dz < 4 {
                            continue;
                        }
                        for dy in -*max_height..=*max_height {
                            let cand = origin.offset(dx, dy, dz);
                            if !self.cache.is_loaded(cand.chunk_pos()) {
                                continue;
                            }
                            let below = cand.offset(0, -1, 0);
                            let s_cand = self.cache.get_block(cand);
                            let s_below = self.cache.get_block(below);
                            if types.type_id(s_cand) != pt::OPEN
                                || types.type_id(s_below) == pt::WATER
                            {
                                continue;
                            }
                            if self.mob_kind == crate::entity::ai::FROG
                                && (is_frog_preferred_jump_block(s_cand)
                                    || is_frog_preferred_jump_block(s_below))
                            {
                                preferred.push(cand);
                            } else if !shapes.boxes(s_below).is_empty() {
                                fallback.push(cand);
                            }
                        }
                    }
                }
                let pool = if !preferred.is_empty() {
                    preferred
                } else {
                    fallback
                };
                if !pool.is_empty() {
                    let chosen = pool[rng.next_u32_bounded(pool.len() as u32) as usize];
                    let from = self.mob_pos();
                    let to = Vec3::new(
                        f64::from(chosen.x) + 0.5,
                        f64::from(chosen.y),
                        f64::from(chosen.z) + 0.5,
                    );
                    let dx = to.x - from.x;
                    let dz = to.z - from.z;
                    let horiz = dx.hypot(dz).max(1.0e-4);
                    let vx = (dx / horiz) * 0.45;
                    let vz = (dz / horiz) * 0.45;
                    let vy = (0.48 + ((to.y - from.y).max(0.0) * 0.12)).min(0.75);
                    self.level
                        .entities
                        .set_velocity(self.mob_id, Vec3::new(vx, vy, vz));
                    brain.set_memory(MemoryModuleType::LongJumpMidJump, MemoryValue::Bool(true));
                    brain.set_memory(
                        MemoryModuleType::LookTarget,
                        MemoryValue::LookTarget(BrainPositionTarget::Block(chosen)),
                    );
                    self.set_pose_and_tongue(Some(POSE_LONG_JUMPING), None);
                    self.side_effects.sounds.push((
                        self.dim_id.clone(),
                        from,
                        "minecraft:entity.frog.long_jump",
                        1.0,
                    ));
                } else {
                    let span = (*max_cooldown - *min_cooldown + 1).max(1) as u32;
                    let cd = *min_cooldown + rng.next_u32_bounded(span) as i32;
                    brain.set_memory(
                        MemoryModuleType::LongJumpCooldownTicks,
                        MemoryValue::Int(cd),
                    );
                }
            }
            BehaviorKind::AnimalMakeLove { due } => {
                let partner = self.breeding_partner(brain, None);
                if let Some(pid) = partner {
                    *due = game_time + 60 + i64::from(rng.next_u32_bounded(50));
                    brain.set_memory(MemoryModuleType::BreedTarget, MemoryValue::Entity(pid));
                    if let Some(mut partner) = self.level.entities.get_comp_mut::<MobBrain>(pid) {
                        partner.set_memory(
                            MemoryModuleType::BreedTarget,
                            MemoryValue::Entity(self.mob_id),
                        );
                    }
                    self.face_and_follow_mate(brain, pid);
                }
            }
            BehaviorKind::VillagerPanicTrigger => {
                brain.set_active_activity(Activity::Panic);
            }
            BehaviorKind::WorkAtPoi => {
                brain.set_memory(
                    MemoryModuleType::LastWorkedAtPoi,
                    MemoryValue::Long(game_time),
                );
                if let Some(v) = self
                    .level
                    .entities
                    .query_handle_mut::<&mut crate::entity::VillagerState>(self.mob_handle)
                {
                    v.trade_uses.clear();
                }
            }
            BehaviorKind::SleepInBed => {
                brain.set_memory(MemoryModuleType::LastSlept, MemoryValue::Long(game_time));
            }
            _ => {}
        }
    }

    fn can_still_use(
        &mut self,
        brain: &mut MobBrain,
        kind: &mut BehaviorKind,
        _game_time: i64,
    ) -> bool {
        match kind {
            BehaviorKind::Swim { .. } => self.is_in_water(),
            BehaviorKind::AnimalPanic { .. } => {
                brain.has_memory_value(MemoryModuleType::IsPanicking)
            }
            BehaviorKind::LookAtTargetSink => matches!(
                brain.get_memory(MemoryModuleType::LookTarget),
                Some(MemoryValue::LookTarget(target)) if self.resolve_target_pos(*target).is_some()
            ),
            BehaviorKind::MoveToTargetSink { .. } => {
                let nav_done = self
                    .level
                    .entities
                    .query_handle::<&MobNavigation>(self.mob_handle)
                    .get()
                    .map_or(true, |n| n.is_done());
                if nav_done {
                    return false;
                }
                let Some(MemoryValue::WalkTarget(wt)) =
                    brain.get_memory(MemoryModuleType::WalkTarget).cloned()
                else {
                    return false;
                };
                let Some(goal_block) = self.resolve_target_block(wt.target) else {
                    return false;
                };
                let mob_bp = self.mob_pos().block_pos();
                let dist_manh = (goal_block.x - mob_bp.x).abs()
                    + (goal_block.y - mob_bp.y).abs()
                    + (goal_block.z - mob_bp.z).abs();
                dist_manh > wt.close_enough_dist
            }
            BehaviorKind::CountDownCooldownTicks { memory } => {
                matches!(brain.get_memory(*memory), Some(MemoryValue::Int(t)) if *t > 0)
            }
            BehaviorKind::FollowTemptation { .. } => {
                !brain.has_memory_value(MemoryModuleType::IsPanicking)
                    && matches!(
                        brain.get_memory(MemoryModuleType::TemptingPlayer),
                        Some(MemoryValue::Entity(pid)) if self.is_entity_alive_in_dim(*pid)
                    )
            }
            BehaviorKind::ShootTongue { phase, .. } => {
                *phase != TonguePhase::Done
                    && brain.has_memory_value(MemoryModuleType::AttackTarget)
                    && !brain.has_memory_value(MemoryModuleType::IsPanicking)
            }
            BehaviorKind::Croak { croak_counter } => *croak_counter < 60 && !self.is_in_water(),
            BehaviorKind::LongJumpMidJump { .. } => {
                brain.has_memory_value(MemoryModuleType::LongJumpMidJump)
                    && !self.mob_on_ground()
                    && !self.is_in_water()
            }
            BehaviorKind::GoatLongJump(jump) => {
                brain.is_active(Activity::LongJump)
                    && self.mob_pos() == jump.origin
                    && !self.is_in_water()
                    && !brain.has_memory_value(MemoryModuleType::LongJumpMidJump)
                    && !brain.has_memory_value(MemoryModuleType::IsPanicking)
                    && (jump.launch.is_some()
                        || jump.pending.is_some()
                        || (jump.tries > 0 && !jump.candidates.is_empty()))
            }
            BehaviorKind::LongJumpToPreferredBlock { .. } => false,
            BehaviorKind::AnimalMakeLove { due } => {
                let Some(MemoryValue::Entity(pid)) =
                    brain.get_memory(MemoryModuleType::BreedTarget)
                else {
                    return false;
                };
                _game_time <= *due && self.breeding_partner(brain, Some(*pid)).is_some()
            }
            BehaviorKind::VillagerPanicTrigger => {
                brain.has_memory_value(MemoryModuleType::HurtBy)
                    || brain.has_memory_value(MemoryModuleType::NearestHostile)
            }
            BehaviorKind::DoNothing => true,
            _ => false,
        }
    }

    fn tick_behavior(
        &mut self,
        brain: &mut MobBrain,
        kind: &mut BehaviorKind,
        game_time: i64,
        rng: &mut LegacyRandomSource,
    ) {
        match kind {
            BehaviorKind::GoatLongJump(jump) => self.tick_goat_jump(brain, jump, game_time, rng),
            BehaviorKind::Swim { chance } => {
                if rng.next_f32() < *chance
                    && let Some(controls) = self
                        .level
                        .entities
                        .query_handle_mut::<&mut MobControls>(self.mob_handle)
                {
                    controls.jump_control.jump();
                }
            }
            BehaviorKind::LookAtTargetSink => {
                if let Some(MemoryValue::LookTarget(target)) =
                    brain.get_memory(MemoryModuleType::LookTarget).cloned()
                    && let Some(pos) = self.resolve_target_pos(target)
                    && let Some(controls) = self
                        .level
                        .entities
                        .query_handle_mut::<&mut MobControls>(self.mob_handle)
                {
                    controls.look_control.set_look_at_default(pos);
                }
            }
            BehaviorKind::MoveToTargetSink {
                last_target,
                speed_modifier,
                ..
            } => {
                if let Some(MemoryValue::WalkTarget(wt)) =
                    brain.get_memory(MemoryModuleType::WalkTarget).cloned()
                    && let Some(goal_block) = self.resolve_target_block(wt.target)
                    && let Some(prev) = *last_target
                {
                    let dx = f64::from(goal_block.x - prev.x);
                    let dy = f64::from(goal_block.y - prev.y);
                    let dz = f64::from(goal_block.z - prev.z);
                    if dx * dx + dy * dy + dz * dz > 4.0
                        && let Ok(Some(new_path)) = self
                            .compute_path_to(goal_block, Self::walk_request(wt.target, goal_block))
                    {
                        *last_target = Some(goal_block);
                        *speed_modifier = wt.speed_modifier;
                        self.install_path(&new_path, wt.speed_modifier);
                    }
                }
            }
            BehaviorKind::CountDownCooldownTicks { memory } => {
                if let Some(MemoryValue::Int(t)) = brain.get_memory(*memory).cloned() {
                    let next = t - 1;
                    if next <= 0 {
                        brain.erase_memory(*memory);
                    } else {
                        brain.set_memory(*memory, MemoryValue::Int(next));
                    }
                }
            }
            BehaviorKind::FollowTemptation { speed_multiplier } => {
                if let Some(MemoryValue::Entity(pid)) =
                    brain.get_memory(MemoryModuleType::TemptingPlayer).cloned()
                    && let Some(ppos) = self
                        .level
                        .entities
                        .get_comp::<Transform>(pid)
                        .map(|tf| tf.position)
                {
                    brain.set_memory(
                        MemoryModuleType::LookTarget,
                        MemoryValue::LookTarget(BrainPositionTarget::Entity {
                            id: pid,
                            track_eye: true,
                        }),
                    );
                    let speed_multiplier =
                        if self.mob_kind == crate::entity::ai::AXOLOTL && !self.is_in_water() {
                            0.15
                        } else {
                            *speed_multiplier
                        };
                    let adult_shell = self.mob_kind.is_nautilus()
                        && self
                            .level
                            .entities
                            .get_comp::<Ageable>(self.mob_id)
                            .is_some_and(|a| !a.is_baby);
                    if self.mob_pos().distance_squared(ppos)
                        < if adult_shell { 12.25 } else { 6.25 }
                    {
                        brain.erase_memory(MemoryModuleType::WalkTarget);
                    } else {
                        brain.set_memory(
                            MemoryModuleType::WalkTarget,
                            MemoryValue::WalkTarget(BrainWalkTarget {
                                target: BrainPositionTarget::Entity {
                                    id: pid,
                                    track_eye: false,
                                },
                                speed_modifier: speed_multiplier,
                                close_enough_dist: 2,
                            }),
                        );
                    }
                }
            }
            BehaviorKind::ShootTongue {
                phase,
                eat_timer,
                calc_path_counter,
            } => {
                let Some(MemoryValue::Entity(target_id)) =
                    brain.get_memory(MemoryModuleType::AttackTarget).cloned()
                else {
                    *phase = TonguePhase::Done;
                    return;
                };
                self.set_combat_target_mirror(Some(target_id));
                self.set_pose_and_tongue(None, Some(Some(target_id)));
                let mob_pos = self.mob_pos();
                match *phase {
                    TonguePhase::MoveToTarget => {
                        let Some(target_pos) = self
                            .level
                            .entities
                            .get_comp::<Transform>(target_id)
                            .map(|tf| tf.position)
                        else {
                            *phase = TonguePhase::Done;
                            return;
                        };
                        let dist = mob_pos.distance_squared(target_pos).sqrt();
                        if dist < 1.75 {
                            self.side_effects.sounds.push((
                                self.dim_id.clone(),
                                mob_pos,
                                "minecraft:entity.frog.tongue",
                                2.0,
                            ));
                            self.set_pose_and_tongue(
                                Some(POSE_USING_TONGUE),
                                Some(Some(target_id)),
                            );
                            let dx = mob_pos.x - target_pos.x;
                            let dy = mob_pos.y - target_pos.y;
                            let dz = mob_pos.z - target_pos.z;
                            let len = (dx * dx + dy * dy + dz * dz).sqrt().max(1.0e-6);
                            self.level.entities.set_velocity(
                                target_id,
                                Vec3::new(dx / len * 0.75, dy / len * 0.75, dz / len * 0.75),
                            );
                            brain.erase_memory(MemoryModuleType::WalkTarget);
                            self.stop_navigation();
                            *eat_timer = 0;
                            *phase = TonguePhase::CatchAnimation;
                        } else if *calc_path_counter <= 0 {
                            brain.set_memory(
                                MemoryModuleType::WalkTarget,
                                MemoryValue::WalkTarget(BrainWalkTarget {
                                    target: BrainPositionTarget::Entity {
                                        id: target_id,
                                        track_eye: false,
                                    },
                                    speed_modifier: 2.0,
                                    close_enough_dist: 0,
                                }),
                            );
                            *calc_path_counter = 10;
                        } else {
                            *calc_path_counter -= 1;
                        }
                    }
                    TonguePhase::CatchAnimation => {
                        let prev = *eat_timer;
                        *eat_timer += 1;
                        if prev >= 6 {
                            *phase = TonguePhase::EatAnimation;
                            self.side_effects.sounds.push((
                                self.dim_id.clone(),
                                mob_pos,
                                "minecraft:entity.frog.eat",
                                2.0,
                            ));
                            if self.is_entity_alive_in_dim(target_id) {
                                self.melee_attacks.push((self.mob_id, target_id, 10.0));
                            }
                        }
                    }
                    TonguePhase::EatAnimation => {
                        if *eat_timer >= 10 {
                            *phase = TonguePhase::Done;
                        } else {
                            *eat_timer += 1;
                        }
                    }
                    TonguePhase::Done => {}
                }
            }
            BehaviorKind::Croak { croak_counter } => {
                *croak_counter += 1;
            }
            BehaviorKind::AnimalMakeLove { due } => {
                if let Some(MemoryValue::Entity(pid)) =
                    brain.get_memory(MemoryModuleType::BreedTarget).cloned()
                    && let Some(ppos) = self
                        .level
                        .entities
                        .get_comp::<Transform>(pid)
                        .map(|tf| tf.position)
                {
                    self.face_and_follow_mate(brain, pid);
                    if game_time < *due || self.mob_pos().distance_squared(ppos) >= 9. {
                        return;
                    }
                    self.level
                        .spawn_experience_orbs(&self.dim_id, self.mob_pos(), 3);
                    // Frogs lay spawn later. Other parents produce a baby now.
                    if self.mob_kind == crate::entity::ai::FROG {
                        brain.set_memory(MemoryModuleType::IsPregnant, MemoryValue::Unit);
                    } else if self.mob_kind == crate::entity::ai::SNIFFER {
                        if let Some(egg) =
                            crate::entity::ItemStack::from_name("minecraft:sniffer_egg", 1)
                        {
                            self.level
                                .spawn_item_entity_in(&self.dim_id, egg, self.mob_pos(), 10);
                        }
                    } else if let Some(baby) =
                        self.level
                            .spawn_baby_mob(&self.dim_id, self.mob_kind, self.mob_pos())
                    {
                        if self.mob_kind.is_nautilus() {
                            self.level.set_mob_owner_uuid(
                                baby,
                                self.level.mob_owner_uuid(self.mob_id).flatten(),
                            );
                        } else if self.mob_kind == crate::entity::ai::HOGLIN
                            && let Some(mut core) =
                                self.level.entities.get_comp_mut::<MobCore>(baby)
                        {
                            core.persistence_required = true;
                        }
                    }
                    brain.erase_memory(MemoryModuleType::BreedTarget);
                    if let Some(mut other) = self.level.entities.get_comp_mut::<MobBrain>(pid) {
                        other.erase_memory(MemoryModuleType::BreedTarget);
                        other.erase_memory(MemoryModuleType::WalkTarget);
                    }
                    for id in [self.mob_id, pid] {
                        if let Some(age) = self.level.entities.query_one_mut::<&mut Ageable>(id) {
                            age.love_ticks = 0;
                            age.age_ticks = 6_000;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn stop_behavior(
        &mut self,
        brain: &mut MobBrain,
        kind: &mut BehaviorKind,
        _game_time: i64,
        rng: &mut LegacyRandomSource,
    ) {
        match kind {
            BehaviorKind::AnimalPanic { .. } => {
                brain.erase_memory(MemoryModuleType::IsPanicking);
            }
            BehaviorKind::LookAtTargetSink => {
                brain.erase_memory(MemoryModuleType::LookTarget);
            }
            BehaviorKind::MoveToTargetSink {
                remaining_cooldown, ..
            } => {
                let stuck = self
                    .level
                    .entities
                    .query_handle::<&MobNavigation>(self.mob_handle)
                    .get()
                    .is_ok_and(|n| n.is_stuck);
                if stuck && brain.has_memory_value(MemoryModuleType::WalkTarget) {
                    *remaining_cooldown = rng.next_u32_bounded(40) as i32;
                }
                self.stop_navigation();
                brain.erase_memory(MemoryModuleType::WalkTarget);
                brain.erase_memory(MemoryModuleType::Path);
            }
            BehaviorKind::FollowTemptation { .. } => {
                brain.set_memory(
                    MemoryModuleType::TemptationCooldownTicks,
                    MemoryValue::Int(100),
                );
                brain.erase_memory(MemoryModuleType::WalkTarget);
                brain.erase_memory(MemoryModuleType::LookTarget);
            }
            BehaviorKind::ShootTongue { phase, .. } => {
                *phase = TonguePhase::Done;
                brain.erase_memory(MemoryModuleType::AttackTarget);
                self.set_combat_target_mirror(None);
                self.set_pose_and_tongue(Some(POSE_STANDING), Some(None));
            }
            BehaviorKind::Croak { .. } => {
                self.set_pose_and_tongue(Some(POSE_STANDING), None);
            }
            BehaviorKind::GoatLongJump(jump) => {
                **jump = Default::default();
                if !brain.has_memory_value(MemoryModuleType::LongJumpMidJump) {
                    brain.erase_memory(MemoryModuleType::LookTarget);
                    brain.set_memory(
                        MemoryModuleType::LongJumpCooldownTicks,
                        MemoryValue::Int((600 + rng.next_u32_bounded(601) as i32) / 2),
                    );
                }
            }
            BehaviorKind::LongJumpMidJump {
                min_cooldown,
                max_cooldown,
            } => {
                brain.erase_memory(MemoryModuleType::LongJumpMidJump);
                let span = (*max_cooldown - *min_cooldown + 1).max(1) as u32;
                let cd = *min_cooldown + rng.next_u32_bounded(span) as i32;
                brain.set_memory(
                    MemoryModuleType::LongJumpCooldownTicks,
                    MemoryValue::Int(cd),
                );
                self.set_pose_and_tongue(Some(POSE_STANDING), None);
                self.side_effects.sounds.push((
                    self.dim_id.clone(),
                    self.mob_pos(),
                    if self.mob_kind == crate::entity::ai::GOAT {
                        "minecraft:entity.goat.step"
                    } else {
                        "minecraft:entity.frog.step"
                    },
                    1.0,
                ));
            }
            BehaviorKind::AnimalMakeLove { .. } => {
                if let Some(MemoryValue::Entity(pid)) =
                    brain.get_memory(MemoryModuleType::BreedTarget)
                    && let Some(mut other) = self.level.entities.get_comp_mut::<MobBrain>(*pid)
                    && other.get_memory(MemoryModuleType::BreedTarget)
                        == Some(&MemoryValue::Entity(self.mob_id))
                {
                    other.erase_memory(MemoryModuleType::BreedTarget);
                    other.erase_memory(MemoryModuleType::WalkTarget);
                }
                brain.erase_memory(MemoryModuleType::WalkTarget);
                brain.erase_memory(MemoryModuleType::LookTarget);
                brain.erase_memory(MemoryModuleType::BreedTarget);
            }
            _ => {}
        }
    }

    fn trigger_one_shot(
        &mut self,
        brain: &mut MobBrain,
        kind: &mut BehaviorKind,
        game_time: i64,
        rng: &mut LegacyRandomSource,
    ) -> bool {
        match kind {
            BehaviorKind::StartAttacking {
                only_when_not_breeding,
            } => {
                if *only_when_not_breeding && brain.has_memory_value(MemoryModuleType::BreedTarget)
                {
                    return false;
                }
                let Some(MemoryValue::Entity(target_id)) = brain
                    .get_memory(MemoryModuleType::NearestAttackable)
                    .cloned()
                else {
                    return false;
                };
                if !self.is_entity_alive_in_dim(target_id) {
                    return false;
                }
                brain.set_memory(
                    MemoryModuleType::AttackTarget,
                    MemoryValue::Entity(target_id),
                );
                brain.erase_memory(MemoryModuleType::CantReachWalkTargetSince);
                self.set_combat_target_mirror(Some(target_id));
                true
            }
            BehaviorKind::StopAttackingIfTargetInvalid => {
                let valid = matches!(
                    brain.get_memory(MemoryModuleType::AttackTarget),
                    Some(MemoryValue::Entity(tid)) if self.is_entity_alive_in_dim(*tid)
                );
                if !valid {
                    brain.erase_memory(MemoryModuleType::AttackTarget);
                    self.set_combat_target_mirror(None);
                    true
                } else {
                    false
                }
            }
            BehaviorKind::SetEntityLookTargetSometimes {
                max_dist,
                min_interval,
                max_interval,
                ticks_until_next,
            } => {
                if *ticks_until_next > 0 {
                    *ticks_until_next -= 1;
                    return false;
                }
                let span = (*max_interval - *min_interval + 1).max(1) as u32;
                *ticks_until_next = *min_interval + rng.next_u32_bounded(span) as i32;
                let mob_pos = self.mob_pos();
                let max_d2 = f64::from(*max_dist) * f64::from(*max_dist);
                let player = self
                    .level
                    .entities
                    .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
                    .iter()
                    .filter(|(ident, tf, living, p)| {
                        ident.dimension == self.dim_id
                            && !living.dead
                            && p.game_mode != GameMode::Spectator
                            && mob_pos.distance_squared(tf.position) <= max_d2
                    })
                    .min_by(|a, b| {
                        mob_pos
                            .distance_squared(a.1.position)
                            .total_cmp(&mob_pos.distance_squared(b.1.position))
                    })
                    .map(|(ident, _, _, _)| ident.id);
                if let Some(pid) = player {
                    brain.set_memory(
                        MemoryModuleType::LookTarget,
                        MemoryValue::LookTarget(BrainPositionTarget::Entity {
                            id: pid,
                            track_eye: true,
                        }),
                    );
                    true
                } else {
                    false
                }
            }
            BehaviorKind::SetWalkTargetFromLookTarget {
                speed_multiplier,
                close_enough,
            } => {
                if self.level.camel_refuses_to_move(self.mob_id) {
                    return false;
                }
                let Some(MemoryValue::LookTarget(target)) =
                    brain.get_memory(MemoryModuleType::LookTarget).cloned()
                else {
                    return false;
                };
                brain.set_memory(
                    MemoryModuleType::WalkTarget,
                    MemoryValue::WalkTarget(BrainWalkTarget {
                        target,
                        speed_modifier: *speed_multiplier,
                        close_enough_dist: *close_enough,
                    }),
                );
                true
            }
            BehaviorKind::RandomStroll {
                speed_multiplier,
                swim,
            } => {
                if self.level.camel_refuses_to_move(self.mob_id) {
                    return false;
                }
                let Some(dest) =
                    self.find_random_stroll_block(rng, *swim, self.mob_pos().block_pos(), 6)
                else {
                    return false;
                };
                brain.set_memory(
                    MemoryModuleType::WalkTarget,
                    MemoryValue::WalkTarget(BrainWalkTarget {
                        target: BrainPositionTarget::Block(dest),
                        speed_modifier: *speed_multiplier,
                        close_enough_dist: 0,
                    }),
                );
                true
            }
            BehaviorKind::TriggerIfOnGround => self.mob_on_ground(),
            BehaviorKind::TriggerIfInWater => self.is_in_water(),
            BehaviorKind::TryFindLand {
                range,
                speed_multiplier,
                next_start_tick,
            } => {
                if !self.is_in_water() || game_time < *next_start_tick {
                    return false;
                }
                *next_start_tick = game_time + 60;
                if let Some(land) = self.find_land_block(*range, false) {
                    brain.set_memory(
                        MemoryModuleType::WalkTarget,
                        MemoryValue::WalkTarget(BrainWalkTarget {
                            target: BrainPositionTarget::Block(land),
                            speed_modifier: *speed_multiplier,
                            close_enough_dist: 0,
                        }),
                    );
                    brain.set_memory(
                        MemoryModuleType::LookTarget,
                        MemoryValue::LookTarget(BrainPositionTarget::Block(land)),
                    );
                    true
                } else {
                    false
                }
            }
            BehaviorKind::TryFindLandNearLiquid {
                range,
                speed_multiplier,
                next_start_tick,
            } => {
                if game_time < *next_start_tick {
                    return false;
                }
                *next_start_tick = game_time + 40;
                if let Some(land) = self.find_land_block(*range, true) {
                    brain.set_memory(
                        MemoryModuleType::WalkTarget,
                        MemoryValue::WalkTarget(BrainWalkTarget {
                            target: BrainPositionTarget::Block(land),
                            speed_modifier: *speed_multiplier,
                            close_enough_dist: 0,
                        }),
                    );
                    brain.set_memory(
                        MemoryModuleType::LookTarget,
                        MemoryValue::LookTarget(BrainPositionTarget::Block(land)),
                    );
                    true
                } else {
                    false
                }
            }
            BehaviorKind::TryLaySpawnOnFluidNearLand => {
                if self.is_in_water() || !self.mob_on_ground() {
                    return false;
                }
                let below = self.mob_pos().block_pos().offset(0, -1, 0);
                let types = BlockPathTypeTable::global();
                for (dx, dz) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                    let water_pos = below.offset(dx, 0, dz);
                    let spawn_pos = water_pos.offset(0, 1, 0);
                    if !self.cache.is_loaded(water_pos.chunk_pos()) {
                        continue;
                    }
                    if types.type_id(self.cache.get_block(water_pos)) == pt::WATER
                        && self.cache.get_block(spawn_pos) == 0
                        && let Some(frogspawn) =
                            GameRegistries::global().block_state_id("minecraft:frogspawn")
                    {
                        self.side_effects.block_placements.push((
                            self.dim_id.clone(),
                            spawn_pos,
                            frogspawn,
                        ));
                        self.side_effects.sounds.push((
                            self.dim_id.clone(),
                            self.mob_pos(),
                            "minecraft:entity.frog.lay_spawn",
                            1.0,
                        ));
                        brain.erase_memory(MemoryModuleType::IsPregnant);
                        return true;
                    }
                }
                false
            }
            BehaviorKind::UpdateActivityFromSchedule => {
                brain.update_activity_from_schedule(self.level.day_time, game_time);
                true
            }
            BehaviorKind::WakeUp => {
                if !brain.is_active(Activity::Rest)
                    && brain.has_memory_value(MemoryModuleType::LastSlept)
                {
                    brain.set_memory(MemoryModuleType::LastWoken, MemoryValue::Long(game_time));
                    true
                } else {
                    false
                }
            }
            BehaviorKind::SetWalkTargetFromBlockMemory {
                memory,
                speed_multiplier,
                close_enough,
                too_far,
            } => {
                let Some(MemoryValue::GlobalPos(gp)) = brain.get_memory(*memory).cloned() else {
                    return false;
                };
                if gp.dimension != self.dim_id {
                    return false;
                }
                let mob_bp = self.mob_pos().block_pos();
                let dist = (gp.pos.x - mob_bp.x).abs()
                    + (gp.pos.y - mob_bp.y).abs()
                    + (gp.pos.z - mob_bp.z).abs();
                if dist <= *close_enough || dist > *too_far {
                    return false;
                }
                brain.set_memory(
                    MemoryModuleType::WalkTarget,
                    MemoryValue::WalkTarget(BrainWalkTarget {
                        target: BrainPositionTarget::Block(gp.pos),
                        speed_modifier: *speed_multiplier,
                        close_enough_dist: *close_enough,
                    }),
                );
                true
            }
            BehaviorKind::StrollAroundPoi {
                memory,
                speed_multiplier,
                max_dist,
            } => {
                let Some(MemoryValue::GlobalPos(gp)) = brain.get_memory(*memory).cloned() else {
                    return false;
                };
                if gp.dimension != self.dim_id {
                    return false;
                }
                let Some(dest) =
                    self.find_random_stroll_block(rng, false, gp.pos, (*max_dist).min(8))
                else {
                    return false;
                };
                brain.set_memory(
                    MemoryModuleType::WalkTarget,
                    MemoryValue::WalkTarget(BrainWalkTarget {
                        target: BrainPositionTarget::Block(dest),
                        speed_modifier: *speed_multiplier,
                        close_enough_dist: 1,
                    }),
                );
                true
            }
            BehaviorKind::ValidateNearbyPoi { memory } => {
                let Some(MemoryValue::GlobalPos(gp)) = brain.get_memory(*memory).cloned() else {
                    return false;
                };
                if gp.dimension != self.dim_id {
                    return false;
                }
                let center = Vec3::new(
                    f64::from(gp.pos.x) + 0.5,
                    f64::from(gp.pos.y),
                    f64::from(gp.pos.z) + 0.5,
                );
                if self.mob_pos().distance_squared(center) > 256.0
                    || !self.cache.is_loaded(gp.pos.chunk_pos())
                {
                    return false;
                }
                let state = self.cache.get_block(gp.pos);
                let still_valid = match *memory {
                    MemoryModuleType::Home => is_bed_block(state),
                    MemoryModuleType::JobSite | MemoryModuleType::PotentialJobSite => {
                        is_workstation_block(state)
                    }
                    MemoryModuleType::MeetingPoint => is_bell_block(state),
                    _ => true,
                };
                if !still_valid {
                    brain.erase_memory(*memory);
                    true
                } else {
                    false
                }
            }
            BehaviorKind::InteractWithDoor => false,
            _ => false,
        }
    }
}

impl ServerLevel {
    /// Executes one Paper `Brain.tick()` + species post-tick activity update for a Brain mob.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tick_brain_mob(
        &mut self,
        mob_id: EntityId,
        mob_handle: hecs::Entity,
        mob_kind: MobKind,
        dim_id: &str,
        collider: Collider,
        follow_range: f64,
        is_daytime: bool,
        cache: &mut OwnedChunkReadCache,
        nav_eval: &mut NavEvalScratch,
        sensing: &mut MobSensing,
        rng: &mut LegacyRandomSource,
        melee_attacks: &mut Vec<(EntityId, EntityId, f32)>,
        metadata_broadcasts: &mut Vec<MetadataBroadcast>,
        side_effects: &mut BrainSideEffects,
    ) {
        let Some(mut brain) = self
            .entities
            .query_handle_mut::<&mut MobBrain>(mob_handle)
            .map(std::mem::take)
        else {
            return;
        };

        // Purge dead/despawned/cross-dimension entity references before running sensors & behaviors.
        let dim_owned = dim_id.to_owned();
        brain.purge_invalid_entities(|id| {
            self.entities
                .get_comp::<EntityIdentity>(id)
                .is_some_and(|ident| ident.dimension == dim_owned)
                && self
                    .entities
                    .get_comp::<LivingStats>(id)
                    .is_some_and(|l| !l.dead)
        });

        let game_time = self.current_tick as i64;
        {
            let mut ctx = BrainTickContext {
                path_deferred: false,
                level: self,
                mob_id,
                mob_handle,
                mob_kind,
                dim_id: dim_owned,
                collider,
                follow_range,
                is_daytime,
                cache,
                nav_eval,
                sensing,
                melee_attacks,
                metadata_broadcasts,
                side_effects,
            };
            if mob_kind == crate::entity::ai::GOAT
                && !brain.has_memory_value(MemoryModuleType::LongJumpMidJump)
            {
                // Reserve the movement activity before idle behaviors can start a stroll.
                brain.set_active_activity_to_first_valid(&[
                    Activity::Ram,
                    Activity::LongJump,
                    Activity::Idle,
                ]);
            }
            brain.tick_with(game_time, rng, &mut ctx);

            if mob_kind == crate::entity::ai::COPPER_GOLEM {
                ctx.update_copper(&mut brain, rng);
            } else if mob_kind == MobKind::Piglin {
                ctx.update_piglin(&mut brain, rng, false);
            } else if mob_kind == crate::entity::ai::PIGLIN_BRUTE {
                ctx.update_piglin(&mut brain, rng, true);
            } else if mob_kind == crate::entity::ai::HOGLIN {
                ctx.update_hoglin(&mut brain, rng);
            } else if mob_kind == crate::entity::ai::ZOGLIN {
                ctx.update_zoglin(&mut brain, rng);
            } else if mob_kind == crate::entity::ai::HAPPY_GHAST {
                ctx.update_happy_ghast(&mut brain);
            } else if mob_kind.is_camel() {
                ctx.update_camel(&mut brain, rng);
            } else if mob_kind == crate::entity::ai::ALLAY {
                ctx.update_allay(&mut brain, rng);
            } else if mob_kind == crate::entity::ai::SNIFFER {
                ctx.update_sniffer(&mut brain, rng);
            } else if mob_kind == crate::entity::ai::GOAT {
                ctx.update_goat(&mut brain, rng);
            } else if mob_kind == crate::entity::ai::ARMADILLO {
                ctx.update_armadillo(&mut brain, rng);
            } else if mob_kind == crate::entity::ai::AXOLOTL {
                ctx.update_axolotl(&mut brain);
            } else if mob_kind.is_nautilus() {
                ctx.level.tick_nautilus(
                    mob_id,
                    &ctx.dim_id,
                    ctx.cache,
                    &mut brain,
                    rng,
                    ctx.melee_attacks,
                );
            }
            // Species activity switch point:
            // - Frog (`Frog.customServerAiStep`): runs `FrogAi.updateActivity` right after `Brain.tick()`.
            // - Villager: switches inside `Brain.tick()` via `UpdateActivityFromSchedule` / `VillagerPanicTrigger`.
            if mob_kind.entity_type_name() == "minecraft:frog" {
                let prev_activity = brain.active_non_core_activity();
                brain.set_active_activity_to_first_valid(&FROG_ACTIVITY_ORDER);
                if prev_activity == Some(Activity::Tongue) && !brain.is_active(Activity::Tongue) {
                    ctx.set_combat_target_mirror(None);
                    ctx.set_pose_and_tongue(Some(POSE_STANDING), Some(None));
                }
            }
        }

        if let Some(slot) = self.entities.query_handle_mut::<&mut MobBrain>(mob_handle) {
            *slot = brain;
        }
    }

    /// Paper `Villager.refreshBrain(level)`: stops running behaviors, packs serializable memories,
    /// rebuilds activities/schedule for current `is_baby` state, and restores memories.
    pub(super) fn refresh_villager_brain(&mut self, mob_id: EntityId) {
        let Some((mob_handle, mob_kind, is_baby)) = self
            .entities
            .query_one::<(&MobCore, Option<&Ageable>)>(mob_id)
            .get()
            .ok()
            .and_then(|(core, age)| {
                let handle = self.entities.handle(mob_id)?;
                Some((handle, core.mob_kind, age.is_some_and(|a| a.is_baby)))
            })
        else {
            return;
        };
        if mob_kind != MobKind::Villager {
            return;
        }
        let Some((ident, core, collider, brain)) =
            self.entities
                .query_handle_mut::<(&EntityIdentity, &MobCore, &Collider, &mut MobBrain)>(
                    mob_handle,
                )
        else {
            return;
        };
        let dim_id = ident.dimension.clone();
        let follow_range = core.follow_range;
        let collider = *collider;
        let mut old = std::mem::take(brain);
        let game_time = self.current_tick as i64;
        let mut rng = LegacyRandomSource::new((self.current_tick ^ mob_id as u64) as i64);
        if old.running_behavior_count() != 0 {
            let chunks = self
                .dimensions
                .get(&dim_id)
                .map_or(&self.chunks, |d| &d.chunks)
                .clone();
            let is_daytime = (0..12_500).contains(&self.day_time.rem_euclid(24_000));
            let mut ctx = BrainTickContext {
                level: self,
                mob_id,
                mob_handle,
                mob_kind,
                dim_id,
                collider,
                follow_range,
                is_daytime,
                path_deferred: false,
                cache: &mut OwnedChunkReadCache::new(chunks),
                nav_eval: &mut NavEvalScratch::default(),
                sensing: &mut MobSensing::default(),
                melee_attacks: &mut Vec::new(),
                metadata_broadcasts: &mut Vec::new(),
                side_effects: &mut BrainSideEffects::default(),
            };
            old.stop_all(game_time, &mut rng, &mut ctx);
        }
        self.navigation_scratch
            .nav_eval
            .path_queue
            .cancel(mob_handle);
        let packed = old.to_nbt();
        if let Some(mut fresh) = MobBrain::for_species(MobKind::Villager, is_baby, Some(&mut rng)) {
            fresh.load_nbt(&packed);
            fresh.update_activity_from_schedule(self.day_time, self.current_tick as i64);
            if let Some(slot) = self.entities.query_handle_mut::<&mut MobBrain>(mob_handle) {
                *slot = fresh;
            }
        }
    }
}
