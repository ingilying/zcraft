//! Authenticated connection reservations, generic chunk-scoped entity AOI,
//! and bounded Play packet fanout.
mod chat;
mod delivery;
mod entities;
mod index;
mod query;
#[cfg(test)]
mod tests;
use self::index::ChunkIndex;
use crate::{
    protocol::{Clientbound, invalid, packets::play_entities::*},
    world::{DimensionId, chunk_at},
};
pub(crate) use chat::ChatRequest;
pub(crate) use delivery::{Delivery, Peer, PlayerControl};
pub(crate) use entities::{SyncOp, TrackedEntity, TrackedEntityPatch};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque, hash_map::Entry},
    io,
    ops::Bound::{Excluded, Unbounded},
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::sync::Notify;
use uuid::Uuid;

/// Queued messages per connection, in addition to at most one in-flight write.
pub const BROADCAST_QUEUE_CAPACITY: usize = 32;

#[derive(Clone)]
pub struct Players {
    max: u32,
    registry: Arc<Mutex<Registry>>,
}

type Chunk = [i32; 2];
type DimChunk = (DimensionId, Chunk);

#[derive(Default, Debug)]
struct Registry {
    players: HashMap<Uuid, Slot>,
    online: u32,
    // Spatial indexes only contain visible, non-lagged Play sessions.
    entities: ChunkIndex<DimChunk, Uuid>,
    watchers: ChunkIndex<DimChunk, Uuid>,
    block_watchers: ChunkIndex<DimChunk, Uuid>,
    // Generic non-player world entities (item drops, mobs, projectiles, etc.).
    world_entities: HashMap<i32, TrackedEntity>,
    world_entities_by_chunk: ChunkIndex<DimChunk, i32>,
}

#[derive(Debug, Clone, Copy)]
struct KnownWorldEntity {
    chunk: Chunk,
    meta_rev: u64,
    move_rev: u64,
}

#[derive(Debug)]
struct Slot {
    signals: Arc<Signals>,
    online: bool,
    receiving: bool,
    chat_mode: i32,
    // A command chain is bound to one uninterrupted ready-Play lifetime.
    command_epoch: Arc<()>,
    lagged: bool,
    queue: VecDeque<Delivery>,
    dimension: DimensionId,
    visible: Option<Peer>,
    // Reconcile the latest state per peer, not a FIFO of outdated poses.
    dirty: BTreeSet<Uuid>,
    last_refreshed: Option<Uuid>,
    departed: BTreeSet<Uuid>,
    known: HashMap<Uuid, KnownPeer>,
    wire_entities: ChunkIndex<Chunk, Uuid>,
    // Coalesced per-chunk tracking for generic non-player world entities.
    dirty_world_entities: BTreeSet<i32>,
    last_world_entity_refreshed: Option<i32>,
    departed_world_entities: BTreeSet<i32>,
    known_world_entities: HashMap<i32, KnownWorldEntity>,
    wire_world_entities: ChunkIndex<Chunk, i32>,
    view: Option<(Chunk, i32)>,
    sent_chunks: HashSet<Chunk>,
}

#[derive(Debug, Clone, Copy)]
struct KnownPeer {
    id: i32,
    // Independent of Tab membership. This is the most recent pose handed to
    // the single writer, so unloads can remove entities at their wire location.
    pose: Option<EntityPose>,
}

impl Slot {
    fn enqueue(&mut self, delivery: Delivery) -> bool {
        if self.queue.len() == BROADCAST_QUEUE_CAPACITY {
            self.lagged = true;
            self.queue.clear();
            self.dirty.clear();
            self.departed.clear();
            self.dirty_world_entities.clear();
            self.departed_world_entities.clear();
            self.signals.lagged.notify_one();
            false
        } else {
            self.queue.push_back(delivery);
            self.signals.ready.notify_one();
            true
        }
    }

    fn discard_terrain(&mut self, chunks: &HashSet<Chunk>) {
        self.queue.retain_mut(|delivery| {
            if let Delivery::Terrain { chunk, ack, .. } = delivery
                && chunks.contains(chunk)
            {
                if let Some(body) = ack.take() {
                    *delivery = Delivery::Packet(body);
                    return true;
                }
                return false;
            }
            true
        });
    }

    fn tracks(&self, chunk: Chunk) -> bool {
        self.sent_chunks.contains(&chunk) && in_view(self.view, chunk)
    }

    /// Match vanilla `ChunkMap.TrackedEntity.updatePlayer`: a world entity is visible
    /// iff it is in the same dimension, its chunk is tracked, and horizontal distance
    /// is within `min(entity.tracking_range_blocks(), player_view_distance * 16)`.
    fn tracks_world_entity(&self, entity: &TrackedEntity) -> bool {
        if entity.dimension != self.dimension || !self.tracks(entity.chunk) {
            return false;
        }
        let (Some(peer), Some((_, view_radius))) = (&self.visible, self.view) else {
            return false;
        };
        let px = f64::from_bits(peer.pose.position[0]);
        let pz = f64::from_bits(peer.pose.position[2]);
        let dx = px - entity.position[0];
        let dz = pz - entity.position[2];
        let range = entity
            .tracking_range_blocks()
            .min(f64::from(view_radius.max(0) * 16));
        dx * dx + dz * dz <= range * range
    }

    fn remember(&mut self, uuid: Uuid, peer: KnownPeer) -> Option<KnownPeer> {
        let previous = self.known.insert(uuid, peer);
        let old_chunk = previous.and_then(|known| known.pose.map(pose_chunk));
        let new_chunk = peer.pose.map(pose_chunk);
        if old_chunk != new_chunk {
            if let Some(chunk) = old_chunk {
                self.wire_entities.remove(chunk, uuid);
            }
            if let Some(chunk) = new_chunk {
                self.wire_entities.insert(chunk, uuid);
            }
        }
        previous
    }

