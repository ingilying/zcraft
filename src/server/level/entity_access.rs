//! Stable high-level entity query and mutation helpers on [`ServerLevel`].
//!
//! External callers and integration tests access entity state through these methods so they
//! remain decoupled from the underlying entity storage layout.

use uuid::Uuid;

use crate::core::{BlockPos, Vec3};
use crate::entity::ai::MobGoal;
use crate::entity::components::{CubeSize, SulfurCubeState};
use crate::entity::{
    ActivationState, Ageable, Collider, CreeperState, EntityId, EntityIdentity, EntityKind,
    GuardianState, ItemEntityData, ItemStack, LivingStats, MobCombatTarget, MobCore, MobKind,
    MobNavigation, MoveIntent, PlayerData, PrimedTntData, ProjectileData, SkeletonRangedState,
    Tameable, Transform, VillagerState, entity_from_nbt_at, entity_to_nbt,
};
use crate::nbt::NbtCompound;

use super::ServerLevel;

impl ServerLevel {
    /// Set runtime team membership shared by collision and combat targeting.
    pub fn set_entity_team(&mut self, id: EntityId, team: Option<super::CollisionTeam>) -> bool {
        if let Some(team) = team {
            self.entities.insert_one(id, team)
        } else {
            self.entities
                .remove_one::<super::CollisionTeam>(id)
                .is_some()
        }
    }

    /// Resolve only loaded living owners in this dimension, as EntityReference does.
    pub(super) fn tame_owner(&self, id: EntityId) -> Option<EntityId> {
        let uuid = self.mob_owner_uuid(id)??;
        let owner = self.entities.id_by_uuid(uuid)?;
        let pet = self.entities.get_comp::<EntityIdentity>(id)?;
        let other = self.entities.get_comp::<EntityIdentity>(owner)?;
        (id != owner
            && pet.dimension == other.dimension
            && self.entities.get_comp::<LivingStats>(owner).is_some())
        .then_some(owner)
    }

    fn root_owner(&self, id: EntityId) -> Option<EntityId> {
        let mut owner = self.tame_owner(id)?;
        if self.mob_owner_uuid(owner).is_none() {
            return Some(owner);
        }
        // Only nested ownership needs cycle detection.
        let mut seen = vec![id];
        while self.mob_owner_uuid(owner).is_some() {
            if seen.contains(&owner) {
                return None;
            }
            seen.push(owner);
            owner = self.tame_owner(owner)?;
        }
        Some(owner)
    }

    /// Entity.isAlliedTo is symmetric. A tame animal inherits its owner's team
    /// unless explicitly assigned one, and also defers to its owner's allies.
    pub(super) fn ai_allies(&self, a: EntityId, b: EntityId) -> bool {
        let left = self.root_owner(a);
        let right = self.root_owner(b);
        if a == b || left == Some(b) || right == Some(a) {
            return true;
        }
        let team = |id| {
            self.entities
                .get_comp::<super::CollisionTeam>(id)
                .map(|t| t.id)
        };
        let owner_a = left.and_then(team);
        let owner_b = right.and_then(team);
        let team_a = team(a).or(owner_a);
        let team_b = team(b).or(owner_b);
        team_a.is_some_and(|t| Some(t) == team_b || Some(t) == owner_b)
            || owner_a.is_some_and(|t| Some(t) == team_b)
    }

    /// Snapshot of the player's active block breaking session.
    pub fn mining_session(&self, id: EntityId) -> Option<crate::entity::MiningSession> {
        self.entities
            .get_comp::<crate::entity::MiningSession>(id)
            .map(|s| (*s).clone())
    }

    /// Snapshot of the active item use, if the player still holds the same item.
    pub fn item_use(&self, id: EntityId) -> Option<crate::entity::UsingItem> {
        let session = self.entities.get_comp::<crate::entity::UsingItem>(id)?;
        session
            .matches(&self.entities.player(id)?.0)
            .then(|| (*session).clone())
    }

    /// Total number of live entities currently owned by this level.
    pub fn entity_count(&self) -> usize {
        self.entities.len()
    }

    /// Returns whether an entity with `id` exists in this level.
    pub fn has_entity(&self, id: EntityId) -> bool {
        self.entities.contains(id)
    }

    /// Removes an entity directly by ID, returning `true` if it existed.
    pub fn remove_entity(&mut self, id: EntityId) -> bool {
        let passengers = self
            .entities
            .get_comp::<crate::entity::MobMount>(id)
            .map(|m| m.passenger_list())
            .unwrap_or_default();
        for pid in passengers {
            let _ = self.dismount_entity(pid);
        }
        let _ = self.dismount_entity(id);
        let dim = self.entity_dimension(id).to_owned();
        let removed = self.entities.despawn(id);
        if removed && let Some(d) = self.dimensions.get_mut(&dim) {
            d.runtime.tracker.remove_entity(id);
        }
        removed
    }

    /// Returns the persistent UUID of an entity, if present.
    pub fn entity_uuid(&self, id: EntityId) -> Option<Uuid> {
        self.entities.uuid(id)
    }

    /// Returns the MC 26.3 registry `entity_type` ID of an entity, if present.
    pub fn entity_type_id(&self, id: EntityId) -> Option<u32> {
        self.entities.entity_type_id(id)
    }

    /// Updates an entity's dimension string directly.
    pub fn set_entity_dimension(&mut self, id: EntityId, dim: impl Into<String>) -> bool {
        let dim = dim.into();
        let old_dim = self.entity_dimension(id).to_owned();
        if old_dim != dim {
            self.cancel_player_actions(id);
            if let Some(d) = self.dimensions.get_mut(&old_dim) {
                d.runtime.tracker.remove_entity(id);
            }
        }
        self.entities.set_dimension(id, dim)
    }

    /// Returns all entity IDs matching `kind`.
    pub fn find_entities_by_kind(&self, kind: EntityKind) -> Vec<EntityId> {
        self.entities
            .query::<&EntityIdentity>()
            .iter()
            .filter(|ident| ident.kind == kind)
            .map(|ident| ident.id)
            .collect()
    }

