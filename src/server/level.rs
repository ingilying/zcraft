//! Single-owner 20 TPS `ServerLevel` actor (`net.minecraft.server.level.ServerLevel`).
//!
//! Owns all entities, gameplay state, and the synchronous `EventBus` lock-free inside the
//! 20 TPS tick loop. Async TCP connection tasks forward decoded inputs via `LevelHandle`
//! and receive outbound packets over per-player `mpsc` channels.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use tokio::time::{MissedTickBehavior, interval};
use tracing::debug;
use uuid::Uuid;

use crate::api::{
    BlockBreakEvent, BlockPlaceEvent, EventBus, PlayerChatEvent, PlayerCommandPreprocessEvent,
    PlayerJoinEvent, PlayerMoveEvent, PlayerQuitEvent,
};
use crate::core::{BlockPos, ChunkPos, Direction, TICKS_PER_SECOND, Vec3};
use crate::entity::{Entity, EntityId};
use crate::protocol::packets::{
    ClientboundPlayerPositionPacket, ProfileProperty, encode_add_entity, encode_block_changed_ack,
    encode_block_update, encode_chunk_batch_finished, encode_entity_position_sync,
    encode_forget_level_chunk, encode_player_info_add, encode_player_info_remove,
    encode_remove_entities, encode_rotate_head, encode_set_chunk_cache_center, encode_system_chat,
    ids,
};
use crate::world::{ChunkManager, chunk_view_diff};

use super::command::execute_command;
use super::tick::TickMetrics;

/// Default player spawn point above the superflat stone floor.
pub const SPAWN_POS: Vec3 = Vec3::new(0.5, -48.0, 0.5);

/// An encoded packet queued for asynchronous delivery to a player's TCP connection.
#[derive(Debug, Clone)]
pub struct OutboundPacket {
    pub id: i32,
    pub body: Vec<u8>,
}

impl OutboundPacket {
    pub fn new(id: i32, body: Vec<u8>) -> Self {
        Self { id, body }
    }
}

/// Decoded client actions forwarded from async connection tasks to `ServerLevel`.
#[derive(Debug)]
pub enum LevelAction {
    PlayerJoin {
        entity_id: EntityId,
        uuid: Uuid,
        name: String,
        properties: Vec<ProfileProperty>,
        view_distance: i32,
        tx: mpsc::UnboundedSender<OutboundPacket>,
    },
    PlayerLeave {
        entity_id: EntityId,
    },
    PlayerMove {
        entity_id: EntityId,
        position: Vec3,
        yaw: Option<f32>,
        pitch: Option<f32>,
        on_ground: bool,
    },
    PlayerSelectSlot {
        entity_id: EntityId,
        slot: u8,
    },
    PlayerBreakBlock {
        entity_id: EntityId,
        pos: BlockPos,
        sequence: i32,
    },
    PlayerPlaceBlock {
        entity_id: EntityId,
        pos: BlockPos,
        direction: Direction,
        sequence: i32,
    },
    PlayerChat {
        entity_id: EntityId,
        message: String,
    },
    PlayerCommand {
        entity_id: EntityId,
        command: String,
    },
}

/// Cloneable handle used by async network tasks to submit `LevelAction`s to `ServerLevel`.
#[derive(Clone)]
pub struct LevelHandle {
    tx: mpsc::UnboundedSender<LevelAction>,
}

impl LevelHandle {
    pub fn send(&self, action: LevelAction) {
        let _ = self.tx.send(action);
    }
}

/// Authoritative world state owned exclusively by the 20 TPS tick loop (zero gameplay locks).
pub struct ServerLevel {
    pub entities: HashMap<EntityId, Entity>,
    connections: HashMap<EntityId, mpsc::UnboundedSender<OutboundPacket>>,
    pub chunks: Arc<ChunkManager>,
    pub events: EventBus,
    pub metrics: Arc<TickMetrics>,
    pub day_time: i64,
    next_teleport_id: i32,
    shutdown_tx: watch::Sender<bool>,
    action_rx: mpsc::UnboundedReceiver<LevelAction>,
    pending_actions: Vec<LevelAction>,
}