    fn forget(&mut self, uuid: Uuid) -> KnownPeer {
        let known = self.known.remove(&uuid).expect("known departure");
        if let Some(pose) = known.pose {
            self.wire_entities.remove(pose_chunk(pose), uuid);
        }
        known
    }

    fn remember_world_entity(&mut self, id: i32, state: KnownWorldEntity) {
        let previous = self.known_world_entities.insert(id, state);
        if previous.map(|p| p.chunk) != Some(state.chunk) {
            if let Some(prev) = previous {
                self.wire_world_entities.remove(prev.chunk, id);
            }
            self.wire_world_entities.insert(state.chunk, id);
        }
    }

    fn forget_world_entity(&mut self, id: i32) -> Option<KnownWorldEntity> {
        let known = self.known_world_entities.remove(&id)?;
        self.wire_world_entities.remove(known.chunk, id);
        Some(known)
    }

    fn untrack_wire_chunk(&mut self, chunk: Chunk, removed: &mut Vec<i32>) {
        for source in self.wire_entities.take(chunk) {
            let known = self.known.get_mut(&source).expect("wire entity is known");
            known.pose = None;
            removed.push(known.id);
            // A newer authoritative pose might be in a different loaded chunk.
            if !self.departed.contains(&source) {
                self.refresh(source);
            }
        }
        for id in self.wire_world_entities.take(chunk) {
            self.known_world_entities.remove(&id);
            removed.push(id);
            if !self.departed_world_entities.remove(&id) {
                // Entity may have moved into another loaded chunk before this unload.
                self.refresh_world_entity(id);
            }
        }
    }

    fn refresh(&mut self, uuid: Uuid) {
        if self.dirty.insert(uuid) {
            self.signals.ready.notify_one();
        }
    }

    fn refresh_world_entity(&mut self, id: i32) {
        if self.dirty_world_entities.insert(id) {
            self.signals.ready.notify_one();
        }
    }

    fn next_dirty(&mut self) -> Option<Uuid> {
        // Rotate by UUID so a frequently moving peer cannot starve others.
        let next = self
            .last_refreshed
            .and_then(|last| {
                self.dirty
                    .range((Excluded(last), Unbounded))
                    .next()
                    .copied()
            })
            .or_else(|| self.dirty.first().copied())?;
        self.dirty.remove(&next);
        self.last_refreshed = Some(next);
        Some(next)
    }

    fn next_dirty_world_entity(&mut self) -> Option<i32> {
        // Rotate by entity ID so noisy entities cannot starve others.
        let next = self
            .last_world_entity_refreshed
            .and_then(|last| {
                self.dirty_world_entities
                    .range((Excluded(last), Unbounded))
                    .next()
                    .copied()
            })
            .or_else(|| self.dirty_world_entities.first().copied())?;
        self.dirty_world_entities.remove(&next);
        self.last_world_entity_refreshed = Some(next);
        Some(next)
    }

    fn clear_world_entity_tracking(&mut self) {
        self.dirty_world_entities.clear();
        self.last_world_entity_refreshed = None;
        self.departed_world_entities.clear();
        self.known_world_entities.clear();
        self.wire_world_entities.0.clear();
    }
}

fn in_view(view: Option<(Chunk, i32)>, [cx, cz]: Chunk) -> bool {
    view.is_some_and(|([x, z], radius)| (cx - x).abs().max((cz - z).abs()) <= radius)
}

fn pose_chunk(pose: EntityPose) -> Chunk {
    chunk_at(
        f64::from_bits(pose.position[0]),
        f64::from_bits(pose.position[2]),
    )
}

impl Registry {
    fn enqueue_terrain(
        &mut self,
        uuid: Uuid,
        chunk: Chunk,
        updates: Arc<[Arc<[u8]>]>,
        ack: Option<Arc<[u8]>>,
    ) {
        if let Some(slot) = self.players.get_mut(&uuid)
            && !slot.lagged
            && !slot.enqueue(Delivery::Terrain {
                chunk,
                updates,
                ack,
            })
        {
            self.deactivate(uuid);
        }
    }

    fn withdraw(&mut self, source: Uuid) {
        for slot in self.players.values_mut() {
            slot.dirty.remove(&source);
            // Process departures before additions. Even with UUID churn the
            // known roster stays bounded by max_players.
            if slot.known.contains_key(&source) && slot.departed.insert(source) {
                slot.signals.ready.notify_one();
            }
        }
    }

    fn deactivate(&mut self, uuid: Uuid) {
        let slot = self.players.get_mut(&uuid).expect("owned slot");
        let dim = slot.dimension;
        if let Some(peer) = slot.visible.take() {
            slot.command_epoch = Arc::new(());
            self.entities.remove((dim, pose_chunk(peer.pose)), uuid);
            for &chunk in &slot.sent_chunks {
                if in_view(slot.view, chunk) {
                    self.watchers.remove((dim, chunk), uuid);
                }
            }
            slot.dirty_world_entities.clear();
            slot.departed_world_entities.clear();
            self.withdraw(uuid);
        }
    }

    fn move_entity(&mut self, uuid: Uuid, dim: DimensionId, from: Chunk, to: Chunk) {
        if from != to {
            self.entities.remove((dim, from), uuid);
            self.entities.insert((dim, to), uuid);
        }
        let affected = self.watchers.at((dim, from)).chain(
            (from != to)
                .then_some(to)
                .into_iter()
                .flat_map(|chunk| self.watchers.at((dim, chunk))),
        );
        for other in affected.filter(|&other| other != uuid) {
            self.players
                .get_mut(&other)
                .expect("indexed watcher")
                .refresh(uuid);
        }
    }

