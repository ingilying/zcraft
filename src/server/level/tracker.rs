//! Spatial chunk-bucketed entity tracker (`SpatialEntityTracker`), MC 26.3 delta movement
//! encoding (`VecDeltaCodec`), and `BundleDelimiter` batching.
//!
//! Replaces O(E * P) full-dimension broadcasts with O(k) local chunk-bucket queries and
//! automatically emits `AddEntity` (bundled with metadata/equipment) / `RemoveEntities`
//! as players and entities enter or leave tracking range.

use rustc_hash::FxHashMap;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use crate::core::{ChunkPos, GameRegistries, Identifier, Vec3};
use crate::entity::{EntityId, EntityIdentity, EntityKind, EntityStore, Transform};
use crate::protocol::packets::{
    VecDeltaCodec, encode_entity_position_sync, encode_move_entity_pos, encode_move_entity_pos_rot,
    encode_move_entity_rot, encode_rotate_head, ids, pack_angle_byte,
};

use super::OutboundPacket;

/// Default tracking range in chunks (`4` chunks = `64` blocks).
pub const DEFAULT_TRACKING_RANGE_CHUNKS: i32 = 4;

/// Extended tracking range for Ender Dragon (`10` chunks = `160` blocks, matching vanilla).
pub const DRAGON_TRACKING_RANGE_CHUNKS: i32 = 10;

fn ender_dragon_type_id() -> Option<u32> {
    static ID: OnceLock<Option<u32>> = OnceLock::new();
    *ID.get_or_init(|| {
        let ident = Identifier::parse("minecraft:ender_dragon").ok()?;
        GameRegistries::global().entity_types.id_of(&ident)
    })
}

#[inline]
fn tracking_range_chunks_for(entity_type_id: u32) -> i32 {
    if Some(entity_type_id) == ender_dragon_type_id() {
        DRAGON_TRACKING_RANGE_CHUNKS
    } else {
        DEFAULT_TRACKING_RANGE_CHUNKS
    }
}

/// Maximum sub-packets allowed inside a single vanilla MC 26.3 bundle (`ClientboundBundlePacket`).
pub const MAX_BUNDLE_SUBPACKETS: usize = 4096;

/// Force a full `EntityPositionSync` every 400 ticks (20s) to prevent floating-point drift.
pub const FULL_SYNC_INTERVAL_TICKS: u16 = 400;

/// Per-entity tracking state and last-synced quantized transform.
#[derive(Debug, Clone)]
pub struct TrackedEntity {
    pub id: EntityId,
    pub is_player: bool,
    pub chunk: ChunkPos,
    pub position: Vec3,
    /// Last position at which visibility buckets were evaluated (avoids rescanning on sub-block jitters).
    pub last_vis_pos: Vec3,
    /// Set when `update_entity_position` moved buckets eagerly so `sync_dimension` still computes enter/leave diffs.
    vis_dirty: bool,
    pub tracking_range_chunks: i32,
    pub tracking_range_sq: f64,
    /// Online players currently observing this entity.
    pub observers: HashSet<EntityId>,
    /// Last position synced to `observers` (quantized base for `VecDeltaCodec`).
    pub synced_base: Vec3,
    pub synced_yaw: i8,
    pub synced_pitch: i8,
    pub synced_head_yaw: i8,
    pub synced_on_ground: bool,
    pub ticks_since_full_sync: u16,
    seen_gen: u64,
}

impl TrackedEntity {
    fn update_position(
        &mut self,
        pos: Vec3,
        by_chunk: &mut HashMap<ChunkPos, Vec<EntityId>>,
        player_chunks: &mut HashMap<ChunkPos, Vec<EntityId>>,
    ) {
        if self.position == pos {
            return;
        }
        let old_chunk = self.chunk;
        let new_chunk = pos.block_pos().chunk_pos();
        self.position = pos;
        let chunk_changed = old_chunk != new_chunk;
        if chunk_changed {
            remove_from_bucket(by_chunk, old_chunk, self.id);
            by_chunk.entry(new_chunk).or_default().push(self.id);
            if self.is_player {
                remove_from_bucket(player_chunks, old_chunk, self.id);
                player_chunks.entry(new_chunk).or_default().push(self.id);
            }
            self.chunk = new_chunk;
        }
        if chunk_changed || self.last_vis_pos.distance_squared(pos) >= 1.0 {
            self.vis_dirty = true;
        }
    }

