//! Multi-dimension parallel actor architecture (`DimensionActor`, `LevelRouter`, `ServerCoordinator`).
//!
//! Each dimension (Overworld, Nether, The End) runs its own independent 20 TPS actor loop
//! owning its chunks, entities, scheduled ticks, active furnaces, and spatial tracker lock-free.
//! Cross-dimension travel transfers `Entity` ownership atomically over channels through
//! `ServerCoordinator`, issuing the full MC 26.3 `Respawn` + chunk view + tracker rebuild sequence.

mod handoff;
use handoff::{Handoff, TransferTicket};

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicI32;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::core::{Identifier, Vec3};
use crate::entity::{
    EntityId, EntityIdentity, PlayerState, TransferredEntity, Transform, Velocity,
};
use crate::protocol::packets::{
    ClientboundRespawnPacket, ProfileProperty, encode_game_event, encode_player_info_add,
    encode_player_info_remove, encode_remove_entities, encode_set_chunk_cache_center,
    encode_set_default_spawn_position, encode_set_time, encode_system_chat, ids, obfuscate_seed,
};
use crate::world::{
    ChunkManager, DIM_OVERWORLD, DIM_THE_END, DIM_THE_NETHER, TicketKind, normalize_dimension_id,
};

use super::dimension::{
    DimensionWorld, END_SPAWN_POS, NETHER_SPAWN_POS, PORTAL_COOLDOWN_TICKS, PortalArrival,
    end_exit_spawn,
};
use super::net::OutboundSender;
use super::{LevelAction, OutboundPacket, SPAWN_POS, ServerLevel};
use crate::server::tick::{TickMetrics, TickScheduler};

/// Lightweight runtime snapshot reported by a `DimensionActor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DimensionSummary {
    pub id: String,
    pub entity_count: usize,
    pub player_count: usize,
    pub ticks_executed: u64,
}

/// Outbound cross-dimension entity transfer request emitted by a `DimensionActor`.
#[derive(Debug)]
pub struct CrossDimensionTransfer {
    pub entity: TransferredEntity,
    pub target_dimension: String,
    pub target_pos: Vec3,
    pub connection: Option<OutboundSender>,
}

/// Cross-dimension coordination events emitted by `DimensionActor` instances to `ServerCoordinator`.
#[derive(Debug)]
pub enum CoordinatorEvent {
    /// Requests atomic transfer of `entity_id` from `from_dim` to `target_dim`.
    RequestTransfer {
        entity_id: EntityId,
        from_dim: String,
        target_dim: String,
        arrival: PortalArrival,
    },
    /// Player joined a dimension; coordinator syncs Tab-list (`PlayerInfoUpdate`) across all other dimensions.
    PlayerJoinedGlobal {
        entity_id: EntityId,
        uuid: Uuid,
        name: String,
        properties: Vec<ProfileProperty>,
        dim_id: String,
        tx: OutboundSender,
    },
    /// Player disconnected; coordinator broadcasts `PlayerInfoRemove` to all other dimensions.
    PlayerLeftGlobal {
        entity_id: EntityId,
        uuid: Uuid,
        from_dim: String,
    },
    /// Global system chat broadcast originating in `from_dim` to be forwarded to all other dimensions.
    GlobalSystemChat { from_dim: String, message: String },
    /// Teleports a player to another online player possibly owned by a different dimension actor.
    TeleportToPlayer {
        requester_id: EntityId,
        target_name: String,
    },
    /// Overworld clock tick update propagated to secondary dimensions.
    ClockSync { current_tick: u64, day_time: i64 },
    /// Requests every `DimensionActor` (except `exclude_dim`, already saved locally) to flush dirty chunks.
    SaveAll {
        exclude_dim: String,
        reply: oneshot::Sender<usize>,
    },
    /// Synchronizes an updated operator list across all `DimensionActor`s.
    OpsUpdated { from_dim: String, ops: Vec<String> },
}

/// Messages accepted by a running `DimensionActor`.
#[derive(Debug)]
pub enum DimensionMessage {
    /// Routes a decoded player action to the actor currently owning the player.
    Action(LevelAction),
    /// Atomically transfers ownership of an entity (and optional player channel) into this dimension.
    TransferIn {
        entity: TransferredEntity,
        arrival: PortalArrival,
        override_yaw: Option<f32>,
        connection: Option<OutboundSender>,
        send_respawn_protocol: bool,
    },
    /// Ordered extraction into the shared transfer receipt.
    Extract {
        ticket: Arc<TransferTicket>,
        target: String,
        reply: oneshot::Sender<bool>,
    },
    Install {
        ticket: Arc<TransferTicket>,
        arrival: PortalArrival,
        override_yaw: Option<f32>,
        send_respawn_protocol: bool,
        reply: oneshot::Sender<bool>,
    },
    Restore {
        transfer: Box<CrossDimensionTransfer>,
        reply: oneshot::Sender<bool>,
    },
    /// Requests that this actor extract an entity and hand ownership to another dimension.
    TransferOut {
        entity_id: EntityId,
        target_dimension: String,
        target_pos: Option<Vec3>,
        reply: oneshot::Sender<Option<CrossDimensionTransfer>>,
    },
    /// Broadcasts a pre-encoded packet to every player currently in this dimension.
    BroadcastPacket(OutboundPacket),
    /// Synchronizes global world time from the coordinator.
    SyncClock { current_tick: u64, day_time: i64 },
    /// Start a fresh timing window or release profiling storage.
    SetTickProfiling(bool),
    QueryTickProfile {
        reply: oneshot::Sender<Vec<super::PhaseStats>>,
    },
    /// One local snapshot. Queued gameplay inputs still wait for the next tick.
    QueryPlayerPositions {
        reply: oneshot::Sender<Vec<(EntityId, Vec3)>>,
    },
    /// Queries a read-only summary of this dimension's runtime state.
    QuerySummary {
        reply: oneshot::Sender<DimensionSummary>,
    },
    /// Flushes dirty chunks in this dimension and replies with the saved count.
    SaveDirty { reply: oneshot::Sender<usize> },
    /// Replaces this dimension's operator set with the latest global list and refreshes command trees.
    SyncOps(Vec<String>),
}

/// Cloneable handle for sending messages to a specific `DimensionActor`.
#[derive(Clone)]
pub struct DimensionHandle {
    pub id: String,
    chunks: Arc<ChunkManager>,
    tx: mpsc::UnboundedSender<DimensionMessage>,
}

impl DimensionHandle {
    pub fn send(&self, msg: DimensionMessage) -> bool {
        self.tx.send(msg).is_ok()
    }

    /// Queue a change to profiling on this dimension only.
    pub fn set_tick_profiling(&self, enabled: bool) -> bool {
        self.send(DimensionMessage::SetTickProfiling(enabled))
    }

