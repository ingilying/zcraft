//! Shared Play-phase service: hosts the decoupled `bevy_ecs` `GameEngine`,
//! world persistence handle, OP list, command registry, and graceful shutdown trigger.
use super::sync;
use crate::{
    config::GameMode,
    game::{
        GameEngine, GameInput, Inventory, PlayerSnapshot,
        resources::{EntityIdAllocator, EntityIdLease},
        runtime::{EngineCommand, GameRuntime, Reply, send_command_async},
    },
    players::Players,
    protocol::{
        Clientbound,
        packets::play::{GameEvent, TimeUpdate},
    },
    world::{self, World},
};
use std::{
    collections::HashSet,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
};
use uuid::Uuid;

use crate::game::runtime::GAME_INPUT_QUEUE_CAPACITY;

enum PlayerSaveCommand {
    Save(Box<crate::game::Player>, Box<Inventory>),
    LoadChunkEntities([i32; 2]),
    SaveChunkEntities([i32; 2], Vec<world::SavedMob>),
    Flush(Reply<()>),
}

/// Handle owning the `GameRuntime` (20 TPS game-loop + outbound sync worker)
/// and the background playerdata persistence worker.
/// Calling `shutdown()` (or dropping the handle) stops the loop cleanly,
/// drains remaining queued commands, flushes outbound sync and playerdata saves,
/// joins all threads, and returns `GameEngine` ownership back to `PlayService`.
pub struct GameLoopHandle {
    runtime: Option<GameRuntime>,
    player_save_tx: Arc<Mutex<Option<mpsc::Sender<PlayerSaveCommand>>>>,
    save_thread: Option<JoinHandle<()>>,
}

impl GameLoopHandle {
    /// Gracefully stop the dedicated game-loop thread, draining queued commands,
    /// flushing all outbound sync batches and pending playerdata writes, and
    /// returning `GameEngine` ownership.
    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        // 1. Shut down game loop + outbound sync worker first so all `PersistPlayer`
        //    outputs are enqueued and the worker's `save_tx` clone is dropped.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown();
        }
        // 2. Detach the shared save sender and wait for all pending playerdata writes.
        *self.player_save_tx.lock().expect("player_save_tx poisoned") = None;
        if let Some(handle) = self.save_thread.take()
            && let Err(error) = handle.join()
        {
            tracing::error!(?error, "player persistence worker thread panicked");
        }
    }
}

impl Drop for GameLoopHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

pub struct PlayService {
    world: Arc<World>,
    /// Holds `Some(GameEngine)` when running headless (no dedicated game loop
    /// attached) and `None` while the dedicated OS game-loop thread exclusively
    /// owns the engine. Ownership is restored on clean loop shutdown.
    engine: Arc<Mutex<Option<GameEngine>>>,
    /// Bounded FIFO channel to the dedicated OS game-loop thread when active.
    loop_tx: Arc<Mutex<Option<SyncSender<EngineCommand>>>>,
    /// Background playerdata persistence worker channel (off the game-loop thread).
    player_save_tx: Arc<Mutex<Option<mpsc::Sender<PlayerSaveCommand>>>>,
    /// Exponential-moving-average tick duration in microseconds (MSPT * 1000).
    mspt_micros: Arc<AtomicU64>,
    ops: Mutex<HashSet<String>>,
    shutdown: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
    pub(super) game_mode: GameMode,
    commands: crate::command::CommandRegistry,
    max_view_distance: i32,
    entity_ids: Arc<EntityIdAllocator>,
}

impl PlayService {
    pub fn new() -> io::Result<Self> {
        Self::with_max_view_distance(world::DEFAULT_VIEW_DISTANCE)
    }

    pub fn with_max_view_distance(max_view_distance: i32) -> io::Result<Self> {
        Self::with_options(max_view_distance, GameMode::default())
    }

    pub fn with_options(max_view_distance: i32, game_mode: GameMode) -> io::Result<Self> {
        Self::with_world(max_view_distance, game_mode, Arc::new(World::new()))
    }