    /// Re-evaluate horizontal tracking-range membership for `uuid` after a player
    /// moves horizontally or changes view distance.
    fn reconcile_world_entities_for(&mut self, uuid: Uuid) {
        if self.world_entities.is_empty() {
            return;
        }
        let Registry {
            players,
            world_entities,
            world_entities_by_chunk,
            ..
        } = self;
        let Some(slot) = players.get_mut(&uuid) else {
            return;
        };
        if slot.lagged || slot.visible.is_none() || slot.view.is_none() {
            return;
        }
        let mut to_refresh = Vec::new();
        for &id in slot.known_world_entities.keys() {
            if !world_entities
                .get(&id)
                .is_some_and(|entity| slot.tracks_world_entity(entity))
            {
                to_refresh.push(id);
            }
        }
        if world_entities.len() <= slot.sent_chunks.len() {
            for (&id, entity) in world_entities.iter() {
                if !slot.known_world_entities.contains_key(&id) && slot.tracks_world_entity(entity)
                {
                    to_refresh.push(id);
                }
            }
        } else {
            let dim = slot.dimension;
            for &chunk in &slot.sent_chunks {
                if !in_view(slot.view, chunk) {
                    continue;
                }
                for id in world_entities_by_chunk.at((dim, chunk)) {
                    if !slot.known_world_entities.contains_key(&id)
                        && world_entities
                            .get(&id)
                            .is_some_and(|entity| slot.tracks_world_entity(entity))
                    {
                        to_refresh.push(id);
                    }
                }
            }
        }
        for id in to_refresh {
            slot.refresh_world_entity(id);
        }
    }