    /// Returns whether any live entity has the given `kind`.
    pub fn has_entity_of_kind(&self, kind: EntityKind) -> bool {
        self.entities
            .query::<&EntityIdentity>()
            .iter()
            .any(|ident| ident.kind == kind)
    }

    /// Serializes an entity to vanilla-shaped entity NBT, if present.
    pub fn entity_to_nbt(&self, id: EntityId) -> Option<NbtCompound> {
        self.entities.entity_ref(id).map(entity_to_nbt)
    }

    /// Deserializes an entity from vanilla-shaped entity NBT and inserts it under `id`.
    /// Regenerates the UUID if another live entity already owns it.
    pub fn spawn_entity_from_nbt(&mut self, id: EntityId, tag: &NbtCompound) -> bool {
        let mut builder = hecs::EntityBuilder::new();
        let Some(mut uuid) = entity_from_nbt_at(
            id,
            crate::world::DIM_OVERWORLD,
            tag,
            self.current_tick,
            &mut builder,
        ) else {
            return false;
        };
        if self.entities.id_by_uuid(uuid).is_some() {
            uuid = Uuid::new_v4();
            if let Some(ident) = builder.get_mut::<&mut EntityIdentity>() {
                ident.uuid = uuid;
            }
        }
        if tag.get_string("id") == Some("minecraft:ender_dragon") {
            self.next_entity_id
                .fetch_max(id.saturating_add(9), std::sync::atomic::Ordering::Relaxed);
        }
        self.entities.spawn_builder(id, uuid, &mut builder);
        if self.mob_kind(id) == Some(MobKind::ZombieVillager)
            && let Some((starter, time)) = self
                .entities
                .get_comp::<crate::entity::components::ZombieVillagerCuring>(id)
                .filter(|c| c.is_converting())
                .map(|c| (c.conversion_starter, c.conversion_time))
        {
            self.start_zombie_villager_curing(id, starter, time, false);
        }
        self.refresh_villager_brain(id);
        true
    }

    /// Returns an entity's current world-space position.
    pub fn entity_position(&self, id: EntityId) -> Option<Vec3> {
        self.entities.position(id)
    }

    /// Returns an entity's full spatial transform.
    pub fn entity_transform(&self, id: EntityId) -> Option<Transform> {
        self.entities.transform(id)
    }

    /// Updates an entity's transform and marks it dirty for tracker sync.
    pub fn set_entity_transform(
        &mut self,
        id: EntityId,
        position: Vec3,
        yaw: Option<f32>,
        pitch: Option<f32>,
        on_ground: bool,
    ) -> bool {
        let updated = self
            .entities
            .set_transform(id, position, yaw, pitch, on_ground);
        if updated {
            let dim = self.entity_dimension(id).to_owned();
            if let Some(d) = self.dimensions.get_mut(&dim) {
                d.runtime.tracker.update_entity_position(id, position);
            }
        }
        updated
    }

    /// Sets an entity's world-space position without altering rotation or groundedness.
    pub fn set_entity_position(&mut self, id: EntityId, position: Vec3) -> bool {
        let updated = self.entities.set_position(id, position);
        if updated {
            let dim = self.entity_dimension(id).to_owned();
            if let Some(d) = self.dimensions.get_mut(&dim) {
                d.runtime.tracker.update_entity_position(id, position);
            }
        }
        updated
    }

    /// Sets an entity's `on_ground` flag directly.
    pub fn set_entity_on_ground(&mut self, id: EntityId, on_ground: bool) -> bool {
        if let Some(tf) = self.entities.query_one_mut::<&mut Transform>(id) {
            tf.on_ground = on_ground;
            true
        } else {
            false
        }
    }

    /// Returns an entity's current velocity vector.
    pub fn entity_velocity(&self, id: EntityId) -> Option<Vec3> {
        self.entities.velocity(id)
    }

    /// Sets an entity's velocity vector directly.
    pub fn set_entity_velocity(&mut self, id: EntityId, velocity: Vec3) -> bool {
        self.entities.set_velocity(id, velocity)
    }

    /// Sets an entity's Entity Activation Range active flag directly.
    pub fn set_entity_active(&mut self, id: EntityId, active: bool) -> bool {
        self.entities.set_active(id, active)
    }

    /// Counts entities currently marked active by Entity Activation Range.
    pub fn active_entity_count(&self) -> usize {
        self.entities
            .query::<&ActivationState>()
            .iter()
            .filter(|a| a.active)
            .count()
    }

    /// Returns a copy of an entity's `LivingStats`, if it is a living entity.
    pub fn entity_living(&self, id: EntityId) -> Option<LivingStats> {
        self.entities.living(id)
    }

    /// Returns an entity's current health, if it is a living entity.
    pub fn entity_health(&self, id: EntityId) -> Option<f32> {
        self.entities.living(id).map(|l| l.health)
    }

    /// Mutates an entity's `LivingStats` in place.
    pub fn with_living_mut<R>(
        &mut self,
        id: EntityId,
        f: impl FnOnce(&mut LivingStats) -> R,
    ) -> Option<R> {
        self.entities.living_mut(id).map(f)
    }

    /// Inspects a player's `PlayerData` immutably.
    pub fn with_player<R>(&self, id: EntityId, f: impl FnOnce(&PlayerData) -> R) -> Option<R> {
        self.entities.player(id).map(|p| f(&p))
    }

    /// Mutates a player's `PlayerData` in place.
    pub fn with_player_mut<R>(
        &mut self,
        id: EntityId,
        f: impl FnOnce(&mut PlayerData) -> R,
    ) -> Option<R> {
        self.entities.player_mut(id).map(f)
    }

    /// Inspects a dropped item entity's `ItemEntityData`.
    pub fn with_item_entity<R>(
        &self,
        id: EntityId,
        f: impl FnOnce(&ItemEntityData) -> R,
    ) -> Option<R> {
        self.entities.get_comp::<ItemEntityData>(id).map(|i| f(&i))
    }