    fn new(
        ident: &EntityIdentity,
        transform: Transform,
        tracking_range_chunks: i32,
        seen_gen: u64,
    ) -> Self {
        let pos = transform.position;
        let range_blocks = f64::from(tracking_range_chunks.max(1) * 16);
        let yaw = pack_angle_byte(transform.yaw);
        let pitch = pack_angle_byte(transform.pitch);
        Self {
            id: ident.id,
            is_player: ident.kind == EntityKind::Player,
            chunk: pos.block_pos().chunk_pos(),
            position: pos,
            last_vis_pos: pos,
            vis_dirty: false,
            tracking_range_chunks: tracking_range_chunks.max(1),
            tracking_range_sq: range_blocks * range_blocks,
            observers: HashSet::new(),
            synced_base: pos,
            synced_yaw: yaw,
            synced_pitch: pitch,
            synced_head_yaw: yaw,
            synced_on_ground: transform.on_ground,
            ticks_since_full_sync: 0,
            seen_gen,
        }
    }
}

/// Visibility changes computed by `SpatialEntityTracker::sync_dimension`.
#[derive(Debug, Default)]
pub struct TrackerSyncDiff {
    /// `(observer_player_id, target_entity_id)` pairs that newly entered view range.
    pub entered: Vec<(EntityId, EntityId)>,
    /// `(observer_player_id, target_entity_id)` pairs that left view range (or despawned).
    pub left: Vec<(EntityId, EntityId)>,
}

/// Wraps a sequence of entity spawn/init packets in `[BundleDelimiter, ..., BundleDelimiter]`
/// pairs, automatically chunking if the list exceeds MC 26.3's 4096-packet bundle limit.
pub fn wrap_in_bundles(packets: Vec<OutboundPacket>) -> Vec<OutboundPacket> {
    if packets.len() <= 1 {
        return packets;
    }
    let mut out =
        Vec::with_capacity(packets.len() + 2 * (packets.len() / MAX_BUNDLE_SUBPACKETS + 1));
    let mut packets = packets.into_iter();
    while packets.len() != 0 {
        out.push(OutboundPacket::empty(ids::PLAY_CB_BUNDLE_DELIMITER));
        out.extend(packets.by_ref().take(MAX_BUNDLE_SUBPACKETS));
        out.push(OutboundPacket::empty(ids::PLAY_CB_BUNDLE_DELIMITER));
    }
    out
}

/// Spatial chunk-bucketed entity tracker for a single dimension.
#[derive(Debug, Default)]
pub struct SpatialEntityTracker {
    by_chunk: HashMap<ChunkPos, Vec<EntityId>>,
    player_chunks: HashMap<ChunkPos, Vec<EntityId>>,
    // Only server-assigned integer IDs use Fx hashing.
    tracked: FxHashMap<EntityId, TrackedEntity>,
    /// Reverse index: `player_id -> set of entity_ids currently observed by that player`.
    observing: FxHashMap<EntityId, HashSet<EntityId>>,
    /// Largest tracking range (in chunks) currently present among tracked entities.
    max_tracking_range_chunks: i32,
    /// Monotonic generation counter to detect removals without scanning `entities` per tracked ID.
    sync_gen: u64,
    unseen: usize,
    dirty_entities: Vec<EntityId>,
    dirty_players: Vec<EntityId>,
    desired: HashSet<EntityId>,
}

