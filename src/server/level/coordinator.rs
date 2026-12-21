//! Multi-dimension parallel actor architecture (`DimensionActor` + `ServerCoordinator`).
//!
//! Each dimension (Overworld, Nether, The End) can run its own independent 20 TPS actor loop
//! owning its chunks, entities, scheduled ticks, and active furnaces lock-free. Cross-dimension
//! travel transfers `Entity` ownership atomically over channels through `ServerCoordinator`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicI32;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{MissedTickBehavior, interval};

use crate::core::{TICKS_PER_SECOND, Vec3};
use crate::entity::{Entity, EntityId};

use super::dimension::DimensionWorld;
use super::{LevelAction, OutboundPacket, ServerLevel};
use crate::server::tick::TickMetrics;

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
    pub entity: Box<Entity>,
    pub target_dimension: String,
    pub target_pos: Vec3,
    pub connection: Option<mpsc::UnboundedSender<OutboundPacket>>,
}

/// Messages accepted by a running `DimensionActor`.
#[derive(Debug)]
pub enum DimensionMessage {
    /// Routes a decoded player action to the actor currently owning the player.
    Action(LevelAction),
    /// Atomically transfers ownership of an entity (and optional player channel) into this dimension.
    TransferIn {
        entity: Box<Entity>,
        target_pos: Vec3,
        connection: Option<mpsc::UnboundedSender<OutboundPacket>>,
    },
    /// Requests that this actor extract an entity and hand ownership to another dimension.
    TransferOut {
        entity_id: EntityId,
        target_dimension: String,
        target_pos: Vec3,
        reply: oneshot::Sender<Option<CrossDimensionTransfer>>,
    },
    /// Synchronizes global world time from the coordinator.
    SyncClock { current_tick: u64, day_time: i64 },
    /// Queries a read-only summary of this dimension's runtime state.
    QuerySummary {
        reply: oneshot::Sender<DimensionSummary>,
    },
}

/// Cloneable handle for sending messages to a specific `DimensionActor`.
#[derive(Clone)]
pub struct DimensionHandle {
    pub id: String,
    tx: mpsc::UnboundedSender<DimensionMessage>,
}

impl DimensionHandle {
    pub fn send(&self, msg: DimensionMessage) -> bool {
        self.tx.send(msg).is_ok()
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
        target_pos: Vec3,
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
            ServerLevel::new(chunks, metrics, next_entity_id, shutdown_tx);
        level.dimensions.clear();
        level.register_dimension(world);
        let (tx, rx) = mpsc::unbounded_channel();
        let actor = Self {
            dim_id: dim_id.clone(),
            level,
            rx,
            ticks_executed: 0,
        };
        (actor, DimensionHandle { id: dim_id, tx })
    }

    /// Runs this dimension's independent 20 TPS loop until `shutdown` signals `true`.
    pub async fn run(mut self, mut shutdown: watch::Receiver<bool>) {
        let tick_duration = Duration::from_micros(1_000_000 / u64::from(TICKS_PER_SECOND));
        let mut ticker = interval(tick_duration);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                Some(msg) = self.rx.recv() => {
                    self.handle_message(msg).await;
                }
                _ = ticker.tick() => {
                    while let Ok(msg) = self.rx.try_recv() {
                        self.handle_message(msg).await;
                    }
                    self.level.tick().await;
                    self.ticks_executed += 1;
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }

        let _ = self.level.save_all_dimensions().await;
        self.level.shutdown_all_dimensions();
    }