    /// Snapshot the completed ticks in this actor's profiling window.
    pub async fn tick_profile(&self) -> Option<Vec<super::PhaseStats>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DimensionMessage::QueryTickProfile { reply })
            .ok()?;
        rx.await.ok()
    }

    /// Inspect committed player ownership and positions without draining the actor mailbox.
    pub async fn player_positions(&self) -> Option<Vec<(EntityId, Vec3)>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(DimensionMessage::QueryPlayerPositions { reply })
            .ok()?;
        rx.await.ok()
    }

    pub async fn summary(&self) -> Option<DimensionSummary> {
        let (tx, rx) = oneshot::channel();
        if self
            .tx
            .send(DimensionMessage::QuerySummary { reply: tx })
            .is_err()
        {
            return None;
        }
        rx.await.ok()
    }

    pub async fn transfer_out(
        &self,
        entity_id: EntityId,
        target_dimension: impl Into<String>,
        target_pos: Option<Vec3>,
    ) -> Option<CrossDimensionTransfer> {
        let (tx, rx) = oneshot::channel();
        if self
            .tx
            .send(DimensionMessage::TransferOut {
                entity_id,
                target_dimension: target_dimension.into(),
                target_pos,
                reply: tx,
            })
            .is_err()
        {
            return None;
        }
        rx.await.ok().flatten()
    }
}

enum PlayerRoute {
    Active(DimensionHandle),
    Moving(Vec<LevelAction>),
}

/// Concurrent lock-light router dispatching `LevelAction` directly from TCP connection tasks
/// to the `DimensionActor` currently owning each player.
#[derive(Clone)]
pub struct LevelRouter {
    default_dim: DimensionHandle,
    dimensions: Arc<RwLock<HashMap<String, DimensionHandle>>>,
    player_routes: Arc<RwLock<HashMap<EntityId, PlayerRoute>>>,
}

