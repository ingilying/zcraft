#![allow(clippy::collapsible_if)]
//! Single-owner 20 TPS `ServerLevel` actor (`net.minecraft.server.level.ServerLevel`).
//!
//! Owns all entities, gameplay state, scheduled ticks, commands, and the synchronous `EventBus`
//! lock-free inside the 20 TPS tick loop.

mod activation;
mod ai_budget;
mod block_entities;
mod brain_ai;
mod chunk_loader;
mod combat;
mod coordinator;
mod dimension;
mod dragon;
mod effects;
mod entity_access;
mod entity_push;
pub use entity_push::{CollisionRule, CollisionTeam};
mod bat_ai;
mod cat_ai;
mod environment;
mod explosion;
mod inventory;
mod mob_ai;
mod mob_physics;
mod navigation;
mod net;
mod panda_ai;
mod parrot_ai;
mod player_actions;
mod player_data;
mod player_movement;
mod player_state;
mod profile;
mod projectiles;
mod region;
mod spawner;
mod strider_ai;
mod systems;
mod tracker;
mod vehicle;
mod villager;
mod weather;
mod world_sim;
mod xp_orb;
mod zombie_ai;

pub use super::config::AiBudget;
pub use ai_budget::AiWork;
pub use chunk_loader::PlayerChunkLoaderManager;
pub use coordinator::{
    CoordinatorEvent, CrossDimensionTransfer, DimensionActor, DimensionHandle, DimensionMessage,
    DimensionSummary, LevelRouter, ServerCoordinator,
};
pub use dimension::{
    BlockEvent, BlockEventQueue, DimensionRuntime, DimensionWorld, EMPTY_DIMENSION_PAUSE_TICKS,
    END_SPAWN_POS, NETHER_SPAWN_POS, PORTAL_COOLDOWN_TICKS, PortalArrival, SlimeSpawnConfig,
};
pub use net::{
    DEFAULT_OUTBOUND_MAX_BYTES, DEFAULT_OUTBOUND_MAX_PACKETS, OutboundReceiver, OutboundSendError,
    OutboundSender, PacketBroadcaster, outbound_channel, outbound_channel_with_limits,
};
pub use player_data::{SavedJoinState, peek_saved_player_join_state};
pub use profile::{PhaseStats, TickPhase};
pub use region::{
    DEFAULT_REGION_MERGE_DISTANCE, RegionEntitySnapshot, RegionPartitioner, RegionScheduler,
    RegionTickDelta, RegionWorkItem, TickRegion,
};
pub use tracker::{SpatialEntityTracker, TrackedEntity, TrackerSyncDiff, wrap_in_bundles};

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Instant;

use bytes::Bytes;
use tokio::sync::{mpsc, watch};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::api::{
    DamageKind, EventBus, PlayerChatEvent, PlayerCommandPreprocessEvent, PlayerJoinEvent,
    PlayerMoveEvent, PlayerQuitEvent,
};
use crate::core::{BlockPos, ChunkPos, Direction, Vec3};
use crate::entity::{
    Ageable, CreeperState, EnderDragonFight, EntityId, EntityIdentity, EntityStore,
    ExperienceOrbData, FallingBlockData, GameMode, HandEquipment, ItemEntityData, ItemStack,
    LivingStats, MobCore, MobKind, PlayerBundle, PlayerState, ProjectileData, Transform,
    VehicleData, Velocity, VillagerState,
};
use crate::protocol::packets::{
    ClientboundPlayerPositionPacket, ProfileProperty, encode_add_entity_full,
    encode_chunk_batch_finished, encode_forget_level_chunk, encode_player_info_add_with_gamemode,
    encode_player_info_remove, encode_remove_entities, encode_rotate_head,
    encode_set_chunk_cache_center, encode_set_entity_motion, encode_set_passengers,
    encode_set_time, encode_system_chat, ids,
};
use crate::world::{
    BiomeSpawnTable, ChunkManager, DIM_OVERWORLD, DimensionTypeDef, GameplayDataPack, LevelData,
    OVERWORLD_SEA_LEVEL, SimulationBlocks, chunk_view_diff,
};

use super::command::{CommandTree, execute_command, permission};
use super::tick::{TickMetrics, TickRateManager, TickScheduler};
use crate::server::config::EntityActivationConfig;

/// Maximum queued player actions drained from `action_rx` in a single tick so floods cannot starve the loop.
const MAX_ACTIONS_PER_TICK: usize = 4096;

/// Vanilla interval (in ticks) between periodic `ClientboundSetTimePacket` broadcasts (1 second).
pub const TIME_SYNC_INTERVAL_TICKS: u64 = 20;

/// Default interval (in ticks) between automatic world saves (5 minutes = 6000 ticks).
pub const DEFAULT_AUTOSAVE_INTERVAL_TICKS: u64 = 6000;

/// Maximum chunk radius sent synchronously during the initial login Play handshake.
/// Larger view distances stream their outer rings asynchronously via `PlayerChunkLoaderManager`
/// with `PLAY_SB_CHUNK_BATCH_RECEIVED` flow control so players enter the world immediately.
pub const INITIAL_LOGIN_CHUNK_RADIUS: i32 = 2;

pub(super) fn initial_login_chunk_radius(dimension: &str, view_distance: i32) -> i32 {
    if dimension == DIM_OVERWORLD {
        view_distance.clamp(0, INITIAL_LOGIN_CHUNK_RADIUS)
    } else {
        0
    }
}

/// Default player spawn point above the superflat stone floor.
pub const SPAWN_POS: Vec3 = Vec3::new(0.5, -48.0, 0.5);

/// Default pickup delay (ticks) when a player drops an item (vanilla = 40 ticks / 2 seconds).
pub const PLAYER_DROP_PICKUP_DELAY: u16 = 40;

/// Despawn age (ticks) for dropped items (vanilla = 6000 ticks / 5 minutes).
pub const ITEM_DESPAWN_AGE: u32 = 6000;

/// Entity movement sync tracking range in blocks (`64.0` blocks -> `4096.0` squared).
pub const ENTITY_TRACKING_RANGE_SQ: f64 = 64.0 * 64.0;

/// An encoded packet queued for asynchronous delivery to a player's TCP connection.
///
/// Backed by `bytes::Bytes` so cloning a packet across hundreds of observers is a zero-copy
/// atomic refcount increment rather than duplicating the payload buffer.
#[derive(Debug, Clone)]
pub struct OutboundPacket {
    pub id: i32,
    pub body: Bytes,
}

impl OutboundPacket {
    pub fn new(id: i32, body: impl Into<Bytes>) -> Self {
        Self {
            id,
            body: body.into(),
        }
    }