impl ServerLevel {
    pub fn new(
        chunks: Arc<ChunkManager>,
        metrics: Arc<TickMetrics>,
        shutdown_tx: watch::Sender<bool>,
    ) -> (Self, LevelHandle) {
        let (tx, action_rx) = mpsc::unbounded_channel();
        let level = Self {
            entities: HashMap::new(),
            connections: HashMap::new(),
            chunks,
            events: EventBus::new(),
            metrics,
            day_time: 1000,
            next_teleport_id: 2,
            shutdown_tx,
            action_rx,
            pending_actions: Vec::new(),
        };
        (level, LevelHandle { tx })
    }

    pub fn events_mut(&mut self) -> &mut EventBus {
        &mut self.events
    }

    pub fn next_teleport_id(&mut self) -> i32 {
        let id = self.next_teleport_id;
        self.next_teleport_id += 1;
        id
    }

    pub fn request_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub fn send_to(&self, entity_id: EntityId, pkt: OutboundPacket) {
        if let Some(tx) = self.connections.get(&entity_id) {
            let _ = tx.send(pkt);
        }
    }

    pub fn broadcast(&self, pkt: OutboundPacket) {
        for tx in self.connections.values() {
            let _ = tx.send(pkt.clone());
        }
    }

    pub fn broadcast_except(&self, excluded: EntityId, pkt: OutboundPacket) {
        for (&id, tx) in &self.connections {
            if id != excluded {
                let _ = tx.send(pkt.clone());
            }
        }
    }

    fn broadcast_system_chat(&self, text: &str) {
        if let Ok(body) = encode_system_chat(text, false) {
            self.broadcast(OutboundPacket::new(ids::PLAY_CB_SYSTEM_CHAT, body));
        }
    }

