//! `hecs`-backed entity storage with O(1) network ID and UUID indices.
//!
//! Every `ServerLevel` / `DimensionActor` owns its `EntityStore` exclusively inside its
//! single-owner 20 TPS tick loop. All lifecycle mutations must pass through `EntityStore`
//! so `by_net_id`, `by_uuid`, and `hecs::World` stay strictly synchronized.

use std::collections::HashMap;
use std::fmt;

use uuid::Uuid;

use crate::core::{Aabb, BlockPos, Vec3};

use super::components::{
    ActivationState, Collider, EntityIdentity, PlayerBundle, PlayerState, Velocity,
};
use super::{EntityId, EntityKind, LivingStats, PlayerData, Transform};

/// Detached ECS entity payload ready to move across `DimensionActor` channels without
/// serializing or copying component buffers.
pub struct TransferredEntity {
    pub id: EntityId,
    pub uuid: Uuid,
    pub position: Vec3,
    pub respawn_point: Option<(String, BlockPos, f32)>,
    pub builder: hecs::EntityBuilder,
}

impl TransferredEntity {
    /// Wraps a freshly constructed [`PlayerBundle`] as a transferable ECS entity payload.
    pub fn from_player(bundle: PlayerBundle) -> Self {
        let id = bundle.identity.id;
        let uuid = bundle.identity.uuid;
        let position = bundle.transform.position;
        let respawn_point = bundle.player.respawn_point.clone();
        let mut builder = hecs::EntityBuilder::new();
        builder.add_bundle(bundle);
        Self {
            id,
            uuid,
            position,
            respawn_point,
            builder,
        }
    }

    /// Wraps any [`hecs::DynamicBundle`] as a transferable ECS entity payload.
    pub fn from_bundle(
        id: EntityId,
        uuid: Uuid,
        position: Vec3,
        bundle: impl hecs::DynamicBundle,
    ) -> Self {
        let mut builder = hecs::EntityBuilder::new();
        builder.add_bundle(bundle);
        Self {
            id,
            uuid,
            position,
            respawn_point: None,
            builder,
        }
    }
}

impl fmt::Debug for TransferredEntity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransferredEntity")
            .field("id", &self.id)
            .field("uuid", &self.uuid)
            .field("position", &self.position)
            .finish_non_exhaustive()
    }
}

/// Authoritative per-dimension ECS entity container backed by `hecs::World`.
pub struct EntityStore {
    world: hecs::World,
    by_net_id: HashMap<EntityId, hecs::Entity>,
    by_uuid: HashMap<Uuid, EntityId>,
    /// Reusable command buffer for deferred structural changes during queries.
    cmd: hecs::CommandBuffer,
    /// Network IDs queued for removal alongside `cmd.despawn(...)`.
    pending_despawns: Vec<EntityId>,
    /// Reusable builder for dynamic entity spawning.
    spawn_builder: hecs::EntityBuilder,
}

impl Default for EntityStore {
    fn default() -> Self {
        Self::new()
    }
}

impl EntityStore {
    pub fn new() -> Self {
        Self {
            world: hecs::World::new(),
            by_net_id: HashMap::new(),
            by_uuid: HashMap::new(),
            cmd: hecs::CommandBuffer::new(),
            pending_despawns: Vec::new(),
            spawn_builder: hecs::EntityBuilder::new(),
        }
    }

    /// Number of live entities stored in this world.
    pub fn len(&self) -> usize {
        self.by_net_id.len()
    }

    /// Whether there are zero live entities.
    pub fn is_empty(&self) -> bool {
        self.by_net_id.is_empty()
    }

    /// O(1) existence check by network `EntityId`.
    pub fn contains(&self, id: EntityId) -> bool {
        self.by_net_id.contains_key(&id)
    }

    /// Compatibility alias matching `HashMap::contains_key`.
    pub fn contains_key(&self, id: &EntityId) -> bool {
        self.by_net_id.contains_key(id)
    }