    pub fn empty(id: i32) -> Self {
        Self {
            id,
            body: Bytes::new(),
        }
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
        tx: OutboundSender,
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
    /// Raw wire flags include horizontal collision in bit 1.
    PlayerMovePacket {
        entity_id: EntityId,
        position: Vec3,
        yaw: Option<f32>,
        pitch: Option<f32>,
        flags: u8,
    },
    PlayerMoveStatus {
        entity_id: EntityId,
        yaw: Option<f32>,
        pitch: Option<f32>,
        on_ground: bool,
    },
    /// Sent only after the network connection has written the login position.
    PlayerInitialPositionSent {
        entity_id: EntityId,
    },
    PlayerAcceptTeleport {
        entity_id: EntityId,
        teleport_id: i32,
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
        state_id: i32,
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
        action: i32,
        pos: BlockPos,
        sequence: i32,
    },
    /// A client block interaction. Buckets act on the subsequent UseItem packet.
    PlayerUseItemOn {
        entity_id: EntityId,
        packet: crate::protocol::packets::ServerboundUseItemOn,
    },
    /// Explicit placement requested by an in-process caller, without a follow-up packet.
    PlayerPlaceBlock {
        entity_id: EntityId,
        hand: i32,
        pos: BlockPos,
        direction: Direction,
        click_x: f32,
        click_y: f32,
        click_z: f32,
        inside: bool,
        sequence: i32,
    },
    PlayerUseItem {
        entity_id: EntityId,
        hand: i32,
        sequence: i32,
        y_rot: f32,
        x_rot: f32,
    },
    PlayerClientInfo {
        entity_id: EntityId,
        skin_parts: u8,
        main_hand: u8,
        view_distance: Option<i32>,
    },
    PlayerInput {
        entity_id: EntityId,
        flags: u8,
    },
    PlayerCommandState {
        entity_id: EntityId,
        action: i32,
        data: i32,
    },
    PlayerPunch {
        entity_id: EntityId,
    },
    PlayerAbilities {
        entity_id: EntityId,
        flags: u8,
    },
    PlayerContainerClose {
        entity_id: EntityId,
        container_id: i32,
    },
    PlayerPlaceRecipe {
        entity_id: EntityId,
        container_id: i32,
        recipe_display_id: i32,
        use_max_items: bool,
    },
    PlayerSignUpdate {
        entity_id: EntityId,
        pos: BlockPos,
        is_front_text: bool,
        lines: [String; 4],
    },
    PlayerContainerButtonClick {
        entity_id: EntityId,
        container_id: i32,
        button_id: i32,
    },
    PlayerInteract {
        entity_id: EntityId,
        target_id: EntityId,
        hand: i32,
    },
    PlayerSwapHands {
        entity_id: EntityId,
    },
    PlayerReleaseUse {
        entity_id: EntityId,
    },
    PlayerRenameItem {
        entity_id: EntityId,
        name: String,
    },
    PlayerSetBeacon {
        entity_id: EntityId,
        primary: Option<i32>,
        secondary: Option<i32>,
    },
    PlayerSelectTrade {
        entity_id: EntityId,
        slot: i32,
    },
    PlayerMoveVehicle {
        entity_id: EntityId,
        position: Vec3,
        yaw: f32,
        pitch: f32,
        on_ground: bool,
    },
    PlayerPaddleBoat {
        entity_id: EntityId,
        left: bool,
        right: bool,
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
    PlayerChunkBatchReceived {
        entity_id: EntityId,
        desired_chunks_per_tick: f32,
    },
}

impl LevelAction {
    /// Returns the acting player's `EntityId` for direct `LevelRouter` dispatch.
    pub fn entity_id(&self) -> EntityId {
        match *self {
            Self::PlayerJoin { entity_id, .. }
            | Self::PlayerLeave { entity_id }
            | Self::PlayerMove { entity_id, .. }
            | Self::PlayerMovePacket { entity_id, .. }
            | Self::PlayerMoveStatus { entity_id, .. }
            | Self::PlayerInitialPositionSent { entity_id }
            | Self::PlayerAcceptTeleport { entity_id, .. }
            | Self::PlayerSelectSlot { entity_id, .. }
            | Self::PlayerSetCreativeSlot { entity_id, .. }
            | Self::PlayerContainerClick { entity_id, .. }
            | Self::PlayerDropItem { entity_id, .. }
            | Self::PlayerBreakBlock { entity_id, .. }
            | Self::PlayerUseItemOn { entity_id, .. }
            | Self::PlayerPlaceBlock { entity_id, .. }
            | Self::PlayerUseItem { entity_id, .. }
            | Self::PlayerClientInfo { entity_id, .. }
            | Self::PlayerInput { entity_id, .. }
            | Self::PlayerCommandState { entity_id, .. }
            | Self::PlayerPunch { entity_id }
            | Self::PlayerAbilities { entity_id, .. }
            | Self::PlayerContainerClose { entity_id, .. }
            | Self::PlayerPlaceRecipe { entity_id, .. }
            | Self::PlayerSignUpdate { entity_id, .. }
            | Self::PlayerContainerButtonClick { entity_id, .. }
            | Self::PlayerInteract { entity_id, .. }
            | Self::PlayerSwapHands { entity_id }
            | Self::PlayerReleaseUse { entity_id }
            | Self::PlayerRenameItem { entity_id, .. }
            | Self::PlayerSetBeacon { entity_id, .. }
            | Self::PlayerSelectTrade { entity_id, .. }
            | Self::PlayerMoveVehicle { entity_id, .. }
            | Self::PlayerPaddleBoat { entity_id, .. }
            | Self::PlayerChat { entity_id, .. }
            | Self::PlayerCommand { entity_id, .. }
            | Self::PlayerRespawn { entity_id }
            | Self::PlayerChunkBatchReceived { entity_id, .. } => entity_id,
            Self::PlayerAttack { attacker_id, .. } => attacker_id,
        }
    }
}

#[derive(Clone)]
enum LevelHandleInner {
    Single(mpsc::UnboundedSender<LevelAction>),
    Multi(LevelRouter),
}

/// Cloneable handle used by async network tasks to submit `LevelAction`s to either a
/// single `ServerLevel` (tests) or a multi-dimension `LevelRouter` (production).
#[derive(Clone)]
pub struct LevelHandle {
    inner: LevelHandleInner,
}

impl LevelHandle {
    pub fn from_router(router: LevelRouter) -> Self {
        Self {
            inner: LevelHandleInner::Multi(router),
        }
    }

    pub fn send(&self, action: LevelAction) {
        match &self.inner {
            LevelHandleInner::Single(tx) => {
                let _ = tx.send(action);
            }
            LevelHandleInner::Multi(router) => router.send(action),
        }
    }

    pub fn set_entity_route(&self, entity_id: EntityId, dim_id: &str) -> bool {
        match &self.inner {
            LevelHandleInner::Single(_) => true,
            LevelHandleInner::Multi(router) => router.set_entity_route(entity_id, dim_id),
        }
    }
}

/// Authoritative world state owned exclusively by the 20 TPS tick loop (zero gameplay locks).
pub struct ServerLevel {
    pub entities: EntityStore,
    pub(super) net: PacketBroadcaster,
    pub chunks: Arc<ChunkManager>,
    pub dimensions: HashMap<String, DimensionWorld>,
    pub gameplay_data: Arc<GameplayDataPack>,
    pub spawn_table: Arc<BiomeSpawnTable>,
    pub natural_spawning_enabled: bool,
    pub dragon_fight: EnderDragonFight,
    pub events: EventBus,
    pub commands: CommandTree,
    pub ops: HashSet<String>,
    pub enforce_op: bool,
    pub(super) default_game_mode: GameMode,
    /// Player dimension + position at the last activation pass (drives incremental EAR).
    pub(super) activation_players: HashMap<EntityId, (String, Vec3)>,
    /// Initial `ClientInformation` received before `PlayerJoin` is processed.
    pub(super) pending_player_client_info: HashMap<EntityId, (u8, u8)>,
    pub(super) sim_blocks: SimulationBlocks,
    pub metrics: Arc<TickMetrics>,
    transform_packets: Vec<OutboundPacket>,
    pub ai_budget: AiBudget,
    ai_work: AiWork,
    target_random: Option<crate::world::noise::LegacyRandomSource>,
    stroll_queue: ai_budget::WorkQueue,
    navigation_scratch: mob_ai::NavigationScratch,
    profile: profile::Profiler,
    collision_counts: HashMap<EntityId, usize>,
    pub current_tick: u64,
    pub day_time: i64,
    pub level_data: LevelData,
    pub(super) dragon_killed: Arc<std::sync::atomic::AtomicBool>,
    level_dat_path: Option<PathBuf>,
    player_data_dir: Option<PathBuf>,
    ops_path: Option<PathBuf>,
    pub(super) next_entity_id: Arc<AtomicI32>,
    shutdown_tx: watch::Sender<bool>,
    pub(super) coordinator_tx: Option<mpsc::UnboundedSender<CoordinatorEvent>>,
    action_rx: mpsc::UnboundedReceiver<LevelAction>,
    pub(super) pending_actions: Vec<LevelAction>,
    tick_deadline: Option<Instant>,
    pub autosave_interval_ticks: u64,
    pub tick_rate: TickRateManager,
    pub pause_when_empty_seconds: u64,
    empty_server_ticks: u64,
    paused_when_empty: bool,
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
                chunk_unload_delay_secs: crate::server::config::DEFAULT_CHUNK_UNLOAD_DELAY_SECS,
                runtime: DimensionRuntime::default(),
            },
        );
        let level = Self {
            entities: EntityStore::new(),
            net: PacketBroadcaster::new(),
            chunks,
            dimensions,
            gameplay_data: Arc::new(GameplayDataPack::empty()),
            spawn_table: Arc::new(BiomeSpawnTable::default_fallback()),
            natural_spawning_enabled: true,
            dragon_fight: EnderDragonFight::new(),
            events: EventBus::new(),
            commands: CommandTree::build_default(),
            ops: HashSet::new(),
            enforce_op: false,
            default_game_mode: GameMode::Creative,
            activation_players: HashMap::new(),
            pending_player_client_info: HashMap::new(),
            sim_blocks: SimulationBlocks::load(),
            metrics,
            transform_packets: Vec::with_capacity(2),
            ai_budget: AiBudget::default(),
            ai_work: AiWork::default(),
            target_random: None,
            stroll_queue: Default::default(),
            navigation_scratch: Default::default(),
            profile: profile::Profiler::default(),
            collision_counts: HashMap::new(),
            current_tick: 0,
            day_time: 1000,
            level_data: LevelData::default(),
            dragon_killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            level_dat_path: None,
            player_data_dir: None,
            ops_path: None,
            next_entity_id,
            shutdown_tx,
            coordinator_tx: None,
            action_rx,
            pending_actions: Vec::new(),
            tick_deadline: None,
            autosave_interval_ticks: DEFAULT_AUTOSAVE_INTERVAL_TICKS,
            tick_rate: TickRateManager::new(),
            pause_when_empty_seconds: 60,
            empty_server_ticks: 0,
            paused_when_empty: false,
        };
        (
            level,
            LevelHandle {
                inner: LevelHandleInner::Single(tx),
            },
        )
    }

    pub fn events_mut(&mut self) -> &mut EventBus {
        &mut self.events
    }

    pub fn set_gameplay_data(&mut self, data: Arc<GameplayDataPack>) {
        self.gameplay_data = data;
    }

    pub fn set_spawn_table(&mut self, table: Arc<BiomeSpawnTable>) {
        self.spawn_table = table;
    }

    pub fn add_op(&mut self, player_name: impl Into<String>) -> bool {
        self.ops.insert(player_name.into().to_ascii_lowercase())
    }

    pub fn remove_op(&mut self, player_name: &str) -> bool {
        self.ops.remove(&player_name.to_ascii_lowercase())
    }

    /// Sets the `ops.json` persistence file path (saved on `/save-all` and server shutdown).
    pub fn set_ops_path(&mut self, path: Option<PathBuf>) {
        self.ops_path = path;
    }

    /// Loads persisted operators from `ops.json` (accepts vanilla `[{"name": "...", "level": 4}]`
    /// or plain string array `["..."]`) and merges them into `self.ops`.
    pub fn load_ops_from_path(&mut self, path: &std::path::Path) {
        for name in load_ops_file(path) {
            self.add_op(name);
        }
    }

    /// Atomically persists the current operator set to `ops.json` when disk persistence is active.
    pub fn save_ops(&self) {
        let Some(path) = &self.ops_path else {
            return;
        };
        if let Some(dir) = path.parent()
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            warn!(path = %dir.display(), error = %e, "failed to create ops.json parent directory");
            return;
        }
        let mut names: Vec<&String> = self.ops.iter().collect();
        names.sort();
        let entries: Vec<serde_json::Value> = names
            .into_iter()
            .map(|name| {
                serde_json::json!({
                    "name": name,
                    "level": 4,
                    "bypassesPlayerLimit": false
                })
            })
            .collect();
        match serde_json::to_string_pretty(&entries) {
            Ok(json) => {
                let tmp = path.with_extension("json.tmp");
                if let Err(e) = std::fs::write(&tmp, json) {
                    warn!(path = %tmp.display(), error = %e, "failed to write temp ops.json");
                    return;
                }
                if let Err(e) = std::fs::rename(&tmp, path) {
                    warn!(path = %path.display(), error = %e, "failed to commit ops.json");
                    let _ = std::fs::remove_file(&tmp);
                }
            }
            Err(e) => {
                warn!(path = %path.display(), error = %e, "failed to serialize ops.json");
            }
        }
    }

    /// Broadcasts the updated operator set to all other `DimensionActor`s via `ServerCoordinator`.
    pub fn sync_ops_across_dimensions(&self) {
        if let Some(coord_tx) = &self.coordinator_tx {
            let ops: Vec<String> = self.ops.iter().cloned().collect();
            let _ = coord_tx.send(CoordinatorEvent::OpsUpdated {
                from_dim: self.primary_dimension_id().to_owned(),
                ops,
            });
        }
    }

    /// Partitions active chunks and entities of `dim_id` into disjoint `TickRegion`s
    /// using Union-Find over `TicketManager::entity_ticking_chunks()`.
    pub fn partition_regions(&mut self, dim_id: &str) -> Vec<TickRegion> {
        let active_chunks = self
            .dimensions
            .get_mut(dim_id)
            .map(|d| d.runtime.tickets.entity_ticking_chunks())
            .unwrap_or_default();
        RegionPartitioner::partition(
            &active_chunks,
            &self.entities,
            dim_id,
            DEFAULT_REGION_MERGE_DISTANCE,
        )
    }

    /// Applies loaded `LevelData` (world seed, time, spawn) and optional `level.dat` path.
    pub fn apply_level_data(&mut self, data: LevelData, path: Option<PathBuf>) {
        self.current_tick = data.game_time.max(0) as u64;
        self.day_time = data.day_time;
        let spawn = Vec3::new(
            f64::from(data.spawn_pos.x) + 0.5,
            f64::from(data.spawn_pos.y),
            f64::from(data.spawn_pos.z) + 0.5,
        );
        if let Some(ow) = self.dimensions.get_mut(DIM_OVERWORLD) {
            ow.spawn_pos = spawn;
        }
        self.level_data = data;
        self.level_dat_path = path;
    }

    /// Sets the shared `<world>/playerdata` directory independently of `level.dat` ownership,
    /// so Nether and End `DimensionActor`s persist player state on disconnect/shutdown.
    pub fn set_player_data_dir(&mut self, dir: Option<PathBuf>) {
        self.player_data_dir = dir;
    }

    /// Returns the authoritative Overworld spawn position derived from `DimensionWorld` / `LevelData`.
    pub fn overworld_spawn_pos(&self) -> Vec3 {
        if let Some(ow) = self.dimensions.get(DIM_OVERWORLD) {
            return ow.spawn_pos;
        }
        Vec3::new(
            f64::from(self.level_data.spawn_pos.x) + 0.5,
            f64::from(self.level_data.spawn_pos.y),
            f64::from(self.level_data.spawn_pos.z) + 0.5,
        )
    }

    /// Returns the primary dimension ID owned by this `ServerLevel` (the sole dimension for
    /// secondary `DimensionActor`s, or `DIM_OVERWORLD` otherwise).
    pub fn primary_dimension_id(&self) -> &str {
        if self.dimensions.len() == 1
            && let Some(id) = self.dimensions.keys().next()
        {
            return id.as_str();
        }
        DIM_OVERWORLD
    }

    /// Persists updated `level.dat` (game time, day time, spawn, seed) when disk persistence is active.
    pub fn save_level_data(&mut self) {
        self.level_data.game_time = self.current_tick as i64;
        self.level_data.day_time = self.day_time;
        self.level_data.dragon_killed |= self.dragon_killed.load(Ordering::Acquire);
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
            .with_player(entity_id, |p| {
                self.ops.contains(&p.name.to_ascii_lowercase())
            })
            .unwrap_or(false);
        if is_op {
            permission::ADMIN
        } else {
            permission::ALL
        }
    }

    /// Register before queuing the packet. A newer teleport supersedes any outstanding one.
    pub(super) fn send_player_position(
        &mut self,
        id: EntityId,
        position: Vec3,
        yaw: f32,
        pitch: f32,
    ) {
        let Some(player) = self.entities.player_mut(id) else {
            return;
        };
        player.movement_window = None;
        player.glide_step = None;
        player.glide_rockets.clear();
        player.teleport_sequence = player.teleport_sequence.checked_add(1).unwrap_or(2);
        player.pending_teleport_id = Some(player.teleport_sequence);
        let packet = ClientboundPlayerPositionPacket {
            teleport_id: player.teleport_sequence,
            position,
            delta_movement: Vec3::ZERO,
            yaw,
            pitch,
            relative_flags: 0,
        };
        self.send_to(
            id,
            OutboundPacket::new(ids::PLAY_CB_PLAYER_POSITION, packet.encode()),
        );
    }

    pub fn request_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub fn send_to(&self, entity_id: EntityId, pkt: OutboundPacket) {
        self.net.send_to(entity_id, pkt);
    }

    pub fn broadcast(&self, pkt: OutboundPacket) {
        self.net.broadcast(pkt);
    }

    pub fn broadcast_within_range(
        &self,
        origin: Vec3,
        excluded: EntityId,
        range_sq: f64,
        pkt: OutboundPacket,
    ) {
        self.net
            .broadcast_within_range(&self.entities, origin, excluded, range_sq, pkt);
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

    /// Configures the automatic save interval in ticks (`0` disables periodic autosave).
    pub fn set_autosave_interval(&mut self, ticks: u64) {
        self.autosave_interval_ticks = ticks;
    }

    /// Returns `true` if at least one player entity is currently online in this level.
    pub fn has_online_players(&self) -> bool {
        self.entities
            .query::<hecs::With<&EntityIdentity, &PlayerState>>()
            .iter()
            .next()
            .is_some()
    }

    /// Returns `true` if the server has entered empty-server pause mode.
    pub fn is_paused_when_empty(&self) -> bool {
        self.paused_when_empty
    }

    /// Returns `true` if every dimension in this level has reached the `EMPTY_DIMENSION_PAUSE_TICKS` threshold.
    pub fn is_dimension_empty_paused(&self, dim_id: &str) -> bool {
        self.dimensions
            .get(dim_id)
            .is_some_and(|d| d.runtime.empty_ticks >= EMPTY_DIMENSION_PAUSE_TICKS)
    }

    /// Broadcasts `PLAY_CB_SET_TIME` with the current game time and day time to all online players.
    pub fn broadcast_time_sync(&self) {
        let speed = if self.tick_rate.runs_normally() {
            1.0
        } else {
            0.0
        };
        self.broadcast(OutboundPacket::new(
            ids::PLAY_CB_SET_TIME,
            encode_set_time(self.current_tick as i64, self.day_time, speed),
        ));
    }

    /// Persists all online players, `ops.json`, `level.dat`, and dirty chunks in local dimensions.
    pub async fn autosave(&mut self) -> usize {
        self.save_all_players();
        self.save_ops();
        self.save_level_data();
        match self.save_local_dimensions().await {
            Ok(saved) => {
                if saved > 0 {
                    debug!(saved, tick = self.current_tick, "autosaved dirty chunks");
                }
                saved
            }
            Err(e) => {
                warn!(error = %e, "autosave failed to flush dirty chunks");
                0
            }
        }
    }

    /// Sets the deadline for the current tick so internal phases can query [`Self::have_time`].
    pub(crate) fn set_tick_deadline(&mut self, deadline: Option<Instant>) {
        self.tick_deadline = deadline;
    }

    /// Returns `true` if the current tick still has remaining time budget before the next deadline
    /// (or if no deadline is active, e.g. during direct test invocations).
    pub fn have_time(&self) -> bool {
        self.tick_deadline.is_none_or(|d| Instant::now() < d)
    }

    /// Runs the 20 TPS (`50ms/tick`) main world loop until `shutdown` becomes `true`.
    pub async fn run(mut self, mut shutdown: watch::Receiver<bool>) {
        let mut scheduler = TickScheduler::new(Instant::now());

        loop {
            self.tick_rate.sync_scheduler(&mut scheduler);

            // Sprint mode: advance ticks immediately with zero sleep until sprint finishes or shutdown.
            if self.tick_rate.is_sprinting() {
                if *shutdown.borrow() {
                    break;
                }
                while let Ok(action) = self.action_rx.try_recv() {
                    self.pending_actions.push(action);
                }
                self.set_tick_deadline(None);
                self.tick().await;
                if !self.tick_rate.is_sprinting() {
                    scheduler.reset_deadline(Instant::now());
                }
                tokio::task::yield_now().await;
                continue;
            }

            let sleep =
                tokio::time::sleep_until(tokio::time::Instant::from_std(scheduler.next_deadline()));
            tokio::pin!(sleep);

            tokio::select! {
                biased;
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = &mut sleep => {
                    let was_paused = self.paused_when_empty;
                    scheduler.begin_tick(Instant::now());
                    self.set_tick_deadline(Some(scheduler.next_deadline()));
                    self.tick().await;
                    self.set_tick_deadline(None);
                    if was_paused && !self.paused_when_empty {
                        scheduler.reset_deadline(Instant::now());
                    }
                }
                Some(action) = self.action_rx.recv() => {
                    self.pending_actions.push(action);
                }
            }
        }

        // Drain any remaining queued actions before saving on shutdown.
        while let Ok(action) = self.action_rx.try_recv() {
            self.pending_actions.push(action);
        }
        self.drain_pending_actions().await;
        self.save_all_players();
        self.save_level_data();
        match self.save_all_dimensions().await {
            Ok(saved) if saved > 0 => debug!(saved, "saved dirty chunks across all dimensions"),
            Ok(_) => {}
            Err(e) => warn!(error = %e, "failed to save dirty chunks on level shutdown"),
        }
        self.shutdown_all_dimensions();
    }

    /// Processes all currently queued `pending_actions` (used at tick start and on graceful shutdown).
    pub(super) async fn drain_pending_actions(&mut self) {
        let actions = std::mem::take(&mut self.pending_actions);
        for action in actions {
            self.process_action(action).await;
        }
    }

    /// Executes one deterministic world tick following vanilla `ServerLevel.tick` phase order:
    /// 1. Pending player actions
    /// 2. Weather & world time
    /// 3. Scheduled ticks (`block_ticks` then `fluid_ticks`)
    /// 4. Chunk source ticks (random blocks, natural spawning, time-budgeted idle chunk sweep)
    /// 5. Block events (`run_block_events`)
    /// 6. Entities (dragon fight, activation, players, items/xp/fluids/vehicles/villagers/mobs/projectiles, falling blocks, primed TNT)
    /// 7. Block entities (furnaces, workstations, hoppers, pressure plates)
    /// 8. Sync & flush (`flush_dirty_transforms`)
    pub async fn tick(&mut self) {
        let start = Instant::now();
        self.profile.begin(start);
        self.ai_work = AiWork::default();
        self.net.begin_tick_batch();

        // 1. Input batch processing (always runs, even when frozen or empty-paused)
        let mut drained = 0usize;
        while drained < MAX_ACTIONS_PER_TICK
            && let Ok(action) = self.action_rx.try_recv()
        {
            self.pending_actions.push(action);
            drained += 1;
        }
        self.profile
            .count(TickPhase::Input, self.pending_actions.len());
        self.drain_pending_actions().await;
        self.profile.mark(TickPhase::Input);

        // Whole-server empty pause (vanilla `pauseWhenEmptySeconds`):
        // autosave once on entering pause, then only sweep idle chunks & accept joins.
        if self.has_online_players() {
            self.empty_server_ticks = 0;
            self.paused_when_empty = false;
        } else if self.pause_when_empty_seconds > 0 {
            let pause_threshold = self
                .pause_when_empty_seconds
                .saturating_mul(u64::from(crate::core::TICKS_PER_SECOND));
            self.empty_server_ticks = self.empty_server_ticks.saturating_add(1);
            if self.empty_server_ticks >= pause_threshold {
                if !self.paused_when_empty {
                    self.paused_when_empty = true;
                    let _ = self.autosave().await;
                }
                self.sweep_idle_chunks().await;
                self.profile.mark(TickPhase::Pause);
                self.finish_replication();
                self.profile.finish();
                let elapsed_ns = start.elapsed().as_nanos() as u64;
                self.metrics.record_tick(elapsed_ns);
                return;
            }
        }

        // Per-dimension `emptyTime` tracking (vanilla `ServerLevel.EMPTY_TIME_NO_TICK = 300`).
        let mut player_query = self
            .entities
            .query::<hecs::With<&EntityIdentity, &PlayerState>>();
        let player_dims: HashSet<&str> = player_query
            .iter()
            .map(|ident| ident.dimension.as_str())
            .collect();
        for (dim_id, dim) in &mut self.dimensions {
            if player_dims.contains(dim_id.as_str()) || dim.runtime.tickets.ticket_count() > 0 {
                dim.runtime.empty_ticks = 0;
            } else {
                dim.runtime.empty_ticks = dim.runtime.empty_ticks.saturating_add(1);
            }
        }
        drop(player_query);
        let all_dims_empty_paused = !self.dimensions.is_empty()
            && self
                .dimensions
                .values()
                .all(|d| d.runtime.empty_ticks >= EMPTY_DIMENSION_PAUSE_TICKS);

        self.profile.mark(TickPhase::Pause);
        // Frozen world (`TickRateManager`): keep player responsiveness & transforms,
        // pause world time, weather, scheduled ticks, and non-player simulation.
        if !self.tick_rate.runs_normally() {
            self.profile
                .count(TickPhase::Partitions, self.entities.len());
            self.sync_dimension_entity_partitions();
            self.profile.mark(TickPhase::Partitions);
            self.tick_player_mining().await;
            self.profile.mark(TickPhase::Mining);
            self.flush_dirty_transforms();
            self.finish_replication();
            self.profile.finish();
            let elapsed_ns = start.elapsed().as_nanos() as u64;
            self.metrics.record_tick(elapsed_ns);
            return;
        }

        // 2. Weather & time progression
        self.tick_weather().await;
        self.current_tick += 1;
        self.day_time += 1;
        self.profile.mark(TickPhase::Clock);
        self.profile
            .count(TickPhase::Partitions, self.entities.len());
        self.sync_dimension_entity_partitions();
        self.profile.mark(TickPhase::Partitions);

        // Periodic client time sync every 20 ticks (secondary dimensions receive SyncClock from Overworld).
        if self.current_tick.is_multiple_of(TIME_SYNC_INTERVAL_TICKS)
            && (self.coordinator_tx.is_none() || self.primary_dimension_id() == DIM_OVERWORLD)
        {
            self.broadcast_time_sync();
            self.profile.mark(TickPhase::Clock);
        }

        // 3. Scheduled ticks (vanilla order: block_ticks -> fluid_ticks)
        self.process_block_ticks().await;
        self.process_fluid_ticks().await;
        self.profile.mark(TickPhase::ScheduledBlocks);

        // 4. Chunk source ticks (player chunk streaming, random ticks, natural spawning, idle chunk sweep)
        self.tick_player_chunk_loaders();
        self.profile.mark(TickPhase::ChunkStreaming);
        self.tick_random_blocks().await;
        if !all_dims_empty_paused {
            self.tick_natural_spawning().await;
        }
        self.sweep_idle_chunks().await;

        // 5. Block events (deduplicated FIFO, e.g. pistons)
        self.run_block_events().await;
        self.profile.mark(TickPhase::WorldSimulation);

        // 6. Entities & 7. Block entities (paused when all dimensions exceed emptyTime >= 300)
        if !all_dims_empty_paused {
            self.tick_dragon_fight().await;
            self.profile.mark(TickPhase::WorldSimulation);
            let living = systems::cooldown::tick_cooldowns(&mut self.entities);
            self.profile.count(TickPhase::Cooldowns, living);
            self.profile.mark(TickPhase::Cooldowns);
            self.update_entity_activation();
            self.profile.mark(TickPhase::Activation);
            self.tick_player_mining().await;
            self.profile.mark(TickPhase::Mining);
            self.tick_player_survival();
            self.tick_glide_rockets();
            self.profile.mark(TickPhase::Survival);
            self.tick_environment().await;
            self.profile.mark(TickPhase::Environment);
            let pushed = systems::movement::push_by_fluids(
                &mut self.entities,
                world_sim::DimChunkCache::new(&self.dimensions, &self.chunks),
            );
            self.profile.count(TickPhase::FluidPush, pushed);
            self.profile.mark(TickPhase::FluidPush);
            self.tick_item_entities();
            self.profile.mark(TickPhase::Items);
            self.tick_experience_orbs();
            self.profile.mark(TickPhase::Experience);
            self.tick_vehicles();
            self.profile.mark(TickPhase::Vehicles);
            self.tick_villager_restock();
            self.profile.mark(TickPhase::Villagers);
            self.tick_mobs().await;
            self.tick_parrots();
            self.tick_pandas();
            self.profile.mark(TickPhase::MobAi);
            self.tick_projectiles().await;
            self.profile.mark(TickPhase::Projectiles);
            self.tick_falling_blocks().await;
            self.profile.mark(TickPhase::FallingBlocks);
            self.tick_primed_tnt().await;
            self.profile.mark(TickPhase::Tnt);

            // 7. Block entities & open container validity
            self.tick_piston_moves().await;
            self.tick_open_menus().await;
            self.tick_active_furnaces().await;
            self.tick_workstations().await;
            self.tick_hoppers().await;
            self.tick_pressure_plates().await;
            self.profile.mark(TickPhase::BlockEntities);
        }

        // 8. Sync & batch flush
        self.flush_dirty_transforms();
        self.finish_replication();

        // Consume one sprint tick if tick-sprinting is active.
        self.tick_rate.consume_sprint_tick();

        // Periodic autosave (players, ops, level.dat, dirty chunks) every `autosave_interval_ticks`.
        if self.autosave_interval_ticks > 0
            && self.current_tick > 0
            && self
                .current_tick
                .is_multiple_of(self.autosave_interval_ticks)
        {
            let _ = self.autosave().await;
            self.profile.mark(TickPhase::Autosave);
        }

        self.profile.finish();
        let elapsed_ns = start.elapsed().as_nanos() as u64;
        let tick = self.metrics.record_tick(elapsed_ns);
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
        let previous = self.action_stack_before_edit(&action);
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
                self.handle_player_move_checked(entity_id, position, yaw, pitch, on_ground, false)
                    .await;
            }
            LevelAction::PlayerMovePacket {
                entity_id,
                position,
                yaw,
                pitch,
                flags,
            } => {
                self.handle_player_move_checked(
                    entity_id,
                    position,
                    yaw,
                    pitch,
                    flags & 1 != 0,
                    flags & 2 != 0,
                )
                .await;
            }
            LevelAction::PlayerMoveStatus {
                entity_id,
                yaw,
                pitch,
                on_ground,
            } => {
                self.handle_player_move_status(entity_id, yaw, pitch, on_ground);
            }
            LevelAction::PlayerInitialPositionSent { entity_id } => {
                if let Some(player) = self.entities.player_mut(entity_id)
                    && player.teleport_sequence == 1
                {
                    player.pending_teleport_id = Some(1);
                }
            }
            LevelAction::PlayerAcceptTeleport {
                entity_id,
                teleport_id,
            } => {
                if let Some(player) = self.entities.player_mut(entity_id)
                    && player.pending_teleport_id == Some(teleport_id)
                {
                    player.pending_teleport_id = None;
                }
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
                state_id,
                slot,
                button,
                mode,
            } => {
                self.handle_container_click(entity_id, container_id, state_id, slot, button, mode)
                    .await
            }
            LevelAction::PlayerDropItem { entity_id, all } => self.handle_drop_item(entity_id, all),
            LevelAction::PlayerBreakBlock {
                entity_id,
                action,
                pos,
                sequence,
            } => {
                self.handle_break_block(entity_id, action, pos, sequence)
                    .await;
            }
            LevelAction::PlayerUseItemOn { entity_id, packet } => {
                self.handle_place_block(
                    entity_id,
                    packet.hand,
                    packet.pos,
                    packet.direction,
                    packet.click_x,
                    packet.click_y,
                    packet.click_z,
                    true,
                    packet.sequence,
                )
                .await;
            }
            LevelAction::PlayerPlaceBlock {
                entity_id,
                hand,
                pos,
                direction,
                click_x,
                click_y,
                click_z,
                inside: _,
                sequence,
            } => {
                self.handle_place_block(
                    entity_id, hand, pos, direction, click_x, click_y, click_z, false, sequence,
                )
                .await;
            }
            LevelAction::PlayerUseItem {
                entity_id,
                hand,
                sequence,
                y_rot,
                x_rot,
            } => {
                self.handle_use_item(entity_id, hand, sequence, y_rot, x_rot)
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
            } => self.handle_player_attack(attacker_id, target_id).await,
            LevelAction::PlayerRespawn { entity_id } => self.handle_player_respawn(entity_id).await,
            LevelAction::PlayerChunkBatchReceived {
                entity_id,
                desired_chunks_per_tick,
            } => {
                let dim_id = self.entity_dimension(entity_id).to_owned();
                if let Some(dim) = self.dimensions.get_mut(&dim_id) {
                    dim.runtime
                        .chunk_loader
                        .on_chunk_batch_received(entity_id, desired_chunks_per_tick);
                }
            }
            LevelAction::PlayerClientInfo {
                entity_id,
                skin_parts,
                main_hand,
                view_distance,
            } => self.handle_client_info(entity_id, skin_parts, main_hand, view_distance),
            LevelAction::PlayerInput { entity_id, flags } => {
                self.handle_player_input(entity_id, flags)
            }
            LevelAction::PlayerCommandState {
                entity_id,
                action,
                data,
            } => self.handle_player_command_state(entity_id, action, data),
            LevelAction::PlayerPunch { entity_id } => self.handle_player_punch(entity_id),
            LevelAction::PlayerAbilities { entity_id, flags } => {
                self.handle_player_abilities(entity_id, flags)
            }
            LevelAction::PlayerContainerClose {
                entity_id,
                container_id,
            } => self.handle_container_close(entity_id, container_id).await,
            LevelAction::PlayerPlaceRecipe {
                entity_id,
                container_id,
                recipe_display_id,
                use_max_items,
            } => {
                self.handle_place_recipe(entity_id, container_id, recipe_display_id, use_max_items)
                    .await
            }
            LevelAction::PlayerSignUpdate {
                entity_id,
                pos,
                is_front_text,
                lines,
            } => {
                self.handle_sign_update(entity_id, pos, is_front_text, lines)
                    .await
            }
            LevelAction::PlayerContainerButtonClick {
                entity_id,
                container_id,
                button_id,
            } => {
                self.handle_container_button_click(entity_id, container_id, button_id)
                    .await
            }
            LevelAction::PlayerInteract {
                entity_id,
                target_id,
                hand,
            } => {
                self.handle_player_interact(entity_id, target_id, hand)
                    .await
            }
            LevelAction::PlayerSwapHands { entity_id } => self.handle_swap_hands(entity_id),
            LevelAction::PlayerReleaseUse { entity_id } => self.handle_release_use(entity_id),
            LevelAction::PlayerRenameItem { entity_id, name } => {
                self.handle_rename_item(entity_id, name).await;
            }
            LevelAction::PlayerSetBeacon {
                entity_id,
                primary,
                secondary,
            } => {
                self.handle_set_beacon(entity_id, primary, secondary).await;
            }
            LevelAction::PlayerSelectTrade { entity_id, slot } => {
                self.handle_select_trade(entity_id, slot).await;
            }
            LevelAction::PlayerMoveVehicle {
                entity_id,
                position,
                yaw,
                pitch,
                on_ground,
            } => {
                self.handle_move_vehicle(entity_id, position, yaw, pitch, on_ground);
            }
            LevelAction::PlayerPaddleBoat {
                entity_id,
                left,
                right,
            } => {
                self.handle_paddle_boat(entity_id, left, right);
            }
        }
        if let Some((id, slot, before)) = previous
            && self.with_player(id, |p| p.inventory.get(slot) != &before) == Some(true)
        {
            self.cancel_player_actions(id);
        }
    }

    fn handle_player_join(
        &mut self,
        entity_id: EntityId,
        uuid: Uuid,
        name: String,
        properties: Vec<ProfileProperty>,
        view_distance: i32,
        tx: OutboundSender,
    ) {
        let primary_dim = self.primary_dimension_id().to_owned();
        let default_spawn = self
            .dimensions
            .get(&primary_dim)
            .map(|d| d.spawn_pos)
            .unwrap_or_else(|| self.overworld_spawn_pos());
        let mut bundle = PlayerBundle::new(
            entity_id,
            uuid,
            name.clone(),
            properties.clone(),
            primary_dim,
            default_spawn,
            view_distance,
        );
        bundle.player.game_mode = self.default_game_mode;
        bundle.player.flying = self.default_game_mode == GameMode::Spectator;
        if self.default_game_mode != GameMode::Creative {
            bundle.player.inventory = crate::entity::Inventory::new();
        }
        self.load_player(&mut bundle);
        if let Some((skin_parts, main_hand)) = self.pending_player_client_info.remove(&entity_id) {
            bundle.player.skin_parts = skin_parts;
            bundle.player.main_hand = main_hand;
        }
        bundle.player.current_chunk = bundle.transform.position.block_pos().chunk_pos();

        let join_game_mode = bundle.player.game_mode as u8;
        let _ = tx.send(OutboundPacket::new(
            ids::PLAY_CB_PLAYER_INFO_UPDATE,
            encode_player_info_add_with_gamemode(uuid, &name, &properties, join_game_mode, true),
        ));

        let newcomer_info = OutboundPacket::new(
            ids::PLAY_CB_PLAYER_INFO_UPDATE,
            encode_player_info_add_with_gamemode(uuid, &name, &properties, join_game_mode, true),
        );

        // Exchange global tab-list entries (`PlayerInfoUpdate`) with all online players.
        for (ident, p) in self
            .entities
            .query::<(&EntityIdentity, &PlayerState)>()
            .iter()
        {
            let _ = tx.send(OutboundPacket::new(
                ids::PLAY_CB_PLAYER_INFO_UPDATE,
                encode_player_info_add_with_gamemode(
                    ident.uuid,
                    &p.name,
                    &p.properties,
                    p.game_mode as u8,
                    true,
                ),
            ));
            if let Some(other_tx) = self.net.get(ident.id) {
                let _ = other_tx.send(newcomer_info.clone());
            }
        }

        let join_dim = bundle.identity.dimension.clone();
        let join_chunk = bundle.player.current_chunk;
        let join_vd = bundle.player.view_distance;
        self.entities.spawn_bundle(entity_id, uuid, bundle);
        self.net.insert(entity_id, tx.clone());
        if let Some(dim) = self.dimensions.get_mut(&join_dim) {
            let initial_r = initial_login_chunk_radius(&join_dim, join_vd);
            let mut already_sent = HashSet::new();
            for dz in -initial_r..=initial_r {
                for dx in -initial_r..=initial_r {
                    already_sent.insert(ChunkPos::new(join_chunk.x + dx, join_chunk.z + dz));
                }
            }
            dim.runtime
                .add_player_view(entity_id, join_chunk, join_vd, already_sent);
        }
        if let Some(coord_tx) = &self.coordinator_tx {
            let _ = coord_tx.send(CoordinatorEvent::PlayerJoinedGlobal {
                entity_id,
                uuid,
                name: name.clone(),
                properties,
                dim_id: join_dim.clone(),
                tx,
            });
        }
        // Synchronize spatial visibility within tracking range (emits bundled AddEntity/Data/Equipment).
        self.sync_dimension_tracker(&join_dim);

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
        self.sync_restored_player_state(entity_id);
        self.sync_player_metadata_to_self(entity_id);
        self.sync_weather_to_player(entity_id);

        let mut ev = PlayerJoinEvent {
            entity_id,
            uuid,
            name: name.clone(),
            join_message: Some(format!("{name} joined the game")),
        };
        self.events.dispatch(&mut ev);
        if let Some(msg) = ev.join_message {
            self.broadcast_system_chat(&msg);
            if let Some(coord_tx) = &self.coordinator_tx {
                let _ = coord_tx.send(CoordinatorEvent::GlobalSystemChat {
                    from_dim: join_dim,
                    message: msg,
                });
            }
        }
    }

    fn handle_player_leave(&mut self, entity_id: EntityId) {
        self.cancel_player_actions(entity_id);
        if let Some(menu) = self
            .entities
            .player_mut(entity_id)
            .and_then(|p| p.open_menu.take())
        {
            self.return_menu_items(entity_id, menu);
        }
        self.save_player(entity_id);
        self.net.remove(entity_id);
        let Some((removed_dim, removed_uuid, removed_name)) = self
            .entities
            .query_one::<(&EntityIdentity, Option<&PlayerState>)>(entity_id)
            .get()
            .ok()
            .map(|(ident, player)| {
                (
                    ident.dimension.clone(),
                    ident.uuid,
                    player.map(|p| p.name.clone()),
                )
            })
        else {
            return;
        };
        self.entities.despawn(entity_id);
        let observers = self
            .dimensions
            .get_mut(&removed_dim)
            .map(|d| {
                d.runtime.remove_player_view(entity_id, self.current_tick);
                d.runtime.tracker.remove_entity(entity_id)
            })
            .unwrap_or_default();
        if !observers.is_empty() {
            self.net.send_to_many(
                observers,
                OutboundPacket::new(
                    ids::PLAY_CB_REMOVE_ENTITIES,
                    encode_remove_entities(&[entity_id]),
                ),
            );
        }
        if let Some(player_name) = removed_name {
            self.broadcast(OutboundPacket::new(
                ids::PLAY_CB_PLAYER_INFO_REMOVE,
                encode_player_info_remove(&[removed_uuid]),
            ));
            if let Some(coord_tx) = &self.coordinator_tx {
                let _ = coord_tx.send(CoordinatorEvent::PlayerLeftGlobal {
                    entity_id,
                    uuid: removed_uuid,
                    from_dim: removed_dim.clone(),
                });
            }
            let mut ev = PlayerQuitEvent {
                entity_id,
                uuid: removed_uuid,
                name: player_name.clone(),
                quit_message: Some(format!("{player_name} left the game")),
            };
            self.events.dispatch(&mut ev);
            if let Some(msg) = ev.quit_message {
                self.broadcast_system_chat(&msg);
                if let Some(coord_tx) = &self.coordinator_tx {
                    let _ = coord_tx.send(CoordinatorEvent::GlobalSystemChat {
                        from_dim: removed_dim,
                        message: msg,
                    });
                }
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
        horizontal_collision: bool,
    ) {
        let Some(from) = self.entities.position(entity_id) else {
            return;
        };
        if self
            .with_player(entity_id, |p| p.pending_teleport_id.is_some())
            .unwrap_or(false)
        {
            return;
        }

        // Passenger positions follow the vehicle, including when a separate rotation packet arrives.
        if self
            .with_player(entity_id, |p| p.riding_vehicle_id.is_some())
            .unwrap_or(false)
        {
            self.handle_player_move_status(entity_id, yaw, pitch, on_ground);
            return;
        }
        let mut ev = PlayerMoveEvent {
            entity_id,
            from,
            to: position,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        let rotated = self.entity_transform(entity_id).is_some_and(|tf| {
            yaw.is_some_and(|y| y != tf.yaw) || pitch.is_some_and(|p| p != tf.pitch)
        });
        let contact = (!ev.cancelled
            && player_movement::valid_motion(from, ev.to, yaw, pitch)
            && self.within_move_budget(entity_id, entity_id, from, ev.to, rotated))
        .then(|| self.player_contact(entity_id, from, ev.to, on_ground))
        .flatten();
        let Some(contact) = contact else {
            if let Some(tf) = self.entity_transform(entity_id) {
                self.send_player_position(entity_id, from, tf.yaw, tf.pitch);
            }
            return;
        };
        let on_ground = contact.grounded;
        let was_on_ground = self
            .entity_transform(entity_id)
            .is_some_and(|tf| tf.on_ground);
        self.handle_player_move(entity_id, ev.to, yaw, pitch, on_ground);
        self.check_glide_impact(
            entity_id,
            from,
            ev.to,
            horizontal_collision && ev.to == position,
        );

        // Movement is summed here and charged once per survival tick. A ground jump is
        // detected as leaving the ground while rising; water and vehicle moves never jump.
        let sprinting = self
            .with_player(entity_id, |p| p.sprinting)
            .unwrap_or(false);
        if let Some(player) = self.entities.player_mut(entity_id) {
            player.move_delta.x += ev.to.x - from.x;
            player.move_delta.y += ev.to.y - from.y;
            player.move_delta.z += ev.to.z - from.z;
            if was_on_ground && !on_ground && ev.to.y > from.y && !contact.water {
                player.jump_exhaustion += if sprinting {
                    crate::entity::hunger::EXHAUSTION_SPRINT_JUMP
                } else {
                    crate::entity::hunger::EXHAUSTION_JUMP
                };
            }
        }
        let fall_damage = if let Some(living) = self.entities.living_mut(entity_id) {
            crate::entity::physics::track_fall(
                &mut living.fall_distance,
                ev.to.y - from.y,
                on_ground,
                contact.reset_fall,
                contact.surface,
            )
        } else {
            0.0
        };

        if fall_damage > 0.0 {
            self.hurt(entity_id, None, DamageKind::Fall, fall_damage);
        }

        self.check_player_portal_trigger(entity_id).await;
    }

    /// Applies a rotation and/or `on_ground` status update without changing position
    /// (`ServerboundMovePlayerPacket.Rot` / `StatusOnly`).
    pub fn handle_player_move_status(
        &mut self,
        entity_id: EntityId,
        yaw: Option<f32>,
        pitch: Option<f32>,
        on_ground: bool,
    ) {
        let Some(pos) = self.entities.position(entity_id) else {
            return;
        };
        if !player_movement::valid_motion(pos, pos, yaw, pitch) {
            return;
        }
        let rotated = self.entity_transform(entity_id).is_some_and(|tf| {
            yaw.is_some_and(|y| y != tf.yaw) || pitch.is_some_and(|p| p != tf.pitch)
        });
        if self
            .with_player(entity_id, |p| p.riding_vehicle_id.is_none())
            .unwrap_or(false)
            && !self.within_move_budget(entity_id, entity_id, pos, pos, rotated)
        {
            return;
        }
        let Some(contact) = self.player_contact(entity_id, pos, pos, on_ground) else {
            return;
        };
        let Some((tf, living)) = self
            .entities
            .query_one_mut::<(&mut Transform, &mut LivingStats)>(entity_id)
        else {
            return;
        };
        tf.set_transform(pos, yaw, pitch, contact.grounded);
        let fall_damage = crate::entity::physics::track_fall(
            &mut living.fall_distance,
            0.,
            contact.grounded,
            contact.reset_fall,
            contact.surface,
        );
        if fall_damage > 0.0 {
            self.hurt(entity_id, None, DamageKind::Fall, fall_damage);
        }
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
        let Some((ident, tf, player)) =
            self.entities
                .query_one_mut::<(&EntityIdentity, &mut Transform, Option<&mut PlayerState>)>(
                    entity_id,
                )
        else {
            return;
        };
        tf.set_transform(position, yaw, pitch, on_ground);
        let dim_id = ident.dimension.clone();

        let chunk_change = player.and_then(|p| {
            let next_chunk = position.block_pos().chunk_pos();
            if next_chunk != p.current_chunk {
                let old_chunk = p.current_chunk;
                p.current_chunk = next_chunk;
                Some((old_chunk, next_chunk, p.view_distance))
            } else {
                None
            }
        });

        if let Some(dim) = self.dimensions.get_mut(&dim_id) {
            dim.runtime
                .tracker
                .update_entity_position(entity_id, position);
            if let Some((_old_chunk, new_chunk, radius)) = chunk_change {
                dim.runtime.update_player_view(
                    entity_id,
                    new_chunk,
                    radius,
                    &self.net,
                    self.current_tick,
                );
            }
        }
    }

    /// Advances every dimension's `PlayerChunkLoaderManager` without blocking the tick loop.
    fn tick_player_chunk_loaders(&mut self) {
        for dim in self.dimensions.values_mut() {
            let chunks = Arc::clone(&dim.chunks);
            self.profile.count(
                TickPhase::ChunkStreaming,
                dim.runtime.chunk_loader.player_count(),
            );
            dim.runtime.chunk_loader.tick(&chunks, &self.net);
        }
    }

    fn handle_player_chat(&self, entity_id: EntityId, message: String) {
        let player_name = self
            .with_player(entity_id, |p| p.name.clone())
            .unwrap_or_else(|| "Unknown".to_owned());

        let mut ev = PlayerChatEvent {
            entity_id,
            player_name,
            message,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        if !ev.cancelled {
            let formatted = format!("<{}> {}", ev.player_name, ev.message);
            self.broadcast_system_chat(&formatted);
            if let Some(coord_tx) = &self.coordinator_tx {
                let from_dim = self.entity_dimension(entity_id).to_owned();
                let _ = coord_tx.send(CoordinatorEvent::GlobalSystemChat {
                    from_dim,
                    message: formatted,
                });
            }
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

    /// Builds the raw spawn packet sequence (`AddEntity` + initial metadata/equipment + `RotateHead`
    /// for players) for an entity entering a player's view, without outer `BundleDelimiter` framing.
    fn build_entity_spawn_packets(&self, target_id: EntityId) -> Vec<OutboundPacket> {
        let mut q = self.entities.query_one::<(
            &EntityIdentity,
            &Transform,
            &Velocity,
            Option<&ItemEntityData>,
            Option<&PlayerState>,
            Option<&HandEquipment>,
            Option<&CreeperState>,
            Option<&ProjectileData>,
            Option<&ExperienceOrbData>,
            Option<&FallingBlockData>,
            Option<&MobCore>,
            Option<&VillagerState>,
            Option<&Ageable>,
            Option<&VehicleData>,
        )>(target_id);
        let Ok((
            ident,
            tf,
            vel,
            item_opt,
            player_opt,
            hand_opt,
            creeper_opt,
            proj_opt,
            orb_opt,
            falling_opt,
            mob_opt,
            villager_opt,
            age_opt,
            vehicle_opt,
        )) = q.get()
        else {
            return Vec::new();
        };
        let spawn_data = if let Some(proj) = proj_opt {
            proj.shooter_id.unwrap_or(0)
        } else if let Some(orb) = orb_opt {
            orb.value
        } else if let Some(fb) = falling_opt {
            fb.block_state_id as i32
        } else {
            0
        };
        let mut pkts = Vec::with_capacity(4);
        pkts.push(OutboundPacket::new(
            ids::PLAY_CB_ADD_ENTITY,
            encode_add_entity_full(
                ident.id,
                ident.uuid,
                ident.entity_type_id as i32,
                tf.position,
                vel.0,
                tf.yaw,
                tf.pitch,
                tf.yaw,
                spawn_data,
            ),
        ));
        if proj_opt.is_some() {
            pkts.push(OutboundPacket::new(
                ids::PLAY_CB_SET_ENTITY_MOTION,
                encode_set_entity_motion(ident.id, vel.0),
            ));
        }
        if let Some(orb) = orb_opt
            && let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
                ident.id,
                &[(
                    8,
                    crate::protocol::entity_data::EntityDataValue::VarInt(orb.value),
                )],
            )
        {
            pkts.push(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
        }
        if let Some(item) = item_opt
            && let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
                ident.id,
                &[(
                    crate::protocol::entity_data::DATA_ITEM,
                    crate::protocol::entity_data::EntityDataValue::ItemStack(item.stack.clone()),
                )],
            )
        {
            pkts.push(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
        }
        let is_player = if let Some(p) = player_opt {
            let use_flags = self
                .item_use(target_id)
                .map_or(0, |session| session.living_flags());
            if let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
                ident.id,
                &[
                    (
                        crate::protocol::entity_data::DATA_SHARED_FLAGS,
                        crate::protocol::entity_data::EntityDataValue::Byte(
                            p.shared_flags(
                                self.entities
                                    .living(target_id)
                                    .is_some_and(|l| l.fire_ticks > 0),
                            ),
                        ),
                    ),
                    (
                        crate::protocol::entity_data::DATA_POSE,
                        crate::protocol::entity_data::EntityDataValue::Pose(p.pose()),
                    ),
                    (
                        crate::protocol::entity_data::DATA_LIVING_FLAGS,
                        crate::protocol::entity_data::EntityDataValue::Byte(use_flags),
                    ),
                    (
                        crate::protocol::entity_data::DATA_SKIN_PARTS,
                        crate::protocol::entity_data::EntityDataValue::Byte(p.skin_parts),
                    ),
                    (
                        crate::protocol::entity_data::DATA_MAIN_HAND,
                        crate::protocol::entity_data::EntityDataValue::HumanoidArm(p.main_hand),
                    ),
                    parrot_ai::shoulder_entry(p, 0),
                    parrot_ai::shoulder_entry(p, 1),
                ],
            ) {
                pkts.push(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
            }
            true
        } else {
            false
        };
        let mut equipment = Vec::new();
        if let Some(hand) = hand_opt {
            if !hand.main_hand.is_empty() {
                equipment.push((0, hand.main_hand.clone()));
            }
            if !hand.off_hand.is_empty() {
                equipment.push((1, hand.off_hand.clone()));
            }
        }
        if let Some(head) = self
            .entities
            .get_comp::<crate::entity::components::HeadEquipment>(target_id)
            && !head.0.is_empty()
        {
            equipment.push((5, head.0.clone()));
        }
        if let Some(sulfur) = self
            .entities
            .get_comp::<crate::entity::components::SulfurCubeState>(target_id)
            && !sulfur.body_item.is_empty()
        {
            equipment.push((6, sulfur.body_item.clone()));
        }
        let mut mob_metadata = Vec::new();
        if let Some(b) = self
            .entities
            .get_comp::<crate::entity::components::PolarBearState>(target_id)
        {
            mob_metadata.push((
                18,
                crate::protocol::entity_data::EntityDataValue::Boolean(b.standing),
            ));
        }
        if let Some(t) = self
            .entities
            .get_comp::<crate::entity::aquatic::TurtleState>(target_id)
        {
            mob_metadata.push((
                17,
                crate::protocol::entity_data::EntityDataValue::Boolean(t.egg),
            ));
            mob_metadata.push((
                18,
                crate::protocol::entity_data::EntityDataValue::Boolean(t.digging > 0),
            ));
        }
        if let Some(s) = self
            .entities
            .get_comp::<crate::entity::components::SnifferState>(target_id)
        {
            use crate::protocol::entity_data::EntityDataValue as Data;
            mob_metadata.extend([
                (17, Data::SnifferState(s.phase as i32)),
                (18, Data::VarInt(s.drop_tick)),
            ]);
        }
        if let Some(a) = self
            .entities
            .get_comp::<crate::entity::components::AllayState>(target_id)
        {
            use crate::protocol::entity_data::EntityDataValue as Data;
            mob_metadata.extend([
                (16, Data::Boolean(a.jukebox.is_some())),
                (17, Data::Boolean(a.cooldown == 0)),
            ]);
        }
        if let Some(p) = self
            .entities
            .get_comp::<crate::entity::components::PiglinState>(target_id)
        {
            use crate::protocol::entity_data::EntityDataValue as Data;
            mob_metadata.push((16, Data::Boolean(p.immune_to_zombification)));
            if self.mob_kind(target_id) == Some(MobKind::Piglin) {
                mob_metadata.extend([
                    (18, Data::Boolean(p.charging_crossbow)),
                    (19, Data::Boolean(p.dancing)),
                ]);
            }
        }
        if let Some(h) = self
            .entities
            .get_comp::<crate::entity::components::HoglinState>(target_id)
        {
            use crate::protocol::entity_data::EntityDataValue as Data;
            mob_metadata.push((18, Data::Boolean(h.immune_to_zombification)));
        }
        if let Some(g) = self
            .entities
            .get_comp::<crate::entity::components::HappyGhastState>(target_id)
        {
            use crate::protocol::entity_data::EntityDataValue as Data;
            if let Some(stack) = &g.harness {
                equipment.push((6, stack.clone()));
            }
            mob_metadata.extend([
                (18, Data::Boolean(g.leash_holder_time > 0)),
                (19, Data::Boolean(g.still_timeout > 0)),
            ]);
        }
        if let Some(c) = self
            .entities
            .get_comp::<crate::entity::components::CamelState>(target_id)
        {
            use crate::protocol::entity_data::{
                DATA_POSE, EntityDataValue as Data, POSE_SITTING, POSE_STANDING,
            };
            if let Some(stack) = &c.saddle {
                equipment.push((7, stack.clone()));
            }
            mob_metadata.extend([
                (
                    DATA_POSE,
                    Data::Pose(if c.is_sitting() {
                        POSE_SITTING
                    } else {
                        POSE_STANDING
                    }),
                ),
                (18, Data::Byte(2)),
                (19, Data::Boolean(c.dashing)),
                (20, Data::VarLong(c.last_pose_tick)),
            ]);
        }
        if let Some(c) = self
            .entities
            .get_comp::<crate::entity::components::CopperState>(target_id)
        {
            use crate::protocol::entity_data::EntityDataValue as Data;
            mob_metadata.extend([
                (16, Data::CopperWeather(c.weather as i32)),
                (17, Data::CopperGolemState(c.phase as i32)),
            ]);
        }
        if let Some(g) = self
            .entities
            .get_comp::<crate::entity::components::GoatState>(target_id)
        {
            use crate::protocol::entity_data::{DATA_POSE, EntityDataValue as Data};
            let adult = self.mob_is_baby(target_id) == Some(false);
            mob_metadata.extend([
                (17, Data::Boolean(g.screaming)),
                (18, Data::Boolean(adult && g.horns[0])),
                (19, Data::Boolean(adult && g.horns[1])),
                (DATA_POSE, Data::Pose(g.pose)),
            ]);
        }
        if let Some(s) = self
            .entities
            .get_comp::<crate::entity::components::ArmadilloState>(target_id)
        {
            mob_metadata.push((
                17,
                crate::protocol::entity_data::EntityDataValue::ArmadilloState(*s as i32),
            ));
        }
        if let Some(f) = self
            .entities
            .get_comp::<crate::entity::components::FireballState>(target_id)
            && let Some(m) = mob_opt.as_ref()
        {
            mob_metadata.push(f.metadata(m.mob_kind));
        }
        if let Some(g) = self
            .entities
            .get_comp::<crate::entity::GuardianState>(target_id)
        {
            mob_metadata.push((
                16,
                crate::protocol::entity_data::EntityDataValue::Boolean(g.moving),
            ));
            if g.warmup == 0
                && let Some(v) = g.beam_target
            {
                mob_metadata.push((17, crate::protocol::entity_data::EntityDataValue::VarInt(v)));
            }
        }
        if let Some(d) = self
            .entities
            .get_comp::<crate::entity::aquatic::DolphinState>(target_id)
        {
            mob_metadata.push((
                17,
                crate::protocol::entity_data::EntityDataValue::Boolean(d.fed),
            ));
            mob_metadata.push((
                18,
                crate::protocol::entity_data::EntityDataValue::VarInt(d.moisture),
            ));
        }
        if self.mob_kind(target_id) == Some(MobKind::GlowSquid)
            && let Some(s) = self
                .entities
                .get_comp::<crate::entity::aquatic::SquidState>(target_id)
        {
            mob_metadata.push((
                17,
                crate::protocol::entity_data::EntityDataValue::VarInt(s.dark),
            ));
        }
        if let Some(b) = self
            .entities
            .get_comp::<crate::entity::components::BeeState>(target_id)
        {
            mob_metadata.push((
                18,
                crate::protocol::entity_data::EntityDataValue::Byte(b.flags()),
            ));
        }
        if let Some(h) = self
            .entities
            .get_comp::<crate::entity::components::EquineState>(target_id)
        {
            mob_metadata.push((
                18,
                crate::protocol::entity_data::EntityDataValue::Byte(h.flags()),
            ));
            if h.chest {
                mob_metadata.push((
                    19,
                    crate::protocol::entity_data::EntityDataValue::Boolean(true),
                ));
            }
            if let Some(stack) = &h.saddle {
                equipment.push((7, stack.clone()));
            }
        }
        if let Some(fox) = self
            .entities
            .get_comp::<crate::entity::components::FoxState>(target_id)
        {
            mob_metadata.extend(fox.metadata());
        }
        if let Some(n) = self
            .entities
            .get_comp::<crate::entity::components::NautilusState>(target_id)
        {
            if let Some(stack) = &n.saddle {
                equipment.push((7, stack.clone()));
            }
            if self.mob_owner_uuid(target_id).flatten().is_some() {
                mob_metadata.push((
                    crate::protocol::entity_data::DATA_TAME_FLAGS,
                    crate::protocol::entity_data::EntityDataValue::Byte(4),
                ));
            }
            mob_metadata.push((
                20,
                crate::protocol::entity_data::EntityDataValue::Boolean(n.dash >= 34),
            ));
        }
        if let Some(s) = self
            .entities
            .get_comp::<crate::entity::components::StriderState>(target_id)
        {
            if let Some(stack) = &s.saddle {
                equipment.push((7, stack.clone()));
            }
            mob_metadata.push((
                strider_ai::COLD,
                crate::protocol::entity_data::EntityDataValue::Boolean(s.cold),
            ));
            mob_metadata.push((
                strider_ai::BOOST,
                crate::protocol::entity_data::EntityDataValue::VarInt(s.boost_total as i32),
            ));
        }
        if !equipment.is_empty() {
            pkts.push(OutboundPacket::new(
                ids::PLAY_CB_SET_EQUIPMENT,
                crate::protocol::entity_data::encode_set_equipment(ident.id, &equipment),
            ));
        }
        if let Some(bird) = self
            .entities
            .get_comp::<crate::entity::components::ParrotState>(target_id)
        {
            mob_metadata.extend(parrot_ai::bird_entries(&bird));
        }
        if mob_opt.is_some_and(|m| m.mob_kind == MobKind::Wolf)
            && let Some(tame) = self.entities.get_comp::<crate::entity::Tameable>(target_id)
        {
            mob_metadata.extend(crate::protocol::entity_data::wolf_pose_entries(
                tame.wolf_pose,
            ));
        }
        if mob_opt.is_some_and(|m| m.mob_kind.is_feline())
            && let Some(cat) = self
                .entities
                .get_comp::<crate::entity::components::FelineState>(target_id)
        {
            use crate::protocol::entity_data::{
                DATA_OCELOT_TRUSTING, DATA_POSE, DATA_SHARED_FLAGS, EntityDataValue,
                POSE_CROUCHING, shared_flags,
            };
            if mob_opt.is_some_and(|m| m.mob_kind == MobKind::Cat) {
                mob_metadata.extend(self.cat_metadata(target_id));
            } else {
                mob_metadata.push((DATA_OCELOT_TRUSTING, EntityDataValue::Boolean(cat.trusting)));
            }
            if cat.crouching {
                mob_metadata.push((DATA_POSE, EntityDataValue::Pose(POSE_CROUCHING)));
            }
            if cat.sprinting {
                let fire = self
                    .entities
                    .living(target_id)
                    .is_some_and(|l| l.fire_ticks > 0);
                mob_metadata.push((
                    DATA_SHARED_FLAGS,
                    EntityDataValue::Byte(shared_flags(fire, false, true)),
                ));
            }
        }
        if mob_opt.is_some_and(|m| m.mob_kind == MobKind::Bat)
            && let Some(bat) = self
                .entities
                .get_comp::<crate::entity::components::BatState>(target_id)
        {
            mob_metadata.push((
                crate::protocol::entity_data::DATA_BAT_FLAGS,
                crate::protocol::entity_data::EntityDataValue::Byte(bat.flags),
            ));
        }
        if mob_opt.is_some_and(|m| m.mob_kind == MobKind::Witch)
            && self
                .entities
                .get_comp::<crate::entity::components::WitchState>(target_id)
                .is_some_and(|w| w.using_item)
        {
            mob_metadata.push((
                crate::protocol::entity_data::DATA_WITCH_USING_ITEM,
                crate::protocol::entity_data::EntityDataValue::Boolean(true),
            ));
        }
        if self
            .entities
            .get_comp::<crate::entity::SheepState>(target_id)
            .is_some_and(|s| s.sheared)
        {
            mob_metadata.push((
                crate::protocol::entity_data::DATA_SHEEP_WOOL,
                crate::protocol::entity_data::EntityDataValue::Byte(16),
            ));
        }
        if let Some(mob) = mob_opt
            && mob.synced_flags() != 0
        {
            mob_metadata.push((
                crate::protocol::entity_data::DATA_MOB_FLAGS,
                crate::protocol::entity_data::EntityDataValue::Byte(mob.synced_flags()),
            ));
        }
        if let Some(dragon) = self
            .entities
            .get_comp::<crate::entity::DragonState>(target_id)
        {
            mob_metadata.push((
                crate::protocol::entity_data::DATA_DRAGON_PHASE,
                crate::protocol::entity_data::EntityDataValue::VarInt(dragon.phase as i32),
            ));
        }
        if let Some(size) = self
            .entities
            .get_comp::<crate::entity::components::CubeSize>(target_id)
        {
            mob_metadata.push((
                16,
                crate::protocol::entity_data::EntityDataValue::VarInt(size.0.into()),
            ));
        }
        if let Some(mob) = mob_opt
            && let Some(fish) = self
                .entities
                .get_comp::<crate::entity::aquatic::AquaticMob>(target_id)
        {
            crate::protocol::entity_data::aquatic_metadata(&mut mob_metadata, mob.mob_kind, &fish);
        }
        if let Some(mob) = mob_opt
            && matches!(mob.mob_kind, MobKind::Villager | MobKind::ZombieVillager)
        {
            let (villager_type, profession, level) = villager_opt
                .map(|v| (v.villager_type, v.profession, v.level))
                .unwrap_or((2, 0, 1));
            mob_metadata.push((
                if mob.mob_kind == MobKind::Villager {
                    crate::protocol::entity_data::DATA_VILLAGER_DATA
                } else {
                    crate::protocol::entity_data::DATA_ZOMBIE_VILLAGER_DATA
                },
                crate::protocol::entity_data::EntityDataValue::VillagerData {
                    villager_type,
                    profession,
                    level,
                },
            ));
            if mob.mob_kind == MobKind::ZombieVillager
                && self
                    .entities
                    .get_comp::<crate::entity::components::ZombieVillagerCuring>(target_id)
                    .is_some_and(|c| c.is_converting())
            {
                mob_metadata.push((
                    crate::protocol::entity_data::DATA_ZOMBIE_VILLAGER_CONVERTING,
                    crate::protocol::entity_data::EntityDataValue::Boolean(true),
                ));
            }
        }
        if age_opt.is_some_and(|a| a.is_baby) {
            let baby_data_id = if mob_opt.is_some_and(|m| m.mob_kind == MobKind::Piglin) {
                crate::protocol::entity_data::DATA_PIGLIN_BABY
            } else {
                crate::protocol::entity_data::DATA_AGEABLE_BABY
            };
            mob_metadata.push((
                baby_data_id,
                crate::protocol::entity_data::EntityDataValue::Boolean(true),
            ));
        }
        if self
            .entities
            .get_comp::<crate::entity::components::ZombieGoals>(target_id)
            .is_some_and(|z| z.conversion.is_some())
        {
            mob_metadata.push((
                crate::protocol::entity_data::DATA_ZOMBIE_DROWNED_CONVERSION,
                crate::protocol::entity_data::EntityDataValue::Boolean(true),
            ));
        }
        if mob_opt.is_some_and(|m| m.mob_kind == crate::entity::ai::BOGGED)
            && self
                .entities
                .get_comp::<crate::entity::components::BoggedState>(target_id)
                .is_some_and(|b| b.sheared)
        {
            mob_metadata.push((
                crate::protocol::entity_data::DATA_BOGGED_SHEARED,
                crate::protocol::entity_data::EntityDataValue::Boolean(true),
            ));
        }
        if mob_opt.is_some_and(|m| m.mob_kind.is_spider())
            && self
                .entities
                .get_comp::<crate::entity::MobNavigation>(target_id)
                .is_some_and(|nav| nav.horizontal_collision)
        {
            mob_metadata.push((
                crate::protocol::entity_data::DATA_SPIDER_FLAGS,
                crate::protocol::entity_data::EntityDataValue::Byte(1),
            ));
        }
        if mob_opt.is_some_and(|m| m.mob_kind == MobKind::Enderman) {
            if let Some(em) = self
                .entities
                .get_comp::<crate::entity::components::EndermanState>(target_id)
            {
                if let Some(carried) = em.carried_block {
                    mob_metadata.push((
                        crate::protocol::entity_data::DATA_ENDERMAN_CARRY_STATE,
                        crate::protocol::entity_data::EntityDataValue::OptionalBlockState(carried),
                    ));
                }
                if em.stared_at {
                    mob_metadata.push((
                        crate::protocol::entity_data::DATA_ENDERMAN_STARED_AT,
                        crate::protocol::entity_data::EntityDataValue::Boolean(true),
                    ));
                }
            }
            if self
                .entities
                .get_comp::<crate::entity::MobCombatTarget>(target_id)
                .is_some_and(|c| c.target_entity.is_some())
            {
                mob_metadata.push((
                    crate::protocol::entity_data::DATA_ENDERMAN_CREEPY,
                    crate::protocol::entity_data::EntityDataValue::Boolean(true),
                ));
            }
        }
        if let Some(creeper) = creeper_opt {
            if creeper.ignited {
                mob_metadata.push((
                    crate::protocol::entity_data::DATA_CREEPER_IS_IGNITED,
                    crate::protocol::entity_data::EntityDataValue::Boolean(true),
                ));
            }
            if creeper.powered {
                mob_metadata.push((
                    crate::protocol::entity_data::DATA_CREEPER_IS_POWERED,
                    crate::protocol::entity_data::EntityDataValue::Boolean(true),
                ));
            }
            if creeper.swell_dir == 1 {
                mob_metadata.push((
                    crate::protocol::entity_data::DATA_CREEPER_SWELL_DIR,
                    crate::protocol::entity_data::EntityDataValue::VarInt(1),
                ));
            }
        }
        if !mob_metadata.is_empty()
            && let Ok(body) =
                crate::protocol::entity_data::encode_set_entity_data(ident.id, &mob_metadata)
        {
            pkts.push(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
        }
        if let Some(vehicle) = vehicle_opt
            && let Some(passenger_id) = vehicle.passenger_id
        {
            pkts.push(OutboundPacket::new(
                ids::PLAY_CB_SET_PASSENGERS,
                encode_set_passengers(ident.id, &[passenger_id]),
            ));
        } else if let Some(mount) = self.entities.get_comp::<crate::entity::MobMount>(target_id) {
            let passengers = mount.passenger_list();
            if !passengers.is_empty() {
                pkts.push(OutboundPacket::new(
                    ids::PLAY_CB_SET_PASSENGERS,
                    encode_set_passengers(ident.id, &passengers),
                ));
            }
        }
        let id = ident.id;
        let yaw = tf.yaw;
        drop(q);
        if is_player {
            let slots = self.player_equipment(id);
            pkts.push(OutboundPacket::new(
                ids::PLAY_CB_SET_EQUIPMENT,
                crate::protocol::entity_data::encode_set_equipment(id, &slots),
            ));
            pkts.push(OutboundPacket::new(
                ids::PLAY_CB_ROTATE_HEAD,
                encode_rotate_head(id, yaw),
            ));
        }
        pkts
    }

    /// Registers a newly spawned entity in `dim_id`'s `SpatialEntityTracker` in O(1) time
    /// and immediately delivers its spawn bundle only to online players within tracking range.
    pub(super) fn track_spawned_entity(&mut self, dim_id: &str, entity_id: EntityId) {
        let Some((ident, tf)) = self
            .entities
            .query_one::<(&EntityIdentity, &Transform)>(entity_id)
            .get()
            .ok()
            .map(|(ident, tf)| (ident.clone(), *tf))
        else {
            return;
        };
        let observers = {
            let Some(dim) = self.dimensions.get_mut(dim_id) else {
                return;
            };
            dim.runtime.tracker.track_entity(&ident, tf)
        };
        if observers.is_empty() {
            return;
        }
        let bundle = wrap_in_bundles(self.build_entity_spawn_packets(entity_id));
        if !bundle.is_empty() {
            self.net.send_slice_to_many(observers, &bundle);
        }
    }

    /// Removes `entity_ids` from `dim_id`'s `SpatialEntityTracker` immediately and sends
    /// compact per-observer `RemoveEntities` packets only to players who were observing them.
    pub(super) fn untrack_and_notify_removed(&mut self, dim_id: &str, entity_ids: &[EntityId]) {
        if entity_ids.is_empty() {
            return;
        }
        let mut by_observer: HashMap<EntityId, Vec<EntityId>> = HashMap::new();
        if let Some(dim) = self.dimensions.get_mut(dim_id) {
            for &eid in entity_ids {
                for obs in dim.runtime.tracker.remove_entity(eid) {
                    by_observer.entry(obs).or_default().push(eid);
                }
            }
        }
        for (observer, targets) in by_observer {
            self.net.send_to(
                observer,
                OutboundPacket::new(
                    ids::PLAY_CB_REMOVE_ENTITIES,
                    encode_remove_entities(&targets),
                ),
            );
        }
    }

    /// Sends an entity-scoped packet (`SetEntityData`, `SetEquipment`, `SetPassengers`,
    /// `HurtAnimation`, etc.) only to current `SpatialEntityTracker` observers of `entity_id`
    /// (plus `entity_id` itself when `include_self` is `true`).
    pub(super) fn broadcast_to_observers(
        &self,
        dim_id: &str,
        entity_id: EntityId,
        include_self: bool,
        pkt: OutboundPacket,
    ) {
        if let Some(observers) = self
            .dimensions
            .get(dim_id)
            .and_then(|d| d.runtime.tracker.observers_of(entity_id))
        {
            for &obs in observers {
                self.net.send_to(obs, pkt.clone());
            }
        }
        if include_self {
            self.net.send_to(entity_id, pkt);
        }
    }

    /// Reconciles `SpatialEntityTracker` for `dim_id`, sending bundled `AddEntity` sequences
    /// to new observers and `RemoveEntities` to players who moved out of range.
    pub(super) fn sync_dimension_tracker(&mut self, dim_id: &str) {
        let diff = {
            let Some(dim) = self.dimensions.get_mut(dim_id) else {
                return;
            };
            dim.runtime.tracker.sync_dimension(&self.entities, dim_id)
        };

        self.send_tracker_diff(diff);
    }

    fn send_tracker_diff(&self, diff: TrackerSyncDiff) {
        // Encode each newly-entered target's spawn packets once (zero-copy `Bytes`), then wrap
        // each observer's combined spawn packets in one `BundleDelimiter` batch per 4096 packets.
        if !diff.entered.is_empty() {
            let mut by_target: HashMap<EntityId, Vec<EntityId>> = HashMap::new();
            for (observer, target) in diff.entered {
                by_target.entry(target).or_default().push(observer);
            }
            let mut by_observer: HashMap<EntityId, Vec<OutboundPacket>> = HashMap::new();
            for (target_id, observers) in by_target {
                let raw = self.build_entity_spawn_packets(target_id);
                if raw.is_empty() {
                    continue;
                }
                for observer in observers {
                    by_observer
                        .entry(observer)
                        .or_default()
                        .extend(raw.iter().cloned());
                }
            }
            for (observer, pkts) in by_observer {
                let bundled = wrap_in_bundles(pkts);
                self.net
                    .send_slice_to_many(std::iter::once(observer), &bundled);
            }
        }

        // Group removals by observer so each player gets one compact `RemoveEntities` packet.
        if !diff.left.is_empty() {
            let mut by_observer: HashMap<EntityId, Vec<EntityId>> = HashMap::new();
            for (observer, target) in diff.left {
                by_observer.entry(observer).or_default().push(target);
            }
            for (observer, targets) in by_observer {
                self.net.send_to(
                    observer,
                    OutboundPacket::new(
                        ids::PLAY_CB_REMOVE_ENTITIES,
                        encode_remove_entities(&targets),
                    ),
                );
            }
        }
    }

    /// Returns `(total_queued_packets, total_queued_bytes, max_single_player_packets)` across all
    /// connected players.
    pub fn outbound_backlog(&self) -> (usize, usize, usize) {
        self.net.outbound_backlog()
    }

    /// Cumulative capacity increases of per-player outbound packet vectors.
    pub fn outbound_buffer_growths(&self) -> u64 {
        self.net.buffer_growths()
    }

    fn finish_replication(&mut self) {
        let start = self.profile.start_detail();
        let sent = self.net.flush_tick_batch();
        self.evict_overflowed_connections();
        self.profile
            .detail(TickPhase::ReplicationFlush, start, sent);
        self.profile.mark(TickPhase::Replication);
    }

    fn evict_overflowed_connections(&mut self) {
        loop {
            let evicted = self.net.take_overflowed();
            if evicted.is_empty() {
                break;
            }
            for entity_id in evicted {
                if self.entities.player(entity_id).is_some() || self.net.get(entity_id).is_some() {
                    warn!(
                        entity_id,
                        "evicting slow client after outbound packet queue overflow"
                    );
                    self.handle_player_leave(entity_id);
                }
            }
        }
    }

    /// Tick-end diff sync: first emits minimal MC 26.3 delta movement packets to existing
    /// observers (advancing each entity's `synced_base` to its current position), then
    /// reconciles spatial visibility buckets so newly-entered observers receive `AddEntity`
    /// at the exact latest position without double-applying the same tick's delta.
    fn flush_dirty_transforms(&mut self) {
        let start = self.profile.start_detail();
        let changed = systems::replication::flush_transforms(
            &mut self.entities,
            &mut self.dimensions,
            &self.net,
            &mut self.profile,
            &mut self.transform_packets,
        );
        self.profile
            .detail(TickPhase::ReplicationTransforms, start, self.entities.len());
        self.profile.count(TickPhase::Replication, changed);
        let start = self.profile.start_detail();

        let mut diffs = Vec::new();
        for (id, dim) in &mut self.dimensions {
            let diff = dim.runtime.tracker.finish_sync(&self.entities, id);
            if !diff.entered.is_empty() || !diff.left.is_empty() {
                diffs.push(diff);
            }
        }
        for diff in diffs {
            self.send_tracker_diff(diff);
        }
        self.profile.detail(
            TickPhase::ReplicationVisibility,
            start,
            self.dimensions.len(),
        );
        self.entities.debug_assert_invariants();
    }
}

/// Parses an `ops.json` file (either vanilla `[{"name": "...", "level": 4}]` or `["..."]`).
pub fn load_ops_file(path: &std::path::Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        if let Some(s) = item.as_str() {
            if !s.is_empty() {
                out.push(s.to_ascii_lowercase());
            }
        } else if let Some(s) = item.get("name").and_then(|n| n.as_str())
            && !s.is_empty()
        {
            out.push(s.to_ascii_lowercase());
        }
    }
    out
}

/// Asynchronously loads and streams chunk view diff packets into `tx` without blocking the tick loop.
pub fn spawn_chunk_view_stream(
    chunks: Arc<ChunkManager>,
    tx: OutboundSender,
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
            let _ = tx.send(OutboundPacket::empty(ids::PLAY_CB_CHUNK_BATCH_START));
            let mut sent = 0;
            for pos in to_load {
                if let Ok(body) = chunks.encode_chunk_cached(pos).await {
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