    /// Runs the 20 TPS (`50ms/tick`) main world loop until `shutdown` becomes `true`.
    pub async fn run(mut self, mut shutdown: watch::Receiver<bool>) {
        let tick_duration = Duration::from_micros(1_000_000 / u64::from(TICKS_PER_SECOND));
        let mut ticker = interval(tick_duration);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                Some(action) = self.action_rx.recv() => {
                    self.pending_actions.push(action);
                }
                _ = ticker.tick() => {
                    self.tick().await;
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    }

    /// Executes one deterministic world tick.
    pub async fn tick(&mut self) {
        let start = Instant::now();

        while let Ok(action) = self.action_rx.try_recv() {
            self.pending_actions.push(action);
        }

        let actions = std::mem::take(&mut self.pending_actions);
        for action in actions {
            self.process_action(action).await;
        }

        self.day_time += 1;
        for entity in self.entities.values_mut() {
            if let Some(living) = &mut entity.living {
                living.invulnerable_ticks = living.invulnerable_ticks.saturating_sub(1);
            }
        }

        self.flush_dirty_transforms();

        let tick = self.metrics.tick_count.fetch_add(1, Ordering::Relaxed) + 1;
        let elapsed_ns = start.elapsed().as_nanos() as u64;
        self.metrics
            .last_tick_nanos
            .store(elapsed_ns, Ordering::Relaxed);
        if tick.is_multiple_of(200) {
            debug!(
                tick,
                mspt = self.metrics.last_mspt(),
                entities = self.entities.len(),
                "level heartbeat"
            );
        }
    }

    async fn process_action(&mut self, action: LevelAction) {
        match action {
            LevelAction::PlayerJoin {
                entity_id,
                uuid,
                name,
                properties,
                view_distance,
                tx,
            } => self.handle_player_join(entity_id, uuid, name, properties, view_distance, tx),
            LevelAction::PlayerLeave { entity_id } => self.handle_player_leave(entity_id),
            LevelAction::PlayerMove {
                entity_id,
                position,
                yaw,
                pitch,
                on_ground,
            } => self.handle_player_move_checked(entity_id, position, yaw, pitch, on_ground),
            LevelAction::PlayerSelectSlot { entity_id, slot } => {
                self.handle_select_slot(entity_id, slot);
            }
            LevelAction::PlayerBreakBlock {
                entity_id,
                pos,
                sequence,
            } => self.handle_break_block(entity_id, pos, sequence).await,
            LevelAction::PlayerPlaceBlock {
                entity_id,
                pos,
                direction,
                sequence,
            } => {
                self.handle_place_block(entity_id, pos, direction, sequence)
                    .await;
            }
            LevelAction::PlayerChat { entity_id, message } => {
                self.handle_player_chat(entity_id, message);
            }
            LevelAction::PlayerCommand { entity_id, command } => {
                self.handle_player_command(entity_id, command).await;
            }
        }
    }

    fn handle_player_join(
        &mut self,
        entity_id: EntityId,
        uuid: Uuid,
        name: String,
        properties: Vec<ProfileProperty>,
        view_distance: i32,
        tx: mpsc::UnboundedSender<OutboundPacket>,
    ) {
        let entity = Entity::new_player(
            entity_id,
            uuid,
            name.clone(),
            properties.clone(),
            SPAWN_POS,
            view_distance,
        );

        let _ = tx.send(OutboundPacket::new(
            ids::PLAY_CB_PLAYER_INFO_UPDATE,
            encode_player_info_add(uuid, &name, &properties, true),
        ));

        let newcomer_info = OutboundPacket::new(
            ids::PLAY_CB_PLAYER_INFO_UPDATE,
            encode_player_info_add(uuid, &name, &properties, true),
        );
        let newcomer_spawn = OutboundPacket::new(
            ids::PLAY_CB_ADD_ENTITY,
            encode_add_entity(
                entity_id,
                uuid,
                entity.entity_type_id as i32,
                SPAWN_POS,
                0.0,
                0.0,
            ),
        );

        for existing in self.entities.values() {
            let Some(p) = &existing.player else {
                continue;
            };
            let _ = tx.send(OutboundPacket::new(
                ids::PLAY_CB_PLAYER_INFO_UPDATE,
                encode_player_info_add(existing.uuid, &p.name, &p.properties, true),
            ));
            let _ = tx.send(OutboundPacket::new(
                ids::PLAY_CB_ADD_ENTITY,
                encode_add_entity(
                    existing.id,
                    existing.uuid,
                    existing.entity_type_id as i32,
                    existing.transform.position,
                    existing.transform.yaw,
                    existing.transform.pitch,
                ),
            ));

            if let Some(other_tx) = self.connections.get(&existing.id) {
                let _ = other_tx.send(newcomer_info.clone());
                let _ = other_tx.send(newcomer_spawn.clone());
            }
        }

        self.entities.insert(entity_id, entity);
        self.connections.insert(entity_id, tx);

        let mut ev = PlayerJoinEvent {
            entity_id,
            uuid,
            name,
            join_message: None,
        };
        self.events.dispatch(&mut ev);
        if let Some(msg) = ev.join_message {
            self.broadcast_system_chat(&msg);
        }
    }

    fn handle_player_leave(&mut self, entity_id: EntityId) {
        self.connections.remove(&entity_id);
        let Some(removed) = self.entities.remove(&entity_id) else {
            return;
        };
        self.broadcast(OutboundPacket::new(
            ids::PLAY_CB_REMOVE_ENTITIES,
            encode_remove_entities(&[entity_id]),
        ));
        if let Some(player) = removed.player {
            self.broadcast(OutboundPacket::new(
                ids::PLAY_CB_PLAYER_INFO_REMOVE,
                encode_player_info_remove(&[removed.uuid]),
            ));
            let mut ev = PlayerQuitEvent {
                entity_id,
                uuid: removed.uuid,
                name: player.name,
                quit_message: None,
            };
            self.events.dispatch(&mut ev);
            if let Some(msg) = ev.quit_message {
                self.broadcast_system_chat(&msg);
            }
        }
    }

    fn handle_select_slot(&mut self, entity_id: EntityId, slot: u8) {
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            player.selected_slot = slot.min(8);
        }
    }