    pub fn with_world(
        max_view_distance: i32,
        game_mode: GameMode,
        world: Arc<World>,
    ) -> io::Result<Self> {
        world::validate_view_distance(max_view_distance)?;
        let entity_ids = Arc::new(EntityIdAllocator::default());
        let engine = GameEngine::new(world.clone(), entity_ids.clone());
        Ok(Self {
            world,
            engine: Arc::new(Mutex::new(Some(engine))),
            loop_tx: Arc::new(Mutex::new(None)),
            player_save_tx: Arc::new(Mutex::new(None)),
            mspt_micros: Arc::new(AtomicU64::new(0)),
            ops: Mutex::new(HashSet::new()),
            shutdown: Mutex::new(None),
            game_mode,
            commands: crate::command::CommandRegistry::default(),
            max_view_distance,
            entity_ids,
        })
    }

    /// Move `GameEngine` into a dedicated OS thread with a bounded FIFO command
    /// queue and an independent 20 TPS tick loop so Tokio async IO workers never
    /// contend on `GameEngine` or execute gameplay simulation.
    pub(crate) fn start_game_loop(
        &self,
        players: Players,
        tick_notify: Option<tokio::sync::mpsc::Sender<()>>,
    ) -> io::Result<GameLoopHandle> {
        self.start_game_loop_with_capacity(players, GAME_INPUT_QUEUE_CAPACITY, tick_notify)
    }

    pub(crate) fn start_game_loop_with_capacity(
        &self,
        players: Players,
        capacity: usize,
        tick_notify: Option<tokio::sync::mpsc::Sender<()>>,
    ) -> io::Result<GameLoopHandle> {
        let engine = self
            .engine
            .lock()
            .expect("game engine poisoned")
            .take()
            .ok_or_else(|| io::Error::other("game loop is already running"))?;

        let (save_tx, save_rx) = mpsc::channel::<PlayerSaveCommand>();
        let save_world = self.world.clone();
        let save_loop_tx = self.loop_tx.clone();
        let save_thread = thread::Builder::new()
            .name("zcraft-player-save".into())
            .spawn(move || {
                while let Ok(cmd) = save_rx.recv() {
                    match cmd {
                        PlayerSaveCommand::Save(player, inventory) => {
                            if let Err(error) = save_world.save_player(&player, &inventory) {
                                tracing::warn!(
                                    uuid = %player.uuid,
                                    %error,
                                    "failed to save playerdata"
                                );
                            }
                        }
                        PlayerSaveCommand::LoadChunkEntities(chunk) => {
                            match save_world.load_chunk_entities(chunk) {
                                Ok(mobs) => {
                                    let tx = save_loop_tx
                                        .lock()
                                        .expect("loop_tx poisoned")
                                        .clone();
                                    if let Some(tx) = tx {
                                        let _ = tx.send(EngineCommand::Input(
                                            GameInput::ChunkEntitiesLoaded { chunk, mobs },
                                        ));
                                    }
                                }
                                Err(error) => {
                                    tracing::warn!(
                                        ?chunk,
                                        %error,
                                        "failed to load chunk entities"
                                    );
                                }
                            }
                        }
                        PlayerSaveCommand::SaveChunkEntities(chunk, mobs) => {
                            if let Err(error) = save_world.save_chunk_entities(&[(chunk, mobs)]) {
                                tracing::warn!(
                                    ?chunk,
                                    %error,
                                    "failed to save chunk entities"
                                );
                            }
                        }
                        PlayerSaveCommand::Flush(done) => {
                            done.send(());
                        }
                    }
                }
            })?;
        *self.player_save_tx.lock().expect("player_save_tx poisoned") = Some(save_tx.clone());

        let sync_players = players.clone();
        let sync_save_tx = save_tx.clone();
        drop(save_tx);

        let runtime = match GameRuntime::start(
            engine,
            self.engine.clone(),
            self.loop_tx.clone(),
            capacity,
            self.mspt_micros.clone(),
            tick_notify,
            move |outputs| {
                sync::apply_outputs(&sync_players, outputs, |op| {
                    enqueue_persist_op(&sync_save_tx, op)
                })
            },
        ) {
            Ok(runtime) => runtime,
            Err(error) => {
                *self.player_save_tx.lock().expect("player_save_tx poisoned") = None;
                let _ = save_thread.join();
                return Err(error);
            }
        };

        Ok(GameLoopHandle {
            runtime: Some(runtime),
            player_save_tx: self.player_save_tx.clone(),
            save_thread: Some(save_thread),
        })
    }

    fn current_loop_tx(&self) -> Option<SyncSender<EngineCommand>> {
        self.loop_tx.lock().expect("loop_tx poisoned").clone()
    }