    /// Resolves a network `EntityId` to its `hecs::Entity` handle.
    pub fn handle(&self, id: EntityId) -> Option<hecs::Entity> {
        self.by_net_id.get(&id).copied()
    }

    /// O(1) lookup of network `EntityId` by persistent `Uuid`.
    pub fn id_by_uuid(&self, uuid: Uuid) -> Option<EntityId> {
        self.by_uuid.get(&uuid).copied()
    }

    /// Iterates over all live network `EntityId` references.
    pub fn keys(&self) -> impl Iterator<Item = &EntityId> {
        self.by_net_id.keys()
    }

    /// Iterates over all live network `EntityId` values.
    pub fn ids(&self) -> impl Iterator<Item = EntityId> + '_ {
        self.by_net_id.keys().copied()
    }

    /// Verifies bidirectional index consistency in debug builds.
    #[inline]
    pub fn debug_assert_invariants(&self) {
        debug_assert_eq!(self.by_net_id.len(), self.world.len() as usize);
        debug_assert_eq!(self.by_uuid.len(), self.by_net_id.len());
    }

    /// Spawns an entity from a static or dynamic bundle, replacing any previous entity with `id`.
    pub fn spawn_bundle(
        &mut self,
        id: EntityId,
        uuid: Uuid,
        bundle: impl hecs::DynamicBundle,
    ) -> hecs::Entity {
        if self.by_net_id.contains_key(&id) {
            let _ = self.despawn(id);
        }
        let handle = self.world.spawn(bundle);
        self.by_net_id.insert(id, handle);
        self.by_uuid.insert(uuid, id);
        handle
    }

    /// Spawns an entity from an external `hecs::EntityBuilder`.
    pub fn spawn_builder(
        &mut self,
        id: EntityId,
        uuid: Uuid,
        builder: &mut hecs::EntityBuilder,
    ) -> hecs::Entity {
        if self.by_net_id.contains_key(&id) {
            let _ = self.despawn(id);
        }
        let handle = self.world.spawn(builder.build());
        self.by_net_id.insert(id, handle);
        self.by_uuid.insert(uuid, id);
        handle
    }

    /// Spawns an entity using the store's internal reusable `EntityBuilder`.
    pub fn with_spawn_builder(
        &mut self,
        id: EntityId,
        uuid: Uuid,
        build: impl FnOnce(&mut hecs::EntityBuilder),
    ) -> hecs::Entity {
        if self.by_net_id.contains_key(&id) {
            let _ = self.despawn(id);
        }
        self.spawn_builder.clear();
        build(&mut self.spawn_builder);
        let handle = self.world.spawn(self.spawn_builder.build());
        self.by_net_id.insert(id, handle);
        self.by_uuid.insert(uuid, id);
        handle
    }

    /// Despawns an entity by network `EntityId`, returning `true` if it existed.
    pub fn despawn(&mut self, id: EntityId) -> bool {
        let Some(handle) = self.by_net_id.remove(&id) else {
            return false;
        };
        if let Ok(ident) = self.world.get::<&EntityIdentity>(handle)
            && self.by_uuid.get(&ident.uuid) == Some(&id)
        {
            self.by_uuid.remove(&ident.uuid);
        }
        let _ = self.world.despawn(handle);
        true
    }

    /// Detaches an entity and all its components into a `'static + Send` `TransferredEntity`
    /// without serializing component payloads.
    pub fn take_for_transfer(&mut self, id: EntityId) -> Option<TransferredEntity> {
        let handle = self.by_net_id.remove(&id)?;
        let uuid = self.world.get::<&EntityIdentity>(handle).ok()?.uuid;
        let position = self
            .world
            .get::<&Transform>(handle)
            .map(|tf| tf.position)
            .unwrap_or(Vec3::ZERO);
        let respawn_point = self
            .world
            .get::<&PlayerState>(handle)
            .ok()
            .and_then(|p| p.respawn_point.clone());
        if self.by_uuid.get(&uuid) == Some(&id) {
            self.by_uuid.remove(&uuid);
        }

        let taken = self.world.take(handle).ok()?;
        let mut builder = hecs::EntityBuilder::new();
        builder.add_bundle(taken);
        Some(TransferredEntity {
            id,
            uuid,
            position,
            respawn_point,
            builder,
        })
    }

    /// Re-spawns a previously detached `TransferredEntity` into this dimension's ECS world.
    pub fn spawn_transferred(&mut self, mut transferred: TransferredEntity) -> hecs::Entity {
        if self.by_net_id.contains_key(&transferred.id) {
            let _ = self.despawn(transferred.id);
        }
        let handle = self.world.spawn(transferred.builder.build());
        self.by_net_id.insert(transferred.id, handle);
        self.by_uuid.insert(transferred.uuid, transferred.id);
        handle
    }

    /// Queues a deferred despawn executed on the next [`Self::flush_commands`] call.
    pub fn queue_despawn(&mut self, id: EntityId) {
        if let Some(handle) = self.handle(id) {
            self.cmd.despawn(handle);
            self.pending_despawns.push(id);
        }
    }

    /// Splits mutable borrows of the inner `hecs::World`, `CommandBuffer`, and pending despawn
    /// queue so callers can iterate `world.query_mut(...)` while recording deferred structural ops.
    pub fn split_mut(
        &mut self,
    ) -> (
        &mut hecs::World,
        &mut hecs::CommandBuffer,
        &mut Vec<EntityId>,
    ) {
        (&mut self.world, &mut self.cmd, &mut self.pending_despawns)
    }

    /// Synchronizes indices for all queued despawns and applies buffered `hecs::CommandBuffer` ops.
    pub fn flush_commands(&mut self) {
        for id in self.pending_despawns.drain(..) {
            if let Some(handle) = self.by_net_id.remove(&id)
                && let Ok(ident) = self.world.get::<&EntityIdentity>(handle)
                && self.by_uuid.get(&ident.uuid) == Some(&id)
            {
                self.by_uuid.remove(&ident.uuid);
            }
        }
        self.cmd.run_on(&mut self.world);
    }

    /// Immutably borrows a single component `T` on entity `id`.
    pub fn get_comp<T: hecs::Component>(&self, id: EntityId) -> Option<hecs::Ref<'_, T>> {
        let handle = self.handle(id)?;
        self.world.get::<&T>(handle).ok()
    }

    /// Mutably borrows a single component `T` on entity `id` (runtime borrow checked).
    pub fn get_comp_mut<T: hecs::Component>(&self, id: EntityId) -> Option<hecs::RefMut<'_, T>> {
        let handle = self.handle(id)?;
        self.world.get::<&mut T>(handle).ok()
    }

    /// Zero-overhead single-entity query using exclusive `&mut self` access.
    pub fn query_one_mut<Q: hecs::Query>(&mut self, id: EntityId) -> Option<Q::Item<'_>> {
        let handle = self.handle(id)?;
        self.world.query_one_mut::<Q>(handle).ok()
    }

    /// Direct handle query bypassing `EntityId -> hecs::Entity` hashing.
    pub fn query_handle<Q: hecs::Query>(&self, handle: hecs::Entity) -> hecs::QueryOne<'_, Q> {
        self.world.query_one::<Q>(handle)
    }

    /// Direct mutable handle query bypassing `EntityId -> hecs::Entity` hashing.
    pub fn query_handle_mut<Q: hecs::Query>(
        &mut self,
        handle: hecs::Entity,
    ) -> Option<Q::Item<'_>> {
        self.world.query_one_mut::<Q>(handle).ok()
    }

    /// Dynamic-borrow single-entity query (`hecs 0.11`: call `.get()` on the returned `QueryOne`).
    pub fn query_one<Q: hecs::Query>(&self, id: EntityId) -> hecs::QueryOne<'_, Q> {
        match self.handle(id) {
            Some(handle) => self.world.query_one::<Q>(handle),
            None => hecs::QueryOne::default(),
        }
    }

    /// Returns a dynamic read-only view over all components of entity `id`.
    pub fn entity_ref(&self, id: EntityId) -> Option<hecs::EntityRef<'_>> {
        let handle = self.handle(id)?;
        self.world.entity(handle).ok()
    }

    /// Executes an immutable archetype query across the world.
    pub fn query<Q: hecs::Query>(&self) -> hecs::QueryBorrow<'_, Q> {
        self.world.query::<Q>()
    }

    /// Executes a lock-free mutable archetype query across the world.
    pub fn query_mut<Q: hecs::Query>(&mut self) -> hecs::QueryMut<'_, Q> {
        self.world.query_mut::<Q>()
    }

    /// Builds a random-access `hecs::View` supporting `get_disjoint_mut` for multi-entity ops.
    pub fn view_mut<Q: hecs::Query>(&mut self) -> hecs::View<'_, Q> {
        self.world.view_mut::<Q>()
    }

    /// Attaches or replaces a single component `T` on entity `id`.
    pub fn insert_one<T: hecs::Component>(&mut self, id: EntityId, component: T) -> bool {
        let Some(handle) = self.handle(id) else {
            return false;
        };
        self.world.insert_one(handle, component).is_ok()
    }

    /// Removes and returns a single component `T` from entity `id`.
    pub fn remove_one<T: hecs::Component>(&mut self, id: EntityId) -> Option<T> {
        let handle = self.handle(id)?;
        self.world.remove_one::<T>(handle).ok()
    }

    /// Atomically swaps component `Old` for `New` on entity `id` in one archetype transition.
    pub fn exchange_one<Old: hecs::Component, New: hecs::Component>(
        &mut self,
        id: EntityId,
        new_component: New,
    ) -> Option<Old> {
        let handle = self.handle(id)?;
        self.world
            .exchange_one::<Old, New>(handle, new_component)
            .ok()
    }

    /// Crate-internal read-only access to the underlying `hecs::World` (for diagnostics/tests).
    #[allow(dead_code)]
    pub(crate) fn world(&self) -> &hecs::World {
        &self.world
    }

    /// Crate-internal mutable access to the underlying `hecs::World` (callers must never despawn
    /// entities directly through `world_mut`).
    #[allow(dead_code)]
    pub(crate) fn world_mut(&mut self) -> &mut hecs::World {
        &mut self.world
    }

    // -------------------------------------------------------------------------
    // Native Layer 1 convenience accessors (always backed by native components).
    // -------------------------------------------------------------------------

    pub fn identity(&self, id: EntityId) -> Option<hecs::Ref<'_, EntityIdentity>> {
        self.get_comp::<EntityIdentity>(id)
    }

    pub fn transform(&self, id: EntityId) -> Option<Transform> {
        self.get_comp::<Transform>(id).map(|t| *t)
    }

    pub fn position(&self, id: EntityId) -> Option<Vec3> {
        self.get_comp::<Transform>(id).map(|t| t.position)
    }

    pub fn velocity(&self, id: EntityId) -> Option<Vec3> {
        self.get_comp::<Velocity>(id).map(|v| v.0)
    }

    pub fn collider(&self, id: EntityId) -> Option<Collider> {
        self.get_comp::<Collider>(id).map(|c| *c)
    }

    pub fn bounding_box(&self, id: EntityId) -> Option<Aabb> {
        let mut q = self.query_one::<(&Transform, &Collider)>(id);
        let (tf, col) = q.get().ok()?;
        Some(col.bounding_box(tf.position))
    }

    pub fn is_active(&self, id: EntityId) -> bool {
        self.get_comp::<ActivationState>(id)
            .is_some_and(|a| a.active)
    }

    pub fn dimension(&self, id: EntityId) -> Option<String> {
        self.get_comp::<EntityIdentity>(id)
            .map(|i| i.dimension.clone())
    }

    pub fn uuid(&self, id: EntityId) -> Option<Uuid> {
        self.get_comp::<EntityIdentity>(id).map(|i| i.uuid)
    }

    pub fn kind(&self, id: EntityId) -> Option<EntityKind> {
        self.get_comp::<EntityIdentity>(id).map(|i| i.kind)
    }

    pub fn entity_type_id(&self, id: EntityId) -> Option<u32> {
        self.get_comp::<EntityIdentity>(id)
            .map(|i| i.entity_type_id)
    }

    pub fn set_transform(
        &mut self,
        id: EntityId,
        position: Vec3,
        yaw: Option<f32>,
        pitch: Option<f32>,
        on_ground: bool,
    ) -> bool {
        if let Some(tf) = self.query_one_mut::<&mut Transform>(id) {
            tf.set_transform(position, yaw, pitch, on_ground);
            true
        } else {
            false
        }
    }

    pub fn set_position(&mut self, id: EntityId, position: Vec3) -> bool {
        if let Some(tf) = self.query_one_mut::<&mut Transform>(id) {
            tf.position = position;
            true
        } else {
            false
        }
    }

    pub fn set_velocity(&mut self, id: EntityId, velocity: Vec3) -> bool {
        if let Some(v) = self.query_one_mut::<&mut Velocity>(id) {
            v.0 = velocity;
            true
        } else {
            false
        }
    }

    pub fn set_dimension(&mut self, id: EntityId, dim: impl Into<String>) -> bool {
        if let Some(ident) = self.query_one_mut::<&mut EntityIdentity>(id) {
            ident.dimension = dim.into();
            true
        } else {
            false
        }
    }

    pub fn set_active(&mut self, id: EntityId, active: bool) -> bool {
        if let Some(act) = self.query_one_mut::<&mut ActivationState>(id) {
            act.active = active;
            true
        } else {
            false
        }
    }

    // -------------------------------------------------------------------------
    // Native Living & Player convenience accessors.
    // -------------------------------------------------------------------------

    pub fn living(&self, id: EntityId) -> Option<LivingStats> {
        self.get_comp::<LivingStats>(id).map(|l| *l)
    }

    pub fn living_mut(&mut self, id: EntityId) -> Option<&mut LivingStats> {
        self.query_one_mut::<&mut LivingStats>(id)
    }

    pub fn player(&self, id: EntityId) -> Option<hecs::Ref<'_, PlayerState>> {
        self.get_comp::<PlayerState>(id)
    }

    pub fn player_mut(&mut self, id: EntityId) -> Option<&mut PlayerData> {
        self.query_one_mut::<&mut PlayerState>(id)
            .map(|p| p.0.as_mut())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Vec3;
    use crate::entity::{
        Ageable, CreeperState, EntityKind, GuardianState, HandEquipment, MobCore, MobKind,
        SheepState, SkeletonRangedState, Tameable, VillagerState, build_mob_entity,
    };

    #[derive(Debug, Clone, PartialEq)]
    struct DummyHealth(f32);

    fn spawn_test_mob(store: &mut EntityStore, id: EntityId, kind: MobKind, pos: Vec3) -> Uuid {
        let uuid = Uuid::new_v4();
        store.with_spawn_builder(id, uuid, |b| {
            build_mob_entity(b, id, uuid, "minecraft:overworld".to_owned(), kind, pos);
        });
        uuid
    }

    #[test]
    fn entity_store_spawn_despawn_and_index_consistency() {
        let mut store = EntityStore::new();
        let u1 = Uuid::new_v4();
        let u2 = Uuid::new_v4();

        let p1 = PlayerBundle::new(
            1,
            u1,
            "Alice".to_owned(),
            Vec::new(),
            "minecraft:overworld".to_owned(),
            Vec3::ZERO,
            4,
        );
        store.spawn_bundle(1, u1, p1);
        assert_eq!(store.len(), 1);
        assert!(store.contains(1));
        assert_eq!(store.id_by_uuid(u1), Some(1));
        store.debug_assert_invariants();

        // Overwriting an existing EntityId replaces the old UUID mapping cleanly.
        let p1_new = PlayerBundle::new(
            1,
            u2,
            "Alice2".to_owned(),
            Vec::new(),
            "minecraft:overworld".to_owned(),
            Vec3::ZERO,
            4,
        );
        store.spawn_bundle(1, u2, p1_new);
        assert_eq!(store.len(), 1);
        assert_eq!(store.id_by_uuid(u1), None);
        assert_eq!(store.id_by_uuid(u2), Some(1));
        store.debug_assert_invariants();

        // Native spawn_bundle + despawn
        let u3 = Uuid::new_v4();
        let ident3 = EntityIdentity {
            id: 3,
            uuid: u3,
            entity_type_id: 1,
            kind: EntityKind::Mob,
            dimension: "minecraft:overworld".to_owned(),
        };
        store.spawn_bundle(3, u3, (ident3, DummyHealth(20.0)));
        assert_eq!(store.len(), 2);
        assert_eq!(store.id_by_uuid(u3), Some(3));
        assert_eq!(
            store.query_one_mut::<&DummyHealth>(3),
            Some(&DummyHealth(20.0))
        );
        store.debug_assert_invariants();

        assert!(store.despawn(3));
        assert!(!store.contains(3));
        assert_eq!(store.id_by_uuid(u3), None);
        assert_eq!(store.len(), 1);
        store.debug_assert_invariants();
    }

    #[test]
    fn entity_store_deferred_commands_and_cross_world_transfer() {
        let mut src = EntityStore::new();
        let mut dst = EntityStore::new();

        let mob_uuid = spawn_test_mob(&mut src, 10, MobKind::Zombie, Vec3::new(1.0, 64.0, 2.0));
        let mob2_uuid = spawn_test_mob(&mut src, 11, MobKind::Pig, Vec3::new(3.0, 64.0, 4.0));

        // Deferred despawn via split_mut + CommandBuffer
        {
            let (world, cmd, pending) = src.split_mut();
            for (handle, ident) in world.query_mut::<(hecs::Entity, &EntityIdentity)>() {
                if ident.id == 11 {
                    cmd.despawn(handle);
                    pending.push(ident.id);
                }
            }
        }
        src.flush_commands();
        assert!(!src.contains(11));
        assert_eq!(src.id_by_uuid(mob2_uuid), None);
        assert_eq!(src.len(), 1);
        src.debug_assert_invariants();

        // Zero-serialization transfer to destination EntityStore
        let transferred = src.take_for_transfer(10).expect("take entity 10");
        assert!(src.is_empty());
        assert_eq!(src.id_by_uuid(mob_uuid), None);
        src.debug_assert_invariants();

        dst.spawn_transferred(transferred);
        assert_eq!(dst.len(), 1);
        assert_eq!(dst.id_by_uuid(mob_uuid), Some(10));
        assert_eq!(dst.uuid(10), Some(mob_uuid));
        assert_eq!(
            dst.get_comp::<MobCore>(10).unwrap().mob_kind,
            MobKind::Zombie
        );
        dst.debug_assert_invariants();
    }

    #[test]
    fn entity_store_disjoint_view_mut_updates_two_entities() {
        let mut store = EntityStore::new();
        let u1 = Uuid::new_v4();
        let u2 = Uuid::new_v4();
        store.spawn_bundle(
            1,
            u1,
            (
                EntityIdentity {
                    id: 1,
                    uuid: u1,
                    entity_type_id: 1,
                    kind: EntityKind::Mob,
                    dimension: "minecraft:overworld".to_owned(),
                },
                DummyHealth(20.0),
            ),
        );
        store.spawn_bundle(
            2,
            u2,
            (
                EntityIdentity {
                    id: 2,
                    uuid: u2,
                    entity_type_id: 1,
                    kind: EntityKind::Mob,
                    dimension: "minecraft:overworld".to_owned(),
                },
                DummyHealth(20.0),
            ),
        );

        let h1 = store.handle(1).unwrap();
        let h2 = store.handle(2).unwrap();
        let mut view = store.view_mut::<&mut DummyHealth>();
        if let [Some(a), Some(b)] = view.get_disjoint_mut([h1, h2]) {
            a.0 -= 2.0;
            b.0 -= 5.0;
        } else {
            panic!("expected both entities in disjoint view");
        }
        assert_eq!(
            store.query_one_mut::<&DummyHealth>(1),
            Some(&DummyHealth(18.0))
        );
        assert_eq!(
            store.query_one_mut::<&DummyHealth>(2),
            Some(&DummyHealth(15.0))
        );
    }

    #[test]
    fn toggling_dirty_and_active_never_causes_archetype_migration() {
        let mut store = EntityStore::new();
        let _ = spawn_test_mob(&mut store, 1, MobKind::Zombie, Vec3::new(1.0, 64.0, 2.0));
        let gen_before = store.world().archetypes_generation();
        let count_before = store.world().archetypes().len();

        for i in 0..50 {
            store.set_transform(
                1,
                Vec3::new(f64::from(i), 64.0, 2.0),
                None,
                None,
                i % 2 == 0,
            );
            if let Some((tf, act)) =
                store.query_one_mut::<(&mut Transform, &mut ActivationState)>(1)
            {
                tf.dirty = false;
                act.active = i % 2 == 0;
                act.dirty = !act.dirty;
            }
        }

        assert_eq!(store.world().archetypes_generation(), gen_before);
        assert_eq!(store.world().archetypes().len(), count_before);
    }

    #[test]
    fn player_state_is_pointer_sized() {
        assert_eq!(
            std::mem::size_of::<PlayerState>(),
            std::mem::size_of::<usize>()
        );
        let mut store = EntityStore::new();
        let u1 = Uuid::new_v4();
        let p1 = PlayerBundle::new(
            1,
            u1,
            "Steve".to_owned(),
            Vec::new(),
            "minecraft:overworld".to_owned(),
            Vec3::ZERO,
            8,
        );
        store.spawn_bundle(1, u1, p1);
        assert!(store.player(1).is_some());
        assert!(store.living(1).is_some());
    }

    #[test]
    fn mob_species_mount_only_relevant_components() {
        let mut store = EntityStore::new();
        let _ = spawn_test_mob(&mut store, 10, MobKind::Creeper, Vec3::ZERO);
        assert!(store.get_comp::<MobCore>(10).is_some());
        assert!(store.get_comp::<CreeperState>(10).is_some());
        assert!(store.get_comp::<VillagerState>(10).is_none());
        assert!(store.get_comp::<SheepState>(10).is_none());
        assert!(store.get_comp::<HandEquipment>(10).is_none());
        assert!(store.get_comp::<Tameable>(10).is_none());
        assert!(store.get_comp::<GuardianState>(10).is_none());
        assert!(store.get_comp::<SkeletonRangedState>(10).is_none());

        let _ = spawn_test_mob(&mut store, 11, MobKind::Skeleton, Vec3::ZERO);
        assert!(store.get_comp::<HandEquipment>(11).unwrap().holds_bow());
        assert!(store.get_comp::<SkeletonRangedState>(11).is_some());
        assert!(store.get_comp::<CreeperState>(11).is_none());
        assert!(store.get_comp::<VillagerState>(11).is_none());

        let _ = spawn_test_mob(&mut store, 12, MobKind::Villager, Vec3::ZERO);
        assert!(store.get_comp::<VillagerState>(12).is_some());
        assert!(store.get_comp::<Ageable>(12).is_some());
        assert!(store.get_comp::<CreeperState>(12).is_none());
        assert!(store.get_comp::<GuardianState>(12).is_none());
    }
}