    fn handle_player_move_checked(
        &mut self,
        entity_id: EntityId,
        position: Vec3,
        yaw: Option<f32>,
        pitch: Option<f32>,
        on_ground: bool,
    ) {
        let Some(from) = self.entities.get(&entity_id).map(|e| e.transform.position) else {
            return;
        };

        let mut ev = PlayerMoveEvent {
            entity_id,
            from,
            to: position,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        if ev.cancelled {
            let tp_id = self.next_teleport_id();
            let (cur_yaw, cur_pitch) = self
                .entities
                .get(&entity_id)
                .map(|e| (e.transform.yaw, e.transform.pitch))
                .unwrap_or((0.0, 0.0));
            let rollback = ClientboundPlayerPositionPacket {
                teleport_id: tp_id,
                position: from,
                delta_movement: Vec3::ZERO,
                yaw: cur_yaw,
                pitch: cur_pitch,
                relative_flags: 0,
            };
            self.send_to(
                entity_id,
                OutboundPacket::new(ids::PLAY_CB_PLAYER_POSITION, rollback.encode()),
            );
            return;
        }

        self.handle_player_move(entity_id, ev.to, yaw, pitch, on_ground);
    }

    /// Applies a player position update without firing `PlayerMoveEvent` (used by `/tp` & post-event move).
    pub fn handle_player_move(
        &mut self,
        entity_id: EntityId,
        position: Vec3,
        yaw: Option<f32>,
        pitch: Option<f32>,
        on_ground: bool,
    ) {
        let Some(entity) = self.entities.get_mut(&entity_id) else {
            return;
        };
        entity.set_transform(position, yaw, pitch, on_ground);

        let chunk_change = entity.player.as_mut().and_then(|p| {
            let next_chunk = position.block_pos().chunk_pos();
            if next_chunk != p.current_chunk {
                let old_chunk = p.current_chunk;
                p.current_chunk = next_chunk;
                Some((old_chunk, next_chunk, p.view_distance))
            } else {
                None
            }
        });

        if let Some((old_chunk, new_chunk, radius)) = chunk_change
            && let Some(tx) = self.connections.get(&entity_id).cloned()
        {
            spawn_chunk_view_stream(
                Arc::clone(&self.chunks),
                tx,
                Some(old_chunk),
                new_chunk,
                radius,
            );
        }
    }

    async fn handle_break_block(&mut self, entity_id: EntityId, pos: BlockPos, sequence: i32) {
        let previous_block = self.get_world_block(pos).await;
        let mut ev = BlockBreakEvent {
            entity_id,
            pos,
            previous_block,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        if ev.cancelled {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_UPDATE,
                    encode_block_update(pos, previous_block as i32),
                ),
            );
        } else {
            self.set_world_block(pos, 0).await;
        }

        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_CHANGED_ACK,
                encode_block_changed_ack(sequence),
            ),
        );
    }

    async fn handle_place_block(
        &mut self,
        entity_id: EntityId,
        pos: BlockPos,
        direction: Direction,
        sequence: i32,
    ) {
        let target = pos.relative(direction);
        let block_state_id = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .map(|p| p.held_block_state())
            .unwrap_or(1);
        let previous_block = self.get_world_block(target).await;

        let mut ev = BlockPlaceEvent {
            entity_id,
            pos: target,
            block_state_id,
            previous_block,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        if ev.cancelled {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_UPDATE,
                    encode_block_update(target, previous_block as i32),
                ),
            );
        } else {
            self.set_world_block(target, ev.block_state_id).await;
        }

        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_CHANGED_ACK,
                encode_block_changed_ack(sequence),
            ),
        );
    }

    fn handle_player_chat(&self, entity_id: EntityId, message: String) {
        let player_name = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "Unknown".to_owned());

        let mut ev = PlayerChatEvent {
            entity_id,
            player_name,
            message,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        if !ev.cancelled {
            self.broadcast_system_chat(&format!("<{}> {}", ev.player_name, ev.message));
        }
    }

    async fn handle_player_command(&mut self, entity_id: EntityId, command: String) {
        let mut ev = PlayerCommandPreprocessEvent {
            entity_id,
            command,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        if !ev.cancelled {
            execute_command(self, entity_id, &ev.command).await;
        }
    }

    async fn get_world_block(&self, pos: BlockPos) -> u32 {
        let Ok(handle) = self.chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return 0;
        };
        let (lx, _, lz) = pos.section_local();
        handle
            .read()
            .await
            .get_block(usize::from(lx), pos.y, usize::from(lz))
    }

    async fn set_world_block(&self, pos: BlockPos, block_state_id: u32) {
        let Ok(handle) = self.chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return;
        };
        let (lx, _, lz) = pos.section_local();
        if handle
            .write()
            .await
            .set_block(usize::from(lx), pos.y, usize::from(lz), block_state_id)
            .is_some()
        {
            self.broadcast(OutboundPacket::new(
                ids::PLAY_CB_BLOCK_UPDATE,
                encode_block_update(pos, block_state_id as i32),
            ));
        }
    }

    /// Tick-end diff sync: broadcasts updated transforms for all dirty entities once per tick.
    fn flush_dirty_transforms(&mut self) {
        let mut updates = Vec::new();
        for entity in self.entities.values_mut() {
            if entity.dirty_transform {
                entity.dirty_transform = false;
                updates.push((entity.id, entity.transform));
            }
        }

        for (entity_id, transform) in updates {
            let sync_pkt = OutboundPacket::new(
                ids::PLAY_CB_ENTITY_POSITION_SYNC,
                encode_entity_position_sync(
                    entity_id,
                    transform.position,
                    transform.yaw,
                    transform.pitch,
                    transform.on_ground,
                ),
            );
            let head_pkt = OutboundPacket::new(
                ids::PLAY_CB_ROTATE_HEAD,
                encode_rotate_head(entity_id, transform.yaw),
            );
            self.broadcast_except(entity_id, sync_pkt);
            self.broadcast_except(entity_id, head_pkt);
        }
    }
}