    /// Wait for any queued background playerdata writes to hit disk before loading.
    pub(crate) fn flush_player_saves(&self) {
        let tx = self
            .player_save_tx
            .lock()
            .expect("player_save_tx poisoned")
            .clone();
        if let Some(tx) = tx {
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            if tx
                .send(PlayerSaveCommand::Flush(Reply::Sync(done_tx)))
                .is_ok()
            {
                let _ = done_rx.recv();
            }
        }
    }

    /// Non-blocking async barrier waiting for queued background playerdata writes.
    pub(crate) async fn flush_player_saves_async(&self) {
        let tx = self
            .player_save_tx
            .lock()
            .expect("player_save_tx poisoned")
            .clone();
        if let Some(tx) = tx {
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            if tx
                .send(PlayerSaveCommand::Flush(Reply::Async(done_tx)))
                .is_ok()
            {
                let _ = done_rx.await;
            }
        }
    }

    fn with_inline_engine<R>(&self, f: impl FnOnce(&mut GameEngine) -> R) -> io::Result<R> {
        let mut guard = self.engine.lock().expect("game engine poisoned");
        let engine = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("game engine unavailable"))?;
        Ok(f(engine))
    }

    fn persist_inline(&self, players: &Players, op: sync::PersistOp) {
        match op {
            sync::PersistOp::Player(player, inventory) => {
                if let Err(error) = self.world.save_player(&player, &inventory) {
                    tracing::warn!(
                        uuid = %player.uuid,
                        %error,
                        "failed to save playerdata"
                    );
                }
            }
            sync::PersistOp::SaveChunkEntities(chunk, mobs) => {
                if let Err(error) = self.world.save_chunk_entities(&[(chunk, mobs)]) {
                    tracing::warn!(?chunk, %error, "failed to save chunk entities");
                }
            }
            sync::PersistOp::LoadChunkEntities(chunk) => {
                match self.world.load_chunk_entities(chunk) {
                    Ok(mobs) => {
                        if let Ok(outputs) = self.with_inline_engine(|engine| {
                            engine.push_input(GameInput::ChunkEntitiesLoaded { chunk, mobs });
                            engine.drain_inputs_only()
                        }) {
                            let _ = sync::apply_outputs(players, outputs, |_| {});
                        }
                    }
                    Err(error) => {
                        tracing::warn!(?chunk, %error, "failed to load chunk entities");
                    }
                }
            }
        }
    }

    /// Submit a fire-and-forget gameplay input to the bounded FIFO game-loop queue.
    /// Returns `WouldBlock` when the queue is full (inbound backpressure), or falls
    /// back to inline execution when running headless without a game loop.
    pub(crate) fn dispatch_input(&self, input: GameInput, players: &Players) -> io::Result<()> {
        let pending = if let Some(tx) = self.current_loop_tx() {
            match tx.try_send(EngineCommand::Input(input)) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(_)) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "game engine input queue full",
                    ));
                }
                Err(TrySendError::Disconnected(EngineCommand::Input(unsent))) => unsent,
                Err(TrySendError::Disconnected(_)) => unreachable!(),
            }
        } else {
            input
        };
        self.submit_input_inline(pending, players)
    }

    /// Reliable async enqueue for server-generated transport state syncs
    /// (`PlayerChunkTracked`, `PlayerChunksUntracked`) that must never be silently
    /// dropped during transient bursts, without blocking Tokio async workers.
    pub(crate) async fn enqueue_input_async(
        &self,
        input: GameInput,
        players: &Players,
    ) -> io::Result<()> {
        let pending = if let Some(tx) = self.current_loop_tx() {
            match send_command_async(tx, EngineCommand::Input(input)).await {
                Ok(()) => return Ok(()),
                Err(Some(EngineCommand::Input(unsent))) => unsent,
                Err(None) => {
                    return Err(io::Error::other("game loop command dispatch cancelled"));
                }
                Err(Some(_)) => unreachable!(),
            }
        } else {
            input
        };
        self.submit_input_inline(pending, players)
    }

    /// Submit a gameplay input with a synchronous FIFO completion barrier (used for
    /// Drop guards, commands, and headless tests).
    pub(crate) fn submit_input_sync(&self, input: GameInput, players: &Players) -> io::Result<()> {
        let pending = if let Some(tx) = self.current_loop_tx() {
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            match tx.send(EngineCommand::InputSync {
                input,
                done: Reply::Sync(done_tx),
            }) {
                Ok(()) => {
                    return done_rx
                        .recv()
                        .unwrap_or_else(|_| Err(io::Error::other("game loop terminated")));
                }
                Err(mpsc::SendError(EngineCommand::InputSync { input: unsent, .. })) => unsent,
                Err(mpsc::SendError(_)) => unreachable!(),
            }
        } else {
            input
        };
        self.submit_input_inline(pending, players)
    }

    /// Async FIFO completion barrier using `tokio::sync::oneshot` so Tokio async
    /// workers never block waiting on the game-loop thread.
    pub(crate) async fn submit_input_async(
        &self,
        input: GameInput,
        players: &Players,
    ) -> io::Result<()> {
        let pending = if let Some(tx) = self.current_loop_tx() {
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            let cmd = EngineCommand::InputSync {
                input,
                done: Reply::Async(done_tx),
            };
            match send_command_async(tx, cmd).await {
                Ok(()) => {
                    return done_rx
                        .await
                        .unwrap_or_else(|_| Err(io::Error::other("game loop terminated")));
                }
                Err(Some(EngineCommand::InputSync { input: unsent, .. })) => unsent,
                Err(None) => {
                    return Err(io::Error::other("game loop command dispatch cancelled"));
                }
                Err(Some(_)) => unreachable!(),
            }
        } else {
            input
        };
        self.submit_input_inline(pending, players)
    }

    /// Latest exponential-moving-average tick duration in microseconds (MSPT * 1000).
    pub fn mspt_micros(&self) -> u64 {
        self.mspt_micros.load(Ordering::Relaxed)
    }

    fn submit_input_inline(&self, input: GameInput, players: &Players) -> io::Result<()> {
        let outputs = self.with_inline_engine(|engine| {
            engine.push_input(input);
            engine.drain_inputs_only()
        })?;
        sync::apply_outputs(players, outputs, |op| self.persist_inline(players, op))
    }

    /// Advance the entire `bevy_ecs` game simulation by one 20 TPS tick and
    /// synchronize emitted state changes to `players`.
    pub(crate) fn tick_engine(&self, players: &Players) -> io::Result<()> {
        if let Some(tx) = self.current_loop_tx() {
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            if tx
                .send(EngineCommand::Tick {
                    done: Reply::Sync(done_tx),
                })
                .is_ok()
            {
                return done_rx
                    .recv()
                    .unwrap_or_else(|_| Err(io::Error::other("game loop terminated")));
            }
        }
        let outputs = self.with_inline_engine(GameEngine::tick)?;
        sync::apply_outputs(players, outputs, |op| self.persist_inline(players, op))
    }

    /// Read-only snapshot of an active player entity from the ECS world.
    pub fn player_snapshot(&self, uuid: Uuid) -> Option<PlayerSnapshot> {
        if let Some(tx) = self.current_loop_tx() {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            if tx
                .send(EngineCommand::PlayerSnapshot {
                    uuid,
                    reply: Reply::Sync(reply_tx),
                })
                .is_ok()
            {
                return reply_rx.recv().ok().flatten();
            }
        }
        self.engine
            .lock()
            .expect("game engine poisoned")
            .as_ref()
            .and_then(|engine| engine.player_snapshot(uuid))
    }

    /// Non-blocking async snapshot query for Tokio handlers.
    pub async fn player_snapshot_async(&self, uuid: Uuid) -> Option<PlayerSnapshot> {
        if let Some(tx) = self.current_loop_tx() {
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            let cmd = EngineCommand::PlayerSnapshot {
                uuid,
                reply: Reply::Async(reply_tx),
            };
            if send_command_async(tx, cmd).await.is_ok() {
                return reply_rx.await.ok().flatten();
            }
        }
        self.engine
            .lock()
            .expect("game engine poisoned")
            .as_ref()
            .and_then(|engine| engine.player_snapshot(uuid))
    }

    /// Clone a player's current authoritative inventory from the ECS world.
    pub fn player_inventory(&self, uuid: Uuid) -> Option<Inventory> {
        if let Some(tx) = self.current_loop_tx() {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            if tx
                .send(EngineCommand::PlayerInventory {
                    uuid,
                    reply: Reply::Sync(reply_tx),
                })
                .is_ok()
            {
                return reply_rx.recv().ok().flatten();
            }
        }
        self.engine
            .lock()
            .expect("game engine poisoned")
            .as_ref()
            .and_then(|engine| engine.player_inventory(uuid))
    }

    /// Non-blocking async inventory query for Tokio handlers.
    pub async fn player_inventory_async(&self, uuid: Uuid) -> Option<Inventory> {
        if let Some(tx) = self.current_loop_tx() {
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            let cmd = EngineCommand::PlayerInventory {
                uuid,
                reply: Reply::Async(reply_tx),
            };
            if send_command_async(tx, cmd).await.is_ok() {
                return reply_rx.await.ok().flatten();
            }
        }
        self.engine
            .lock()
            .expect("game engine poisoned")
            .as_ref()
            .and_then(|engine| engine.player_inventory(uuid))
    }

    pub fn world(&self) -> &Arc<World> {
        &self.world
    }

    /// Snapshot living mobs grouped by chunk for active chunks (works both with
    /// a running game loop and in headless mode).
    pub fn active_chunk_mob_snapshots(&self) -> Vec<([i32; 2], Vec<world::SavedMob>)> {
        if let Some(tx) = self.current_loop_tx() {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            if tx
                .send(EngineCommand::ActiveChunkMobSnapshots {
                    reply: Reply::Sync(reply_tx),
                })
                .is_ok()
            {
                return reply_rx.recv().unwrap_or_default();
            }
        }
        self.engine
            .lock()
            .expect("game engine poisoned")
            .as_mut()
            .map_or_else(Vec::new, |engine| engine.active_chunk_mob_snapshots())
    }

    pub fn save_world(&self) -> io::Result<world::SaveSummary> {
        self.flush_player_saves();
        if self.world.has_storage() {
            let chunk_mobs = self.active_chunk_mob_snapshots();
            self.world.save_chunk_entities(&chunk_mobs)?;
        }
        self.world.save_all()
    }

    pub fn load_player(&self, uuid: Uuid) -> io::Result<Option<world::SavedPlayer>> {
        self.flush_player_saves();
        self.world.load_player(uuid)
    }

    pub fn save_player(
        &self,
        player: &crate::game::Player,
        inventory: &crate::game::Inventory,
    ) -> io::Result<()> {
        self.world.save_player(player, inventory)
    }

    pub(super) fn allocate_entity_id(&self) -> io::Result<EntityIdLease> {
        self.entity_ids
            .allocate_lease()
            .ok_or_else(|| io::Error::other("entity ID space exhausted"))
    }

    pub fn with_ops(self, ops: impl IntoIterator<Item = String>) -> Self {
        {
            let mut set = self.ops.lock().expect("ops poisoned");
            for entry in ops {
                set.insert(normalize_op(&entry));
            }
        }
        self
    }

    pub fn permission_for(&self, uuid: Uuid, username: &str) -> u8 {
        let ops = self.ops.lock().expect("ops poisoned");
        if ops.contains(&uuid.to_string()) || ops.contains(&username.to_ascii_lowercase()) {
            4
        } else {
            0
        }
    }

    pub fn add_op(&self, target: &str) -> bool {
        self.ops
            .lock()
            .expect("ops poisoned")
            .insert(normalize_op(target))
    }

    pub fn remove_op(&self, target: &str) -> bool {
        self.ops
            .lock()
            .expect("ops poisoned")
            .remove(&normalize_op(target))
    }

    pub fn set_shutdown_trigger(&self, tx: tokio::sync::watch::Sender<bool>) {
        *self.shutdown.lock().expect("shutdown poisoned") = Some(tx);
    }

    pub fn request_shutdown(&self) -> bool {
        if let Some(tx) = self.shutdown.lock().expect("shutdown poisoned").as_ref() {
            let _ = tx.send(true);
            true
        } else {
            false
        }
    }

    pub fn set_block(
        &self,
        players: &Players,
        pos: world::BlockPos,
        state: i32,
    ) -> io::Result<bool> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.submit_input_sync(
            GameInput::ControlSetBlock {
                pos,
                state,
                reply: Some(reply_tx),
            },
            players,
        )?;
        reply_rx
            .recv()
            .map_err(|_| io::Error::other("game loop terminated"))
    }

    pub fn summon_mob(
        &self,
        players: &Players,
        kind: crate::game::MobKind,
        position: [f64; 3],
        yaw: f32,
    ) -> io::Result<Option<i32>> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.submit_input_sync(
            GameInput::ControlSummonMob {
                kind,
                position,
                yaw,
                reply: Some(reply_tx),
            },
            players,
        )?;
        reply_rx
            .recv()
            .map_err(|_| io::Error::other("game loop terminated"))
    }

    pub fn fill_blocks(
        &self,
        players: &Players,
        from: world::BlockPos,
        to: world::BlockPos,
        state: i32,
    ) -> io::Result<usize> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.submit_input_sync(
            GameInput::ControlFillBlocks {
                from,
                to,
                state,
                reply: Some(reply_tx),
            },
            players,
        )?;
        reply_rx
            .recv()
            .map_err(|_| io::Error::other("game loop terminated"))?
    }

    pub fn world_time(&self) -> (i64, i64) {
        let time = self.world.time();
        (time.world_age, time.day_time)
    }

    pub fn weather(&self) -> world::WeatherSnapshot {
        self.world.weather()
    }

    pub fn set_day_time(&self, day_time: i64) -> TimeUpdate {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if let Some(tx) = self.current_loop_tx() {
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            if tx
                .send(EngineCommand::InputSync {
                    input: GameInput::ControlSetDayTime {
                        day_time,
                        reply: Some(reply_tx),
                    },
                    done: Reply::Sync(done_tx),
                })
                .is_ok()
            {
                let _ = done_rx.recv();
                if let Ok(snap) = reply_rx.recv() {
                    return TimeUpdate::from(snap);
                }
            }
        } else if self
            .with_inline_engine(|engine| {
                engine.push_input(GameInput::ControlSetDayTime {
                    day_time,
                    reply: Some(reply_tx),
                });
                let _ = engine.drain_inputs_only();
            })
            .is_ok()
            && let Ok(snap) = reply_rx.recv()
        {
            return TimeUpdate::from(snap);
        }
        TimeUpdate::from(self.world.set_day_time(day_time))
    }

    pub(crate) fn set_day_time_for(
        &self,
        players: &Players,
        day_time: i64,
    ) -> io::Result<TimeUpdate> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.submit_input_sync(
            GameInput::ControlSetDayTime {
                day_time,
                reply: Some(reply_tx),
            },
            players,
        )?;
        let snap = reply_rx
            .recv()
            .map_err(|_| io::Error::other("game loop terminated"))?;
        Ok(TimeUpdate::from(snap))
    }

    pub fn set_weather(&self, raining: bool, thundering: bool, duration: u32) -> Vec<Clientbound> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if let Some(tx) = self.current_loop_tx() {
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            if tx
                .send(EngineCommand::InputSync {
                    input: GameInput::ControlSetWeather {
                        raining,
                        thundering,
                        duration,
                        reply: Some(reply_tx),
                    },
                    done: Reply::Sync(done_tx),
                })
                .is_ok()
            {
                let _ = done_rx.recv();
                if let Ok(events) = reply_rx.recv() {
                    return events
                        .into_iter()
                        .map(|e| GameEvent::from(e).into())
                        .collect();
                }
            }
        } else if self
            .with_inline_engine(|engine| {
                engine.push_input(GameInput::ControlSetWeather {
                    raining,
                    thundering,
                    duration,
                    reply: Some(reply_tx),
                });
                let _ = engine.drain_inputs_only();
            })
            .is_ok()
            && let Ok(events) = reply_rx.recv()
        {
            return events
                .into_iter()
                .map(|e| GameEvent::from(e).into())
                .collect();
        }
        self.world
            .set_weather(raining, thundering, duration)
            .into_iter()
            .map(|e| GameEvent::from(e).into())
            .collect()
    }

    pub(crate) fn set_weather_for(
        &self,
        players: &Players,
        raining: bool,
        thundering: bool,
        duration: u32,
    ) -> io::Result<Vec<Clientbound>> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.submit_input_sync(
            GameInput::ControlSetWeather {
                raining,
                thundering,
                duration,
                reply: Some(reply_tx),
            },
            players,
        )?;
        let events = reply_rx
            .recv()
            .map_err(|_| io::Error::other("game loop terminated"))?;
        Ok(events
            .into_iter()
            .map(|e| GameEvent::from(e).into())
            .collect())
    }

    pub(super) fn initial_environment_packets(&self) -> Vec<Clientbound> {
        let (time, weather) = self.world.initial_environment();
        let mut packets = Vec::with_capacity(weather.len() + 1);
        packets.push(TimeUpdate::from(time).into());
        packets.extend(weather.into_iter().map(|e| GameEvent::from(e).into()));
        packets
    }

    /// Install a validated immutable registry before serving connections.
    pub fn with_commands(mut self, commands: crate::command::CommandRegistry) -> Self {
        self.commands = commands;
        self
    }

    pub fn commands(&self) -> &crate::command::CommandRegistry {
        &self.commands
    }

    pub fn game_mode(&self) -> GameMode {
        self.game_mode
    }

    pub fn max_view_distance(&self) -> i32 {
        self.max_view_distance
    }

    pub(super) fn view_distance(
        &self,
        information: Option<&crate::protocol::packets::common::ClientInformation>,
    ) -> i32 {
        information.map_or(self.max_view_distance, |info| {
            i32::from(info.view_distance).clamp(world::VIEW_DISTANCE, self.max_view_distance)
        })
    }
}