    fn apply_sync_op(&mut self, op: SyncOp) {
        match op {
            SyncOp::BroadcastGlobal(body) => {
                let mut lagged = Vec::new();
                for (&uuid, slot) in &mut self.players {
                    if !slot.receiving || slot.lagged {
                        continue;
                    }
                    if !slot.enqueue(Delivery::Packet(body.clone())) {
                        lagged.push(uuid);
                    }
                }
                for uuid in lagged {
                    self.deactivate(uuid);
                }
            }
            SyncOp::BroadcastSystemChat(body) => {
                let mut lagged = Vec::new();
                for (&uuid, slot) in &mut self.players {
                    if slot.chat_ready()
                        && slot.chat_mode != 2
                        && !slot.enqueue(Delivery::Chat {
                            body: body.clone(),
                            private: false,
                        })
                    {
                        lagged.push(uuid);
                    }
                }
                for uuid in lagged {
                    self.deactivate(uuid);
                }
            }
            SyncOp::PublishWorldUpdates {
                dimension,
                chunk,
                updates,
            } => {
                if updates.is_empty() {
                    return;
                }
                let viewers: Vec<_> = self.block_watchers.at((dimension, chunk)).collect();
                for viewer in viewers {
                    self.enqueue_terrain(viewer, chunk, updates.clone(), None);
                }
            }
            SyncOp::PublishLightChunk {
                dimension,
                chunk,
                light,
            } => {
                let viewers: Vec<_> = self.block_watchers.at((dimension, chunk)).collect();
                let updates: Arc<[Arc<[u8]>]> = Arc::from([light]);
                for viewer in viewers {
                    self.enqueue_terrain(viewer, chunk, updates.clone(), None);
                }
            }
            SyncOp::PublishBlocksFor {
                actor,
                dimension,
                chunk,
                updates,
                ack,
            } => {
                let viewers: Vec<_> = self.block_watchers.at((dimension, chunk)).collect();
                for viewer in viewers {
                    let ack = (viewer == actor).then(|| ack.clone());
                    self.enqueue_terrain(viewer, chunk, updates.clone(), ack);
                }
            }
            SyncOp::CorrectBlocksFor {
                player,
                corrections,
                ack,
            } => {
                for (chunk, body) in corrections {
                    self.enqueue_terrain(player, chunk, Arc::from([body]), None);
                }
                if let Some(slot) = self.players.get_mut(&player)
                    && !slot.lagged
                    && !slot.enqueue(Delivery::Packet(ack))
                {
                    self.deactivate(player);
                }
            }
            SyncOp::SpawnWorldEntity(entity) => {
                let id = entity.id;
                let key = (entity.dimension, entity.chunk);
                if let Some(prev) = self.world_entities.insert(id, *entity) {
                    self.world_entities_by_chunk
                        .remove((prev.dimension, prev.chunk), id);
                }
                self.world_entities_by_chunk.insert(key, id);
                let entity = self.world_entities.get(&id).expect("inserted entity");
                let viewers: Vec<Uuid> = self.watchers.at(key).collect();
                for viewer in viewers {
                    if let Some(slot) = self.players.get_mut(&viewer)
                        && !slot.lagged
                        && (slot.known_world_entities.contains_key(&id)
                            || slot.tracks_world_entity(entity))
                    {
                        slot.refresh_world_entity(id);
                    }
                }
            }
            SyncOp::PatchWorldEntity { id, patch } => {
                let Some(entity) = self.world_entities.get_mut(&id) else {
                    return;
                };
                if !entity.apply_patch(patch) {
                    return;
                }
                let key = (entity.dimension, entity.chunk);
                let viewers: Vec<Uuid> = self.watchers.at(key).collect();
                for viewer in viewers {
                    if let Some(slot) = self.players.get_mut(&viewer)
                        && !slot.lagged
                        && slot.known_world_entities.contains_key(&id)
                    {
                        slot.refresh_world_entity(id);
                    }
                }
            }
            SyncOp::MoveWorldEntity {
                id,
                position,
                yaw,
                pitch,
                on_ground,
                velocity,
            } => {
                let Some(entity) = self.world_entities.get_mut(&id) else {
                    return;
                };
                let dim = entity.dimension;
                let old_chunk = entity.chunk;
                let new_chunk = chunk_at(position[0], position[2]);
                entity.position = position;
                entity.yaw = yaw;
                entity.pitch = pitch;
                entity.on_ground = on_ground;
                entity.velocity = velocity;
                entity.chunk = new_chunk;
                entity.move_rev = entity.move_rev.wrapping_add(1);
                if old_chunk != new_chunk {
                    self.world_entities_by_chunk.remove((dim, old_chunk), id);
                    self.world_entities_by_chunk.insert((dim, new_chunk), id);
                }
                let entity = self.world_entities.get(&id).expect("moved entity");
                let viewers: Vec<Uuid> = self
                    .watchers
                    .at((dim, old_chunk))
                    .chain(
                        (old_chunk != new_chunk)
                            .then_some(new_chunk)
                            .into_iter()
                            .flat_map(|c| self.watchers.at((dim, c))),
                    )
                    .collect();
                for viewer in viewers {
                    if let Some(slot) = self.players.get_mut(&viewer)
                        && !slot.lagged
                        && (slot.known_world_entities.contains_key(&id)
                            || slot.tracks_world_entity(entity))
                    {
                        slot.refresh_world_entity(id);
                    }
                }
            }
            SyncOp::WorldEntityEvent { entity_id, packet } => {
                let Some(entity) = self.world_entities.get(&entity_id) else {
                    return;
                };
                let key = (entity.dimension, entity.chunk);
                let viewers: Vec<Uuid> = self.watchers.at(key).collect();
                for viewer in viewers {
                    if let Some(slot) = self.players.get_mut(&viewer)
                        && !slot.lagged
                        && slot.known_world_entities.contains_key(&entity_id)
                        && !slot.enqueue(Delivery::Packet(packet.clone()))
                    {
                        self.deactivate(viewer);
                    }
                }
            }
            SyncOp::RemoveWorldEntities(ids) => {
                for id in ids {
                    if let Some(entity) = self.world_entities.remove(&id) {
                        self.world_entities_by_chunk
                            .remove((entity.dimension, entity.chunk), id);
                    }
                    for slot in self.players.values_mut() {
                        slot.dirty_world_entities.remove(&id);
                        if slot.known_world_entities.contains_key(&id)
                            && slot.departed_world_entities.insert(id)
                        {
                            slot.signals.ready.notify_one();
                        }
                    }
                }
            }
            SyncOp::UpdatePlayerPose { uuid, pose } => {
                let Some((dim, from)) = self
                    .players
                    .get_mut(&uuid)
                    .filter(|slot| !slot.lagged)
                    .and_then(|slot| {
                        let dim = slot.dimension;
                        let peer = slot.visible.as_mut()?;
                        if peer.pose != pose {
                            Some((dim, std::mem::replace(&mut peer.pose, pose)))
                        } else {
                            None
                        }
                    })
                else {
                    return;
                };
                self.move_entity(uuid, dim, pose_chunk(from), pose_chunk(pose));
                if from.position[0] != pose.position[0] || from.position[2] != pose.position[2] {
                    self.reconcile_world_entities_for(uuid);
                }
            }
            SyncOp::UpdatePlayerGameMode { uuid, mode } => {
                if let Some(slot) = self.players.get_mut(&uuid)
                    && let Some(peer) = slot.visible.as_mut()
                {
                    peer.game_mode = mode;
                }
            }
            SyncOp::SendControl { uuid, control } => {
                if let Some(slot) = self.players.get_mut(&uuid)
                    && slot.receiving
                    && !slot.lagged
                    && !slot.enqueue(Delivery::Control(control))
                {
                    self.deactivate(uuid);
                }
            }
            SyncOp::SendPackets { uuid, packets } => {
                for body in packets {
                    let overflowed = if let Some(slot) = self.players.get_mut(&uuid) {
                        if !slot.receiving || slot.lagged {
                            break;
                        }
                        !slot.enqueue(Delivery::Packet(body))
                    } else {
                        break;
                    };
                    if overflowed {
                        self.deactivate(uuid);
                        break;
                    }
                }
            }
            SyncOp::BroadcastToViewersOf { uuid, packet } => {
                let key = match self
                    .players
                    .get(&uuid)
                    .filter(|slot| !slot.lagged)
                    .and_then(|slot| {
                        slot.visible
                            .as_ref()
                            .map(|peer| (slot.dimension, pose_chunk(peer.pose)))
                    }) {
                    Some(key) => key,
                    None => return,
                };
                let viewers: Vec<Uuid> = self
                    .watchers
                    .at(key)
                    .filter(|&viewer| viewer != uuid)
                    .collect();
                for viewer in viewers {
                    if let Some(slot) = self.players.get_mut(&viewer)
                        && !slot.lagged
                        && !slot.enqueue(Delivery::Packet(packet.clone()))
                    {
                        self.deactivate(viewer);
                    }
                }
            }
            SyncOp::BroadcastToChunk {
                dimension,
                chunk,
                packet,
            } => {
                let viewers: Vec<Uuid> = self.watchers.at((dimension, chunk)).collect();
                for viewer in viewers {
                    if let Some(slot) = self.players.get_mut(&viewer)
                        && !slot.lagged
                        && !slot.enqueue(Delivery::Packet(packet.clone()))
                    {
                        self.deactivate(viewer);
                    }
                }
            }
        }
    }
}

