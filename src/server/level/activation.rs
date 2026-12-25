//! Entity Activation Range (EAR), per-chunk entity caps, and idle chunk unloading
//! (Paper `io.papermc.paper.entity.activation-range` / `chunk-unload-delay`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::core::{ChunkPos, TICKS_PER_SECOND, Vec3};
use crate::entity::{
    ActivationState, EntityId, EntityIdentity, EntityKind, MobCombatTarget, MobCore, PlayerState,
    Transform, entity_from_nbt, entity_to_nbt,
};
use crate::nbt::NbtCompound;
use crate::protocol::packets::{encode_add_entity, encode_remove_entities, ids};
use crate::server::config::EntityActivationConfig;

use super::{OutboundPacket, ServerLevel};

/// How often idle chunks are swept for unloading (1 second).
const CHUNK_SWEEP_INTERVAL_TICKS: u64 = 20;

/// Extra chunk ring kept loaded around every player beyond their view distance.
const CHUNK_KEEP_MARGIN: i32 = 1;

/// Ticks an entity stays active after its last in-range player left (wake-up immunity).
const WAKE_UP_IMMUNITY_TICKS: u64 = 20;

/// Largest chunk radius still served by the per-chunk player buckets; wider activation ranges
/// fall back to a flat scan of the dimension's players.
const MAX_BUCKET_RADIUS: i32 = 4;

/// Player counts up to this are cheaper to scan flat than to look up per chunk.
const FLAT_SCAN_MAX_PLAYERS: usize = 16;

/// Player positions of one dimension, bucketed by chunk for range queries.
#[derive(Debug, Default)]
struct PlayerIndex {
    flat: Vec<Vec3>,
    by_chunk: HashMap<ChunkPos, Vec<Vec3>>,
}

impl PlayerIndex {
    fn insert(&mut self, position: Vec3) {
        self.flat.push(position);
        self.by_chunk
            .entry(position.block_pos().chunk_pos())
            .or_default()
            .push(position);
    }

    /// Whether any player is within `range` blocks of `position`.
    fn within(&self, position: Vec3, range: f64) -> bool {
        let range_sq = range * range;
        let radius = (range / 16.0).ceil() as i32;
        if radius > MAX_BUCKET_RADIUS || self.flat.len() <= FLAT_SCAN_MAX_PLAYERS {
            return self
                .flat
                .iter()
                .any(|p| p.distance_squared(position) <= range_sq);
        }
        let chunk = position.block_pos().chunk_pos();
        for cx in (chunk.x - radius)..=(chunk.x + radius) {
            for cz in (chunk.z - radius)..=(chunk.z + radius) {
                if let Some(players) = self.by_chunk.get(&ChunkPos::new(cx, cz))
                    && players
                        .iter()
                        .any(|p| p.distance_squared(position) <= range_sq)
                {
                    return true;
                }
            }
        }
        false
    }
}

/// Activation range in blocks for an entity, or `None` when it is always active (players).
fn activation_range(
    cfg: Option<&EntityActivationConfig>,
    kind: EntityKind,
    is_hostile_mob: bool,
) -> Option<f64> {
    let cfg = cfg?;
    let blocks = match kind {
        EntityKind::Player => return None,
        EntityKind::Item
        | EntityKind::Projectile
        | EntityKind::FallingBlock
        | EntityKind::PrimedTnt
        | EntityKind::ExperienceOrb
        | EntityKind::Vehicle => cfg.items,
        EntityKind::Mob => {
            if is_hostile_mob {
                cfg.monsters
            } else {
                cfg.animals
            }
        }
    };
    Some(f64::from(blocks))
}

/// Chunks of one dimension whose entities must be re-evaluated this tick.
#[derive(Debug, Default)]
enum DirtyChunks {
    /// Nothing changed: only new / moved entities need a re-check.
    #[default]
    None,
    /// A player joined, left, or changed dimension: re-check everything.
    All,
    /// Players moved: re-check the chunks around their old and new positions.
    Around(HashSet<ChunkPos>),
}

impl DirtyChunks {
    fn mark_all(&mut self) {
        *self = Self::All;
    }