/// Asynchronously loads and streams chunk view diff packets into `tx` without blocking the tick loop.
pub fn spawn_chunk_view_stream(
    chunks: Arc<ChunkManager>,
    tx: mpsc::UnboundedSender<OutboundPacket>,
    old_center: Option<ChunkPos>,
    new_center: ChunkPos,
    radius: i32,
) {
    tokio::spawn(async move {
        let _ = tx.send(OutboundPacket::new(
            ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
            encode_set_chunk_cache_center(new_center.x, new_center.z),
        ));

        let (to_load, to_unload) = chunk_view_diff(old_center, new_center, radius);

        for pos in to_unload {
            let _ = tx.send(OutboundPacket::new(
                ids::PLAY_CB_FORGET_LEVEL_CHUNK,
                encode_forget_level_chunk(pos),
            ));
        }

        if !to_load.is_empty() {
            let _ = tx.send(OutboundPacket::new(ids::PLAY_CB_CHUNK_BATCH_START, vec![]));
            let mut sent = 0;
            for pos in to_load {
                if let Ok(handle) = chunks.get_or_load_chunk(pos).await {
                    let body = handle.read().await.encode_chunk_with_light_packet();
                    let _ = tx.send(OutboundPacket::new(
                        ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT,
                        body,
                    ));
                    sent += 1;
                }
            }
            let _ = tx.send(OutboundPacket::new(
                ids::PLAY_CB_CHUNK_BATCH_FINISHED,
                encode_chunk_batch_finished(sent),
            ));
        }
    });
}