impl LevelRouter {
    pub fn new(default_dim: DimensionHandle) -> Self {
        let mut dims = HashMap::new();
        dims.insert(default_dim.id.clone(), default_dim.clone());
        Self {
            default_dim,
            dimensions: Arc::new(RwLock::new(dims)),
            player_routes: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn register_dimension(&self, handle: DimensionHandle) {
        self.dimensions
            .write()
            .expect("dimensions lock poisoned")
            .insert(handle.id.clone(), handle);
    }

    pub fn set_entity_route(&self, entity_id: EntityId, dim_id: &str) -> bool {
        let handle = self
            .dimensions
            .read()
            .expect("dimensions lock poisoned")
            .get(dim_id)
            .cloned();
        let Some(handle) = handle else {
            return false;
        };
        let mut routes = self.player_routes.write().expect("routes lock poisoned");
        if matches!(routes.get(&entity_id), Some(PlayerRoute::Moving(_))) {
            return false;
        }
        routes.insert(entity_id, PlayerRoute::Active(handle));
        true
    }

    fn begin_transfer(&self, id: EntityId, source: &str) -> bool {
        let mut routes = self.player_routes.write().expect("routes lock poisoned");
        if !matches!(routes.get(&id), Some(PlayerRoute::Active(handle)) if handle.id == source) {
            return false;
        }
        routes.insert(id, PlayerRoute::Moving(Vec::new()));
        true
    }

    // Replay under the same lock as direct sends, so no later input can overtake the queue.
    fn finish_transfer(&self, id: EntityId, owner: &DimensionHandle) -> bool {
        let mut routes = self.player_routes.write().expect("routes lock poisoned");
        let Some(PlayerRoute::Moving(queue)) = routes.get_mut(&id) else {
            return false;
        };
        let left = matches!(queue.last(), Some(LevelAction::PlayerLeave { .. }));
        for action in std::mem::take(queue) {
            if !owner.send(DimensionMessage::Action(action)) {
                routes.remove(&id);
                return false;
            }
        }
        if left {
            routes.remove(&id);
        } else {
            routes.insert(id, PlayerRoute::Active(owner.clone()));
        }
        true
    }

    pub fn remove_entity_route(&self, entity_id: EntityId) {
        self.player_routes
            .write()
            .expect("routes lock poisoned")
            .remove(&entity_id);
    }

    /// (moving players, buffered actions, longest per-player queue), including terminal leaves.
    pub fn transfer_backlog(&self) -> (usize, usize, usize) {
        let routes = self.player_routes.read().expect("routes lock poisoned");
        routes
            .values()
            .filter_map(|route| match route {
                PlayerRoute::Moving(queue) => Some(queue.len()),
                PlayerRoute::Active(_) => None,
            })
            .fold((0, 0, 0), |(moving, total, longest), n| {
                (moving + 1, total + n, longest.max(n))
            })
    }

    /// Hold the route lock through synchronous enqueue, never across an await.
    pub fn send(&self, action: LevelAction) {
        let id = action.entity_id();
        // Ordinary actions share the read lock. Keep it until the actor owns the message.
        if !matches!(
            action,
            LevelAction::PlayerJoin { .. } | LevelAction::PlayerLeave { .. }
        ) {
            let routes = self.player_routes.read().expect("routes lock poisoned");
            if let Some(PlayerRoute::Active(target)) = routes.get(&id) {
                target.send(DimensionMessage::Action(action));
                return;
            }
        }
        let mut routes = self.player_routes.write().expect("routes lock poisoned");
        if matches!(action, LevelAction::PlayerJoin { .. }) {
            routes
                .entry(id)
                .or_insert_with(|| PlayerRoute::Active(self.default_dim.clone()));
        }
        match routes.get_mut(&id) {
            Some(PlayerRoute::Moving(queue)) => {
                if matches!(queue.last(), Some(LevelAction::PlayerLeave { .. })) {
                    return;
                }
                if queue.len() >= MAX_MESSAGES_PER_TICK {
                    tracing::warn!(id, "transfer input limit reached, closing player session");
                    queue.push(LevelAction::PlayerLeave { entity_id: id });
                } else {
                    queue.push(action);
                }
            }
            Some(PlayerRoute::Active(target)) => {
                let leave = matches!(action, LevelAction::PlayerLeave { .. });
                if !target.send(DimensionMessage::Action(action)) || leave {
                    routes.remove(&id);
                }
            }
            None => {} // Input after disconnect cannot fall back to the overworld.
        }
    }
}

/// Upper bound on queued messages drained per tick boundary so a flood cannot starve the tick loop.
const MAX_MESSAGES_PER_TICK: usize = 4096;

/// Independent 20 TPS actor owning a single dimension's `ServerLevel` slice.
pub struct DimensionActor {
    dim_id: String,
    level: ServerLevel,
    rx: mpsc::UnboundedReceiver<DimensionMessage>,
    ticks_executed: u64,
}

impl DimensionActor {
    /// Creates a new `DimensionActor` for `world` along with its `DimensionHandle`.
    pub fn new(
        world: DimensionWorld,
        metrics: Arc<TickMetrics>,
        next_entity_id: Arc<AtomicI32>,
        shutdown_tx: watch::Sender<bool>,
    ) -> (Self, DimensionHandle) {
        let dim_id = world.id.clone();
        let chunks = Arc::clone(&world.chunks);
        let (mut level, _unused_handle) =
            ServerLevel::new(Arc::clone(&chunks), metrics, next_entity_id, shutdown_tx);
        level.dimensions.clear();
        level.register_dimension(world);
        let (tx, rx) = mpsc::unbounded_channel();
        let actor = Self {
            dim_id: dim_id.clone(),
            level,
            rx,
            ticks_executed: 0,
        };
        (
            actor,
            DimensionHandle {
                id: dim_id,
                chunks,
                tx,
            },
        )
    }

    /// Mutable access to the actor's inner `ServerLevel` for startup configuration
    /// (gameplay data, ops, level.dat, event listeners) before `run()`.
    pub fn level_mut(&mut self) -> &mut ServerLevel {
        &mut self.level
    }

    /// Attaches the coordinator event channel so this actor emits cross-dimension transfers,
    /// global Tab-list updates, chat forwards, and clock syncs.
    pub fn set_coordinator_tx(&mut self, tx: mpsc::UnboundedSender<CoordinatorEvent>) {
        self.level.coordinator_tx = Some(tx);
    }

    /// Runs this dimension's independent 20 TPS loop until `shutdown` signals `true`.
    pub async fn run(mut self, mut shutdown: watch::Receiver<bool>) {
        let mut scheduler = TickScheduler::new(Instant::now());

        loop {
            self.level.tick_rate.sync_scheduler(&mut scheduler);

            // Sprint mode: advance ticks immediately with zero sleep until sprint finishes or shutdown.
            if self.level.tick_rate.is_sprinting() {
                if *shutdown.borrow() {
                    break;
                }
                let mut drained = 0usize;
                while drained < MAX_MESSAGES_PER_TICK
                    && let Ok(msg) = self.rx.try_recv()
                {
                    self.enqueue_or_handle_message(msg).await;
                    drained += 1;
                }
                self.level.set_tick_deadline(None);
                self.level.tick().await;
                self.ticks_executed += 1;
                if self.dim_id == DIM_OVERWORLD
                    && self
                        .ticks_executed
                        .is_multiple_of(super::TIME_SYNC_INTERVAL_TICKS)
                    && let Some(coord_tx) = &self.level.coordinator_tx
                {
                    let _ = coord_tx.send(CoordinatorEvent::ClockSync {
                        current_tick: self.level.current_tick,
                        day_time: self.level.day_time,
                    });
                }
                if !self.level.tick_rate.is_sprinting() {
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
                    let was_paused = self.level.is_paused_when_empty();
                    scheduler.begin_tick(Instant::now());
                    self.level.set_tick_deadline(Some(scheduler.next_deadline()));
                    let mut drained = 0usize;
                    while drained < MAX_MESSAGES_PER_TICK
                        && let Ok(msg) = self.rx.try_recv()
                    {
                        self.enqueue_or_handle_message(msg).await;
                        drained += 1;
                    }
                    self.level.tick().await;
                    self.level.set_tick_deadline(None);
                    if was_paused && !self.level.is_paused_when_empty() {
                        scheduler.reset_deadline(Instant::now());
                    }
                    self.ticks_executed += 1;
                    if self.dim_id == DIM_OVERWORLD
                        && self.ticks_executed.is_multiple_of(super::TIME_SYNC_INTERVAL_TICKS)
                        && let Some(coord_tx) = &self.level.coordinator_tx
                    {
                        let _ = coord_tx.send(CoordinatorEvent::ClockSync {
                            current_tick: self.level.current_tick,
                            day_time: self.level.day_time,
                        });
                    }
                }
                Some(msg) = self.rx.recv() => {
                    self.enqueue_or_handle_message(msg).await;
                }
            }
        }

        // Drain any remaining queued player actions (e.g. final PlayerMove/PlayerLeave) before saving.
        while let Ok(msg) = self.rx.try_recv() {
            self.enqueue_or_handle_message(msg).await;
        }
        self.level.drain_pending_actions().await;
        self.level.save_all_players();
        self.level.save_ops();
        self.level.save_level_data();
        let _ = self.level.save_local_dimensions().await;
        self.level.shutdown_all_dimensions();
    }

    /// Queues player `Action`s into `level.pending_actions` so they execute atomically inside
    /// `ServerLevel::tick()` (and count toward MSPT), while handling control/sync messages directly.
    async fn enqueue_or_handle_message(&mut self, msg: DimensionMessage) {
        match msg {
            DimensionMessage::Action(action) => {
                self.level.pending_actions.push(action);
            }
            other => self.handle_control_message(other).await,
        }
    }

    fn extract_entity(
        &mut self,
        entity_id: EntityId,
        target_dimension: String,
        target_pos: Option<Vec3>,
    ) -> Option<CrossDimensionTransfer> {
        self.level.cancel_player_actions(entity_id);
        self.level
            .entities
            .take_for_transfer(entity_id)
            .map(|entity| {
                let observers = self
                    .level
                    .dimensions
                    .get_mut(&self.dim_id)
                    .map(|d| {
                        d.runtime
                            .remove_player_view(entity_id, self.level.current_tick);
                        d.runtime.tracker.remove_entity(entity_id)
                    })
                    .unwrap_or_default();
                if !observers.is_empty() {
                    self.level.net.send_to_many(
                        observers,
                        OutboundPacket::new(
                            ids::PLAY_CB_REMOVE_ENTITIES,
                            encode_remove_entities(&[entity_id]),
                        ),
                    );
                }
                let connection = self.level.net.remove(entity_id);
                // Despawn old-dimension entities on the departing client
                if let Some(tx) = &connection {
                    let old_ids: Vec<EntityId> = self.level.entities.keys().copied().collect();
                    if !old_ids.is_empty() {
                        let _ = tx.send(OutboundPacket::new(
                            ids::PLAY_CB_REMOVE_ENTITIES,
                            encode_remove_entities(&old_ids),
                        ));
                    }
                }
                self.level.sync_dimension_entity_partitions();
                CrossDimensionTransfer {
                    entity,
                    target_dimension: target_dimension.clone(),
                    target_pos: target_pos.unwrap_or_else(|| default_spawn_for(&target_dimension)),
                    connection,
                }
            })
    }

    fn has_conflict(&self, entity: &TransferredEntity) -> bool {
        self.level.entities.contains(entity.id)
            || self.level.entities.id_by_uuid(entity.uuid).is_some()
    }

    fn attach_entity(&mut self, entity: TransferredEntity, connection: Option<OutboundSender>) {
        if let Some(tx) = connection {
            self.level.net.insert(entity.id, tx);
        }
        self.level.entities.spawn_transferred(entity);
    }

    fn restore_transfer(&mut self, transfer: CrossDimensionTransfer) {
        let id = transfer.entity.id;
        self.attach_entity(transfer.entity, transfer.connection);
        if let Some(player) = self.level.entities.player(id)
            && let Some(dim) = self.level.dimensions.get_mut(&self.dim_id)
        {
            dim.runtime.add_player_view(
                id,
                player.current_chunk,
                player.view_distance,
                HashSet::new(),
            );
        }
        self.level.sync_dimension_entity_partitions();
        self.level.sync_dimension_tracker(&self.dim_id);
    }

    async fn resolve_arrival(&mut self, arrival: PortalArrival) -> Vec3 {
        let default_spawn = self
            .level
            .dimensions
            .get(&self.dim_id)
            .map(|d| d.spawn_pos)
            .unwrap_or_else(|| default_spawn_for(&self.dim_id));
        match arrival {
            PortalArrival::Direct(pos) => pos.unwrap_or(default_spawn),
            PortalArrival::NetherPortal(pos, axis) => {
                self.level
                    .nether_portal_arrival(&self.dim_id, pos, axis)
                    .await
            }
            PortalArrival::EndEntry => self.level.prepare_end_entry().await,
            PortalArrival::EndExit => default_spawn,
        }
    }

    async fn finish_install(
        &mut self,
        id: EntityId,
        dest_pos: Vec3,
        override_yaw: Option<f32>,
        send_respawn_protocol: bool,
    ) {
        let dest_chunk = dest_pos.block_pos().chunk_pos();
        let (player_meta, yaw, pitch) = self
            .level
            .entities
            .query_one_mut::<(
                &mut EntityIdentity,
                &mut Transform,
                &mut Velocity,
                Option<&mut PlayerState>,
            )>(id)
            .map(|(ident, tf, vel, player)| {
                ident.dimension = self.dim_id.clone();
                if send_respawn_protocol {
                    vel.0 = Vec3::ZERO;
                }
                tf.set_transform(dest_pos, override_yaw, None, false);
                tf.dirty = false;
                let meta = player.map(|p| {
                    p.current_chunk = dest_chunk;
                    p.portal_cooldown = PORTAL_COOLDOWN_TICKS;
                    (p.game_mode, p.view_distance)
                });
                (meta, tf.yaw, tf.pitch)
            })
            .unwrap_or((None, 0.0, 0.0));
        self.level.sync_dimension_entity_partitions();

        if send_respawn_protocol
            && let Some((game_mode, view_distance)) = player_meta
            && let Some((dim_type_id, sea_level, is_flat, target_chunks)) =
                self.level.dimensions.get(&self.dim_id).map(|d| {
                    (
                        d.dimension_type_id,
                        d.sea_level,
                        d.is_flat,
                        Arc::clone(&d.chunks),
                    )
                })
        {
            if let Ok(dim_ident) = Identifier::parse(&self.dim_id) {
                let respawn = ClientboundRespawnPacket {
                    dimension_type_id: dim_type_id,
                    dimension: dim_ident.clone(),
                    hashed_seed: obfuscate_seed(self.level.level_data.seed),
                    game_type: game_mode as u8,
                    previous_game_type: game_mode as i8,
                    is_debug: false,
                    is_flat,
                    portal_cooldown: 0,
                    sea_level,
                    data_to_keep: 0x03, // KEEP_ATTRIBUTE_MODIFIERS | KEEP_ENTITY_DATA
                };
                self.level.send_to(
                    id,
                    OutboundPacket::new(ids::PLAY_CB_RESPAWN, respawn.encode()),
                );
                self.level.send_to(
                    id,
                    OutboundPacket::new(
                        ids::PLAY_CB_SET_DEFAULT_SPAWN_POSITION,
                        encode_set_default_spawn_position(
                            &dim_ident,
                            dest_pos.block_pos(),
                            0.0,
                            0.0,
                        ),
                    ),
                );
                self.level.send_to(
                    id,
                    OutboundPacket::new(ids::PLAY_CB_GAME_EVENT, encode_game_event(13, 0.0)),
                );
                self.level.send_to(
                    id,
                    OutboundPacket::new(
                        ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
                        encode_set_chunk_cache_center(dest_chunk.x, dest_chunk.z),
                    ),
                );
            }

            if let Some(dim) = self.level.dimensions.get_mut(&self.dim_id) {
                dim.runtime.tickets.add_ticket(
                    TicketKind::Portal,
                    dest_chunk,
                    2,
                    1,
                    Some(300),
                    self.level.current_tick,
                );
                dim.runtime.add_player_view(
                    id,
                    dest_chunk,
                    view_distance.clamp(0, 16),
                    HashSet::new(),
                );
                dim.runtime
                    .chunk_loader
                    .tick(&target_chunks, &self.level.net);
            }

            self.level.send_player_position(id, dest_pos, yaw, pitch);
            self.level.send_to(
                id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_TIME,
                    encode_set_time(self.level.current_tick as i64, self.level.day_time, 1.0),
                ),
            );
            self.level.sync_inventory(id);
            if self.dim_id == DIM_THE_END {
                self.level.sync_dragon_fight_to_player(id);
            }
        }

        self.level.sync_dimension_tracker(&self.dim_id);
    }

    async fn handle_control_message(&mut self, msg: DimensionMessage) {
        match msg {
            DimensionMessage::Action(action) => {
                self.level.pending_actions.push(action);
            }
            DimensionMessage::TransferIn {
                entity,
                arrival,
                override_yaw,
                connection,
                send_respawn_protocol,
            } => {
                if self.has_conflict(&entity) {
                    return;
                }
                let id = entity.id;
                let dest_pos = self.resolve_arrival(arrival).await;
                self.attach_entity(entity, connection);
                self.finish_install(id, dest_pos, override_yaw, send_respawn_protocol)
                    .await;
            }
            DimensionMessage::Extract {
                ticket,
                target,
                reply,
            } => {
                self.level.drain_pending_actions().await;
                let _ = reply.send(ticket.extract(self, target));
            }
            DimensionMessage::Install {
                ticket,
                arrival,
                override_yaw,
                send_respawn_protocol,
                reply,
            } => {
                if !ticket.pending() {
                    return;
                }
                let dest_pos = self.resolve_arrival(arrival).await;
                if ticket.install(self) {
                    self.finish_install(
                        ticket.entity_id,
                        dest_pos,
                        override_yaw,
                        send_respawn_protocol,
                    )
                    .await;
                    let _ = reply.send(true);
                } else {
                    let _ = reply.send(false);
                }
            }
            DimensionMessage::Restore { transfer, reply } => {
                let accepted = !self.has_conflict(&transfer.entity);
                if accepted {
                    self.restore_transfer(*transfer);
                }
                let _ = reply.send(accepted);
            }
            DimensionMessage::TransferOut {
                entity_id,
                target_dimension,
                target_pos,
                reply,
            } => {
                // TransferOut is a FIFO barrier. Do not advance world time here.
                self.level.drain_pending_actions().await;
                if reply.is_closed() {
                    return;
                }
                let transfer = self.extract_entity(entity_id, target_dimension, target_pos);
                if let Err(Some(transfer)) = reply.send(transfer) {
                    self.restore_transfer(transfer);
                }
            }
            DimensionMessage::BroadcastPacket(pkt) => {
                self.level.net.broadcast(pkt);
            }
            DimensionMessage::SyncClock {
                current_tick,
                day_time,
            } => {
                self.level.current_tick = current_tick;
                self.level.day_time = day_time;
                self.level.broadcast_time_sync();
            }
            DimensionMessage::SetTickProfiling(enabled) => self.level.set_tick_profiling(enabled),
            DimensionMessage::QueryTickProfile { reply } => {
                let _ = reply.send(self.level.tick_profile());
            }
            DimensionMessage::QueryPlayerPositions { reply } => {
                let positions = self
                    .level
                    .entities
                    .query::<hecs::With<(&EntityIdentity, &Transform), &PlayerState>>()
                    .iter()
                    .map(|(ident, tf)| (ident.id, tf.position))
                    .collect();
                let _ = reply.send(positions);
            }
            DimensionMessage::QuerySummary { reply } => {
                let player_count = self
                    .level
                    .entities
                    .query::<hecs::With<&crate::entity::EntityIdentity, &crate::entity::PlayerState>>()
                    .iter()
                    .count();
                let _ = reply.send(DimensionSummary {
                    id: self.dim_id.clone(),
                    entity_count: self.level.entities.len(),
                    player_count,
                    ticks_executed: self.ticks_executed,
                });
            }
            DimensionMessage::SaveDirty { reply } => {
                self.level.save_all_players();
                self.level.save_ops();
                let saved = self.level.save_local_dimensions().await.unwrap_or(0);
                let _ = reply.send(saved);
            }
            DimensionMessage::SyncOps(ops) => {
                self.level.ops = ops.into_iter().collect();
                let player_ids: Vec<EntityId> = self
                    .level
                    .entities
                    .query::<hecs::With<&crate::entity::EntityIdentity, &crate::entity::PlayerState>>()
                    .iter()
                    .map(|ident| ident.id)
                    .collect();
                for pid in player_ids {
                    self.level.send_commands_packet(pid);
                }
            }
        }
    }
}

fn default_spawn_for(dim_id: &str) -> Vec3 {
    match dim_id {
        DIM_THE_NETHER => NETHER_SPAWN_POS,
        DIM_THE_END => END_SPAWN_POS,
        _ => SPAWN_POS,
    }
}

#[derive(Clone)]
struct GlobalPlayerEntry {
    uuid: Uuid,
    name: String,
    properties: Vec<ProfileProperty>,
    dim_id: String,
    tx: OutboundSender,
}

/// Top-level coordinator managing one independent `DimensionActor` per dimension and
/// routing players, global chat, Tab-list, clock sync, and cross-dimension transfers between them.
pub struct ServerCoordinator {
    dimensions: HashMap<String, DimensionHandle>,
    transfer_timeout: std::time::Duration,
    entity_routes: HashMap<EntityId, String>,
    router: Option<LevelRouter>,
    event_tx: mpsc::UnboundedSender<CoordinatorEvent>,
    event_rx: Option<mpsc::UnboundedReceiver<CoordinatorEvent>>,
    global_players: HashMap<EntityId, GlobalPlayerEntry>,
    tasks: Vec<JoinHandle<()>>,
    shutdown_tx: watch::Sender<bool>,
}

impl ServerCoordinator {
    pub fn new(shutdown_tx: watch::Sender<bool>) -> Self {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        Self {
            dimensions: HashMap::new(),
            transfer_timeout: handoff::TRANSFER_TIMEOUT,
            entity_routes: HashMap::new(),
            router: None,
            event_tx,
            event_rx: Some(event_rx),
            global_players: HashMap::new(),
            tasks: Vec::new(),
            shutdown_tx,
        }
    }