    /// Returns whether any dropped item entity satisfies `predicate`.
    pub fn any_item_entity(&self, predicate: impl FnMut(&ItemEntityData) -> bool) -> bool {
        self.entities
            .query::<&ItemEntityData>()
            .iter()
            .any(predicate)
    }

    /// Counts dropped item entities matching `predicate`.
    pub fn count_item_entities(&self, mut predicate: impl FnMut(&ItemEntityData) -> bool) -> usize {
        self.entities
            .query::<&ItemEntityData>()
            .iter()
            .filter(|i| predicate(i))
            .count()
    }

    /// Counts dropped item entities within `radius` blocks of `center` matching `predicate`.
    pub fn count_item_entities_near(
        &self,
        center: Vec3,
        radius: f64,
        mut predicate: impl FnMut(&ItemEntityData) -> bool,
    ) -> usize {
        let r2 = radius * radius;
        self.entities
            .query::<(&Transform, &ItemEntityData)>()
            .iter()
            .filter(|(tf, i)| tf.position.distance_squared(center) <= r2 && predicate(i))
            .count()
    }

    /// Inspects a projectile entity's `ProjectileData`.
    pub fn with_projectile<R>(
        &self,
        id: EntityId,
        f: impl FnOnce(&ProjectileData) -> R,
    ) -> Option<R> {
        self.entities.get_comp::<ProjectileData>(id).map(|p| f(&p))
    }

    /// Mutates a projectile entity's `ProjectileData`.
    pub fn with_projectile_mut<R>(
        &mut self,
        id: EntityId,
        f: impl FnOnce(&mut ProjectileData) -> R,
    ) -> Option<R> {
        self.entities
            .query_one_mut::<&mut ProjectileData>(id)
            .map(f)
    }

    /// Returns whether any projectile entity satisfies `predicate`.
    pub fn any_projectile(&self, predicate: impl FnMut(&ProjectileData) -> bool) -> bool {
        self.entities
            .query::<&ProjectileData>()
            .iter()
            .any(predicate)
    }

    /// Returns the remaining fuse ticks of a primed TNT entity.
    pub fn primed_tnt_fuse(&self, id: EntityId) -> Option<u16> {
        self.entities
            .get_comp::<PrimedTntData>(id)
            .map(|t| t.fuse_ticks)
    }

    /// Returns a mob's `MobKind`.
    pub fn mob_kind(&self, id: EntityId) -> Option<MobKind> {
        self.entities.get_comp::<MobCore>(id).map(|m| m.mob_kind)
    }

    /// Returns all entity IDs of mobs matching `mob_kind`.
    pub fn find_mobs_by_kind(&self, mob_kind: MobKind) -> Vec<EntityId> {
        self.entities
            .query::<(&EntityIdentity, &MobCore)>()
            .iter()
            .filter(|(_, m)| m.mob_kind == mob_kind)
            .map(|(ident, _)| ident.id)
            .collect()
    }

    /// Clones a mob's current navigation path waypoints.
    pub fn mob_path(&self, id: EntityId) -> Option<Vec<BlockPos>> {
        self.entities
            .get_comp::<MobNavigation>(id)
            .map(|n| n.path.clone())
    }

    /// Returns a mob's current repath cooldown ticks.
    pub fn mob_repath_cooldown(&self, id: EntityId) -> Option<u16> {
        self.entities
            .get_comp::<MobNavigation>(id)
            .map(|n| n.repath_cooldown)
    }

    /// Returns a mob's current combat target entity ID.
    pub fn mob_target(&self, id: EntityId) -> Option<Option<EntityId>> {
        self.entities
            .get_comp::<MobCombatTarget>(id)
            .map(|c| c.target_entity)
    }

    /// Returns a mob's current `hurt_by_target` entity ID.
    pub fn mob_hurt_by_target(&self, id: EntityId) -> Option<Option<EntityId>> {
        self.entities
            .get_comp::<MobCombatTarget>(id)
            .map(|c| c.hurt_by_target)
    }

    /// Returns whether a mob is currently flagged aggressive.
    pub fn mob_is_aggressive(&self, id: EntityId) -> Option<bool> {
        self.entities.get_comp::<MobCore>(id).map(|m| m.aggressive)
    }

    /// Returns whether a mob's goal selector is currently running `goal`.
    pub fn mob_is_goal_running(&self, id: EntityId, goal: MobGoal) -> bool {
        self.entities.get_comp::<MobCore>(id).is_some_and(|m| {
            m.goal_selector
                .is_running_in(crate::entity::ai::mob_goal_definitions(m.mob_kind), goal)
        })
    }

    /// Returns whether a mob's goal selector is currently running registration `slot`.
    pub fn mob_is_goal_slot_running(&self, id: EntityId, slot: u8) -> bool {
        self.entities
            .get_comp::<MobCore>(id)
            .is_some_and(|m| m.goal_selector.is_slot_running(slot))
    }

    /// Dynamically removes all registrations of `goal` on `id` (`GoalSelector.removeGoal`).
    /// If running, stops each registration once and clears residual navigation/movement state.
    pub fn remove_mob_goal(&mut self, id: EntityId, goal: MobGoal) -> bool {
        self.remove_mob_goal_internal(id, goal)
    }

    /// Restores dynamically removed action goals on `id` so future selector passes see them again.
    pub fn restore_mob_goals(&mut self, id: EntityId) -> bool {
        if let Some(nav) = self.entities.query_one_mut::<&mut MobNavigation>(id) {
            nav.removed_goal_slots = 0;
            true
        } else {
            false
        }
    }

    /// Returns the bitmask of disabled `GOAL_*` control flags on a mob's `GoalSelector`.
    pub fn mob_disabled_goal_flags(&self, id: EntityId) -> Option<u8> {
        self.entities
            .get_comp::<MobCore>(id)
            .map(|m| m.goal_selector.disabled_flags())
    }

