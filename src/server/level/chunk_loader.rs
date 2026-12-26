//! Paper/Moonrise-inspired per-player chunk loading and rate-limited batch sender
//! (`RegionizedPlayerChunkLoader` + `PlayerChunkSender`).
//!
//! Decouples chunk generation, neighbor-ready gating, and packet serialization from the
//! 20 TPS tick loop:
//! - Never blocks the tick thread waiting for disk I/O, worldgen, lighting, or packet encoding.
//! - Emits `PLAY_CB_FORGET_LEVEL_CHUNK` *before* `PLAY_CB_SET_CHUNK_CACHE_CENTER` (matching
//!   Paper so the client does not drop out-of-range unload packets).
//! - Gates sending each chunk on `chunks.are_neighbours_loaded_sync(pos, 1)` so border block/sky
//!   light is stable on first send instead of triggering repeated cache invalidations.
//! - Honors `PLAY_SB_CHUNK_BATCH_RECEIVED` (`desired_chunks_per_tick`) and bounded unacknowledged
//!   batch windows (`PlayerChunkSender`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};

use crate::core::ChunkPos;
use crate::entity::EntityId;
use crate::protocol::packets::{
    encode_chunk_batch_finished, encode_forget_level_chunk, encode_set_chunk_cache_center, ids,
};
use crate::world::ChunkManager;

use super::OutboundPacket;
use super::net::PacketBroadcaster;

/// Minimum chunks per tick accepted from client `ChunkBatchReceived` (vanilla `0.01F`).
pub const MIN_CHUNKS_PER_TICK: f32 = 0.01;

/// Maximum chunks per tick accepted from client `ChunkBatchReceived` (vanilla `64.0F`).
pub const MAX_CHUNKS_PER_TICK: f32 = 64.0;

/// Initial chunks-per-tick quota before the first client ack (vanilla `9.0F`).
const START_CHUNKS_PER_TICK: f32 = 9.0;

/// Maximum concurrent unacknowledged chunk batches after client ack (vanilla `10`).
const MAX_UNACKNOWLEDGED_BATCHES_ACKED: u32 = 10;

/// Maximum newly-scheduled chunk loads/generations per player per tick (rate limiter).
const MAX_CHUNK_LOADS_PER_PLAYER_PER_TICK: usize = 32;

/// Maximum total newly-scheduled chunk loads/generations per dimension per tick.
const MAX_CHUNK_LOADS_PER_DIM_PER_TICK: usize = 64;

/// Distance-ordered micro-batch size for progressive background generation delivery so nearest
/// chunks enter `ChunkManager` and reach clients without waiting for outer rings.
const CHUNK_LOAD_MICRO_BATCH_SIZE: usize = 16;

/// Fallback tick timeout before relaxing the unacknowledged batch gate for minimal headless
/// test clients that never emit `PLAY_SB_CHUNK_BATCH_RECEIVED`.
const UNACKED_FALLBACK_TICKS: u32 = 40;

#[derive(Debug)]
struct PlayerChunkLoaderState {
    last_center: Option<ChunkPos>,
    last_view_distance: i32,
    sent_chunks: HashSet<ChunkPos>,
    pending_send: Vec<ChunkPos>,
    pending_load: VecDeque<ChunkPos>,
    desired_chunks_per_tick: f32,
    batch_quota: f32,
    unacknowledged_batches: u32,
    max_unacknowledged_batches: u32,
    received_client_ack: bool,
    ticks_since_last_send: u32,
    send_in_flight: Arc<AtomicBool>,
}

impl PlayerChunkLoaderState {
    fn new(center: ChunkPos, view_distance: i32, already_sent: HashSet<ChunkPos>) -> Self {
        let mut state = Self {
            last_center: Some(center),
            last_view_distance: view_distance,
            sent_chunks: already_sent,
            pending_send: Vec::new(),
            pending_load: VecDeque::new(),
            desired_chunks_per_tick: START_CHUNKS_PER_TICK,
            batch_quota: 0.0,
            unacknowledged_batches: 0,
            max_unacknowledged_batches: 1,
            received_client_ack: false,
            ticks_since_last_send: 0,
            send_in_flight: Arc::new(AtomicBool::new(false)),
        };
        state.rebuild_queues(center, view_distance);
        state
    }