    /// Bound each delivery or rollback wait. The default is ten seconds.
    pub fn set_transfer_timeout(&mut self, timeout: std::time::Duration) {
        self.transfer_timeout = timeout;
    }

    pub fn with_router(mut self, router: LevelRouter) -> Self {
        self.router = Some(router);
        self
    }

    pub fn event_sender(&self) -> mpsc::UnboundedSender<CoordinatorEvent> {
        self.event_tx.clone()
    }

    /// Registers an already-built `DimensionActor` handle with the coordinator and spawns its task.
    pub fn register_and_spawn_actor(
        &mut self,
        mut actor: DimensionActor,
        handle: DimensionHandle,
    ) -> DimensionHandle {
        let dim_id = handle.id.clone();
        actor.set_coordinator_tx(self.event_tx.clone());
        let rx = self.shutdown_tx.subscribe();
        let task = tokio::spawn(actor.run(rx));
        self.tasks.push(task);
        self.dimensions.insert(dim_id.clone(), handle.clone());
        if let Some(router) = &self.router {
            router.register_dimension(handle.clone());
        } else if dim_id == DIM_OVERWORLD {
            self.router = Some(LevelRouter::new(handle.clone()));
        }
        handle
    }

    /// Spawns a dedicated 20 TPS `DimensionActor` task for `world`.
    pub fn spawn_dimension(
        &mut self,
        world: DimensionWorld,
        metrics: Arc<TickMetrics>,
        next_entity_id: Arc<AtomicI32>,
    ) -> DimensionHandle {
        let (actor, handle) =
            DimensionActor::new(world, metrics, next_entity_id, self.shutdown_tx.clone());
        self.register_and_spawn_actor(actor, handle)
    }