    /// Snapshot of a mob's movement, look, and jump controllers (`Mob.{move,look,jump}Control`).
    pub fn mob_controls(&self, id: EntityId) -> Option<crate::entity::MobControls> {
        self.entities
            .get_comp::<crate::entity::MobControls>(id)
            .map(|c| *c)
    }

    /// Returns a mob's independent head yaw (`LivingEntity.yHeadRot`).
    pub fn mob_head_yaw(&self, id: EntityId) -> Option<f32> {
        self.entities
            .get_comp::<crate::entity::MobControls>(id)
            .map(|c| c.head_yaw)
    }

    /// Snapshot of a mob's current movement input intent produced by AI controls.
    pub fn mob_move_intent(&self, id: EntityId) -> Option<crate::entity::MoveIntent> {
        self.entities
            .get_comp::<crate::entity::MoveIntent>(id)
            .map(|i| *i)
    }

    /// Active non-core Brain [`Activity`](crate::entity::Activity) of a Brain-driven mob.
    pub fn mob_brain_activity(&self, id: EntityId) -> Option<crate::entity::Activity> {
        self.entities
            .get_comp::<crate::entity::MobBrain>(id)
            .and_then(|b| b.active_non_core_activity())
    }

    /// All currently active Brain activities (core + non-core) of a Brain-driven mob.
    pub fn mob_brain_active_activities(
        &self,
        id: EntityId,
    ) -> Option<Vec<crate::entity::Activity>> {
        self.entities
            .get_comp::<crate::entity::MobBrain>(id)
            .map(|b| b.active_activities.clone())
    }

    /// Whether a Brain-driven mob currently has a value in `memory`.
    pub fn mob_brain_has_memory(
        &self,
        id: EntityId,
        memory: crate::entity::MemoryModuleType,
    ) -> bool {
        self.entities
            .get_comp::<crate::entity::MobBrain>(id)
            .is_some_and(|b| b.has_memory_value(memory))
    }

    /// Clones a Brain-driven mob's current value for `memory`, if present.
    pub fn mob_brain_memory(
        &self,
        id: EntityId,
        memory: crate::entity::MemoryModuleType,
    ) -> Option<crate::entity::MemoryValue> {
        self.entities
            .get_comp::<crate::entity::MobBrain>(id)
            .and_then(|b| b.get_memory(memory).cloned())
    }

    /// Returns the remaining TTL (`i64::MAX` if permanent) for a registered Brain memory slot.
    pub fn mob_brain_memory_ttl(
        &self,
        id: EntityId,
        memory: crate::entity::MemoryModuleType,
    ) -> Option<i64> {
        self.entities
            .get_comp::<crate::entity::MobBrain>(id)
            .and_then(|b| b.time_until_expiry(memory))
    }

    /// Writes a typed Brain memory slot on a Brain-driven mob (no-op if unregistered).
    pub fn set_mob_brain_memory(
        &mut self,
        id: EntityId,
        memory: crate::entity::MemoryModuleType,
        value: crate::entity::MemoryValue,
    ) -> bool {
        if let Some(mut brain) = self.entities.get_comp_mut::<crate::entity::MobBrain>(id) {
            brain.try_write(
                memory,
                value,
                crate::entity::brain::MemorySlot::NEVER_EXPIRE,
            )
        } else {
            false
        }
    }

    /// Writes a typed Brain memory slot with an explicit TTL countdown (ticks).
    pub fn set_mob_brain_memory_with_expiry(
        &mut self,
        id: EntityId,
        memory: crate::entity::MemoryModuleType,
        value: crate::entity::MemoryValue,
        ttl: i64,
    ) -> bool {
        if let Some(mut brain) = self.entities.get_comp_mut::<crate::entity::MobBrain>(id) {
            brain.try_write(memory, value, ttl)
        } else {
            false
        }
    }

    /// Erases a Brain memory slot on a Brain-driven mob.
    pub fn erase_mob_brain_memory(
        &mut self,
        id: EntityId,
        memory: crate::entity::MemoryModuleType,
    ) -> bool {
        if let Some(mut brain) = self.entities.get_comp_mut::<crate::entity::MobBrain>(id) {
            brain.erase_memory(memory);
            true
        } else {
            false
        }
    }

    /// Number of currently running top-level Brain behaviors on a Brain-driven mob.
    pub fn mob_brain_running_behaviors(&self, id: EntityId) -> Option<usize> {
        self.entities
            .get_comp::<crate::entity::MobBrain>(id)
            .map(|b| b.running_behavior_count())
    }

    /// Returns a Frog's current synced `Pose` ordinal (`0` Standing, `6` LongJumping, `8` Croaking, `9` UsingTongue).
    pub fn mob_frog_pose(&self, id: EntityId) -> Option<u8> {
        self.entities
            .get_comp::<crate::entity::aquatic::AquaticMob>(id)
            .map(|a| a.pose)
    }

    /// Returns a Frog's current synced `DATA_TONGUE_TARGET_ID`.
    pub fn mob_frog_tongue_target(&self, id: EntityId) -> Option<Option<EntityId>> {
        self.entities
            .get_comp::<crate::entity::aquatic::AquaticMob>(id)
            .map(|a| a.tongue_target)
    }