#[derive(Debug, Default)]
struct Signals {
    ready: Notify,
    lagged: Notify,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AdmissionError {
    Duplicate,
    Full,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct BroadcastReport {
    pub queued: usize,
    /// Recipients newly marked for disconnect. The network aborts their I/O.
    pub lagged: usize,
}

impl Players {
    pub fn new(max: u32) -> Self {
        Self {
            max,
            registry: Arc::default(),
        }
    }

    pub fn max_players(&self) -> u32 {
        self.max
    }

    /// Includes players who finished their first Play initialization and are
    /// now reconfiguring. Pending logins occupy slots but don't count as online.
    pub fn online_count(&self) -> u32 {
        lock(&self.registry).online
    }

    pub fn online_ids(&self) -> Vec<Uuid> {
        let mut ids: Vec<_> = lock(&self.registry)
            .players
            .iter()
            .filter_map(|(id, slot)| slot.online.then_some(*id))
            .collect();
        ids.sort_unstable();
        ids
    }

    pub(crate) fn reserve(&self, uuid: Uuid) -> Result<Reservation, AdmissionError> {
        let mut registry = lock(&self.registry);
        let full = registry.players.len() >= self.max as usize;
        match registry.players.entry(uuid) {
            Entry::Occupied(_) => Err(AdmissionError::Duplicate),
            Entry::Vacant(_) if full => Err(AdmissionError::Full),
            Entry::Vacant(entry) => {
                let signals = Arc::new(Signals::default());
                entry.insert(Slot {
                    signals: signals.clone(),
                    online: false,
                    receiving: false,
                    chat_mode: 0,
                    command_epoch: Arc::new(()),
                    lagged: false,
                    queue: VecDeque::new(),
                    dimension: DimensionId::Overworld,
                    visible: None,
                    dirty: BTreeSet::new(),
                    last_refreshed: None,
                    departed: BTreeSet::new(),
                    known: HashMap::new(),
                    wire_entities: ChunkIndex::default(),
                    dirty_world_entities: BTreeSet::new(),
                    last_world_entity_refreshed: None,
                    departed_world_entities: BTreeSet::new(),
                    known_world_entities: HashMap::new(),
                    wire_world_entities: ChunkIndex::default(),
                    view: None,
                    sent_chunks: HashSet::new(),
                });
                Ok(Reservation(Inbox {
                    uuid,
                    signals,
                    registry: self.registry.clone(),
                }))
            }
        }
    }

    /// Fan out a supported Play data packet without waiting for socket writes.
    /// Protocol control, handshake and connection-specific packets cannot be
    /// queued. Newly lagging recipients are disconnected; healthy ones proceed.
    pub fn broadcast(&self, packet: &Clientbound) -> io::Result<BroadcastReport> {
        // These fieldless packets have fixed encodings (at most 40 bytes).
        // Add new data packets only with a bounded encoder/input size.
        if !matches!(
            packet,
            Clientbound::TimeUpdate(_)
                | Clientbound::GameEvent(_)
                | Clientbound::WorldBorder(_)
                | Clientbound::DefaultSpawnPosition(_)
        ) {
            return Err(invalid("packet is not supported for Play broadcast"));
        }
        let body: Arc<[u8]> = packet.encode()?.into();
        let mut report = BroadcastReport::default();
        let mut registry = lock(&self.registry);
        let mut lagged = Vec::new();
        for (&uuid, slot) in &mut registry.players {
            if !slot.receiving || slot.lagged {
                continue;
            }
            if slot.enqueue(Delivery::Packet(body.clone())) {
                report.queued += 1;
            } else {
                lagged.push(uuid);
            }
        }
        report.lagged = lagged.len();
        for uuid in lagged {
            registry.deactivate(uuid);
        }
        Ok(report)
    }

    /// Apply a full tick's worth of pre-encoded outbound synchronization operations
    /// under a single `Players::registry` mutex acquisition.
    pub(crate) fn apply_sync_batch(&self, ops: Vec<SyncOp>) {
        if ops.is_empty() {
            return;
        }
        let mut registry = lock(&self.registry);
        for op in ops {
            registry.apply_sync_op(op);
        }
    }

    /// Enqueue a server-initiated control action for a ready Play player.
    pub(crate) fn send_control(&self, uuid: Uuid, control: PlayerControl) -> bool {
        let mut registry = lock(&self.registry);
        let Some(slot) = registry.players.get_mut(&uuid) else {
            return false;
        };
        if !slot.receiving || slot.lagged {
            return false;
        }
        if !slot.enqueue(Delivery::Control(control)) {
            registry.deactivate(uuid);
            return false;
        }
        true
    }

    /// Publish world block/light updates to all subscribers of `chunk` in Overworld.
    #[cfg(test)]
    pub(crate) fn publish_world_updates(&self, chunk: Chunk, updates: Arc<[Arc<[u8]>]>) {
        self.apply_sync_batch(vec![SyncOp::PublishWorldUpdates {
            dimension: DimensionId::Overworld,
            chunk,
            updates,
        }]);
    }

    /// Find an online ready player by exact username or unique case-insensitive match.
    pub(crate) fn find_player_by_name(&self, name: &str) -> Option<(Uuid, String)> {
        let registry = lock(&self.registry);
        let mut case_match: Option<(Uuid, String)> = None;
        let mut ambiguous = false;
        for (&uuid, slot) in &registry.players {
            let Some(peer) = &slot.visible else {
                continue;
            };
            if !slot.receiving || slot.lagged {
                continue;
            }
            if peer.name.as_ref() == name {
                return Some((uuid, peer.name.to_string()));
            }
            if peer.name.eq_ignore_ascii_case(name) {
                if case_match.is_some() {
                    ambiguous = true;
                } else {
                    case_match = Some((uuid, peer.name.to_string()));
                }
            }
        }
        (!ambiguous).then_some(case_match).flatten()
    }
}

fn lock(registry: &Mutex<Registry>) -> MutexGuard<'_, Registry> {
    registry.lock().expect("player registry poisoned")
}

/// The connection's unique ownership token. Drop releases both UUID and slot.
#[derive(Debug)]
pub(crate) struct Reservation(Inbox);

impl Reservation {
    pub(crate) fn inbox(&self) -> Inbox {
        self.0.clone()
    }