impl SpatialEntityTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tracked_count(&self) -> usize {
        self.tracked.len()
    }

    pub fn observers_of(&self, entity_id: EntityId) -> Option<&HashSet<EntityId>> {
        self.tracked.get(&entity_id).map(|t| &t.observers)
    }

    /// Inserts a newly spawned entity into the tracker in O(1) local chunk-bucket time and
    /// returns the online players currently within its tracking range.
    ///
    /// Already-tracked entities are ignored (returning an empty `Vec`) so callers never emit
    /// duplicate `AddEntity` bundles.
    pub fn track_entity(&mut self, ident: &EntityIdentity, transform: Transform) -> Vec<EntityId> {
        if self.tracked.contains_key(&ident.id) {
            return Vec::new();
        }
        let pos = transform.position;
        let chunk = pos.block_pos().chunk_pos();
        let is_player = ident.kind == EntityKind::Player;
        let range_chunks = tracking_range_chunks_for(ident.entity_type_id);
        if range_chunks > self.max_tracking_range_chunks {
            self.max_tracking_range_chunks = range_chunks;
        }
        let mut entry = TrackedEntity::new(ident, transform, range_chunks, self.sync_gen);
        let radius = entry.tracking_range_chunks;
        let range_sq = entry.tracking_range_sq;

        let mut observers = Vec::new();
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                let cpos = ChunkPos::new(chunk.x + dx, chunk.z + dz);
                if let Some(players) = self.player_chunks.get(&cpos) {
                    for &pid in players {
                        if pid == ident.id {
                            continue;
                        }
                        if let Some(p) = self.tracked.get(&pid)
                            && p.position.distance_squared(pos) <= range_sq
                            && entry.observers.insert(pid)
                        {
                            self.observing.entry(pid).or_default().insert(ident.id);
                            observers.push(pid);
                        }
                    }
                }
            }
        }

        self.by_chunk.entry(chunk).or_default().push(ident.id);
        if is_player {
            self.player_chunks.entry(chunk).or_default().push(ident.id);
            entry.vis_dirty = true;
        }
        self.tracked.insert(ident.id, entry);
        observers
    }

    /// Updates a tracked entity's cached position and chunk buckets in O(1) time without
    /// advancing `last_vis_pos`, so the next `sync_dimension` still computes enter/leave diffs.
    pub fn update_entity_position(&mut self, entity_id: EntityId, pos: Vec3) {
        let Some(entry) = self.tracked.get_mut(&entity_id) else {
            return;
        };
        entry.update_position(pos, &mut self.by_chunk, &mut self.player_chunks);
    }

    /// Removes `entity_id` from the tracker immediately and returns its former observers.
    pub fn remove_entity(&mut self, entity_id: EntityId) -> Vec<EntityId> {
        let Some(removed) = self.tracked.remove(&entity_id) else {
            return Vec::new();
        };
        remove_from_bucket(&mut self.by_chunk, removed.chunk, entity_id);
        for &obs in &removed.observers {
            if let Some(set) = self.observing.get_mut(&obs) {
                set.remove(&entity_id);
            }
        }
        if removed.is_player {
            remove_from_bucket(&mut self.player_chunks, removed.chunk, entity_id);
            if let Some(watched) = self.observing.remove(&entity_id) {
                for target_id in watched {
                    if let Some(other) = self.tracked.get_mut(&target_id) {
                        other.observers.remove(&entity_id);
                    }
                }
            }
        }
        removed.observers.into_iter().collect()
    }

    /// Reconciles tracker buckets and observer sets with `entities` in `dim_id`.
    ///
    /// Only entities that are new, removed, or moved are re-evaluated against local chunk buckets.
    pub fn sync_dimension(&mut self, entities: &EntityStore, dim_id: &str) -> TrackerSyncDiff {
        self.begin_sync();
        for (ident, transform) in entities.query::<(&EntityIdentity, &Transform)>().iter() {
            if ident.dimension == dim_id {
                self.visit(ident, transform);
            }
        }
        self.finish_sync(entities, dim_id)
    }

    pub(super) fn begin_sync(&mut self) {
        self.sync_gen = self.sync_gen.wrapping_add(1).max(1);
        self.unseen = self.tracked.len();
    }

    /// Visit every live entity once. Bucket updates do not change observer sets until finish_sync.
    pub(super) fn visit(&mut self, ident: &EntityIdentity, transform: &Transform) {
        let epoch = self.sync_gen;
        let pos = transform.position;

        let is_player = ident.kind == EntityKind::Player;

        if let Some(entry) = self.tracked.get_mut(&ident.id) {
            entry.seen_gen = epoch;
            self.unseen -= 1;
            entry.update_position(pos, &mut self.by_chunk, &mut self.player_chunks);
            if std::mem::take(&mut entry.vis_dirty) {
                entry.last_vis_pos = pos;
                self.dirty_entities.push(ident.id);
                if is_player {
                    self.dirty_players.push(ident.id);
                }
            }
        } else {
            let chunk = pos.block_pos().chunk_pos();
            let range_chunks = tracking_range_chunks_for(ident.entity_type_id);
            if range_chunks > self.max_tracking_range_chunks {
                self.max_tracking_range_chunks = range_chunks;
            }
            let entry = TrackedEntity::new(ident, *transform, range_chunks, epoch);
            self.by_chunk.entry(chunk).or_default().push(ident.id);
            if is_player {
                self.player_chunks.entry(chunk).or_default().push(ident.id);
                self.dirty_players.push(ident.id);
            }
            self.tracked.insert(ident.id, entry);
            self.dirty_entities.push(ident.id);
        }
    }

    pub(super) fn finish_sync(&mut self, entities: &EntityStore, dim_id: &str) -> TrackerSyncDiff {
        let mut diff = TrackerSyncDiff::default();
        let epoch = self.sync_gen;
        // 2. Remove entities absent from `dim_id` (skipped completely on ticks with 0 removals).
        if self.unseen != 0 {
            let removed_ids: Vec<EntityId> = self
                .tracked
                .iter()
                .filter(|(_, entry)| entry.seen_gen != epoch)
                .map(|(&id, _)| id)
                .collect();
            for id in removed_ids {
                let former_observers = self.remove_entity(id);
                for obs in former_observers {
                    if entities
                        .identity(obs)
                        .is_some_and(|e| e.dimension == dim_id && e.kind == EntityKind::Player)
                    {
                        diff.left.push((obs, id));
                    }
                }
            }
        }

        // 3. Recompute observers for every new or moved entity (local player_chunks scan)
        let desired = &mut self.desired;
        for &target_id in &self.dirty_entities {
            let Some((target_chunk, target_pos, radius, range_sq)) =
                self.tracked.get(&target_id).map(|t| {
                    (
                        t.chunk,
                        t.position,
                        t.tracking_range_chunks,
                        t.tracking_range_sq,
                    )
                })
            else {
                continue;
            };

            desired.clear();
            let mut consider = |players: &[EntityId]| {
                for &pid in players {
                    if pid != target_id
                        && let Some(p) = self.tracked.get(&pid)
                        && p.position.distance_squared(target_pos) <= range_sq
                    {
                        desired.insert(pid);
                    }
                }
            };
            // Sparse dimensions have fewer occupied buckets than cells in the search square.
            let width = 2 * radius + 1;
            if self.player_chunks.capacity() <= (width * width) as usize {
                for (chunk, players) in &self.player_chunks {
                    if chunk.x.abs_diff(target_chunk.x) <= radius as u32
                        && chunk.z.abs_diff(target_chunk.z) <= radius as u32
                    {
                        consider(players);
                    }
                }
            } else {
                for dz in -radius..=radius {
                    for dx in -radius..=radius {
                        let cpos = ChunkPos::new(target_chunk.x + dx, target_chunk.z + dz);
                        if let Some(players) = self.player_chunks.get(&cpos) {
                            consider(players);
                        }
                    }
                }
            }

            if let Some(target) = self.tracked.get_mut(&target_id) {
                for &pid in desired.iter() {
                    if target.observers.insert(pid) {
                        self.observing.entry(pid).or_default().insert(target_id);
                        diff.entered.push((pid, target_id));
                    }
                }
                target.observers.retain(|&pid| {
                    if desired.contains(&pid) {
                        return true;
                    }
                    if let Some(set) = self.observing.get_mut(&pid) {
                        set.remove(&target_id);
                    }
                    diff.left.push((pid, target_id));
                    false
                });
            }
        }

        // 4. For every new or moved player, check nearby stationary entities in local buckets
        //    and prune only entities in this player's own `observing` set (O(local), never O(E)).
        for &player_id in &self.dirty_players {
            let Some((p_chunk, p_pos)) =
                self.tracked.get(&player_id).map(|t| (t.chunk, t.position))
            else {
                continue;
            };
            let search_radius = self
                .max_tracking_range_chunks
                .max(DEFAULT_TRACKING_RANGE_CHUNKS)
                + 1;
            for dz in -search_radius..=search_radius {
                for dx in -search_radius..=search_radius {
                    let cpos = ChunkPos::new(p_chunk.x + dx, p_chunk.z + dz);
                    let Some(bucket) = self.by_chunk.get(&cpos) else {
                        continue;
                    };
                    for &eid in bucket {
                        if eid == player_id {
                            continue;
                        }
                        let Some(target) = self.tracked.get_mut(&eid) else {
                            continue;
                        };
                        if target.position.distance_squared(p_pos) <= target.tracking_range_sq {
                            if target.observers.insert(player_id) {
                                self.observing.entry(player_id).or_default().insert(eid);
                                diff.entered.push((player_id, eid));
                            }
                        } else if target.observers.remove(&player_id) {
                            if let Some(set) = self.observing.get_mut(&player_id) {
                                set.remove(&eid);
                            }
                            diff.left.push((player_id, eid));
                        }
                    }
                }
            }

            // A teleport can leave previously watched entities outside all scanned buckets.
            if let Some(watched) = self.observing.get_mut(&player_id) {
                watched.retain(|&eid| {
                    let Some(target) = self.tracked.get_mut(&eid) else {
                        return false;
                    };
                    if target.position.distance_squared(p_pos) > target.tracking_range_sq {
                        if target.observers.remove(&player_id) {
                            diff.left.push((player_id, eid));
                        }
                        return false;
                    }
                    true
                });
            }
        }

        // Retain normal tick capacity without pinning a mass spawn's high-water mark.
        if self.dirty_entities.len() < 4096 {
            self.dirty_entities.shrink_to(8192);
        }
        if self.dirty_players.len() < 512 {
            self.dirty_players.shrink_to(1024);
        }
        self.dirty_entities.clear();
        self.dirty_players.clear();
        desired.clear();
        if self.player_chunks.is_empty() {
            desired.shrink_to(1024);
        }
        diff
    }

    /// Encodes the minimal MC 26.3 movement packet(s) for a dirty entity into caller-owned
    /// storage, returning a borrowed observer set without allocating a temporary `Vec<EntityId>`.
    pub(super) fn encode_transform_update_into(
        &mut self,
        entity_id: EntityId,
        transform: Transform,
        out_packets: &mut Vec<OutboundPacket>,
    ) -> Option<&HashSet<EntityId>> {
        out_packets.clear();
        let tracked = self.tracked.get_mut(&entity_id)?;
        tracked.ticks_since_full_sync = tracked.ticks_since_full_sync.saturating_add(1);

        if tracked.observers.is_empty() {
            // Keep baseline synchronized even with 0 observers so future entrants are accurate.
            tracked.synced_base = transform.position;
            let yaw_b = pack_angle_byte(transform.yaw);
            let pitch_b = pack_angle_byte(transform.pitch);
            tracked.synced_yaw = yaw_b;
            tracked.synced_pitch = pitch_b;
            tracked.synced_head_yaw = yaw_b;
            tracked.synced_on_ground = transform.on_ground;
            tracked.ticks_since_full_sync = 0;
            return None;
        }

        let pos = transform.position;
        let yaw = transform.yaw;
        let pitch = transform.pitch;
        let on_ground = transform.on_ground;
        let yaw_b = pack_angle_byte(yaw);
        let pitch_b = pack_angle_byte(pitch);

        let delta = VecDeltaCodec::try_delta(tracked.synced_base, pos);
        let force_full =
            delta.is_none() || tracked.ticks_since_full_sync >= FULL_SYNC_INTERVAL_TICKS;

        if force_full {
            out_packets.push(OutboundPacket::new(
                ids::PLAY_CB_ENTITY_POSITION_SYNC,
                encode_entity_position_sync(entity_id, pos, yaw, pitch, on_ground),
            ));
            tracked.synced_base = pos;
            tracked.synced_yaw = yaw_b;
            tracked.synced_pitch = pitch_b;
            tracked.synced_on_ground = on_ground;
            tracked.ticks_since_full_sync = 0;
        } else if let Some((dx, dy, dz)) = delta {
            let pos_changed = dx != 0 || dy != 0 || dz != 0;
            let rot_changed = yaw_b != tracked.synced_yaw || pitch_b != tracked.synced_pitch;
            let ground_changed = on_ground != tracked.synced_on_ground;

            if pos_changed && rot_changed {
                out_packets.push(OutboundPacket::new(
                    ids::PLAY_CB_MOVE_ENTITY_POS_ROT,
                    encode_move_entity_pos_rot(entity_id, dx, dy, dz, yaw, pitch, on_ground),
                ));
                tracked.synced_base = VecDeltaCodec::apply_delta(tracked.synced_base, dx, dy, dz);
                tracked.synced_yaw = yaw_b;
                tracked.synced_pitch = pitch_b;
                tracked.synced_on_ground = on_ground;
            } else if pos_changed {
                out_packets.push(OutboundPacket::new(
                    ids::PLAY_CB_MOVE_ENTITY_POS,
                    encode_move_entity_pos(entity_id, dx, dy, dz, on_ground),
                ));
                tracked.synced_base = VecDeltaCodec::apply_delta(tracked.synced_base, dx, dy, dz);
                tracked.synced_on_ground = on_ground;
            } else if rot_changed || ground_changed {
                out_packets.push(OutboundPacket::new(
                    ids::PLAY_CB_MOVE_ENTITY_ROT,
                    encode_move_entity_rot(entity_id, yaw, pitch, on_ground),
                ));
                tracked.synced_yaw = yaw_b;
                tracked.synced_pitch = pitch_b;
                tracked.synced_on_ground = on_ground;
            }
        }

        if yaw_b != tracked.synced_head_yaw || force_full {
            out_packets.push(OutboundPacket::new(
                ids::PLAY_CB_ROTATE_HEAD,
                encode_rotate_head(entity_id, yaw),
            ));
            tracked.synced_head_yaw = yaw_b;
        }

        if out_packets.is_empty() {
            return None;
        }

        Some(&tracked.observers)
    }

    /// Encodes the minimal MC 26.3 movement packet(s) for a dirty entity and returns
    /// `(observers, packets)` for zero-copy delivery.
    pub fn encode_transform_update(
        &mut self,
        entity_id: EntityId,
        transform: Transform,
    ) -> Option<(Vec<EntityId>, Vec<OutboundPacket>)> {
        let mut pkts = Vec::with_capacity(2);
        let observers = self.encode_transform_update_into(entity_id, transform, &mut pkts)?;
        Some((observers.iter().copied().collect(), pkts))
    }
}