    async fn handle_message(&mut self, msg: DimensionMessage) {
        match msg {
            DimensionMessage::Action(action) => {
                self.level.process_action(action).await;
            }
            DimensionMessage::TransferIn {
                mut entity,
                target_pos,
                connection,
            } => {
                let id = entity.id;
                entity.dimension = self.dim_id.clone();
                entity.set_transform(target_pos, None, None, false);
                if let Some(tx) = connection {
                    self.level.net.insert(id, tx);
                }
                self.level.entities.insert(id, *entity);
                self.level.sync_dimension_entity_partitions();
            }
            DimensionMessage::TransferOut {
                entity_id,
                target_dimension,
                target_pos,
                reply,
            } => {
                let transfer = self.level.entities.remove(&entity_id).map(|entity| {
                    let connection = self.level.net.remove(entity_id);
                    self.level.sync_dimension_entity_partitions();
                    CrossDimensionTransfer {
                        entity: Box::new(entity),
                        target_dimension,
                        target_pos,
                        connection,
                    }
                });
                let _ = reply.send(transfer);
            }
            DimensionMessage::SyncClock {
                current_tick,
                day_time,
            } => {
                self.level.current_tick = current_tick;
                self.level.day_time = day_time;
            }
            DimensionMessage::QuerySummary { reply } => {
                let player_count = self
                    .level
                    .entities
                    .values()
                    .filter(|e| e.player.is_some())
                    .count();
                let _ = reply.send(DimensionSummary {
                    id: self.dim_id.clone(),
                    entity_count: self.level.entities.len(),
                    player_count,
                    ticks_executed: self.ticks_executed,
                });
            }
        }
    }
}

/// Top-level coordinator managing one independent `DimensionActor` per dimension and
/// routing players / cross-dimension transfers between them.
pub struct ServerCoordinator {
    dimensions: HashMap<String, DimensionHandle>,
    entity_routes: HashMap<EntityId, String>,
    tasks: Vec<JoinHandle<()>>,
    shutdown_tx: watch::Sender<bool>,
}

impl ServerCoordinator {
    pub fn new(shutdown_tx: watch::Sender<bool>) -> Self {
        Self {
            dimensions: HashMap::new(),
            entity_routes: HashMap::new(),
            tasks: Vec::new(),
            shutdown_tx,
        }
    }

    /// Spawns a dedicated 20 TPS `DimensionActor` task for `world`.
    pub fn spawn_dimension(
        &mut self,
        world: DimensionWorld,
        metrics: Arc<TickMetrics>,
        next_entity_id: Arc<AtomicI32>,
    ) -> DimensionHandle {
        let dim_id = world.id.clone();
        let (actor, handle) =
            DimensionActor::new(world, metrics, next_entity_id, self.shutdown_tx.clone());
        let rx = self.shutdown_tx.subscribe();
        let task = tokio::spawn(actor.run(rx));
        self.tasks.push(task);
        self.dimensions.insert(dim_id, handle.clone());
        handle
    }

    pub fn dimension(&self, dim_id: &str) -> Option<&DimensionHandle> {
        self.dimensions.get(dim_id)
    }

    pub fn entity_dimension(&self, entity_id: EntityId) -> Option<&str> {
        self.entity_routes.get(&entity_id).map(String::as_str)
    }

    /// Routes an entity into its initial dimension and records its route.
    pub fn insert_entity(
        &mut self,
        dim_id: &str,
        entity: Entity,
        connection: Option<mpsc::UnboundedSender<OutboundPacket>>,
    ) -> bool {
        let Some(handle) = self.dimensions.get(dim_id) else {
            return false;
        };
        let entity_id = entity.id;
        let pos = entity.transform.position;
        if handle.send(DimensionMessage::TransferIn {
            entity: Box::new(entity),
            target_pos: pos,
            connection,
        }) {
            self.entity_routes.insert(entity_id, dim_id.to_owned());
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
        if from_dim == target_dim {
            return true;
        }
        let Some(from_handle) = self.dimensions.get(&from_dim).cloned() else {
            return false;
        };
        let Some(to_handle) = self.dimensions.get(target_dim).cloned() else {
            return false;
        };
        let Some(transfer) = from_handle
            .transfer_out(entity_id, target_dim, target_pos)
            .await
        else {
            return false;
        };
        if to_handle.send(DimensionMessage::TransferIn {
            entity: transfer.entity,
            target_pos: transfer.target_pos,
            connection: transfer.connection,
        }) {
            self.entity_routes.insert(entity_id, target_dim.to_owned());
            true
        } else {
            false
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
    use uuid::Uuid;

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

        let (tx, _rx) = mpsc::unbounded_channel();
        let player =
            Entity::new_player(1, Uuid::new_v4(), "Steve".into(), Vec::new(), SPAWN_POS, 4);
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
}