    fn rebuild_queues(&mut self, center: ChunkPos, view_distance: i32) {
        let send_radius = view_distance.max(0);
        // Load one extra ring beyond `send_radius` so every sendable chunk has all 3×3
        // neighbors loaded before lighting and packet encoding.
        let load_radius = send_radius + 1;

        let mut send_list = Vec::new();
        let mut load_list = Vec::new();

        for dz in -load_radius..=load_radius {
            for dx in -load_radius..=load_radius {
                let pos = ChunkPos::new(center.x + dx, center.z + dz);
                let dist_sq = i64::from(dx) * i64::from(dx) + i64::from(dz) * i64::from(dz);
                load_list.push((dist_sq, pos));
                if dx.abs() <= send_radius
                    && dz.abs() <= send_radius
                    && !self.sent_chunks.contains(&pos)
                {
                    send_list.push((dist_sq, pos));
                }
            }
        }

        send_list.sort_by_key(|(d, p)| (*d, p.x, p.z));
        load_list.sort_by_key(|(d, p)| (*d, p.x, p.z));

        self.pending_send = send_list.into_iter().map(|(_, p)| p).collect();
        self.pending_load = load_list.into_iter().map(|(_, p)| p).collect();
    }
}

/// Per-dimension manager of all online players' chunk loading and streaming state machines.
#[derive(Debug, Default)]
pub struct PlayerChunkLoaderManager {
    players: HashMap<EntityId, PlayerChunkLoaderState>,
    /// Shared snapshot of `(center, load_radius)` windows for all online players so background
    /// micro-batch streams can skip chunks that became stale (e.g. during fast Elytra flight).
    active_windows: Arc<StdRwLock<Vec<(ChunkPos, i32)>>>,
}