    pub(crate) fn enter_play(&self) {
        let mut registry = lock(&self.0.registry);
        if let Some(slot) = self.0.slot(&mut registry)
            && !slot.lagged
        {
            slot.receiving = true;
            if !std::mem::replace(&mut slot.online, true) {
                registry.online += 1;
            }
        }
    }

    pub(crate) fn show(&self, peer: Peer) {
        let mut registry = lock(&self.0.registry);
        let uuid = self.0.uuid;
        let Registry {
            players,
            watchers,
            entities,
            world_entities,
            world_entities_by_chunk,
            ..
        } = &mut *registry;
        let Some(slot) = self.0.slot_in(players) else {
            return;
        };
        if slot.lagged || slot.visible.is_some() {
            return;
        }
        let dim = slot.dimension;
        entities.insert((dim, pose_chunk(peer.pose)), uuid);
        slot.visible = Some(peer);
        let mut initial_world_entities = BTreeSet::new();
        for &chunk in &slot.sent_chunks {
            if in_view(slot.view, chunk) {
                watchers.insert((dim, chunk), uuid);
                for eid in world_entities_by_chunk.at((dim, chunk)) {
                    if world_entities
                        .get(&eid)
                        .is_some_and(|entity| slot.tracks_world_entity(entity))
                    {
                        initial_world_entities.insert(eid);
                    }
                }
            }
        }
        let mut peers = BTreeSet::new();
        for (&other, slot) in players.iter_mut() {
            if other != uuid && slot.visible.is_some() && !slot.lagged {
                peers.insert(other);
                slot.refresh(uuid);
            }
        }
        let slot = players.get_mut(&uuid).expect("owned slot");
        slot.dirty = peers;
        slot.dirty_world_entities.extend(initial_world_entities);
        slot.signals.ready.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn update_game_mode(&self, mode: crate::config::GameMode) {
        let mut registry = lock(&self.0.registry);
        if let Some(slot) = self.0.slot(&mut registry)
            && let Some(peer) = slot.visible.as_mut()
        {
            peer.game_mode = mode;
        }
    }

    #[cfg(test)]
    pub(crate) fn update_pose(&self, to: EntityPose) {
        let mut registry = lock(&self.0.registry);
        let Some((dim, from)) = self
            .0
            .slot(&mut registry)
            .filter(|slot| !slot.lagged)
            .and_then(|slot| {
                let dim = slot.dimension;
                let peer = slot.visible.as_mut()?;
                if peer.pose != to {
                    Some((dim, std::mem::replace(&mut peer.pose, to)))
                } else {
                    None
                }
            })
        else {
            return;
        };
        registry.move_entity(self.0.uuid, dim, pose_chunk(from), pose_chunk(to));
        if from.position[0] != to.position[0] || from.position[2] != to.position[2] {
            registry.reconcile_world_entities_for(self.0.uuid);
        }
    }

    pub(crate) fn set_view(&self, center: [i32; 2], radius: i32) {
        let mut registry = lock(&self.0.registry);
        let Registry {
            players,
            watchers,
            entities,
            world_entities,
            world_entities_by_chunk,
            ..
        } = &mut *registry;
        let Some(slot) = self.0.slot_in(players) else {
            return;
        };
        let uuid = self.0.uuid;
        let dim = slot.dimension;
        let view = Some((center, radius));
        if slot.view == view {
            return;
        }
        let previous = std::mem::replace(&mut slot.view, view);
        if slot.visible.is_none() {
            return;
        }
        let mut refresh = Vec::new();
        let mut refresh_world = Vec::new();
        for &chunk in &slot.sent_chunks {
            match (in_view(previous, chunk), in_view(view, chunk)) {
                (false, true) => {
                    watchers.insert((dim, chunk), uuid);
                    refresh.extend(entities.at((dim, chunk)).filter(|&other| other != uuid));
                    for eid in world_entities_by_chunk.at((dim, chunk)) {
                        if world_entities
                            .get(&eid)
                            .is_some_and(|entity| slot.tracks_world_entity(entity))
                        {
                            refresh_world.push(eid);
                        }
                    }
                }
                (true, false) => {
                    watchers.remove((dim, chunk), uuid);
                    // A coalesced pending move can make the authoritative and
                    // last written chunks differ. Reconcile the wire location.
                    refresh.extend(
                        slot.wire_entities
                            .at(chunk)
                            .filter(|other| !slot.departed.contains(other)),
                    );
                    refresh_world.extend(
                        slot.wire_world_entities
                            .at(chunk)
                            .filter(|id| !slot.departed_world_entities.contains(id)),
                    );
                }
                _ => {}
            }
        }
        for other in refresh {
            slot.refresh(other);
        }
        for eid in refresh_world {
            slot.refresh_world_entity(eid);
        }
        if previous.map(|(_, r)| r) != Some(radius) {
            registry.reconcile_world_entities_for(uuid);
        }
    }

    /// Reset chunk subscriptions, block watchers, and client-side entity tracking
    /// when sending a `Respawn` packet (which causes the client to drop all loaded
    /// chunks and world entities while preserving the Tab roster).
    pub(crate) fn reset_for_respawn(&self, center: [i32; 2], radius: i32) {
        let mut registry = lock(&self.0.registry);
        let Registry {
            players,
            watchers,
            block_watchers,
            ..
        } = &mut *registry;
        let Some(slot) = self.0.slot_in(players) else {
            return;
        };
        let uuid = self.0.uuid;
        let dim = slot.dimension;
        let old_chunks = std::mem::take(&mut slot.sent_chunks);
        for &chunk in &old_chunks {
            watchers.remove((dim, chunk), uuid);
            block_watchers.remove((dim, chunk), uuid);
        }
        slot.discard_terrain(&old_chunks);
        slot.wire_entities.0.clear();
        for known in slot.known.values_mut() {
            known.pose = None;
        }
        slot.dirty.clear();
        slot.clear_world_entity_tracking();
        slot.view = Some((center, radius));
    }

    pub(crate) fn chunk_sent(&self, chunk: Chunk) {
        let mut registry = lock(&self.0.registry);
        let Registry {
            players,
            watchers,
            entities,
            world_entities,
            world_entities_by_chunk,
            ..
        } = &mut *registry;
        if let Some(slot) = self.0.slot_in(players)
            && slot.view.is_some()
            && slot.sent_chunks.insert(chunk)
            && slot.visible.is_some()
            && in_view(slot.view, chunk)
        {
            let uuid = self.0.uuid;
            let dim = slot.dimension;
            watchers.insert((dim, chunk), uuid);
            for other in entities.at((dim, chunk)).filter(|&other| other != uuid) {
                slot.refresh(other);
            }
            for eid in world_entities_by_chunk.at((dim, chunk)) {
                if world_entities
                    .get(&eid)
                    .is_some_and(|entity| slot.tracks_world_entity(entity))
                {
                    slot.refresh_world_entity(eid);
                }
            }
        }
    }

    /// Called under the shared world edit lock, after the chunk write. Even
    /// before teleport confirmation terrain needs updates; entity visibility
    /// is activated separately by `show`.
    pub(crate) fn watch_blocks(&self, chunk: Chunk, catchup: Arc<[Arc<[u8]>]>) {
        let mut registry = lock(&self.0.registry);
        let uuid = self.0.uuid;
        let dim = self
            .0
            .slot(&mut registry)
            .map_or(DimensionId::Overworld, |slot| slot.dimension);
        registry.block_watchers.insert((dim, chunk), uuid);
        if !catchup.is_empty() {
            registry.enqueue_terrain(uuid, chunk, catchup, None);
        }
    }

    /// The world lock orders edits, snapshot reconciliation and queued updates.
    #[cfg(test)]
    pub(crate) fn publish_blocks(&self, chunk: Chunk, updates: Arc<[Arc<[u8]>]>, ack: Arc<[u8]>) {
        let mut registry = lock(&self.0.registry);
        let dim = self
            .0
            .slot(&mut registry)
            .map_or(DimensionId::Overworld, |slot| slot.dimension);
        let viewers: Vec<_> = registry.block_watchers.at((dim, chunk)).collect();
        for viewer in viewers {
            let ack = (viewer == self.0.uuid).then(|| ack.clone());
            registry.enqueue_terrain(viewer, chunk, updates.clone(), ack);
        }
    }

    pub(crate) fn retire_blocks(&self, chunks: &HashSet<Chunk>) {
        if chunks.is_empty() {
            return;
        }
        let mut registry = lock(&self.0.registry);
        let dim = self
            .0
            .slot(&mut registry)
            .map_or(DimensionId::Overworld, |slot| slot.dimension);
        for &chunk in chunks {
            registry.block_watchers.remove((dim, chunk), self.0.uuid);
        }
        if let Some(slot) = self.0.slot(&mut registry) {
            slot.discard_terrain(chunks);
        }
    }

    pub(crate) fn before_unload(&self, chunks: &HashSet<Chunk>) -> Vec<Clientbound> {
        let mut registry = lock(&self.0.registry);
        let Registry {
            players, watchers, ..
        } = &mut *registry;
        let Some(slot) = self.0.slot_in(players) else {
            return Vec::new();
        };
        let dim = slot.dimension;
        let mut removed = Vec::new();
        for &chunk in chunks {
            if slot.sent_chunks.remove(&chunk)
                && slot.visible.is_some()
                && in_view(slot.view, chunk)
            {
                watchers.remove((dim, chunk), self.0.uuid);
            }
            slot.untrack_wire_chunk(chunk, &mut removed);
        }
        removed
            .chunks(256)
            .map(|batch| RemoveEntities(batch.to_vec()).into())
            .collect()
    }

    pub(crate) fn pause(&self) -> Vec<Clientbound> {
        let mut registry = lock(&self.0.registry);
        registry.deactivate(self.0.uuid);
        let slot = registry.players.get_mut(&self.0.uuid).expect("owned slot");
        let dim = slot.dimension;
        slot.receiving = false;
        slot.queue.clear();
        slot.dirty.clear();
        slot.departed.clear();
        slot.clear_world_entity_tracking();
        slot.view = None;
        let chunks = std::mem::take(&mut slot.sent_chunks);
        slot.wire_entities.0.clear();
        let known = std::mem::take(&mut slot.known);
        for chunk in chunks {
            registry.block_watchers.remove((dim, chunk), self.0.uuid);
        }
        drop(registry);
        // Fixed-size chunks bound the wire size even with a large max_players.
        let mut known = known.into_iter().peekable();
        let mut replies = Vec::new();
        while known.peek().is_some() {
            let mut ids = Vec::new();
            let mut uuids = Vec::new();
            for (uuid, peer) in known.by_ref().take(256) {
                uuids.push(uuid);
                if peer.pose.is_some() {
                    ids.push(peer.id);
                }
            }
            if !ids.is_empty() {
                replies.push(RemoveEntities(ids).into());
            }
            replies.push(RemovePlayerInfo(uuids).into());
        }
        replies
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut registry = lock(&self.0.registry);
        registry.deactivate(self.0.uuid);
        let slot = registry.players.remove(&self.0.uuid).expect("owned slot");
        for chunk in slot.sent_chunks {
            registry
                .block_watchers
                .remove((slot.dimension, chunk), self.0.uuid);
        }
        if slot.online {
            registry.online -= 1;
        }
    }
}

/// A receive handle, not an owner. Only the connection task may poll it.
#[derive(Clone, Debug)]
pub(crate) struct Inbox {
    uuid: Uuid,
    signals: Arc<Signals>,
    registry: Arc<Mutex<Registry>>,
}

impl Inbox {
    fn slot<'a>(&self, registry: &'a mut Registry) -> Option<&'a mut Slot> {
        self.slot_in(&mut registry.players)
    }

