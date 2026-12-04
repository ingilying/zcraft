//! ECS Resources for the voxel world, entity indexes, container viewers, and IO queues.
use super::io::{GameInput, GameOutput};
use crate::{
    protocol::{
        Clientbound,
        packets::{
            play::{LevelEvent, SoundEffect, SoundSource},
            play_blocks::{BlockAction, ContainerSetData},
        },
    },
    world::{BlockPos, World as VoxelTerrain, chunk_at},
};
use bevy_ecs::prelude::{Entity, Resource};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

pub const MAX_ITEM_DROPS: usize = 512;

/// Shared voxel terrain, chunk store, lighting, clock/weather, and persistence service.
#[derive(Resource, Clone)]
pub struct VoxelWorld(pub Arc<VoxelTerrain>);

#[derive(Debug)]
struct EntityIdState {
    next: i32,
    active: HashSet<i32>,
}

/// Thread-safe protocol entity ID allocator (`1..=i32::MAX`) that wraps safely
/// around `i32::MAX` while skipping any currently active entity IDs.
#[derive(Debug)]
pub struct EntityIdAllocator {
    state: Mutex<EntityIdState>,
}

impl Default for EntityIdAllocator {
    fn default() -> Self {
        Self::new(1)
    }
}

impl EntityIdAllocator {
    pub fn new(start: i32) -> Self {
        Self {
            state: Mutex::new(EntityIdState {
                next: start.max(1),
                active: HashSet::new(),
            }),
        }
    }

    pub fn allocate(&self) -> Option<i32> {
        let mut state = self.state.lock().expect("entity id allocator poisoned");
        if state.active.len() >= i32::MAX as usize {
            return None;
        }
        loop {
            let id = state.next;
            state.next = if id == i32::MAX { 1 } else { id + 1 };
            if state.active.insert(id) {
                return Some(id);
            }
        }
    }

    pub fn release(&self, id: i32) {
        if let Ok(mut state) = self.state.lock() {
            state.active.remove(&id);
        }
    }

    /// Allocate a protocol entity ID wrapped in an RAII lease that releases the
    /// ID back to the allocator when dropped.
    pub fn allocate_lease(self: &Arc<Self>) -> Option<EntityIdLease> {
        let id = self.allocate()?;
        Some(EntityIdLease {
            id,
            allocator: Arc::clone(self),
        })
    }
}

/// Exclusive RAII ownership token for a player's allocated protocol entity ID.
/// Survives Play → Configuration → Play reconfiguration without releasing or
/// colliding, and automatically releases on connection teardown or failure.
#[derive(Debug)]
pub struct EntityIdLease {
    id: i32,
    allocator: Arc<EntityIdAllocator>,
}

impl EntityIdLease {
    pub fn id(&self) -> i32 {
        self.id
    }
}

impl Drop for EntityIdLease {
    fn drop(&mut self) {
        self.allocator.release(self.id);
    }
}

/// Fast player entity lookup indexes + wrapping protocol entity ID allocator.
#[derive(Resource)]
pub struct EntityRegistry {
    pub players: HashMap<Uuid, Entity>,
    pub by_net_id: HashMap<i32, Entity>,
    pub entity_ids: Arc<EntityIdAllocator>,
}

impl EntityRegistry {
    pub fn new(entity_ids: Arc<EntityIdAllocator>) -> Self {
        Self {
            players: HashMap::new(),
            by_net_id: HashMap::new(),
            entity_ids,
        }
    }

    pub fn allocate_entity_id(&self) -> Option<i32> {
        self.entity_ids.allocate()
    }

    pub fn release_entity_id(&self, id: i32) {
        self.entity_ids.release(id);
    }
}

/// Tracks which players currently have each block-entity container (chest / furnace) open.
#[derive(Resource, Default)]
pub struct ChestViewers(pub HashMap<BlockPos, HashSet<Uuid>>);