    /// Returns a cloneable `LevelRouter` routing connection actions to the active `DimensionActor`s.
    pub fn router(&self) -> Option<LevelRouter> {
        self.router.clone()
    }

    pub fn dimension(&self, dim_id: &str) -> Option<&DimensionHandle> {
        self.dimensions.get(dim_id)
    }

    pub fn entity_dimension(&self, entity_id: EntityId) -> Option<&str> {
        self.entity_routes.get(&entity_id).map(String::as_str)
    }

    /// Routes a transferable ECS entity into its initial dimension and records its route.
    pub fn insert_entity(
        &mut self,
        dim_id: &str,
        entity: TransferredEntity,
        connection: Option<OutboundSender>,
    ) -> bool {
        let Some(handle) = self.dimensions.get(dim_id) else {
            return false;
        };
        let entity_id = entity.id;
        if self.entity_routes.contains_key(&entity_id) {
            return false;
        }
        let pos = entity.position;
        if handle.send(DimensionMessage::TransferIn {
            entity,
            arrival: PortalArrival::Direct(Some(pos)),
            override_yaw: None,
            connection,
            send_respawn_protocol: false,
        }) {
            self.entity_routes.insert(entity_id, dim_id.to_owned());
            if let Some(router) = &self.router {
                router.set_entity_route(entity_id, dim_id);
            }
            true
        } else {
            false
        }
    }

    /// Atomically transfers ownership of `entity_id` from its current dimension actor to `target_dim`.
    pub async fn transfer_entity(
        &mut self,
        entity_id: EntityId,
        target_dim: &str,
        target_pos: Vec3,
    ) -> bool {
        let Some(from_dim) = self.entity_routes.get(&entity_id).cloned() else {
            return false;
        };
        self.transfer_entity_between(
            entity_id,
            &from_dim,
            target_dim,
            PortalArrival::Direct(Some(target_pos)),
            false,
        )
        .await
    }

    async fn transfer_entity_between(
        &mut self,
        entity_id: EntityId,
        from_dim: &str,
        target_dim: &str,
        arrival: PortalArrival,
        send_respawn_protocol: bool,
    ) -> bool {
        let target_dim = normalize_dimension_id(target_dim)
            .unwrap_or(target_dim)
            .to_owned();
        if from_dim == target_dim {
            return true;
        }
        let Some(from_handle) = self.dimensions.get(from_dim).cloned() else {
            return false;
        };
        let Some(to_handle) = self.dimensions.get(&target_dim).cloned() else {
            return false;
        };
        if let Some(router) = &self.router
            && !router.begin_transfer(entity_id, from_dim)
        {
            return false;
        }
        Handoff::new(self, entity_id, from_handle, to_handle)
            .run(arrival, send_respawn_protocol)
            .await
    }

    fn abandon_route(&mut self, id: EntityId) {
        tracing::error!(
            id,
            "unable to confirm dimension ownership, closing player route"
        );
        if let Some(router) = &self.router {
            router.remove_entity_route(id);
        }
        self.entity_routes.remove(&id);
        self.global_players.remove(&id);
    }