fn normalize_op(entry: &str) -> String {
    if let Ok(uuid) = Uuid::parse_str(entry) {
        uuid.to_string()
    } else {
        entry.to_ascii_lowercase()
    }
}

fn enqueue_persist_op(save_tx: &mpsc::Sender<PlayerSaveCommand>, op: sync::PersistOp) {
    let cmd = match op {
        sync::PersistOp::Player(player, inventory) => PlayerSaveCommand::Save(player, inventory),
        sync::PersistOp::LoadChunkEntities(chunk) => PlayerSaveCommand::LoadChunkEntities(chunk),
        sync::PersistOp::SaveChunkEntities(chunk, mobs) => {
            PlayerSaveCommand::SaveChunkEntities(chunk, mobs)
        }
    };
    if save_tx.send(cmd).is_err() {
        tracing::error!("persistence worker channel closed; task dropped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{Item, Player};

    #[test]
    fn fifo_ordering_prevents_leave_from_overtaking_queued_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let world = Arc::new(World::open(dir.path(), None).unwrap());
        let service = PlayService::with_world(2, GameMode::Creative, world).unwrap();
        let players = Players::new(4);
        let handle = service.start_game_loop(players.clone(), None).unwrap();

        let uuid = Uuid::from_u128(1001);
        let player = Player::at_spawn(1, uuid, "Steve".into(), GameMode::Creative);
        service
            .submit_input_sync(
                GameInput::PlayerJoin {
                    player: Box::new(player),
                    inventory: Box::new(Inventory::default()),
                },
                &players,
            )
            .unwrap();

        // Queue several fire-and-forget inputs followed immediately by a synchronous
        // PlayerLeave barrier. FIFO ordering guarantees the diamond is given and
        // persisted before PlayerLeave despawns the entity.
        let diamond = Item::by_name("diamond").unwrap();
        service
            .dispatch_input(
                GameInput::ControlGive {
                    uuid,
                    item: diamond,
                    count: 5,
                },
                &players,
            )
            .unwrap();
        service
            .submit_input_sync(
                GameInput::PlayerLeave {
                    uuid,
                    persist: true,
                    snapshot: None,
                },
                &players,
            )
            .unwrap();

        handle.shutdown();

        let saved = service
            .load_player(uuid)
            .unwrap()
            .expect("playerdata persisted");
        let diamond_count: u32 = saved
            .inventory
            .slots()
            .iter()
            .flatten()
            .filter(|stack| stack.item == diamond)
            .map(|stack| u32::from(stack.count))
            .sum();
        assert_eq!(diamond_count, 5);
    }

    #[test]
    fn bounded_queue_applies_backpressure_with_would_block() {
        let service = PlayService::new().unwrap();
        let players = Players::new(4);
        let (tx, _rx) = mpsc::sync_channel::<EngineCommand>(2);
        *service.loop_tx.lock().unwrap() = Some(tx);

        let uuid = Uuid::from_u128(2002);
        for _ in 0..2 {
            service
                .dispatch_input(GameInput::PlayerSelectSlot { uuid, slot: 0 }, &players)
                .unwrap();
        }
        let err = service
            .dispatch_input(GameInput::PlayerSelectSlot { uuid, slot: 1 }, &players)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn pending_inputs_cap_enforces_real_inbound_backpressure_on_running_loop() {
        let service = PlayService::new().unwrap();
        let players = Players::new(4);
        let handle = service
            .start_game_loop_with_capacity(players.clone(), 4, None)
            .unwrap();

        // Sync to just after a tick boundary so we have a fresh ~50ms window.
        service.tick_engine(&players).unwrap();

        // Pushing more than `pending_inputs (4) + sync_channel (4)` inputs inside one
        // tick window must trigger WouldBlock instead of draining unboundedly into Vec.
        let uuid = Uuid::from_u128(2003);
        let mut saw_would_block = false;
        for i in 0..32u8 {
            if let Err(err) =
                service.dispatch_input(GameInput::PlayerSelectSlot { uuid, slot: i % 9 }, &players)
                && err.kind() == io::ErrorKind::WouldBlock
            {
                saw_would_block = true;
                break;
            }
        }
        assert!(
            saw_would_block,
            "running game loop must cap pending_inputs so bounded rx enforces WouldBlock"
        );
        handle.shutdown();
    }

    #[test]
    fn shutdown_drains_commands_and_restores_headless_engine_ownership() {
        let service = PlayService::new().unwrap();
        let players = Players::new(4);
        let handle = service.start_game_loop(players.clone(), None).unwrap();

        let uuid = Uuid::from_u128(3003);
        let player = Player::at_spawn(1, uuid, "Alex".into(), GameMode::Survival);
        service
            .submit_input_sync(
                GameInput::PlayerJoin {
                    player: Box::new(player),
                    inventory: Box::new(Inventory::default()),
                },
                &players,
            )
            .unwrap();

        // Queries work lock-free while the dedicated OS thread owns GameEngine.
        let snap = service.player_snapshot(uuid).expect("online snapshot");
        assert_eq!(snap.name, "Alex");
        assert!(service.player_inventory(uuid).is_some());

        // Shut down the dedicated thread and verify GameEngine ownership returns.
        handle.shutdown();
        let snap_after = service
            .player_snapshot(uuid)
            .expect("headless snapshot after shutdown");
        assert_eq!(snap_after.name, "Alex");
        service.tick_engine(&players).unwrap();
    }

    #[test]
    fn dedicated_loop_advances_periodic_ticks_independently() {
        let service = PlayService::new().unwrap();
        let players = Players::new(4);
        let (tick_tx, mut tick_rx) = tokio::sync::mpsc::channel(4);
        let handle = service
            .start_game_loop(players.clone(), Some(tick_tx))
            .unwrap();

        let start_age = service.world_time().0;
        // Wait for at least two 20 TPS ticks (~100ms) from the dedicated OS thread.
        assert!(tick_rx.blocking_recv().is_some());
        assert!(tick_rx.blocking_recv().is_some());
        let end_age = service.world_time().0;
        assert!(end_age >= start_age + 2);

        handle.shutdown();
    }

    #[test]
    fn strict_fixed_timestep_defers_inputs_to_tick_boundary_and_keeps_queries_readonly() {
        let service = PlayService::new().unwrap();
        let players = Players::new(4);
        let handle = service.start_game_loop(players.clone(), None).unwrap();

        let uuid = Uuid::from_u128(4004);
        let player = Player::at_spawn(1, uuid, "Steve".into(), GameMode::Creative);
        service
            .submit_input_sync(
                GameInput::PlayerJoin {
                    player: Box::new(player),
                    inventory: Box::new(Inventory::default()),
                },
                &players,
            )
            .unwrap();

        // Queue a fire-and-forget ControlSetGameMode right after a tick completed.
        // Read-only queries between ticks must NOT flush buffered inputs off-tick.
        service
            .dispatch_input(
                GameInput::ControlSetGameMode {
                    uuid,
                    mode: GameMode::Survival,
                },
                &players,
            )
            .unwrap();
        let snap_mid_tick = service.player_snapshot(uuid).expect("online snapshot");
        assert_eq!(snap_mid_tick.game_mode, GameMode::Creative);

        // Once the next authoritative tick executes, the buffered input takes effect.
        service.tick_engine(&players).unwrap();
        let snap_after_tick = service.player_snapshot(uuid).expect("online snapshot");
        assert_eq!(snap_after_tick.game_mode, GameMode::Survival);

        // World mutations also route through the ECS game loop.
        let pos = world::BlockPos([2, 65, 2]);
        assert!(
            service
                .set_block(&players, pos, crate::game::GLASS_STATE)
                .unwrap()
        );
        assert_eq!(service.world().block_at(pos), crate::game::GLASS_STATE);
        let time = service.set_day_time_for(&players, 6_000).unwrap();
        assert_eq!(time.time_of_day, 6_000);

        handle.shutdown();
    }
}