/// Tracks which chunks currently have active player watchers for lazy entity
/// loading and unloading (`entities/r.<rx>.<rz>.mca`).
#[derive(Resource, Default)]
pub struct LoadedEntityChunks {
    watchers: HashMap<[i32; 2], HashSet<Uuid>>,
    loaded: HashSet<[i32; 2]>,
}

impl LoadedEntityChunks {
    /// Record that `uuid` is tracking `chunk`. Returns `true` if the chunk
    /// just transitioned from inactive (`0`) to active (`1` watcher).
    pub fn track(&mut self, chunk: [i32; 2], uuid: Uuid) -> bool {
        let entry = self.watchers.entry(chunk).or_default();
        let was_empty = entry.is_empty();
        entry.insert(uuid);
        was_empty
    }

    /// Record that `uuid` stopped tracking `chunk`. Returns `true` if the chunk
    /// just transitioned from active to inactive (`0` watchers).
    pub fn untrack(&mut self, chunk: [i32; 2], uuid: Uuid) -> bool {
        if let Some(entry) = self.watchers.get_mut(&chunk) {
            entry.remove(&uuid);
            if entry.is_empty() {
                self.watchers.remove(&chunk);
                self.loaded.remove(&chunk);
                return true;
            }
        }
        false
    }

    /// Remove `uuid` from all tracked chunks (e.g. on player disconnect),
    /// returning every chunk that transitioned to `0` watchers.
    pub fn remove_player(&mut self, uuid: Uuid) -> Vec<[i32; 2]> {
        let mut unloaded = Vec::new();
        self.watchers.retain(|&chunk, set| {
            set.remove(&uuid);
            if set.is_empty() {
                self.loaded.remove(&chunk);
                unloaded.push(chunk);
                false
            } else {
                true
            }
        });
        unloaded
    }

    pub fn is_active(&self, chunk: [i32; 2]) -> bool {
        self.watchers.contains_key(&chunk)
    }

    /// Mark an active chunk's disk entities as loaded. Returns `false` if the
    /// chunk is no longer active or was already marked loaded.
    pub fn mark_loaded(&mut self, chunk: [i32; 2]) -> bool {
        if !self.is_active(chunk) {
            return false;
        }
        self.loaded.insert(chunk)
    }

    pub fn active_chunks(&self) -> Vec<[i32; 2]> {
        self.watchers.keys().copied().collect()
    }
}

impl ChestViewers {
    pub fn open(&mut self, pos: BlockPos, uuid: Uuid) -> usize {
        let entry = self.0.entry(pos).or_default();
        entry.insert(uuid);
        entry.len()
    }

    pub fn close(&mut self, pos: BlockPos, uuid: Uuid) -> usize {
        if let Some(entry) = self.0.get_mut(&pos) {
            entry.remove(&uuid);
            let count = entry.len();
            if count == 0 {
                self.0.remove(&pos);
            }
            count
        } else {
            0
        }
    }

    pub fn remove_player(&mut self, uuid: Uuid) -> Vec<(BlockPos, usize)> {
        let mut changed = Vec::new();
        self.0.retain(|&pos, set| {
            if set.remove(&uuid) {
                changed.push((pos, set.len()));
            }
            !set.is_empty()
        });
        changed
    }

    pub fn others(&self, pos: BlockPos, exclude: Uuid) -> Vec<Uuid> {
        self.0
            .get(&pos)
            .map(|set| set.iter().copied().filter(|&id| id != exclude).collect())
            .unwrap_or_default()
    }
}

/// Authoritative discrete 20 TPS game-loop tick counter.
/// All gameplay durations (mining, eating, hurt invulnerability) derive from
/// this monotonic counter rather than wall-clock instants.
#[derive(Resource, Debug, Default, Clone, Copy)]
pub struct TickClock {
    pub tick: u64,
}

/// Inbound actions queued for the current ECS step.
#[derive(Resource, Default)]
pub struct InputQueue(pub Vec<GameInput>);