    /// Runs the coordinator event loop until `shutdown` signals `true`, then gracefully shuts down
    /// all spawned `DimensionActor` tasks.
    pub async fn run_event_loop(mut self, mut shutdown: watch::Receiver<bool>) {
        let mut rx = self.event_rx.take().expect("event loop already running");
        loop {
            tokio::select! {
                Some(ev) = rx.recv() => {
                    self.handle_event(ev).await;
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
        self.shutdown().await;
    }

    fn send_system_chat_to(&self, entity_id: EntityId, message: &str) {
        if let Some(player) = self.global_players.get(&entity_id)
            && let Ok(body) = encode_system_chat(message, false)
        {
            let _ = player
                .tx
                .send(OutboundPacket::new(ids::PLAY_CB_SYSTEM_CHAT, body));
        }
    }

    async fn handle_event(&mut self, ev: CoordinatorEvent) {
        match ev {
            CoordinatorEvent::RequestTransfer {
                entity_id,
                from_dim,
                target_dim,
                arrival,
            } => {
                self.transfer_entity_between(entity_id, &from_dim, &target_dim, arrival, true)
                    .await;
            }
            CoordinatorEvent::PlayerJoinedGlobal {
                entity_id,
                uuid,
                name,
                properties,
                dim_id,
                tx,
            } => {
                let newcomer_info = OutboundPacket::new(
                    ids::PLAY_CB_PLAYER_INFO_UPDATE,
                    encode_player_info_add(uuid, &name, &properties, true),
                );
                // Sync Tab list only with players currently in OTHER dimensions (same-dim already synced locally).
                for (&other_id, other) in &self.global_players {
                    if other_id == entity_id || other.dim_id == dim_id {
                        continue;
                    }
                    let _ = other.tx.send(newcomer_info.clone());
                    let _ = tx.send(OutboundPacket::new(
                        ids::PLAY_CB_PLAYER_INFO_UPDATE,
                        encode_player_info_add(other.uuid, &other.name, &other.properties, true),
                    ));
                }
                self.entity_routes.insert(entity_id, dim_id.clone());
                self.global_players.insert(
                    entity_id,
                    GlobalPlayerEntry {
                        uuid,
                        name,
                        properties,
                        dim_id,
                        tx,
                    },
                );
            }
            CoordinatorEvent::PlayerLeftGlobal {
                entity_id,
                uuid,
                from_dim,
            } => {
                self.entity_routes.remove(&entity_id);
                self.global_players.remove(&entity_id);
                if let Some(router) = &self.router {
                    router.remove_entity_route(entity_id);
                }
                let remove_pkt = OutboundPacket::new(
                    ids::PLAY_CB_PLAYER_INFO_REMOVE,
                    encode_player_info_remove(&[uuid]),
                );
                for (dim_id, handle) in &self.dimensions {
                    if dim_id != &from_dim {
                        let _ = handle.send(DimensionMessage::BroadcastPacket(remove_pkt.clone()));
                    }
                }
            }
            CoordinatorEvent::GlobalSystemChat { from_dim, message } => {
                if let Ok(body) = encode_system_chat(&message, false) {
                    let pkt = OutboundPacket::new(ids::PLAY_CB_SYSTEM_CHAT, body);
                    for (dim_id, handle) in &self.dimensions {
                        if dim_id != &from_dim {
                            let _ = handle.send(DimensionMessage::BroadcastPacket(pkt.clone()));
                        }
                    }
                }
            }
            CoordinatorEvent::TeleportToPlayer {
                requester_id,
                target_name,
            } => {
                let target_lower = target_name.to_ascii_lowercase();
                let target = self
                    .global_players
                    .iter()
                    .find(|(_, p)| p.name.to_ascii_lowercase() == target_lower)
                    .map(|(&id, p)| (id, p.name.clone(), p.dim_id.clone()));
                let Some((target_id, resolved_name, target_dim)) = target else {
                    self.send_system_chat_to(
                        requester_id,
                        &format!("No player named '{target_name}' is online."),
                    );
                    return;
                };
                let Some(from_dim) = self.entity_routes.get(&requester_id).cloned() else {
                    return;
                };
                if from_dim == target_dim {
                    return;
                }
                let Some(handle) = self.dimensions.get(&target_dim).cloned() else {
                    self.send_system_chat_to(
                        requester_id,
                        &format!("Could not teleport to {resolved_name}."),
                    );
                    return;
                };
                let target_pos = handle.player_positions().await.and_then(|positions| {
                    positions
                        .into_iter()
                        .find(|(id, _)| *id == target_id)
                        .map(|(_, pos)| pos)
                });
                let Some(target_pos) = target_pos else {
                    self.send_system_chat_to(
                        requester_id,
                        &format!("Could not teleport to {resolved_name}."),
                    );
                    return;
                };
                let ok = self
                    .transfer_entity_between(
                        requester_id,
                        &from_dim,
                        &target_dim,
                        PortalArrival::Direct(Some(target_pos)),
                        true,
                    )
                    .await;
                if ok {
                    self.send_system_chat_to(
                        requester_id,
                        &format!("Teleported to {resolved_name}"),
                    );
                } else {
                    self.send_system_chat_to(
                        requester_id,
                        &format!("Could not teleport to {resolved_name}."),
                    );
                }
            }
            CoordinatorEvent::ClockSync {
                current_tick,
                day_time,
            } => {
                for (dim_id, handle) in &self.dimensions {
                    if dim_id != DIM_OVERWORLD {
                        let _ = handle.send(DimensionMessage::SyncClock {
                            current_tick,
                            day_time,
                        });
                    }
                }
            }
            CoordinatorEvent::OpsUpdated { from_dim, ops } => {
                for (dim_id, handle) in &self.dimensions {
                    if dim_id != &from_dim {
                        let _ = handle.send(DimensionMessage::SyncOps(ops.clone()));
                    }
                }
            }
            CoordinatorEvent::SaveAll { exclude_dim, reply } => {
                let mut receivers = Vec::with_capacity(self.dimensions.len());
                for (dim_id, handle) in &self.dimensions {
                    if dim_id == &exclude_dim {
                        continue;
                    }
                    let (tx, rx) = oneshot::channel();
                    if handle.send(DimensionMessage::SaveDirty { reply: tx }) {
                        receivers.push(rx);
                    }
                }
                let mut total = 0usize;
                for rx in receivers {
                    if let Ok(n) = rx.await {
                        total += n;
                    }
                }
                let _ = reply.send(total);
            }
        }
    }

    /// Signals every `DimensionActor` to stop and awaits their graceful shutdown.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::config::EntityActivationConfig;
    use crate::server::level::{DimensionRuntime, NETHER_SPAWN_POS, SPAWN_POS};
    use crate::world::{
        ChunkManager, DIM_OVERWORLD, DIM_THE_NETHER, DimensionTypeDef, VoidGenerator,
    };

    fn make_dim(id: &str, spawn: Vec3) -> DimensionWorld {
        DimensionWorld {
            id: id.to_owned(),
            dimension_type: if id == DIM_THE_NETHER {
                DimensionTypeDef::nether_default()
            } else {
                DimensionTypeDef::overworld_default()
            },
            dimension_type_id: if id == DIM_THE_NETHER { 3 } else { 0 },
            sea_level: 63,
            is_flat: true,
            spawn_pos: spawn,
            chunks: Arc::new(ChunkManager::in_memory(Arc::new(VoidGenerator))),
            entity_activation: EntityActivationConfig::default(),
            chunk_unload_delay_secs: 60,
            runtime: DimensionRuntime::default(),
        }
    }

    #[tokio::test]
    async fn coordinator_runs_independent_dimensions_and_transfers_entity_ownership() {
        let (shutdown_tx, _) = watch::channel(false);
        let mut coord = ServerCoordinator::new(shutdown_tx);
        let metrics = Arc::new(TickMetrics::default());
        let next_id = Arc::new(AtomicI32::new(100));

        let ow = coord.spawn_dimension(
            make_dim(DIM_OVERWORLD, SPAWN_POS),
            Arc::clone(&metrics),
            Arc::clone(&next_id),
        );
        let nether = coord.spawn_dimension(
            make_dim(DIM_THE_NETHER, NETHER_SPAWN_POS),
            Arc::clone(&metrics),
            Arc::clone(&next_id),
        );

        let (tx, _rx) = crate::server::level::outbound_channel();
        let player = TransferredEntity::from_player(crate::entity::PlayerBundle::new(
            1,
            Uuid::new_v4(),
            "Steve".into(),
            Vec::new(),
            DIM_OVERWORLD.to_owned(),
            SPAWN_POS,
            4,
        ));
        assert!(coord.insert_entity(DIM_OVERWORLD, player, Some(tx)));

        let ow_before = ow.summary().await.unwrap();
        let nether_before = nether.summary().await.unwrap();
        assert_eq!(ow_before.player_count, 1);
        assert_eq!(nether_before.player_count, 0);

        assert!(
            coord
                .transfer_entity(1, DIM_THE_NETHER, NETHER_SPAWN_POS)
                .await
        );
        assert_eq!(coord.entity_dimension(1), Some(DIM_THE_NETHER));

        let ow_after = ow.summary().await.unwrap();
        let nether_after = nether.summary().await.unwrap();
        assert_eq!(ow_after.player_count, 0);
        assert_eq!(nether_after.player_count, 1);

        coord.shutdown().await;
    }

    // Drive both actor mailboxes manually. Each receive marks a precise handoff boundary.
    fn transfer_fixture() -> (
        ServerCoordinator,
        LevelRouter,
        DimensionActor,
        DimensionActor,
    ) {
        let shutdown = watch::channel(false).0;
        let mut coord = ServerCoordinator::new(shutdown.clone());
        let actor = |dim, spawn| {
            DimensionActor::new(
                make_dim(dim, spawn),
                Arc::new(TickMetrics::default()),
                Arc::new(AtomicI32::new(100)),
                shutdown.clone(),
            )
        };
        let (source, ow) = actor(DIM_OVERWORLD, SPAWN_POS);
        let (dest, nether) = actor(DIM_THE_NETHER, NETHER_SPAWN_POS);
        let router = LevelRouter::new(ow.clone());
        router.register_dimension(nether.clone());
        coord.router = Some(router.clone());
        coord.dimensions.insert(ow.id.clone(), ow);
        coord.dimensions.insert(nether.id.clone(), nether);
        let player = crate::entity::PlayerBundle::new(
            1,
            Uuid::from_u128(1),
            "Traveler".into(),
            vec![],
            DIM_OVERWORLD.into(),
            SPAWN_POS,
            2,
        );
        assert!(coord.insert_entity(DIM_OVERWORLD, TransferredEntity::from_player(player), None));
        (coord, router, source, dest)
    }

    async fn receive(actor: &mut DimensionActor) {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), actor.rx.recv())
            .await
            .expect("missing actor message")
            .unwrap();
        actor.enqueue_or_handle_message(msg).await;
    }

    fn select(slot: u8) -> LevelAction {
        LevelAction::PlayerSelectSlot { entity_id: 1, slot }
    }

    #[tokio::test]
    async fn transfer_orders_prior_and_buffered_inputs_before_live_input() {
        let (mut coord, router, mut source, mut dest) = transfer_fixture();
        receive(&mut source).await;
        router.send(select(2));
        receive(&mut source).await;
        let (ok, ()) = tokio::join!(
            coord.transfer_entity(1, DIM_THE_NETHER, NETHER_SPAWN_POS),
            async {
                receive(&mut source).await;
                assert!(!source.level.has_entity(1));
                assert_eq!(source.level.current_tick, 0);
                router.send(select(3));
                receive(&mut dest).await;
                assert_eq!(
                    dest.level.with_player(1, |p| p.inventory.selected_hotbar),
                    Some(2)
                );
                assert_eq!(dest.level.entities.id_by_uuid(Uuid::from_u128(1)), Some(1));
                router.send(select(4));
            }
        );
        assert!(ok);
        router.send(select(5));
        for slot in [3, 4, 5] {
            receive(&mut dest).await;
            dest.level.drain_pending_actions().await;
            assert_eq!(
                dest.level.with_player(1, |p| p.inventory.selected_hotbar),
                Some(slot)
            );
        }
        assert!(source.rx.try_recv().is_err() && dest.rx.try_recv().is_err());
        assert_eq!(source.level.entities.id_by_uuid(Uuid::from_u128(1)), None);
    }

    #[tokio::test]
    async fn closed_target_restores_source_and_replays_input() {
        let (mut coord, router, mut source, dest) = transfer_fixture();
        receive(&mut source).await;
        drop(dest);
        let (ok, ()) = tokio::join!(
            coord.transfer_entity(1, DIM_THE_NETHER, NETHER_SPAWN_POS),
            async {
                receive(&mut source).await;
                router.send(select(6));
                receive(&mut source).await;
            }
        );
        assert!(!ok);
        receive(&mut source).await;
        source.level.drain_pending_actions().await;
        assert_eq!(coord.entity_dimension(1), Some(DIM_OVERWORLD));
        assert_eq!(
            source.level.with_player(1, |p| p.inventory.selected_hotbar),
            Some(6)
        );
        assert_eq!(
            source.level.entities.id_by_uuid(Uuid::from_u128(1)),
            Some(1)
        );
        assert_eq!(source.level.entity_position(1), Some(SPAWN_POS));
        let runtime = &mut source
            .level
            .dimensions
            .get_mut(DIM_OVERWORLD)
            .unwrap()
            .runtime;
        assert_eq!(runtime.chunk_loader.player_count(), 1);
        assert_eq!(
            runtime.tickets.level_of(SPAWN_POS.block_pos().chunk_pos()),
            crate::world::ChunkLoadLevel::EntityTicking
        );
    }

    #[tokio::test]
    async fn leave_during_transfer_is_terminal() {
        let (mut coord, router, mut source, mut dest) = transfer_fixture();
        receive(&mut source).await;
        let (ok, ()) = tokio::join!(
            coord.transfer_entity(1, DIM_THE_NETHER, NETHER_SPAWN_POS),
            async {
                receive(&mut source).await;
                router.send(LevelAction::PlayerLeave { entity_id: 1 });
                router.send(select(7));
                receive(&mut dest).await;
            }
        );
        assert!(ok);
        receive(&mut dest).await;
        dest.level.drain_pending_actions().await;
        router.send(select(8));
        assert!(!source.level.has_entity(1) && !dest.level.has_entity(1));
        assert!(source.rx.try_recv().is_err() && dest.rx.try_recv().is_err());
        assert!(!router.player_routes.read().unwrap().contains_key(&1));
    }

    #[tokio::test]
    async fn uuid_conflict_preserves_both_owners_and_source_cooldown() {
        let (mut coord, _, mut source, mut dest) = transfer_fixture();
        receive(&mut source).await;
        source
            .level
            .with_player_mut(1, |p| p.portal_cooldown = 42)
            .unwrap();
        let uuid = Uuid::from_u128(1);
        let resident = crate::entity::PlayerBundle::new(
            2,
            uuid,
            "Resident".into(),
            vec![],
            DIM_THE_NETHER.into(),
            NETHER_SPAWN_POS,
            2,
        );
        dest.level.entities.spawn_bundle(2, uuid, resident);
        let (ok, ()) = tokio::join!(
            coord.transfer_entity(1, DIM_THE_NETHER, NETHER_SPAWN_POS),
            async {
                receive(&mut source).await;
                receive(&mut dest).await;
                receive(&mut source).await;
            }
        );
        assert!(!ok);
        assert_eq!(source.level.with_player(1, |p| p.portal_cooldown), Some(42));
        assert_eq!(source.level.entities.id_by_uuid(uuid), Some(1));
        assert_eq!(dest.level.entities.id_by_uuid(uuid), Some(2));
        assert!(!dest.level.has_entity(1));
    }

    #[tokio::test]
    async fn transfer_overflow_enqueues_one_terminal_leave() {
        let (_, router, mut source, _) = transfer_fixture();
        receive(&mut source).await;
        assert!(router.begin_transfer(1, DIM_OVERWORLD));
        for _ in 0..MAX_MESSAGES_PER_TICK + 2 {
            router.send(select(1));
        }
        assert!(router.finish_transfer(1, &router.default_dim));
        for _ in 0..MAX_MESSAGES_PER_TICK {
            assert!(matches!(
                source.rx.try_recv(),
                Ok(DimensionMessage::Action(
                    LevelAction::PlayerSelectSlot { .. }
                ))
            ));
        }
        assert!(matches!(
            source.rx.try_recv(),
            Ok(DimensionMessage::Action(LevelAction::PlayerLeave { .. }))
        ));
        assert!(source.rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn cancelled_handoff_rejects_late_install_and_replays_after_restore() {
        let (mut coord, router, mut source, mut dest) = transfer_fixture();
        receive(&mut source).await;
        let mut transfer = Box::pin(coord.transfer_entity(1, DIM_THE_NETHER, NETHER_SPAWN_POS));
        let late = tokio::select! {
            _=&mut transfer=>panic!("completed before install"),
            msg=async {
                receive(&mut source).await;
                router.send(select(7));
                dest.rx.recv().await.unwrap()
            }=>msg,
        };
        assert_eq!(router.transfer_backlog(), (1, 1, 1));
        drop(transfer);
        assert_eq!(router.transfer_backlog(), (0, 0, 0));
        assert_eq!(coord.entity_dimension(1), Some(DIM_OVERWORLD));
        dest.enqueue_or_handle_message(late).await;
        assert!(!dest.level.has_entity(1));
        receive(&mut source).await;
        receive(&mut source).await;
        source.level.drain_pending_actions().await;
        assert_eq!(
            source.level.with_player(1, |p| p.inventory.selected_hotbar),
            Some(7)
        );
        assert_eq!(
            source.level.entities.id_by_uuid(Uuid::from_u128(1)),
            Some(1)
        );
    }

    #[tokio::test]
    async fn missing_install_reply_uses_receipt_and_rejects_duplicate_claim() {
        let (mut coord, router, mut source, mut dest) = transfer_fixture();
        receive(&mut source).await;
        let (ok, ()) = tokio::join!(
            coord.transfer_entity(1, DIM_THE_NETHER, NETHER_SPAWN_POS),
            async {
                receive(&mut source).await;
                let Some(DimensionMessage::Install {
                    ticket,
                    arrival,
                    override_yaw,
                    send_respawn_protocol,
                    reply,
                }) = dest.rx.recv().await
                else {
                    panic!("expected install")
                };
                let pos = dest.resolve_arrival(arrival).await;
                assert!(ticket.install(&mut dest));
                assert!(!ticket.install(&mut dest));
                dest.finish_install(1, pos, override_yaw, send_respawn_protocol)
                    .await;
                router.send(select(3));
                drop(reply);
            }
        );
        assert!(ok);
        assert_eq!(coord.entity_dimension(1), Some(DIM_THE_NETHER));
        assert!(!source.level.has_entity(1));
        assert_eq!(dest.level.entity_count(), 1);
        receive(&mut dest).await;
        dest.level.drain_pending_actions().await;
        assert_eq!(
            dest.level.with_player(1, |p| p.inventory.selected_hotbar),
            Some(3)
        );
    }

    #[tokio::test]
    async fn expired_extraction_cannot_remove_player_on_a_later_tick() {
        let (mut coord, router, mut source, mut dest) = transfer_fixture();
        receive(&mut source).await;
        coord.transfer_timeout = std::time::Duration::ZERO;
        assert!(
            !coord
                .transfer_entity(1, DIM_THE_NETHER, NETHER_SPAWN_POS)
                .await
        );
        receive(&mut source).await;
        assert!(source.level.has_entity(1));
        assert_eq!(router.transfer_backlog(), (0, 0, 0));
        assert!(dest.rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn cancelling_after_destination_claim_keeps_new_owner() {
        let (mut coord, router, mut source, mut dest) = transfer_fixture();
        receive(&mut source).await;
        let mut transfer = Box::pin(coord.transfer_entity(1, DIM_THE_NETHER, NETHER_SPAWN_POS));
        tokio::select! {
            _=&mut transfer=>panic!("reply not yet polled"),
            ()=async {
                receive(&mut source).await;
                receive(&mut dest).await;
            }=>{},
        }
        drop(transfer);
        assert_eq!(coord.entity_dimension(1), Some(DIM_THE_NETHER));
        router.send(select(4));
        receive(&mut dest).await;
        assert!(!source.level.has_entity(1));
        assert!(dest.level.has_entity(1));
    }

    #[tokio::test]
    async fn position_snapshot_reads_committed_state_without_advancing_inputs() {
        let (coord, router, mut source, mut dest) = transfer_fixture();
        receive(&mut source).await;
        let ow = coord.dimension(DIM_OVERWORLD).unwrap();
        let nether = coord.dimension(DIM_THE_NETHER).unwrap();
        let moved = Vec3::new(SPAWN_POS.x + 1., SPAWN_POS.y, SPAWN_POS.z);
        router.send(LevelAction::PlayerMove {
            entity_id: 1,
            position: moved,
            yaw: None,
            pitch: None,
            on_ground: true,
        });
        receive(&mut source).await;
        let (before, ()) = tokio::join!(ow.player_positions(), receive(&mut source));
        assert_eq!(before.unwrap(), [(1, SPAWN_POS)]);
        assert_eq!(source.level.pending_actions.len(), 1);
        let (other, ()) = tokio::join!(nether.player_positions(), receive(&mut dest));
        assert!(other.unwrap().is_empty());

        source.level.tick().await;
        let (after, ()) = tokio::join!(ow.player_positions(), receive(&mut source));
        assert_eq!(after.unwrap(), [(1, moved)]);
    }

    #[tokio::test]
    async fn profile_is_scoped_to_the_requested_actor() {
        let (coord, _, mut source, mut dest) = transfer_fixture();
        receive(&mut source).await;
        let handle = coord.dimension(DIM_OVERWORLD).unwrap();
        assert!(handle.set_tick_profiling(true));
        receive(&mut source).await;
        source.level.tick().await;
        dest.level.tick().await;
        let (profile, ()) = tokio::join!(handle.tick_profile(), receive(&mut source));
        assert!(
            profile
                .unwrap()
                .iter()
                .any(|s| s.phase == crate::server::level::TickPhase::Survival && s.mean_work == 1.)
        );
        assert!(dest.level.tick_profile().is_empty());
        assert!(handle.set_tick_profiling(false));
        receive(&mut source).await;
        assert!(source.level.tick_profile().is_empty());
    }
}