    /// Mounts `passenger_id` (a `Mob` or `Player`) onto `vehicle_id` (a `Mob` or `Vehicle`),
    /// immediately refreshing `Mob.updateControlFlags` and broadcasting `SetPassengers (109)`.
    pub fn mount_entity(&mut self, passenger_id: EntityId, vehicle_id: EntityId) -> bool {
        if passenger_id == vehicle_id {
            return false;
        }
        let Some((p_dim, p_kind, p_dead)) = self
            .entities
            .query_one::<(&EntityIdentity, Option<&LivingStats>)>(passenger_id)
            .get()
            .ok()
            .map(|(ident, l)| {
                (
                    ident.dimension.clone(),
                    ident.kind,
                    l.is_some_and(|s| s.dead),
                )
            })
        else {
            return false;
        };
        let Some((v_dim, v_kind, v_pos, v_col, v_dead)) = self
            .entities
            .query_one::<(&EntityIdentity, &Transform, &Collider, Option<&LivingStats>)>(vehicle_id)
            .get()
            .ok()
            .map(|(ident, tf, col, l)| {
                (
                    ident.dimension.clone(),
                    ident.kind,
                    tf.position,
                    *col,
                    l.is_some_and(|s| s.dead),
                )
            })
        else {
            return false;
        };
        if p_dead
            || v_dead
            || p_dim != v_dim
            || !matches!(p_kind, EntityKind::Mob | EntityKind::Player)
            || !matches!(v_kind, EntityKind::Mob | EntityKind::Vehicle)
        {
            return false;
        }
        if p_kind == EntityKind::Player
            && self
                .entities
                .player(passenger_id)
                .is_none_or(|p| p.riding_vehicle_id.is_some())
        {
            return false;
        }
        if p_kind == EntityKind::Mob
            && self
                .entities
                .get_comp::<crate::entity::MobMount>(passenger_id)
                .is_some_and(|m| m.vehicle_id.is_some())
        {
            return false;
        }
        if v_kind == EntityKind::Vehicle {
            let Some(v) = self
                .entities
                .query_one_mut::<&mut crate::entity::VehicleData>(vehicle_id)
            else {
                return false;
            };
            if v.passenger_id.is_some() {
                return false;
            }
            v.passenger_id = Some(passenger_id);
            v.client_driven = false;
        } else {
            let max_passengers = self
                .mob_kind(vehicle_id)
                .map_or(1, crate::entity::MobKind::max_passengers);
            if self
                .entities
                .get_comp::<crate::entity::MobMount>(vehicle_id)
                .is_some_and(|m| {
                    m.has_passenger(passenger_id) || m.passenger_count() >= max_passengers
                })
            {
                return false;
            }
        }

        if p_kind == EntityKind::Player {
            if let Some(p) = self.entities.player_mut(passenger_id) {
                p.riding_vehicle_id = Some(vehicle_id);
            }
        } else {
            let mut existing = self
                .entities
                .get_comp::<crate::entity::MobMount>(passenger_id)
                .map(|m| *m)
                .unwrap_or_default();
            existing.vehicle_id = Some(vehicle_id);
            self.entities.insert_one(passenger_id, existing);
        }
        let mut hg_was_empty = false;
        let all_passengers = if v_kind == EntityKind::Mob {
            let max_passengers = self
                .mob_kind(vehicle_id)
                .map_or(1, crate::entity::MobKind::max_passengers);
            let mut existing = self
                .entities
                .get_comp::<crate::entity::MobMount>(vehicle_id)
                .map(|m| *m)
                .unwrap_or_default();
            hg_was_empty = existing.passenger_id.is_none();
            if !existing.push_passenger(passenger_id, max_passengers) {
                return false;
            }
            let list = existing.passenger_list();
            self.entities.insert_one(vehicle_id, existing);
            list
        } else {
            vec![passenger_id]
        };
        let rider_pos = Vec3::new(v_pos.x, v_pos.y + v_col.height * 0.75, v_pos.z);
        self.entities
            .set_transform(passenger_id, rider_pos, None, None, false);
        self.entities.set_velocity(passenger_id, Vec3::ZERO);
        if self.mob_kind(vehicle_id) == Some(crate::entity::ai::HAPPY_GHAST) {
            self.happy_ghast_on_add_passenger(vehicle_id, hg_was_empty);
        }

        self.refresh_mob_control_flags(passenger_id);
        self.refresh_mob_control_flags(vehicle_id);

        let pkt = super::OutboundPacket::new(
            crate::protocol::packets::ids::PLAY_CB_SET_PASSENGERS,
            crate::protocol::packets::encode_set_passengers(vehicle_id, &all_passengers),
        );
        self.broadcast_to_observers(&v_dim, vehicle_id, false, pkt.clone());
        if p_kind == EntityKind::Player {
            let already_observing = self
                .dimensions
                .get(&v_dim)
                .and_then(|d| d.runtime.tracker.observers_of(vehicle_id))
                .is_some_and(|obs| obs.contains(&passenger_id));
            if !already_observing {
                self.send_to(passenger_id, pkt);
            }
        }
        true
    }

    /// Dismounts `passenger_id` from its current `Mob` or `Vehicle` mount and restores control flags.
    pub fn dismount_entity(&mut self, passenger_id: EntityId) -> bool {
        if self
            .entities
            .player(passenger_id)
            .and_then(|p| p.riding_vehicle_id)
            .is_some_and(|vid| {
                self.entities
                    .get_comp::<crate::entity::VehicleData>(vid)
                    .is_some()
            })
        {
            self.dismount_vehicle(passenger_id);
            return true;
        }
        let vehicle_id = if let Some(p) = self.entities.player_mut(passenger_id) {
            p.riding_vehicle_id.take()
        } else {
            self.entities
                .query_one_mut::<&mut crate::entity::MobMount>(passenger_id)
                .and_then(|m| m.vehicle_id.take())
        };
        let Some(vehicle_id) = vehicle_id else {
            return false;
        };
        let was_first = self
            .entities
            .get_comp::<crate::entity::MobMount>(vehicle_id)
            .is_some_and(|m| m.passenger_id == Some(passenger_id));
        if was_first {
            if let Some(mut n) = self
                .entities
                .get_comp_mut::<crate::entity::components::NautilusState>(vehicle_id)
            {
                n.jump = 0.;
                n.input = 0;
            }
            if let Some(mut c) = self
                .entities
                .get_comp_mut::<crate::entity::components::CamelState>(vehicle_id)
            {
                c.jump = 0.;
                c.input = 0;
            }
            if let Some(mut g) = self
                .entities
                .get_comp_mut::<crate::entity::components::HappyGhastState>(vehicle_id)
            {
                g.input = 0;
            }
            if let Some(h) = self
                .entities
                .query_one_mut::<&mut crate::entity::components::EquineState>(vehicle_id)
            {
                h.jump = 0.;
                h.input = 0;
            }
        }
        let dim = self.entity_dimension(vehicle_id).to_owned();
        if let Some(v) = self
            .entities
            .query_one_mut::<&mut crate::entity::VehicleData>(vehicle_id)
            && v.passenger_id == Some(passenger_id)
        {
            v.passenger_id = None;
            v.client_driven = false;
        }
        let remaining = if let Some(m) = self
            .entities
            .query_one_mut::<&mut crate::entity::MobMount>(vehicle_id)
        {
            m.remove_passenger(passenger_id);
            m.passenger_list()
        } else {
            Vec::new()
        };
        if self.mob_kind(vehicle_id) == Some(crate::entity::ai::HAPPY_GHAST) {
            self.happy_ghast_on_remove_passenger(vehicle_id, passenger_id, remaining.is_empty());
        }
        self.refresh_mob_control_flags(passenger_id);
        self.refresh_mob_control_flags(vehicle_id);
        let pkt = super::OutboundPacket::new(
            crate::protocol::packets::ids::PLAY_CB_SET_PASSENGERS,
            crate::protocol::packets::encode_set_passengers(vehicle_id, &remaining),
        );
        self.broadcast_to_observers(&dim, vehicle_id, false, pkt.clone());
        if self.entities.player(passenger_id).is_some() {
            self.send_to(passenger_id, pkt);
        }
        true
    }