fn remove_from_bucket(map: &mut HashMap<ChunkPos, Vec<EntityId>>, chunk: ChunkPos, id: EntityId) {
    if let Some(bucket) = map.get_mut(&chunk) {
        if let Some(pos) = bucket.iter().position(|&x| x == id) {
            bucket.swap_remove(pos);
        }
        if bucket.is_empty() {
            map.remove(&chunk);
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::entity::{MobKind, PlayerBundle, build_mob_entity};

    fn spawn_player_at(entities: &mut EntityStore, id: EntityId, x: f64, z: f64) {
        let uuid = Uuid::new_v4();
        entities.spawn_bundle(
            id,
            uuid,
            PlayerBundle::new(
                id,
                uuid,
                format!("P{id}"),
                Vec::new(),
                "minecraft:overworld".to_owned(),
                Vec3::new(x, 64.0, z),
                8,
            ),
        );
    }

    fn spawn_mob_at(entities: &mut EntityStore, id: EntityId, kind: MobKind, pos: Vec3) {
        let uuid = Uuid::new_v4();
        entities.with_spawn_builder(id, uuid, |b| {
            build_mob_entity(b, id, uuid, "minecraft:overworld".to_owned(), kind, pos);
        });
    }

    #[test]
    fn tracker_emits_enter_and_leave_across_64_block_boundary() {
        let mut tracker = SpatialEntityTracker::new();
        let mut entities = EntityStore::new();
        spawn_player_at(&mut entities, 1, 0.0, 0.0);
        spawn_player_at(&mut entities, 2, 100.0, 0.0);

        // 100 blocks apart -> no observers
        let diff = tracker.sync_dimension(&entities, "minecraft:overworld");
        assert!(diff.entered.is_empty());
        assert!(diff.left.is_empty());

        // Move player 2 within 50 blocks -> mutual visibility
        entities.set_position(2, Vec3::new(50.0, 64.0, 0.0));
        let diff = tracker.sync_dimension(&entities, "minecraft:overworld");
        assert!(diff.entered.contains(&(1, 2)));
        assert!(diff.entered.contains(&(2, 1)));
        assert!(diff.left.is_empty());

        // Move player 2 back beyond 64 blocks -> mutual removal
        entities.set_position(2, Vec3::new(80.0, 64.0, 0.0));
        let diff = tracker.sync_dimension(&entities, "minecraft:overworld");
        assert!(diff.entered.is_empty());
        assert!(diff.left.contains(&(1, 2)));
        assert!(diff.left.contains(&(2, 1)));
    }

    #[test]
    fn sparse_and_dense_player_buckets_agree_on_unflagged_moves() {
        let dim = "minecraft:overworld";
        for capacity in [0, 128] {
            let mut tracker = SpatialEntityTracker::new();
            tracker.player_chunks.reserve(capacity);
            let mut entities = EntityStore::new();
            spawn_player_at(&mut entities, 1, -64.0, 0.0);
            spawn_player_at(&mut entities, 2, 65.0, 0.0);
            spawn_mob_at(&mut entities, 3, MobKind::Zombie, Vec3::new(0.0, 64.0, 0.0));
            assert_eq!(tracker.sync_dimension(&entities, dim).entered, vec![(1, 3)]);
            entities.set_position(3, Vec3::new(1.0, 64.0, 0.0));
            assert!(!entities.transform(3).unwrap().dirty);
            let diff = tracker.sync_dimension(&entities, dim);
            assert_eq!(diff.left, vec![(1, 3)]);
            assert_eq!(diff.entered, vec![(2, 3)]);
            entities.set_dimension(3, "minecraft:the_nether");
            assert_eq!(tracker.sync_dimension(&entities, dim).left, vec![(2, 3)]);
            assert_eq!(tracker.tracked_count(), 2);
        }
    }

    #[test]
    fn teleport_prunes_stationary_targets_once_and_allows_reentry() {
        let mut tracker = SpatialEntityTracker::new();
        let mut entities = EntityStore::new();
        spawn_player_at(&mut entities, 1, 0.0, 0.0);
        spawn_mob_at(&mut entities, 2, MobKind::Zombie, Vec3::new(4.0, 64.0, 0.0));
        let dim = "minecraft:overworld";
        assert_eq!(tracker.sync_dimension(&entities, dim).entered, vec![(1, 2)]);
        entities.set_position(1, Vec3::new(1024.0, 64.0, 0.0));
        assert_eq!(tracker.sync_dimension(&entities, dim).left, vec![(1, 2)]);
        assert!(tracker.observers_of(2).unwrap().is_empty());
        assert!(tracker.observing[&1].is_empty());
        assert!(tracker.sync_dimension(&entities, dim).left.is_empty());
        entities.set_position(1, Vec3::new(0.0, 64.0, 0.0));
        assert_eq!(tracker.sync_dimension(&entities, dim).entered, vec![(1, 2)]);
    }

    #[test]
    fn delta_encoding_chooses_compact_packets_and_falls_back_above_8_blocks() {
        let mut tracker = SpatialEntityTracker::new();
        let mut entities = EntityStore::new();
        spawn_player_at(&mut entities, 1, 0.0, 0.0);
        spawn_player_at(&mut entities, 2, 10.0, 0.0);
        tracker.sync_dimension(&entities, "minecraft:overworld");

        // Small step -> MoveEntityPos (54)
        entities.set_position(2, Vec3::new(11.5, 64.0, 0.0));
        let (obs, pkts) = tracker
            .encode_transform_update(2, entities.transform(2).unwrap())
            .unwrap();
        assert_eq!(obs, vec![1]);
        assert_eq!(pkts[0].id, ids::PLAY_CB_MOVE_ENTITY_POS);

        // Rotation only -> MoveEntityRot (57) + RotateHead (85)
        entities.query_one_mut::<&mut Transform>(2).unwrap().yaw = 90.0;
        let (_, pkts) = tracker
            .encode_transform_update(2, entities.transform(2).unwrap())
            .unwrap();
        assert_eq!(pkts[0].id, ids::PLAY_CB_MOVE_ENTITY_ROT);
        assert_eq!(pkts[1].id, ids::PLAY_CB_ROTATE_HEAD);

        // Teleport > 8 blocks -> EntityPositionSync (35)
        entities.set_position(2, Vec3::new(30.0, 64.0, 0.0));
        let (_, pkts) = tracker
            .encode_transform_update(2, entities.transform(2).unwrap())
            .unwrap();
        assert_eq!(pkts[0].id, ids::PLAY_CB_ENTITY_POSITION_SYNC);
    }

    #[test]
    fn wrap_in_bundles_splits_at_4096_limit() {
        let pkts: Vec<OutboundPacket> = (0..5000).map(OutboundPacket::empty).collect();
        let bundled = wrap_in_bundles(pkts);
        // Two bundles: [delim, 4096, delim] + [delim, 904, delim] = 5004 packets
        assert_eq!(bundled.len(), 5004);
        assert_eq!(bundled[0].id, ids::PLAY_CB_BUNDLE_DELIMITER);
        assert_eq!(bundled[4097].id, ids::PLAY_CB_BUNDLE_DELIMITER);
        assert_eq!(bundled[4098].id, ids::PLAY_CB_BUNDLE_DELIMITER);
        assert_eq!(bundled[5003].id, ids::PLAY_CB_BUNDLE_DELIMITER);
    }

    #[test]
    fn ender_dragon_uses_10_chunk_tracking_range() {
        let mut tracker = SpatialEntityTracker::new();
        let mut entities = EntityStore::new();
        spawn_player_at(&mut entities, 1, 0.0, 0.0);
        // 120 blocks away (> 64-block default, < 160-block dragon range)
        spawn_mob_at(
            &mut entities,
            2,
            MobKind::Zombie,
            Vec3::new(120.0, 80.0, 0.0),
        );
        entities
            .query_one_mut::<&mut EntityIdentity>(2)
            .unwrap()
            .entity_type_id = ender_dragon_type_id().expect("ender_dragon type id");
        spawn_mob_at(
            &mut entities,
            3,
            MobKind::Zombie,
            Vec3::new(120.0, 64.0, 0.0),
        );

        let diff = tracker.sync_dimension(&entities, "minecraft:overworld");
        assert!(diff.entered.contains(&(1, 2)));
        assert!(!diff.entered.contains(&(1, 3)));
    }

    #[test]
    fn tracker_detects_removal_when_new_entity_spawns_same_tick() {
        let mut tracker = SpatialEntityTracker::new();
        let mut entities = EntityStore::new();
        spawn_player_at(&mut entities, 1, 0.0, 0.0);
        spawn_mob_at(&mut entities, 2, MobKind::Pig, Vec3::new(8.0, 64.0, 0.0));
        let diff = tracker.sync_dimension(&entities, "minecraft:overworld");
        assert!(diff.entered.contains(&(1, 2)));

        // Remove mob 2 and spawn mob 3 in the same tick (total count unchanged).
        assert!(entities.despawn(2));
        spawn_mob_at(&mut entities, 3, MobKind::Pig, Vec3::new(10.0, 64.0, 0.0));
        let diff = tracker.sync_dimension(&entities, "minecraft:overworld");
        assert!(diff.left.contains(&(1, 2)));
        assert!(diff.entered.contains(&(1, 3)));
        assert_eq!(tracker.tracked_count(), 2);
    }

    #[test]
    fn track_entity_and_update_position_avoid_duplicate_add_entity() {
        let mut tracker = SpatialEntityTracker::new();
        let mut entities = EntityStore::new();
        spawn_player_at(&mut entities, 1, 0.0, 0.0);
        spawn_player_at(&mut entities, 2, 200.0, 0.0);
        tracker.sync_dimension(&entities, "minecraft:overworld");

        // Immediate O(1) spawn tracking near player 1: only player 1 observes mob 10.
        spawn_mob_at(
            &mut entities,
            10,
            MobKind::Zombie,
            Vec3::new(8.0, 64.0, 0.0),
        );
        let ident = (*entities.identity(10).unwrap()).clone();
        let tf = entities.transform(10).unwrap();
        assert_eq!(tracker.track_entity(&ident, tf), vec![1]);

        // Tick-end sync_dimension must NOT re-emit `entered` for (1, 10).
        let diff = tracker.sync_dimension(&entities, "minecraft:overworld");
        assert!(diff.entered.is_empty());
        assert!(diff.left.is_empty());

        // Move player 2 next to origin via update_entity_position before spawning mob 11.
        let new_pos = Vec3::new(12.0, 64.0, 0.0);
        entities.set_position(2, new_pos);
        tracker.update_entity_position(2, new_pos);

        spawn_mob_at(&mut entities, 11, MobKind::Pig, Vec3::new(10.0, 64.0, 0.0));
        let ident11 = (*entities.identity(11).unwrap()).clone();
        let tf11 = entities.transform(11).unwrap();
        let mut obs11 = tracker.track_entity(&ident11, tf11);
        obs11.sort_unstable();
        assert_eq!(obs11, vec![1, 2]);

        // Next sync_dimension still computes visibility diffs for pre-existing entities (1 and 10)
        // without duplicating mob 11!
        let diff = tracker.sync_dimension(&entities, "minecraft:overworld");
        assert!(diff.entered.contains(&(2, 1)));
        assert!(diff.entered.contains(&(1, 2)));
        assert!(diff.entered.contains(&(2, 10)));
        assert!(!diff.entered.contains(&(1, 11)));
        assert!(!diff.entered.contains(&(2, 11)));
    }
}