impl PlayerChunkLoaderManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn refresh_active_windows(&self) {
        let mut windows = self
            .active_windows
            .write()
            .expect("active_windows lock poisoned");
        windows.clear();
        for state in self.players.values() {
            if let Some(center) = state.last_center {
                windows.push((center, state.last_view_distance.max(0) + 1));
            }
        }
    }

    /// Registers a player entering this dimension, recording any chunks already sent during
    /// login/respawn handshake and queueing remaining view/margin chunks for async loading.
    pub fn add_player(
        &mut self,
        entity_id: EntityId,
        center: ChunkPos,
        view_distance: i32,
        already_sent: HashSet<ChunkPos>,
    ) {
        self.players.insert(
            entity_id,
            PlayerChunkLoaderState::new(center, view_distance.clamp(0, 32), already_sent),
        );
        self.refresh_active_windows();
    }

    /// Removes a player leaving this dimension or disconnecting.
    pub fn remove_player(&mut self, entity_id: EntityId) {
        self.players.remove(&entity_id);
        self.refresh_active_windows();
    }

    /// Updates a player's chunk center and/or view distance.
    ///
    /// Emits `PLAY_CB_FORGET_LEVEL_CHUNK` for out-of-view chunks *before* sending
    /// `PLAY_CB_SET_CHUNK_CACHE_CENTER`, matching Paper's `RegionizedPlayerChunkLoader`.
    pub fn update_player(
        &mut self,
        entity_id: EntityId,
        new_center: ChunkPos,
        new_view_distance: i32,
        net: &PacketBroadcaster,
    ) {
        let new_vd = new_view_distance.clamp(0, 32);
        let Some(state) = self.players.get_mut(&entity_id) else {
            self.add_player(entity_id, new_center, new_vd, HashSet::new());
            if let Some(tx) = net.get(entity_id) {
                let _ = tx.send(OutboundPacket::new(
                    ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
                    encode_set_chunk_cache_center(new_center.x, new_center.z),
                ));
            }
            return;
        };

        let center_changed = state.last_center != Some(new_center);
        let vd_changed = state.last_view_distance != new_vd;
        if !center_changed && !vd_changed {
            return;
        }

        // 1. Unload chunks outside the new view first (before moving the client's cache center).
        let mut to_unload: Vec<ChunkPos> = state
            .sent_chunks
            .iter()
            .copied()
            .filter(|pos| {
                (pos.x - new_center.x).abs() > new_vd || (pos.z - new_center.z).abs() > new_vd
            })
            .collect();
        to_unload.sort_by_key(|p| (p.x, p.z));
        if let Some(tx) = net.get(entity_id) {
            for pos in &to_unload {
                state.sent_chunks.remove(pos);
                let _ = tx.send(OutboundPacket::new(
                    ids::PLAY_CB_FORGET_LEVEL_CHUNK,
                    encode_forget_level_chunk(*pos),
                ));
            }
            // 2. Update chunk cache center last so the client processes all unload packets above.
            if center_changed {
                let _ = tx.send(OutboundPacket::new(
                    ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
                    encode_set_chunk_cache_center(new_center.x, new_center.z),
                ));
            }
        } else {
            for pos in &to_unload {
                state.sent_chunks.remove(pos);
            }
        }

        state.last_center = Some(new_center);
        state.last_view_distance = new_vd;
        state.rebuild_queues(new_center, new_vd);
        self.refresh_active_windows();
    }

    /// Handles `PLAY_SB_CHUNK_BATCH_RECEIVED` (`desiredChunksPerTick`) from a client,
    /// mirroring `PlayerChunkSender.onChunkBatchReceivedByClient`.
    pub fn on_chunk_batch_received(&mut self, entity_id: EntityId, desired_chunks_per_tick: f32) {
        let Some(state) = self.players.get_mut(&entity_id) else {
            return;
        };
        state.received_client_ack = true;
        state.unacknowledged_batches = state.unacknowledged_batches.saturating_sub(1);
        state.desired_chunks_per_tick = if desired_chunks_per_tick.is_nan() {
            MIN_CHUNKS_PER_TICK
        } else {
            desired_chunks_per_tick.clamp(MIN_CHUNKS_PER_TICK, MAX_CHUNKS_PER_TICK)
        };
        if state.unacknowledged_batches == 0 {
            state.batch_quota = 1.0;
        }
        state.max_unacknowledged_batches = MAX_UNACKNOWLEDGED_BATCHES_ACKED;
    }

    pub(super) fn player_count(&self) -> usize {
        self.players.len()
    }

    /// Advances all players' chunk loading and batch sending state machines for one tick.
    ///
    /// Completely non-blocking: submits bounded background generation batches to `chunks` and
    /// spawns async parallel encoding tasks for ready chunks whose 3×3 neighborhood is loaded.
    pub fn tick(&mut self, chunks: &Arc<ChunkManager>, net: &PacketBroadcaster) {
        if self.players.is_empty() {
            return;
        }

        let mut to_schedule: Vec<ChunkPos> = Vec::new();
        let mut scheduled_set: HashSet<ChunkPos> = HashSet::new();

        for (&entity_id, state) in &mut self.players {
            // 1. Pull up to `MAX_CHUNK_LOADS_PER_PLAYER_PER_TICK` unloaded, non-in-flight chunks
            //    into the dimension's background generation batch.
            let mut player_scheduled = 0usize;
            while to_schedule.len() < MAX_CHUNK_LOADS_PER_DIM_PER_TICK
                && player_scheduled < MAX_CHUNK_LOADS_PER_PLAYER_PER_TICK
            {
                let Some(pos) = state.pending_load.pop_front() else {
                    break;
                };
                if chunks.is_loaded_sync(pos)
                    || chunks.is_in_flight_sync(pos)
                    || !scheduled_set.insert(pos)
                {
                    continue;
                }
                to_schedule.push(pos);
                player_scheduled += 1;
            }

            // 2. Advance rate-limited chunk sending when previous encode task has flushed.
            if state.send_in_flight.load(Ordering::Acquire) {
                continue;
            }

            if state.unacknowledged_batches >= state.max_unacknowledged_batches {
                if !state.received_client_ack {
                    state.ticks_since_last_send = state.ticks_since_last_send.saturating_add(1);
                    if state.ticks_since_last_send >= UNACKED_FALLBACK_TICKS {
                        state.unacknowledged_batches =
                            state.unacknowledged_batches.saturating_sub(1);
                        state.ticks_since_last_send = 0;
                    }
                }
                continue;
            }

            let max_batch = state.desired_chunks_per_tick.max(1.0);
            state.batch_quota = (state.batch_quota + state.desired_chunks_per_tick).min(max_batch);
            if state.batch_quota < 1.0 || state.pending_send.is_empty() {
                continue;
            }

            let max_to_send = state.batch_quota.floor() as usize;
            let mut batch: Vec<ChunkPos> =
                Vec::with_capacity(max_to_send.min(state.pending_send.len()));
            let mut remaining: Vec<ChunkPos> = Vec::with_capacity(state.pending_send.len());

            for pos in state.pending_send.drain(..) {
                if batch.len() < max_to_send && chunks.are_neighbours_loaded_sync(pos, 1) {
                    state.sent_chunks.insert(pos);
                    batch.push(pos);
                } else {
                    remaining.push(pos);
                }
            }
            state.pending_send = remaining;

            if batch.is_empty() {
                continue;
            }

            let Some(tx) = net.get(entity_id).cloned() else {
                continue;
            };

            state.unacknowledged_batches = state.unacknowledged_batches.saturating_add(1);
            state.batch_quota -= batch.len() as f32;
            state.ticks_since_last_send = 0;
            state.send_in_flight.store(true, Ordering::Release);

            let chunks_bg = Arc::clone(chunks);
            let in_flight_flag = Arc::clone(&state.send_in_flight);
            tokio::spawn(async move {
                let encoded = chunks_bg.encode_chunks_batch_parallel(&batch).await;
                if !encoded.is_empty() {
                    let _ = tx.send(OutboundPacket::empty(ids::PLAY_CB_CHUNK_BATCH_START));
                    let sent = encoded.len() as i32;
                    for (_, body) in encoded {
                        let _ = tx.send(OutboundPacket::new(
                            ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT,
                            body,
                        ));
                    }
                    let _ = tx.send(OutboundPacket::new(
                        ids::PLAY_CB_CHUNK_BATCH_FINISHED,
                        encode_chunk_batch_finished(sent),
                    ));
                }
                in_flight_flag.store(false, Ordering::Release);
            });
        }

        if !to_schedule.is_empty() {
            let windows = Arc::clone(&self.active_windows);
            chunks.schedule_chunks_streaming(
                to_schedule,
                CHUNK_LOAD_MICRO_BATCH_SIZE,
                move |pos| {
                    let guard = windows.read().expect("active_windows lock poisoned");
                    guard.iter().any(|&(center, radius)| {
                        (pos.x - center.x).abs() <= radius && (pos.z - center.z).abs() <= radius
                    })
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::outbound_channel;
    use super::*;
    use crate::world::SuperflatGenerator;

    #[tokio::test]
    async fn unloads_before_updating_chunk_cache_center() {
        let mut mgr = PlayerChunkLoaderManager::new();
        let mut net = PacketBroadcaster::new();
        let (tx, mut rx) = outbound_channel();
        net.insert(1, tx);

        let mut initial = HashSet::new();
        for dz in -1..=1 {
            for dx in -1..=1 {
                initial.insert(ChunkPos::new(dx, dz));
            }
        }
        mgr.add_player(1, ChunkPos::ZERO, 1, initial);
        mgr.update_player(1, ChunkPos::new(1, 0), 1, &net);

        let mut received_ids = Vec::new();
        while let Ok(pkt) = rx.try_recv() {
            received_ids.push(pkt.id);
        }
        // 3 ForgetLevelChunk packets must precede SetChunkCacheCenter
        assert_eq!(
            received_ids,
            vec![
                ids::PLAY_CB_FORGET_LEVEL_CHUNK,
                ids::PLAY_CB_FORGET_LEVEL_CHUNK,
                ids::PLAY_CB_FORGET_LEVEL_CHUNK,
                ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
            ]
        );
    }

    #[tokio::test]
    async fn waits_for_neighbours_and_respects_batch_ack_flow_control() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let mut mgr = PlayerChunkLoaderManager::new();
        let mut net = PacketBroadcaster::new();
        let (tx, mut rx) = outbound_channel();
        net.insert(1, tx);

        // Preload 3x3 around (0, 0) so (0, 0) is neighbor-ready
        let mut ring = Vec::new();
        for dz in -1..=1 {
            for dx in -1..=1 {
                ring.push(ChunkPos::new(dx, dz));
            }
        }
        chunks.ensure_tickets_loaded(&ring).await;

        mgr.add_player(1, ChunkPos::ZERO, 0, HashSet::new());
        mgr.tick(&chunks, &net);

        // Wait for async batch encode task to deliver packets
        let first = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("batch start timeout")
            .unwrap();
        assert_eq!(first.id, ids::PLAY_CB_CHUNK_BATCH_START);
        let chunk_pkt = rx.recv().await.unwrap();
        assert_eq!(chunk_pkt.id, ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT);
        let finished = rx.recv().await.unwrap();
        assert_eq!(finished.id, ids::PLAY_CB_CHUNK_BATCH_FINISHED);

        // Client acknowledges with desired_chunks_per_tick = 16.0
        mgr.on_chunk_batch_received(1, 16.0);
        let state = mgr.players.get(&1).unwrap();
        assert_eq!(state.unacknowledged_batches, 0);
        assert_eq!(state.desired_chunks_per_tick, 16.0);
        assert_eq!(
            state.max_unacknowledged_batches,
            MAX_UNACKNOWLEDGED_BATCHES_ACKED
        );
    }
}