    /// Sets a mob's panic timer ticks.
    pub fn set_mob_panic_ticks(&mut self, id: EntityId, ticks: u16) -> bool {
        if let Some(age) = self.entities.query_one_mut::<&mut Ageable>(id) {
            age.panic_ticks = ticks;
            age.panic_damage_tick = None;
            true
        } else {
            false
        }
    }

    /// Returns a tameable mob's owner UUID.
    pub fn mob_owner_uuid(&self, id: EntityId) -> Option<Option<Uuid>> {
        self.entities.get_comp::<Tameable>(id).map(|t| t.owner_uuid)
    }

    /// Sets a tameable mob's owner UUID.
    pub fn set_mob_owner_uuid(&mut self, id: EntityId, owner: Option<Uuid>) -> bool {
        if let Some(tame) = self.entities.query_one_mut::<&mut Tameable>(id) {
            let changed = tame.owner_uuid != owner;
            if changed {
                tame.defended_at = None;
                tame.assisted_at = None;
            }
            tame.owner_uuid = owner;
            if changed
                && self.mob_kind(id) == Some(MobKind::Wolf)
                && let Some(living) = self.entities.living_mut(id)
            {
                living.max_health = if owner.is_some() { 40. } else { 8. };
                living.health = if owner.is_some() {
                    40.
                } else {
                    living.health.min(8.)
                };
            }
            if changed
                && owner.is_some()
                && let Some(combat) = self.entities.query_one_mut::<&mut MobCombatTarget>(id)
            {
                combat.target_entity = None;
                combat.target_selector = Default::default();
            }
            true
        } else {
            false
        }
    }

    /// Returns whether a tameable mob is currently sitting.
    pub fn mob_is_sitting(&self, id: EntityId) -> Option<bool> {
        self.entities.get_comp::<Tameable>(id).map(|t| t.sitting)
    }

    /// Panda gene pair and action flags for scenario assertions.
    pub fn mob_panda_state(&self, id: EntityId) -> Option<(u8, u8, u8)> {
        self.entities
            .get_comp::<crate::entity::components::PandaState>(id)
            .map(|p| (p.main_gene, p.hidden_gene, p.flags))
    }

    pub fn mob_panda_counters(&self, id: EntityId) -> Option<(i32, i32, i32)> {
        self.entities
            .get_comp::<crate::entity::components::PandaState>(id)
            .map(|p| (p.unhappy_counter, p.sneeze_counter, p.eat_counter))
    }

    /// Forces a panda into the sneeze animation (test and admin scenarios).
    pub fn trigger_panda_sneeze(&mut self, id: EntityId) -> bool {
        if let Some(mut panda) = self
            .entities
            .get_comp_mut::<crate::entity::components::PandaState>(id)
        {
            panda.set_flag(crate::entity::components::PANDA_FLAG_SNEEZE, true);
            panda.sneeze_counter = 0;
            true
        } else {
            false
        }
    }

    pub fn mob_panda_hand(&self, id: EntityId) -> Option<ItemStack> {
        self.entities
            .get_comp::<crate::entity::components::HandEquipment>(id)
            .map(|h| h.main_hand.clone())
    }

    /// Sets the shared AI random seed for deterministic scenario checks.
    pub fn set_ai_random_seed(&mut self, seed: i64) {
        self.target_random = Some(crate::world::noise::LegacyRandomSource::new(seed));
    }

    /// Returns whether an ageable mob is a baby.
    pub fn mob_is_baby(&self, id: EntityId) -> Option<bool> {
        self.entities.get_comp::<Ageable>(id).map(|a| a.is_baby)
    }

    /// Toggles `MobCore.no_ai` (`NoAI` NBT flag) on a live mob.
    pub fn set_mob_no_ai(&mut self, id: EntityId, no_ai: bool) -> bool {
        let Some(core) = self.entities.query_one_mut::<&mut MobCore>(id) else {
            return false;
        };
        core.no_ai = no_ai;
        true
    }

    /// Current actual cube size (Paper `AbstractCubeMob.getSize`).
    pub fn mob_cube_size(&self, id: EntityId) -> Option<u8> {
        self.entities
            .get_comp::<crate::entity::components::CubeSize>(id)
            .map(|s| s.0)
    }