    fn mark_around(&mut self, position: Vec3, radius: i32) {
        if matches!(self, Self::All) {
            return;
        }
        let chunk = position.block_pos().chunk_pos();
        let set = match self {
            Self::Around(set) => set,
            _ => {
                *self = Self::Around(HashSet::new());
                match self {
                    Self::Around(set) => set,
                    _ => unreachable!(),
                }
            }
        };
        for cx in (chunk.x - radius)..=(chunk.x + radius) {
            for cz in (chunk.z - radius)..=(chunk.z + radius) {
                set.insert(ChunkPos::new(cx, cz));
            }
        }
    }

    fn contains(&self, chunk: ChunkPos) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Around(set) => set.contains(&chunk),
        }
    }
}

/// Largest chunk radius (around a moved player) that can still affect an entity's activation.
fn dirty_radius(cfg: &EntityActivationConfig) -> i32 {
    let max_range = cfg.monsters.max(cfg.animals).max(cfg.misc).max(cfg.items);
    (f64::from(max_range) / 16.0).ceil() as i32 + 1
}

impl ServerLevel {
    /// Recomputes `Entity::active` from player distances: an entity is active while at least
    /// one player of its dimension is within its activation range, plus a short wake-up
    /// immunity window afterwards so entities do not flap at the range boundary. Inactive
    /// entities skip mob AI and item timers (including despawn aging).
    ///
    /// Work is incremental: an entity is only re-evaluated when it is new, when it moved, or
    /// when a player moved / joined / left near its chunk. Players are bucketed per chunk, so
    /// a re-checked entity only looks at the buckets covering its activation range.
    pub(super) fn update_entity_activation(&mut self) {
        let now = self.current_tick;

        let current: HashMap<EntityId, (String, Vec3)> = self
            .entities
            .query::<(&EntityIdentity, &Transform)>()
            .iter()
            .filter(|(ident, _)| ident.kind == EntityKind::Player)
            .map(|(ident, tf)| (ident.id, (ident.dimension.clone(), tf.position)))
            .collect();

        let mut index: HashMap<String, PlayerIndex> = HashMap::new();
        for (dim, position) in current.values() {
            index.entry(dim.clone()).or_default().insert(*position);
        }

        // Chunks whose entities can change state because a player appeared, vanished, or moved
        let mut dirty: HashMap<String, DirtyChunks> = HashMap::new();
        for (id, (dim, position)) in &current {
            match self.activation_players.get(id) {
                None => dirty.entry(dim.clone()).or_default().mark_all(),
                Some((prev_dim, prev_pos)) if prev_dim != dim => {
                    dirty.entry(dim.clone()).or_default().mark_all();
                    dirty.entry(prev_dim.clone()).or_default().mark_all();
                }
                Some((_, prev_pos)) if prev_pos != position => {
                    let radius = self
                        .dimensions
                        .get(dim)
                        .map(|d| dirty_radius(&d.entity_activation))
                        .unwrap_or(1);
                    let entry = dirty.entry(dim.clone()).or_default();
                    entry.mark_around(*prev_pos, radius);
                    entry.mark_around(*position, radius);
                }
                _ => {}
            }
        }
        for (id, (prev_dim, _)) in &self.activation_players {
            if !current.contains_key(id) {
                dirty.entry(prev_dim.clone()).or_default().mark_all();
            }
        }
        self.activation_players = current;

        let dimensions = &self.dimensions;
        let dirty = &dirty;

        for (ident, tf, act, mob) in self.entities.query_mut::<(
            &EntityIdentity,
            &Transform,
            &mut ActivationState,
            Option<&MobCore>,
        )>() {
            self.profile
                .count(crate::server::level::TickPhase::Activation, 1);
            let is_hostile = mob.is_some_and(|m| m.mob_kind.is_hostile());
            let range = activation_range(
                dimensions
                    .get(&ident.dimension)
                    .map(|d| &d.entity_activation),
                ident.kind,
                is_hostile,
            );
            let Some(range) = range else {
                act.active = true;
                continue;
            };

            let chunk = tf.position.block_pos().chunk_pos();
            let needs_check = act.dirty
                || tf.dirty
                // Immunity window expired: re-check whether a player is still in range
                || (act.active && act.active_until_tick <= now)
                || dirty
                    .get(&ident.dimension)
                    .is_some_and(|d| d.contains(chunk));
            if !needs_check {
                continue;
            }
            act.dirty = false;

            let within = index
                .get(&ident.dimension)
                .is_some_and(|players| players.within(tf.position, range));
            if within {
                act.active = true;
                act.active_until_tick = now + WAKE_UP_IMMUNITY_TICKS;
            } else {
                act.active = now < act.active_until_tick;
            }
        }
    }