    fn slot_in<'a>(&self, players: &'a mut HashMap<Uuid, Slot>) -> Option<&'a mut Slot> {
        players
            .get_mut(&self.uuid)
            .filter(|slot| Arc::ptr_eq(&self.signals, &slot.signals))
    }

    fn pop(&self) -> Option<Delivery> {
        let mut registry = lock(&self.registry);
        let slot = self.slot(&mut registry)?;
        if let Some(delivery) = slot.queue.pop_front() {
            return Some(delivery);
        }
        if slot.lagged || slot.visible.is_none() {
            return None;
        }
        if let Some(uuid) = slot.departed.pop_first() {
            let known = slot.forget(uuid);
            return Some(Delivery::Remove {
                uuid,
                id: known.pose.map(|_| known.id),
            });
        }
        if !slot.departed_world_entities.is_empty() {
            let mut ids = Vec::new();
            while ids.len() < 256
                && let Some(id) = slot.departed_world_entities.pop_first()
            {
                if slot.forget_world_entity(id).is_some() {
                    ids.push(id);
                }
            }
            if !ids.is_empty() {
                return Some(Delivery::RemoveWorldEntities(ids));
            }
        }
        loop {
            let slot = registry.players.get_mut(&self.uuid).expect("owned slot");
            let Some(uuid) = slot.next_dirty() else {
                break;
            };
            let Some((source_dim, peer)) = registry
                .players
                .get(&uuid)
                .filter(|source| !source.lagged)
                .and_then(|source| source.visible.clone().map(|p| (source.dimension, p)))
            else {
                continue;
            };
            let slot = registry.players.get_mut(&self.uuid).expect("owned slot");
            let pose = (source_dim == slot.dimension && slot.tracks(pose_chunk(peer.pose)))
                .then_some(peer.pose);
            let Some(previous) = slot.remember(uuid, KnownPeer { id: peer.id, pose }) else {
                return Some(Delivery::Add {
                    peer,
                    spawn: pose.is_some(),
                });
            };
            match (previous.pose, pose) {
                (None, Some(pose)) => {
                    return Some(Delivery::Spawn(SpawnPlayer {
                        id: peer.id,
                        uuid,
                        pose,
                    }));
                }
                (Some(_), None) => return Some(Delivery::Despawn(peer.id)),
                (Some(from), Some(to)) if from != to => {
                    return Some(Delivery::Move {
                        id: peer.id,
                        from,
                        to,
                    });
                }
                _ => {}
            }
        }
        loop {
            let slot = registry.players.get_mut(&self.uuid).expect("owned slot");
            let id = slot.next_dirty_world_entity()?;
            let Some(entity) = registry.world_entities.get(&id).cloned() else {
                let slot = registry.players.get_mut(&self.uuid).expect("owned slot");
                if slot.forget_world_entity(id).is_some() {
                    return Some(Delivery::Despawn(id));
                }
                continue;
            };
            let slot = registry.players.get_mut(&self.uuid).expect("owned slot");
            let in_aoi = slot.tracks_world_entity(&entity);
            match (slot.known_world_entities.get(&id).copied(), in_aoi) {
                (None, false) => continue,
                (None, true) => {
                    slot.remember_world_entity(
                        id,
                        KnownWorldEntity {
                            chunk: entity.chunk,
                            meta_rev: entity.meta_rev,
                            move_rev: entity.move_rev,
                        },
                    );
                    return Some(Delivery::SpawnWorldEntity(Box::new(entity)));
                }
                (Some(_), false) => {
                    slot.forget_world_entity(id);
                    return Some(Delivery::Despawn(id));
                }
                (Some(prev), true) => {
                    let meta_changed = prev.meta_rev != entity.meta_rev;
                    let move_changed = prev.move_rev != entity.move_rev;
                    slot.remember_world_entity(
                        id,
                        KnownWorldEntity {
                            chunk: entity.chunk,
                            meta_rev: entity.meta_rev,
                            move_rev: entity.move_rev,
                        },
                    );
                    if meta_changed || move_changed {
                        return Some(Delivery::UpdateWorldEntity {
                            entity: Box::new(entity),
                            meta_changed,
                            move_changed,
                        });
                    }
                }
            }
        }
    }

    pub(crate) async fn next(&self) -> Delivery {
        loop {
            if let Some(body) = self.pop() {
                return body;
            }
            self.signals.ready.notified().await;
        }
    }

    pub(crate) async fn cancelled(&self) {
        let already_lagged = self
            .slot(&mut lock(&self.registry))
            .is_some_and(|slot| slot.lagged);
        if !already_lagged {
            // notify_one retains a permit if overflow raced this check.
            self.signals.lagged.notified().await;
        }
    }
}