/// Outbound domain sync events emitted during the current ECS step.
#[derive(Resource, Default)]
pub struct OutputQueue(pub Vec<GameOutput>);

impl OutputQueue {
    pub fn push(&mut self, output: GameOutput) {
        self.0.push(output);
    }

    pub fn send_to(&mut self, uuid: Uuid, packet: impl Into<Clientbound>) {
        self.push(GameOutput::SendPacket {
            uuid,
            packet: Box::new(packet.into()),
        });
    }

    pub fn broadcast_viewers(
        &mut self,
        uuid: Uuid,
        include_self: bool,
        packet: impl Into<Clientbound>,
    ) {
        self.push(GameOutput::BroadcastToViewers {
            uuid,
            include_self,
            packet: Box::new(packet.into()),
        });
    }

    pub fn broadcast_chunk(&mut self, chunk: [i32; 2], packet: impl Into<Clientbound>) {
        self.push(GameOutput::BroadcastToChunk {
            chunk,
            packet: Box::new(packet.into()),
        });
    }

    pub fn broadcast_global(&mut self, packet: impl Into<Clientbound>) {
        self.push(GameOutput::BroadcastGlobal(Box::new(packet.into())));
    }

    pub fn broadcast_chat(&mut self, message: impl Into<String>) {
        self.push(GameOutput::BroadcastSystemChat(message.into()));
    }

    pub fn play_sound(
        &mut self,
        sound_id: &'static str,
        source: SoundSource,
        position: [f64; 3],
        volume: f32,
        pitch: f32,
    ) {
        self.broadcast_chunk(
            chunk_at(position[0], position[2]),
            SoundEffect::new(
                sound_id,
                source,
                position,
                volume,
                pitch,
                rand::random::<i64>(),
            ),
        );
    }

    pub fn level_event(&mut self, pos: BlockPos, event_id: i32, data: i32) {
        self.broadcast_chunk(
            pos.chunk(),
            LevelEvent {
                event_id,
                pos,
                data,
                global: false,
            },
        );
    }

    pub fn block_ack(&mut self, player: Uuid, sequence: i32) {
        self.push(GameOutput::BlockCorrected {
            player,
            corrections: Vec::new(),
            sequence,
        });
    }

    pub fn chest_lid(&mut self, pos: BlockPos, viewer_count: usize) {
        if let Some(chest_block_id) = crate::game::registry()
            .block_by_name("chest")
            .map(|(id, _)| id as i32)
        {
            self.broadcast_chunk(
                pos.chunk(),
                BlockAction {
                    pos,
                    action_id: 1,
                    action_param: viewer_count.min(255) as u8,
                    block_id: chest_block_id,
                },
            );
        }
    }

    pub fn send_furnace_props(&mut self, uuid: Uuid, window_id: u8, props: [i16; 4]) {
        for (property, value) in props.into_iter().enumerate() {
            self.send_to(
                uuid,
                ContainerSetData {
                    window_id,
                    property: property as i16,
                    value,
                },
            );
        }
    }

    pub fn drain(&mut self) -> Vec<GameOutput> {
        std::mem::take(&mut self.0)
    }
}

/// Players whose authoritative inventory changed during the current ECS step
/// and should receive a single coalesced `PlayerInventorySynced` at the end
/// of the tick (`GamePhase::SyncOutputs`).
#[derive(Resource, Default)]
pub struct DirtyInventories {
    order: Vec<Uuid>,
    set: HashSet<Uuid>,
}

impl DirtyInventories {
    pub fn mark(&mut self, uuid: Uuid) {
        if self.set.insert(uuid) {
            self.order.push(uuid);
        }
    }

    pub fn clear(&mut self, uuid: Uuid) {
        if self.set.remove(&uuid) {
            self.order.retain(|&id| id != uuid);
        }
    }

    pub fn drain(&mut self) -> Vec<Uuid> {
        self.set.clear();
        std::mem::take(&mut self.order)
    }
}