    /// Number of non-player entities currently inside `chunk_pos` of `dim_id`.
    pub(super) fn chunk_entity_count(&self, dim_id: &str, chunk_pos: ChunkPos) -> usize {
        self.entities
            .query::<(&EntityIdentity, &Transform)>()
            .iter()
            .filter(|(ident, _)| ident.kind != EntityKind::Player && ident.dimension == dim_id)
            .filter(|(_, tf)| tf.position.block_pos().chunk_pos() == chunk_pos)
            .count()
    }

    /// Whether a new non-player entity may spawn at `position` in `dim_id`
    /// (`max_entities_per_chunk = 0` disables the cap).
    pub(super) fn can_spawn_at(&self, dim_id: &str, position: Vec3) -> bool {
        let cap = self
            .dimensions
            .get(dim_id)
            .map(|d| d.entity_activation.max_entities_per_chunk)
            .unwrap_or(0);
        if cap == 0 {
            return true;
        }
        self.chunk_entity_count(dim_id, position.block_pos().chunk_pos()) < cap as usize
    }

    /// Unloads chunks that have been outside every player's view (+1 chunk margin) for at
    /// least `chunk_unload_delay_secs`, flushing dirty chunks to disk first.
    ///
    /// Entities are unloaded together with their chunk: their NBT is stored in the chunk
    /// (persisted as the Anvil `entities` list) and they are removed from the level until a
    /// player comes back near that chunk, when they are restored.
    pub(super) async fn sweep_idle_chunks(&mut self) {
        if !self.current_tick.is_multiple_of(CHUNK_SWEEP_INTERVAL_TICKS) {
            return;
        }

        let dim_ids: Vec<String> = self.dimensions.keys().cloned().collect();
        for dim_id in dim_ids {
            let Some((chunks, delay_secs)) = self
                .dimensions
                .get(&dim_id)
                .map(|d| (Arc::clone(&d.chunks), d.chunk_unload_delay_secs))
            else {
                continue;
            };
            let delay_ticks = delay_secs.saturating_mul(u64::from(TICKS_PER_SECOND));
            let now = self.current_tick;

            // Sync player tickets and expire temporary tickets (e.g. Portal TTL) in TicketManager.
            let active_players: Vec<(EntityId, ChunkPos, i32)> = self
                .entities
                .query::<(&EntityIdentity, &PlayerState)>()
                .iter()
                .filter(|(ident, _)| ident.dimension == dim_id)
                .map(|(ident, p)| (ident.id, p.current_chunk, p.view_distance))
                .collect();
            let active_player_ids: HashSet<EntityId> =
                active_players.iter().map(|(id, _, _)| *id).collect();

            let occupied: HashSet<ChunkPos> = if let Some(dim) = self.dimensions.get_mut(&dim_id) {
                dim.runtime.tickets.retain_players(&active_player_ids);
                for &(pid, center, view_dist) in &active_players {
                    let load_radius = view_dist + CHUNK_KEEP_MARGIN;
                    let sim_radius = view_dist.min(10);
                    dim.runtime
                        .tickets
                        .upsert_player_ticket(pid, center, load_radius, sim_radius);
                }
                dim.runtime.tickets.tick_expirations(now);
                dim.runtime.tickets.active_chunks()
            } else {
                HashSet::new()
            };

            // Schedule missing ticketed chunks asynchronously without blocking the 20 TPS tick loop.
            if !occupied.is_empty() {
                let missing: Vec<ChunkPos> = occupied
                    .iter()
                    .copied()
                    .filter(|p| !chunks.is_loaded_sync(*p) && !chunks.is_in_flight_sync(*p))
                    .collect();
                if !missing.is_empty() {
                    chunks.schedule_chunks_background(missing);
                }
            }

            let mut loaded: HashSet<ChunkPos> =
                chunks.loaded_positions_sync().into_iter().collect();

            // 1. Restore saved entities in active ticketed chunks (synchronous fast path)
            let mut restored_any = false;
            let mut builder = hecs::EntityBuilder::new();
            for pos in &occupied {
                let saved = chunks.take_entities_if_loaded_sync(*pos);
                loaded.insert(*pos);
                for tag in saved {
                    let id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
                    let Some(mut uuid) = entity_from_nbt(id, &dim_id, &tag, &mut builder) else {
                        continue;
                    };
                    if self.entities.id_by_uuid(uuid).is_some() {
                        uuid = uuid::Uuid::new_v4();
                        if let Some(ident) = builder.get_mut::<&mut EntityIdentity>() {
                            ident.uuid = uuid;
                        }
                    }
                    let entity_type_id = builder
                        .get::<&EntityIdentity>()
                        .map_or(0, |i| i.entity_type_id);
                    let tf = builder
                        .get::<&Transform>()
                        .copied()
                        .unwrap_or_else(|| Transform::new(Vec3::ZERO, 0.0, 0.0, true));
                    restored_any = true;
                    let add_pkt = OutboundPacket::new(
                        ids::PLAY_CB_ADD_ENTITY,
                        encode_add_entity(
                            id,
                            uuid,
                            entity_type_id as i32,
                            tf.position,
                            tf.yaw,
                            tf.pitch,
                        ),
                    );
                    self.entities.spawn_builder(id, uuid, &mut builder);
                    self.broadcast_chunk_in_dimension(&dim_id, *pos, add_pkt);
                }
            }

            // Resolve persisted AI targets (UUID) back to live entity IDs via O(1) index lookup.
            if restored_any {
                let pending_targets: Vec<(EntityId, uuid::Uuid)> = self
                    .entities
                    .query_mut::<(&EntityIdentity, &mut MobCombatTarget)>()
                    .into_iter()
                    .filter_map(|(ident, combat)| {
                        combat.target_uuid.take().map(|uuid| (ident.id, uuid))
                    })
                    .collect();
                for (id, uuid) in pending_targets {
                    let resolved = self.entities.id_by_uuid(uuid);
                    if let Some(combat) = self.entities.query_one_mut::<&mut MobCombatTarget>(id) {
                        combat.target_entity = resolved;
                    }
                }
            }

            // 2. Drain unload candidates from TicketManager
            let due: Vec<ChunkPos> = if let Some(dim) = self.dimensions.get_mut(&dim_id) {
                dim.runtime
                    .tickets
                    .drain_unload_candidates(&loaded, now, delay_ticks)
            } else {
                Vec::new()
            };
            let due_set: HashSet<ChunkPos> = due.iter().copied().collect();

            // 3. Unload entities of chunks that are gone or about to be unloaded: their NBT goes
            //    into the chunk, so nothing is lost and memory stays bounded
            let mut to_store: HashMap<ChunkPos, Vec<NbtCompound>> = HashMap::new();
            let mut unloaded: Vec<EntityId> = Vec::new();
            for (ident, tf) in self
                .entities
                .query::<(&EntityIdentity, &Transform)>()
                .iter()
            {
                if ident.kind == EntityKind::Player || ident.dimension != dim_id {
                    continue;
                }
                let chunk_pos = tf.position.block_pos().chunk_pos();
                if !loaded.contains(&chunk_pos) || due_set.contains(&chunk_pos) {
                    unloaded.push(ident.id);
                }
            }
            if !unloaded.is_empty() {
                for &id in &unloaded {
                    let target_id = self
                        .entities
                        .get_comp::<MobCombatTarget>(id)
                        .and_then(|c| c.target_entity);
                    let target_uuid = target_id.and_then(|tid| self.entities.uuid(tid));
                    if let Some(uuid) = target_uuid
                        && let Some(combat) =
                            self.entities.query_one_mut::<&mut MobCombatTarget>(id)
                    {
                        combat.target_uuid = Some(uuid);
                    }
                    if let Some(pos) = self.entities.position(id)
                        && let Some(ent_ref) = self.entities.entity_ref(id)
                    {
                        let chunk_pos = pos.block_pos().chunk_pos();
                        to_store
                            .entry(chunk_pos)
                            .or_default()
                            .push(entity_to_nbt(ent_ref));
                    }
                }
            }
            for (chunk_pos, tags) in to_store {
                let _ = chunks.store_entities(chunk_pos, tags).await;
            }
            if !unloaded.is_empty() {
                for &id in &unloaded {
                    self.entities.despawn(id);
                }
                self.broadcast_in_dimension(
                    &dim_id,
                    OutboundPacket::new(
                        ids::PLAY_CB_REMOVE_ENTITIES,
                        encode_remove_entities(&unloaded),
                    ),
                );
            }

            // 4. Unload the chunks themselves (dirty chunks, including stored entities, are saved),
            //    bounded by remaining tick time budget so unloading never causes frame spikes.
            for pos in due {
                if !self.have_time() {
                    break;
                }
                if chunks.unload_chunk(pos).await.unwrap_or(false) {
                    loaded.remove(&pos);
                    if let Some(dim) = self.dimensions.get_mut(&dim_id) {
                        dim.runtime.tickets.mark_unloaded(pos);
                        dim.runtime.block_ticks.remove_chunk(pos);
                        dim.runtime.fluid_ticks.remove_chunk(pos);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicI32;

    use tokio::sync::{mpsc, watch};
    use uuid::Uuid;

    use super::*;
    use crate::entity::MobKind;
    use crate::server::level::OutboundPacket;
    use crate::server::tick::TickMetrics;
    use crate::world::{ChunkManager, DIM_OVERWORLD, SuperflatGenerator};

    fn level_with_ear(
        monsters: u32,
        items: u32,
        cap: u32,
    ) -> (ServerLevel, mpsc::UnboundedReceiver<OutboundPacket>) {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let (shutdown_tx, _) = watch::channel(false);
        let (mut level, _handle) = ServerLevel::new(
            chunks,
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(1000)),
            shutdown_tx,
        );
        if let Some(dim) = level.dimensions.get_mut(DIM_OVERWORLD) {
            dim.entity_activation.monsters = monsters;
            dim.entity_activation.items = items;
            dim.entity_activation.max_entities_per_chunk = cap;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        level.handle_player_join(1, Uuid::new_v4(), "tester".to_owned(), Vec::new(), 2, tx);
        (level, rx)
    }

    #[tokio::test]
    async fn entities_outside_activation_range_are_inactive() {
        let (mut level, _rx) = level_with_ear(8, 4, 0);
        let near = level
            .spawn_mob(MobKind::Zombie, Vec3::new(0.5, -48.0, 0.5))
            .unwrap();
        let far = level
            .spawn_mob(MobKind::Zombie, Vec3::new(200.5, -48.0, 0.5))
            .unwrap();

        level.update_entity_activation();
        assert!(level.entities.is_active(near));
        assert!(!level.entities.is_active(far));
        // Players are always active
        assert!(level.entities.is_active(1));
    }

    #[tokio::test]
    async fn wake_up_immunity_keeps_entities_active_for_20_ticks() {
        let (mut level, _rx) = level_with_ear(8, 4, 0);
        let mob = level
            .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48.0, 0.5))
            .unwrap();
        level.current_tick = 100;
        level.update_entity_activation();
        assert!(level.entities.is_active(mob));

        // Player walks far away: the mob stays active until the immunity window expires
        level.entities.set_position(1, Vec3::new(900.5, -48.0, 0.5));
        level.current_tick = 100 + WAKE_UP_IMMUNITY_TICKS - 1;
        level.update_entity_activation();
        assert!(level.entities.is_active(mob));

        level.current_tick = 100 + WAKE_UP_IMMUNITY_TICKS;
        level.update_entity_activation();
        assert!(!level.entities.is_active(mob));
    }

    #[tokio::test]
    async fn chunk_buckets_find_players_across_chunk_borders() {
        let (mut level, _rx) = level_with_ear(16, 16, 0);
        // Player at x=0.5 (chunk 0); mob 16 blocks away at x=16.5 (chunk 1)
        let mob = level
            .spawn_mob(MobKind::Zombie, Vec3::new(16.5, -48.0, 0.5))
            .unwrap();
        level.update_entity_activation();
        assert!(level.entities.is_active(mob));

        // One block further (17) is outside a 16 block range
        if let Some((tf, act)) = level
            .entities
            .query_one_mut::<(&mut Transform, &mut ActivationState)>(mob)
        {
            tf.position = Vec3::new(17.5, -48.0, 0.5);
            act.active_until_tick = 0;
            act.dirty = true;
        }
        level.update_entity_activation();
        assert!(!level.entities.is_active(mob));

        // Very wide ranges fall back to the flat player list
        if let Some(dim) = level.dimensions.get_mut(DIM_OVERWORLD) {
            dim.entity_activation.monsters = 1024;
        }
        level
            .entities
            .query_one_mut::<&mut ActivationState>(mob)
            .unwrap()
            .dirty = true;
        level.update_entity_activation();
        assert!(level.entities.is_active(mob));
    }

    #[tokio::test]
    async fn only_entities_near_a_moved_player_are_rechecked() {
        let (mut level, _rx) = level_with_ear(8, 4, 0);
        let near = level
            .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48.0, 0.5))
            .unwrap();
        // Far away from both the old and the new player position
        let far = level
            .spawn_mob(MobKind::Zombie, Vec3::new(-400.5, -48.0, -400.5))
            .unwrap();
        level.current_tick = 100;
        level.update_entity_activation();
        assert!(level.entities.is_active(near));
        assert!(!level.entities.is_active(far));

        // Player walks away: only chunks around the old / new position are dirty
        level.entities.set_position(1, Vec3::new(900.5, -48.0, 0.5));
        level.current_tick = 100 + WAKE_UP_IMMUNITY_TICKS;
        level.update_entity_activation();
        assert!(!level.entities.is_active(near));
        assert!(!level.entities.is_active(far));
    }

    #[tokio::test]
    async fn inactive_items_do_not_age_or_despawn() {
        let (mut level, _rx) = level_with_ear(32, 4, 0);
        let stack = crate::entity::ItemStack::from_name("minecraft:diamond", 1).unwrap();
        let far = level
            .spawn_item_entity(stack, Vec3::new(300.5, -48.0, 0.5), 0)
            .unwrap();

        for _ in 0..5 {
            level.update_entity_activation();
            level.tick_item_entities();
        }
        assert!(!level.entities.is_active(far));
        assert_eq!(
            level
                .entities
                .get_comp::<crate::entity::ItemEntityData>(far)
                .unwrap()
                .age_ticks,
            0
        );
    }

    #[tokio::test]
    async fn per_chunk_entity_cap_refuses_spawns() {
        let (mut level, _rx) = level_with_ear(32, 16, 2);
        let pos = Vec3::new(0.5, -48.0, 0.5);
        assert!(level.spawn_mob(MobKind::Pig, pos).is_some());
        assert!(level.spawn_mob(MobKind::Pig, pos).is_some());
        // Same chunk -> refused
        assert!(level.spawn_mob(MobKind::Pig, pos).is_none());
        // Other chunk -> allowed
        assert!(
            level
                .spawn_mob(MobKind::Pig, Vec3::new(64.5, -48.0, 0.5))
                .is_some()
        );
    }

    #[tokio::test]
    async fn entities_are_unloaded_with_their_chunk_and_restored() {
        let dir = std::env::temp_dir().join(format!(
            "zcraft_entity_unload_{}_{}",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        let chunks = Arc::new(
            ChunkManager::with_region_dir(dir.clone(), Arc::new(SuperflatGenerator::default()))
                .unwrap(),
        );
        let (shutdown_tx, _) = watch::channel(false);
        let (mut level, _handle) = ServerLevel::new(
            Arc::clone(&chunks),
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(1000)),
            shutdown_tx,
        );
        if let Some(dim) = level.dimensions.get_mut(DIM_OVERWORLD) {
            dim.chunk_unload_delay_secs = 1;
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        level.handle_player_join(1, Uuid::new_v4(), "tester".to_owned(), Vec::new(), 2, tx);

        // Chunk (20, 20) is far outside the player's view (2 + 1)
        chunks
            .get_or_load_chunk(ChunkPos::new(20, 20))
            .await
            .unwrap();
        let mob_pos = Vec3::new(321.5, -48.0, 321.5);
        let mob = level.spawn_mob(MobKind::Pig, mob_pos).unwrap();
        // Chunk (0, 0) around the player stays loaded
        chunks.get_or_load_chunk(ChunkPos::ZERO).await.unwrap();
        let near = level
            .spawn_mob(MobKind::Pig, Vec3::new(0.5, -48.0, 0.5))
            .unwrap();
        while rx.try_recv().is_ok() {}

        level.current_tick = 20;
        level.sweep_idle_chunks().await;
        level.current_tick = 40;
        level.sweep_idle_chunks().await;

        // Unloaded, not deleted: gone from the level and from clients, kept in the chunk NBT
        assert!(!level.entities.contains_key(&mob));
        assert!(level.entities.contains_key(&near));
        let removed: Vec<i32> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|p| p.id == ids::PLAY_CB_REMOVE_ENTITIES)
            .flat_map(|p| {
                let mut r = crate::protocol::PacketReader::new(&p.body);
                let count = r.read_varint().unwrap();
                (0..count)
                    .map(|_| r.read_varint().unwrap())
                    .collect::<Vec<_>>()
            })
            .collect();
        assert!(removed.contains(&mob));
        assert!(
            !chunks
                .loaded_positions()
                .await
                .contains(&ChunkPos::new(20, 20)),
            "far chunk must be unloaded"
        );

        // Player walks over: the chunk loads again and the mob comes back
        {
            let (tf, player) = level
                .entities
                .query_one_mut::<(&mut Transform, &mut PlayerState)>(1)
                .unwrap();
            tf.position = mob_pos;
            player.current_chunk = ChunkPos::new(20, 20);
        }
        while rx.try_recv().is_ok() {}
        level.current_tick = 60;
        level.sweep_idle_chunks().await;
        // Wait for the non-blocking background load scheduled by `sweep_idle_chunks` to finish,
        // then run the next sweep to restore persisted entities from the newly loaded chunk.
        let _ = chunks.get_or_load_chunk(ChunkPos::new(20, 20)).await;
        level.current_tick = 80;
        level.sweep_idle_chunks().await;

        let restored: Vec<MobKind> = level
            .entities
            .query::<(&EntityIdentity, &Transform, &MobCore)>()
            .iter()
            .filter(|(ident, tf, _)| ident.kind == EntityKind::Mob && tf.position == mob_pos)
            .map(|(_, _, m)| m.mob_kind)
            .collect();
        assert_eq!(restored.len(), 1, "exactly one restored mob");
        assert_eq!(restored[0], MobKind::Pig);
        assert!(
            std::iter::from_fn(|| rx.try_recv().ok()).any(|p| p.id == ids::PLAY_CB_ADD_ENTITY),
            "restored entity must be sent to the client"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn idle_chunks_are_unloaded_after_delay() {
        let (mut level, _rx) = level_with_ear(32, 16, 0);
        if let Some(dim) = level.dimensions.get_mut(DIM_OVERWORLD) {
            dim.chunk_unload_delay_secs = 1;
        }
        let chunks = Arc::clone(&level.chunks);
        let far = ChunkPos::new(20, 20);
        // Far away from the player at spawn (view distance 2 + 1 margin)
        chunks.get_or_load_chunk(far).await.unwrap();
        assert!(chunks.loaded_positions().await.contains(&far));

        // Tick 20 -> chunk recorded as idle; tick 40 -> delay elapsed -> unloaded
        level.current_tick = 20;
        level.sweep_idle_chunks().await;
        assert!(chunks.loaded_positions().await.contains(&far));
        level.current_tick = 40;
        level.sweep_idle_chunks().await;
        assert!(!chunks.loaded_positions().await.contains(&far));
    }
}
