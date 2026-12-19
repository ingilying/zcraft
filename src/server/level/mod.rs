//! Single-owner 20 TPS `ServerLevel` actor (`net.minecraft.server.level.ServerLevel`).
//!
//! Owns all entities, gameplay state, scheduled ticks, commands, and the synchronous `EventBus`
//! lock-free inside the 20 TPS tick loop.

mod activation;
mod combat;
mod dimension;
mod inventory;
mod mob_ai;
mod player_data;
mod world_sim;

pub use dimension::{DimensionWorld, END_SPAWN_POS, NETHER_SPAWN_POS, PORTAL_COOLDOWN_TICKS};

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use tokio::time::{MissedTickBehavior, interval};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::api::{
    DamageKind, EventBus, PlayerChatEvent, PlayerCommandPreprocessEvent, PlayerJoinEvent,
    PlayerMoveEvent, PlayerQuitEvent,
};
use crate::core::{BlockPos, ChunkPos, Direction, TICKS_PER_SECOND, Vec3};
use crate::entity::{Entity, EntityId, ItemStack, calculate_fall_damage};
use crate::protocol::packets::{
    ClientboundPlayerPositionPacket, ProfileProperty, encode_add_entity,
    encode_chunk_batch_finished, encode_entity_position_sync, encode_forget_level_chunk,
    encode_player_info_add, encode_player_info_remove, encode_remove_entities, encode_rotate_head,
    encode_set_chunk_cache_center, encode_set_time, encode_system_chat, ids,
};
use crate::world::{
    ChunkManager, DIM_OVERWORLD, DimensionTypeDef, GameplayDataPack, LevelData, LevelTicks,
    OVERWORLD_SEA_LEVEL, SimulationBlocks, chunk_view_diff,
};

use super::command::{CommandTree, execute_command, permission};
use super::tick::TickMetrics;
use crate::server::config::EntityActivationConfig;

/// Default player spawn point above the superflat stone floor.
pub const SPAWN_POS: Vec3 = Vec3::new(0.5, -48.0, 0.5);

/// Default pickup delay (ticks) when a player drops an item (vanilla = 40 ticks / 2 seconds).
pub const PLAYER_DROP_PICKUP_DELAY: u16 = 40;

/// Despawn age (ticks) for dropped items (vanilla = 6000 ticks / 5 minutes).
pub const ITEM_DESPAWN_AGE: u32 = 6000;