    /// Paper `AbstractCubeMob.setSize(size, updateHealth)` for an already spawned entity.
    pub fn set_mob_cube_size(&mut self, id: EntityId, size: u8, update_health: bool) -> bool {
        let actual = size.clamp(1, 127);
        let Some((kind, _)) = self
            .entities
            .query_one::<(&MobCore, &CubeSize)>(id)
            .get()
            .ok()
            .map(|(c, s)| (c.mob_kind, s.0))
        else {
            return false;
        };
        let base = Collider::for_mob(kind, false);
        let scale = f64::from(actual);
        if let Some(mut cube) = self
            .entities
            .get_comp_mut::<crate::entity::components::CubeSize>(id)
        {
            cube.0 = actual;
        }
        if let Some(mut col) = self.entities.get_comp_mut::<Collider>(id) {
            col.half_width = base.half_width * scale;
            col.height = base.height * scale;
        }
        if let Some(mut living) = self.entities.get_comp_mut::<LivingStats>(id) {
            living.max_health = kind.cube_max_health(actual);
            if update_health {
                living.health = living.max_health;
            } else {
                living.health = living.health.min(living.max_health);
            }
        }
        if kind.is_sulfur_cube()
            && update_health
            && actual == 1
            && self
                .entities
                .get_comp::<Ageable>(id)
                .is_some_and(|a| !a.is_baby)
        {
            self.set_mob_baby(id, true);
        }
        true
    }

    /// Witch movement speed after the drinking modifier and swiftness.
    pub fn witch_movement_speed(&self, id: EntityId) -> Option<f64> {
        let state = self
            .entities
            .get_comp::<crate::entity::components::WitchState>(id)?;
        if state.using_item {
            return Some(0.);
        }
        let speed = self
            .entities
            .get_comp::<super::effects::MobMotionEffects>(id)
            .and_then(|effects| crate::entity::effect_amplifier(&effects.0, "minecraft:speed"))
            .map_or(1., |amp| 1. + 0.2 * (f64::from(amp) + 1.));
        Some(MobKind::Witch.move_speed() * speed)
    }

    /// Returns Witch `(using_item, using_time, potion, heal_raiders_cooldown, raid_active)`.
    pub fn mob_witch_state(&self, id: EntityId) -> Option<(bool, i32, Option<String>, i32, bool)> {
        self.entities
            .get_comp::<crate::entity::components::WitchState>(id)
            .map(|s| {
                (
                    s.using_item,
                    s.using_time,
                    s.potion.clone(),
                    s.heal_raiders_cooldown,
                    s.raid_active,
                )
            })
    }

    /// Toggles the A9 raid hook for `Raider.hasActiveRaid()` on a Witch.
    pub fn set_mob_witch_raid_active(&mut self, id: EntityId, active: bool) -> bool {
        self.entities
            .get_comp_mut::<crate::entity::components::WitchState>(id)
            .map(|mut s| {
                s.raid_active = active;
                true
            })
            .unwrap_or(false)
    }

    /// Returns a sulfur cube's `(body_item, fuse, pickup_timer, from_bucket)`.
    pub fn mob_sulfur_state(&self, id: EntityId) -> Option<(ItemStack, i32, i32, bool)> {
        self.entities
            .get_comp::<SulfurCubeState>(id)
            .map(|s| (s.body_item.clone(), s.fuse, s.pickup_timer, s.from_bucket))
    }

    pub fn mob_sulfur_fuse(&self, id: EntityId) -> Option<i32> {
        self.entities
            .get_comp::<SulfurCubeState>(id)
            .map(|s| s.fuse)
    }

    pub fn mob_sulfur_body_item(&self, id: EntityId) -> Option<ItemStack> {
        self.entities
            .get_comp::<SulfurCubeState>(id)
            .map(|s| s.body_item.clone())
    }

    pub fn mob_sulfur_primed(&self, id: EntityId) -> Option<bool> {
        self.entities
            .get_comp::<SulfurCubeState>(id)
            .map(|s| s.is_primed())
    }

    /// Sets a sulfur cube's fuse directly (`-1` = unprimed).
    pub fn set_mob_sulfur_fuse(&mut self, id: EntityId, fuse: i32) -> bool {
        if let Some(mut sulfur) = self.entities.get_comp_mut::<SulfurCubeState>(id) {
            sulfur.fuse = fuse;
            sulfur.max_fuse = fuse;
            true
        } else {
            false
        }
    }

    /// Applies Paper `SulfurCube.collectEquipmentChanges` when the BODY slot changes.
    pub fn set_mob_sulfur_body_item(&mut self, id: EntityId, stack: ItemStack) -> bool {
        let Some((dim, old, kind, from_bucket)) = self
            .entities
            .query_one::<(&EntityIdentity, &SulfurCubeState, &MobCore)>(id)
            .get()
            .ok()
            .map(|(ident, sulfur, core)| {
                (
                    ident.dimension.clone(),
                    sulfur.body_item.clone(),
                    core.mob_kind,
                    sulfur.from_bucket,
                )
            })
        else {
            return false;
        };
        if !kind.is_sulfur_cube() || old == stack {
            return false;
        }
        let mut next = stack;
        if !next.is_empty() {
            next.count = 1;
        }
        let has_body = !next.is_empty();
        if let Some(mut sulfur) = self.entities.get_comp_mut::<SulfurCubeState>(id) {
            sulfur.body_item = next.clone();
            sulfur.refresh_archetype();
            if has_body {
                sulfur.target_item = None;
            } else {
                sulfur.pickup_timer = sulfur.pickup_timer.max(0);
            }
        }
        let goals: Vec<MobGoal> = if has_body {
            crate::entity::ai::goals_for_mob(kind).to_vec()
        } else {
            Vec::new()
        };
        for goal in goals {
            self.remove_mob_goal(id, goal);
        }
        let goal_count = crate::entity::ai::goals_for_mob(kind).len().min(32);
        if let Some(mut nav) = self.entities.get_comp_mut::<MobNavigation>(id) {
            nav.removed_goal_slots = if has_body && goal_count > 0 {
                if goal_count == 32 {
                    u32::MAX
                } else {
                    (1u32 << goal_count) - 1
                }
            } else {
                0
            };
        }
        if let Some(mut core) = self.entities.get_comp_mut::<MobCore>(id) {
            if has_body || from_bucket {
                core.persistence_required = true;
            }
        }
        if let Some(mut cube) = self
            .entities
            .get_comp_mut::<crate::entity::components::CubeMobState>(id)
        {
            if has_body {
                cube.move_operation = false;
                cube.move_speed_modifier = 0.0;
            }
        }
        if let Some(mut intent) = self.entities.get_comp_mut::<MoveIntent>(id) {
            if has_body {
                intent.velocity = crate::core::Vec3::ZERO;
                intent.jump = false;
            }
        }
        let pkt = super::OutboundPacket::new(
            crate::protocol::packets::ids::PLAY_CB_SET_EQUIPMENT,
            crate::protocol::entity_data::encode_set_equipment(id, &[(6, next)]),
        );
        self.broadcast_to_observers(&dim, id, false, pkt);
        true
    }

