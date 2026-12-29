//! Stable high-level entity query and mutation helpers on [`ServerLevel`].
//!
//! External callers and integration tests access entity state through these methods so they
//! remain decoupled from the underlying entity storage layout.

use uuid::Uuid;

use crate::core::{BlockPos, Vec3};
use crate::entity::ai::MobGoal;
use crate::entity::{
    ActivationState, Ageable, Collider, CreeperState, EntityId, EntityIdentity, EntityKind,
    GuardianState, ItemEntityData, LivingStats, MobCombatTarget, MobCore, MobKind, MobNavigation,
    PlayerData, PrimedTntData, ProjectileData, SkeletonRangedState, Tameable, Transform,
    VillagerState, entity_from_nbt, entity_to_nbt,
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

    pub(super) fn same_team(&self, a: EntityId, b: EntityId) -> bool {
        self.entities
            .get_comp::<super::CollisionTeam>(a)
            .is_some_and(|first| {
                self.entities
                    .get_comp::<super::CollisionTeam>(b)
                    .is_some_and(|other| first.id == other.id)
            })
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
        let Some(mut uuid) = entity_from_nbt(id, crate::world::DIM_OVERWORLD, tag, &mut builder)
        else {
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
        self.entities
            .get_comp::<MobCore>(id)
            .is_some_and(|m| m.goal_selector.is_running(goal))
    }

    /// Sets a mob's panic timer ticks.
    pub fn set_mob_panic_ticks(&mut self, id: EntityId, ticks: u16) -> bool {
        if let Some(age) = self.entities.query_one_mut::<&mut Ageable>(id) {
            age.panic_ticks = ticks;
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
            tame.owner_uuid = owner;
            true
        } else {
            false
        }
    }

    /// Returns whether a tameable mob is currently sitting.
    pub fn mob_is_sitting(&self, id: EntityId) -> Option<bool> {
        self.entities.get_comp::<Tameable>(id).map(|t| t.sitting)
    }

    /// Returns whether an ageable mob is a baby.
    pub fn mob_is_baby(&self, id: EntityId) -> Option<bool> {
        self.entities.get_comp::<Ageable>(id).map(|a| a.is_baby)
    }

    /// Sets whether an ageable mob is a baby, keeping its collider and synced entity
    /// metadata in sync with Paper 26.3's baby dimensions.
    pub fn set_mob_baby(&mut self, id: EntityId, is_baby: bool) -> bool {
        let updated = if let Some((ident, age, core, collider)) =
            self.entities
                .query_one_mut::<(&EntityIdentity, &mut Ageable, &MobCore, &mut Collider)>(id)
        {
            if age.is_baby != is_baby {
                age.age_ticks = if is_baby && !core.mob_kind.uses_zombie_baby_nbt() {
                    -24_000
                } else {
                    0
                };
                age.is_baby = is_baby;
            }
            *collider = Collider::for_mob(core.mob_kind, is_baby);
            Some((ident.dimension.clone(), core.mob_kind))
        } else {
            None
        };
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
            .map(|c| (c.fuse, c.swell_dir, c.powered))
    }

    /// Sets a creeper's `swell_dir` and `fuse` directly.
    pub fn set_mob_creeper_swell(&mut self, id: EntityId, swell_dir: i32, fuse: u8) -> bool {
        if let Some(c) = self.entities.query_one_mut::<&mut CreeperState>(id) {
            c.swell_dir = swell_dir;
            c.fuse = fuse;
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