/// Entity movement sync tracking range in blocks (`64.0` blocks -> `4096.0` squared).
pub const ENTITY_TRACKING_RANGE_SQ: f64 = 64.0 * 64.0;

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
    PlayerSetCreativeSlot {
        entity_id: EntityId,
        slot: i16,
        stack: ItemStack,
    },
    PlayerContainerClick {
        entity_id: EntityId,
        container_id: i32,
        slot: i16,
        button: u8,
        mode: u8,
    },
    PlayerDropItem {
        entity_id: EntityId,
        all: bool,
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
    PlayerAttack {
        attacker_id: EntityId,
        target_id: EntityId,
    },
    PlayerRespawn {
        entity_id: EntityId,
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
    pub(super) connections: HashMap<EntityId, mpsc::UnboundedSender<OutboundPacket>>,
    pub chunks: Arc<ChunkManager>,
    pub dimensions: HashMap<String, DimensionWorld>,
    pub gameplay_data: Arc<GameplayDataPack>,
    pub events: EventBus,
    pub commands: CommandTree,
    pub ops: HashSet<String>,
    pub enforce_op: bool,
    pub ticks: LevelTicks,
    /// Tick at which each chunk became unoccupied, per dimension (idle unload candidates).
    pub(super) idle_chunks: HashMap<String, HashMap<ChunkPos, u64>>,
    /// Player dimension + position at the last activation pass (drives incremental EAR).
    pub(super) activation_players: HashMap<EntityId, (String, Vec3)>,
    pub(super) sim_blocks: SimulationBlocks,
    pub metrics: Arc<TickMetrics>,
    pub current_tick: u64,
    pub day_time: i64,
    pub level_data: LevelData,
    level_dat_path: Option<PathBuf>,
    pub(super) next_entity_id: Arc<AtomicI32>,
    next_teleport_id: i32,
    shutdown_tx: watch::Sender<bool>,
    action_rx: mpsc::UnboundedReceiver<LevelAction>,
    pending_actions: Vec<LevelAction>,
}

impl ServerLevel {
    pub fn new(
        chunks: Arc<ChunkManager>,
        metrics: Arc<TickMetrics>,
        next_entity_id: Arc<AtomicI32>,
        shutdown_tx: watch::Sender<bool>,
    ) -> (Self, LevelHandle) {
        let (tx, action_rx) = mpsc::unbounded_channel();
        let mut dimensions = HashMap::new();
        dimensions.insert(
            DIM_OVERWORLD.to_owned(),
            DimensionWorld {
                id: DIM_OVERWORLD.to_owned(),
                dimension_type: DimensionTypeDef::overworld_default(),
                dimension_type_id: 0,
                sea_level: OVERWORLD_SEA_LEVEL,
                is_flat: true,
                spawn_pos: SPAWN_POS,
                chunks: Arc::clone(&chunks),
                entity_activation: EntityActivationConfig::default(),
                chunk_unload_delay_secs: 60,
            },
        );
        let level = Self {
            entities: HashMap::new(),
            connections: HashMap::new(),
            chunks,
            dimensions,
            gameplay_data: Arc::new(GameplayDataPack::empty()),
            events: EventBus::new(),
            commands: CommandTree::build_default(),
            ops: HashSet::new(),
            enforce_op: false,
            ticks: LevelTicks::new(),
            idle_chunks: HashMap::new(),
            activation_players: HashMap::new(),
            sim_blocks: SimulationBlocks::load(),
            metrics,
            current_tick: 0,
            day_time: 1000,
            level_data: LevelData::default(),
            level_dat_path: None,
            next_entity_id,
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

    pub fn set_gameplay_data(&mut self, data: Arc<GameplayDataPack>) {
        self.gameplay_data = data;
    }

    pub fn add_op(&mut self, player_name: impl Into<String>) {
        self.ops.insert(player_name.into().to_ascii_lowercase());
    }

    /// Applies loaded `LevelData` (world seed, time, spawn) and optional `level.dat` path.
    pub fn apply_level_data(&mut self, data: LevelData, path: Option<PathBuf>) {
        self.current_tick = data.game_time.max(0) as u64;
        self.day_time = data.day_time;
        self.level_data = data;
        self.level_dat_path = path;
    }

    /// Persists updated `level.dat` (game time, day time, spawn, seed) when disk persistence is active.
    pub fn save_level_data(&mut self) {
        self.level_data.game_time = self.current_tick as i64;
        self.level_data.day_time = self.day_time;
        if let Some(path) = &self.level_dat_path
            && let Err(e) = self.level_data.save(path)
        {
            warn!(path = %path.display(), error = %e, "failed to save level.dat");
        }
    }

    pub fn player_permission(&self, entity_id: EntityId) -> u8 {
        if !self.enforce_op {
            return permission::ADMIN;
        }
        let is_op = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .is_some_and(|p| self.ops.contains(&p.name.to_ascii_lowercase()));
        if is_op {
            permission::ADMIN
        } else {
            permission::ALL
        }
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

    pub fn broadcast_within_range(
        &self,
        origin: Vec3,
        excluded: EntityId,
        range_sq: f64,
        pkt: OutboundPacket,
    ) {
        for (&id, tx) in &self.connections {
            if id == excluded {
                continue;
            }
            if let Some(other) = self.entities.get(&id)
                && other.transform.position.distance_squared(origin) <= range_sq
            {
                let _ = tx.send(pkt.clone());
            }
        }
    }

    pub(super) fn broadcast_system_chat(&self, text: &str) {
        if let Ok(body) = encode_system_chat(text, false) {
            self.broadcast(OutboundPacket::new(ids::PLAY_CB_SYSTEM_CHAT, body));
        }
    }

    /// Sends the player's permission-filtered Brigadier `ClientboundCommandsPacket` (`id = 16`).
    pub fn send_commands_packet(&self, entity_id: EntityId) {
        let perm = self.player_permission(entity_id);
        let body = self.commands.encode_commands_packet(perm);
        self.send_to(entity_id, OutboundPacket::new(ids::PLAY_CB_COMMANDS, body));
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

        self.save_all_players();
        self.save_level_data();
        match self.save_all_dimensions().await {
            Ok(saved) if saved > 0 => debug!(saved, "saved dirty chunks across all dimensions"),
            Ok(_) => {}
            Err(e) => warn!(error = %e, "failed to save dirty chunks on level shutdown"),
        }
        self.shutdown_all_dimensions();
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

        self.current_tick += 1;
        self.day_time += 1;
        self.process_scheduled_ticks().await;

        for entity in self.entities.values_mut() {
            if let Some(living) = &mut entity.living {
                living.invulnerable_ticks = living.invulnerable_ticks.saturating_sub(1);
            }
            if let Some(player) = &mut entity.player {
                player.portal_cooldown = player.portal_cooldown.saturating_sub(1);
            }
        }

        self.update_entity_activation();
        self.tick_item_entities();
        self.tick_mobs().await;
        self.flush_dirty_transforms();
        self.sweep_idle_chunks().await;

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
            } => {
                self.handle_player_move_checked(entity_id, position, yaw, pitch, on_ground)
                    .await;
            }
            LevelAction::PlayerSelectSlot { entity_id, slot } => {
                self.handle_select_slot(entity_id, slot);
            }
            LevelAction::PlayerSetCreativeSlot {
                entity_id,
                slot,
                stack,
            } => self.handle_set_creative_slot(entity_id, slot, stack),
            LevelAction::PlayerContainerClick {
                entity_id,
                container_id,
                slot,
                button,
                mode,
            } => self.handle_container_click(entity_id, container_id, slot, button, mode),
            LevelAction::PlayerDropItem { entity_id, all } => self.handle_drop_item(entity_id, all),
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
            LevelAction::PlayerAttack {
                attacker_id,
                target_id,
            } => self.handle_player_attack(attacker_id, target_id),
            LevelAction::PlayerRespawn { entity_id } => self.handle_player_respawn(entity_id),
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
        let mut entity = Entity::new_player(
            entity_id,
            uuid,
            name.clone(),
            properties.clone(),
            SPAWN_POS,
            view_distance,
        );
        self.load_player(&mut entity);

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
            let same_dim = existing.dimension == entity.dimension;
            if same_dim {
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
            }

            if let Some(other_tx) = self.connections.get(&existing.id) {
                let _ = other_tx.send(newcomer_info.clone());
                if same_dim {
                    let _ = other_tx.send(newcomer_spawn.clone());
                }
            }
        }

        self.entities.insert(entity_id, entity);
        self.connections.insert(entity_id, tx);

        // Send initial Play state packets required by vanilla clients:
        // Brigadier command tree, 46-slot inventory contents, and world time.
        self.send_commands_packet(entity_id);
        self.sync_inventory(entity_id);
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_SET_TIME,
                encode_set_time(self.current_tick as i64, self.day_time, 1.0),
            ),
        );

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
        self.save_player(entity_id);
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

    async fn handle_player_move_checked(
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

        let fall_damage = if let Some(living) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.living.as_mut())
        {
            let dy = ev.to.y - from.y;
            if dy < 0.0 {
                living.fall_distance += -dy;
            }
            if on_ground {
                let dmg = calculate_fall_damage(living.fall_distance);
                living.fall_distance = 0.0;
                dmg
            } else {
                if dy > 0.0 {
                    living.fall_distance = 0.0;
                }
                0.0
            }
        } else {
            0.0
        };

        if fall_damage > 0.0 {
            self.hurt(entity_id, None, DamageKind::Fall, fall_damage);
        }

        self.check_player_portal_trigger(entity_id).await;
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
        let dim_id = entity.dimension.clone();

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
            let dim_chunks = self.chunks_for_dimension(&dim_id);
            spawn_chunk_view_stream(dim_chunks, tx, Some(old_chunk), new_chunk, radius);
        }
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

    /// Tick-end diff sync: broadcasts updated transforms only to players in the same dimension
    /// within `ENTITY_TRACKING_RANGE`.
    fn flush_dirty_transforms(&mut self) {
        let mut updates = Vec::new();
        for entity in self.entities.values_mut() {
            if entity.dirty_transform {
                entity.dirty_transform = false;
                updates.push((entity.id, entity.dimension.clone(), entity.transform));
            }
        }

        for (entity_id, dim_id, transform) in updates {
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
            self.broadcast_within_range_in_dimension(
                &dim_id,
                transform.position,
                entity_id,
                ENTITY_TRACKING_RANGE_SQ,
                sync_pkt,
            );
            self.broadcast_within_range_in_dimension(
                &dim_id,
                transform.position,
                entity_id,
                ENTITY_TRACKING_RANGE_SQ,
                head_pkt,
            );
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
                if let Ok(body) = chunks.encode_chunk_cached(pos).await {
                    let _ = tx.send(OutboundPacket::new(
                        ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT,
                        body.to_vec(),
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