    /// Current Paper squash animation fields `(oSquish, squish, targetSquish)`.
    pub fn mob_cube_squish(&self, id: EntityId) -> Option<(f32, f32, f32)> {
        self.entities
            .get_comp::<crate::entity::components::CubeMobState>(id)
            .map(|s| (s.o_squish, s.squish, s.target_squish))
    }

    /// Updates Paper `Paper.canWander` runtime gate for cube mobs.
    pub fn set_mob_cube_wander(&mut self, id: EntityId, can_wander: bool) -> bool {
        if let Some(mut state) = self
            .entities
            .get_comp_mut::<crate::entity::components::CubeMobState>(id)
        {
            state.can_wander = can_wander;
            true
        } else {
            false
        }
    }

    /// Sets whether an ageable mob is a baby, keeping its collider and synced entity
    /// metadata in sync with Paper 26.3's baby dimensions.
    pub fn set_mob_baby(&mut self, id: EntityId, is_baby: bool) -> bool {
        let updated = if let Some((ident, age, core, collider, cube)) =
            self.entities.query_one_mut::<(
                &EntityIdentity,
                &mut Ageable,
                &MobCore,
                &mut Collider,
                Option<&CubeSize>,
            )>(id)
        {
            if age.is_baby != is_baby {
                age.age_ticks = if is_baby && core.mob_kind == crate::entity::ai::SNIFFER {
                    -48000
                } else if is_baby && !core.mob_kind.uses_zombie_baby_nbt() {
                    -24_000
                } else {
                    0
                };
                age.is_baby = is_baby;
            }
            *collider = Collider::for_mob(core.mob_kind, is_baby);
            if core.mob_kind.is_cube_mob() {
                let scale = f64::from(cube.map_or(1, |c| c.0));
                collider.half_width *= scale;
                collider.height *= scale;
            }
            Some((ident.dimension.clone(), core.mob_kind))
        } else {
            None
        };
        let updated = updated.map(|(dim, kind)| {
            if kind.is_sulfur_cube() && !is_baby {
                self.set_mob_cube_size(id, 2, true);
            }
            (dim, kind)
        });
        if let Some((dim, kind)) = updated {
            let data_id = if kind == MobKind::Piglin {
                crate::protocol::entity_data::DATA_PIGLIN_BABY
            } else {
                crate::protocol::entity_data::DATA_AGEABLE_BABY
            };
            if let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
                id,
                &[(
                    data_id,
                    crate::protocol::entity_data::EntityDataValue::Boolean(is_baby),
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
            if kind == crate::entity::ai::GOAT
                && let Some(mut goat) = self
                    .entities
                    .get_comp_mut::<crate::entity::components::GoatState>(id)
            {
                if is_baby {
                    goat.horns = [true; 2];
                }
                for (index, horn) in goat.horns.iter().enumerate() {
                    self.marine_sync(
                        id,
                        (
                            18 + index as u8,
                            crate::protocol::entity_data::EntityDataValue::Boolean(
                                !is_baby && *horn,
                            ),
                        ),
                    );
                }
            }
            if kind == MobKind::Villager {
                self.refresh_villager_brain(id);
            }
            true
        } else {
            false
        }
    }

    /// Returns a ranged mob's (skeleton) remaining ranged attack cooldown ticks.
    pub fn mob_ranged_cooldown(&self, id: EntityId) -> Option<u16> {
        self.entities
            .get_comp::<SkeletonRangedState>(id)
            .map(|r| r.ranged_cooldown)
    }

    /// Returns a guardian's current laser beam charge ticks.
    pub fn mob_guardian_beam_ticks(&self, id: EntityId) -> Option<u16> {
        self.entities
            .get_comp::<GuardianState>(id)
            .map(|g| g.beam_ticks)
    }

    /// Returns a creeper's `(fuse, swell_dir, powered)` tuple.
    pub fn mob_creeper_state(&self, id: EntityId) -> Option<(u8, i32, bool)> {
        self.entities
            .get_comp::<CreeperState>(id)
            .map(|c| (c.fuse.min(255) as u8, c.swell_dir, c.powered))
    }

    /// Sets a creeper's `swell_dir` and `fuse` directly.
    pub fn set_mob_creeper_swell(&mut self, id: EntityId, swell_dir: i32, fuse: u8) -> bool {
        if let Some(c) = self.entities.query_one_mut::<&mut CreeperState>(id) {
            c.swell_dir = swell_dir;
            c.fuse = u16::from(fuse);
            true
        } else {
            false
        }
    }

    /// Returns a villager's `(profession, level, xp, trade_uses)`.
    pub fn mob_villager_info(&self, id: EntityId) -> Option<(i32, i32, i32, Vec<i32>)> {
        self.entities
            .get_comp::<VillagerState>(id)
            .map(|v| (v.profession, v.level, v.xp, v.trade_uses.clone()))
    }

    /// Sets a villager's profession, level, xp, and trade usage counts.
    pub fn set_mob_villager_info(
        &mut self,
        id: EntityId,
        profession: i32,
        level: i32,
        xp: i32,
        trade_uses: Vec<i32>,
    ) -> bool {
        if let Some(v) = self.entities.query_one_mut::<&mut VillagerState>(id) {
            v.profession = profession;
            v.level = level;
            v.xp = xp;
            v.trade_uses = trade_uses;
            true
        } else {
            false
        }
    }
}
