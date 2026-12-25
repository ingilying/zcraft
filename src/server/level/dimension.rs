//! Multi-dimension world registry, cross-dimension `ClientboundRespawnPacket` teleportation,
//! and Nether/End portal triggers for `ServerLevel`.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use crate::core::{BlockPos, ChunkPos, GameRegistries, Identifier, Vec3};
use crate::entity::EntityId;
use crate::protocol::packets::{
    ClientboundPlayerPositionPacket, ClientboundRespawnPacket, encode_add_entity,
    encode_game_event, encode_remove_entities, encode_set_chunk_cache_center,
    encode_set_default_spawn_position, encode_set_time, ids, obfuscate_seed,
};
use crate::world::{
    ChunkManager, DIM_OVERWORLD, DIM_THE_END, DIM_THE_NETHER, DimensionTypeDef, LevelTicks,
    TickKind, TickPriority, TicketKind, TicketManager,
};

use super::chunk_loader::PlayerChunkLoaderManager;
use super::tracker::SpatialEntityTracker;
use super::{OutboundPacket, ServerLevel};
use crate::server::config::EntityActivationConfig;

/// Default Nether spawn point (inside the safe clearing at `(0, 64, 0)`).
pub const NETHER_SPAWN_POS: Vec3 = Vec3::new(0.5, 64.0, 0.5);

/// Default End arrival point (above the obsidian platform at `(0, 64, 0)`).
pub const END_SPAWN_POS: Vec3 = Vec3::new(0.5, 65.0, 0.5);

/// Cooldown ticks after a portal transfer to prevent immediate bounce-back (4 seconds).
pub const PORTAL_COOLDOWN_TICKS: u32 = 80;

/// Selects the landing behavior independently of the transfer transport.
#[derive(Debug, Clone, Copy)]
pub enum PortalArrival {
    Direct(Option<Vec3>),
    NetherPortal(Vec3),
    EndEntry,
    EndExit,
}

/// Vanilla empty-dimension threshold (15 seconds = 300 ticks) after which entity/block-entity/spawning ticks pause.
pub const EMPTY_DIMENSION_PAUSE_TICKS: u32 = 300;

/// Vanilla block event queued for the `run_block_events` phase (`net.minecraft.world.level.BlockEventData`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockEvent {
    pub pos: BlockPos,
    pub block_state_id: u32,
    pub event_id: u8,
    pub event_param: u8,
}

/// Deduplicated FIFO queue mirroring `ServerLevel.blockEvents` (`ObjectLinkedOpenHashSet`).
#[derive(Debug, Default)]
pub struct BlockEventQueue {
    queue: VecDeque<BlockEvent>,
    seen: HashSet<BlockEvent>,
}

impl BlockEventQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues `event` if an identical event is not already pending. Returns `true` if inserted.
    pub fn push(&mut self, event: BlockEvent) -> bool {
        if !self.seen.insert(event) {
            return false;
        }
        self.queue.push_back(event);
        true
    }

    /// Pops the oldest pending block event in FIFO order.
    pub fn pop_front(&mut self) -> Option<BlockEvent> {
        let ev = self.queue.pop_front()?;
        self.seen.remove(&ev);
        Some(ev)
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

/// Mutable per-dimension simulation state owned directly by a `DimensionWorld`.
#[derive(Debug, Default)]
pub struct DimensionRuntime {
    /// Scheduled redstone and block ticks for this dimension (vanilla `blockTicks`, cap 65536/tick).
    pub block_ticks: LevelTicks,
    /// Scheduled fluid ticks for this dimension (vanilla `fluidTicks`, cap 65536/tick).
    pub fluid_ticks: LevelTicks,
    /// Deduplicated FIFO block event queue (pistons, note blocks, chests, etc.).
    pub block_events: BlockEventQueue,
    /// Moonrise-style chunk ticket manager driving load levels and idle chunk unloading.
    pub tickets: TicketManager,
    /// Loaded furnaces/blast furnaces/smokers currently ticking in this dimension.
    pub active_furnaces: HashSet<BlockPos>,
    /// Partitioned entity IDs currently residing in this dimension.
    pub entity_ids: HashSet<EntityId>,
    /// Spatial chunk-bucketed entity tracker and MC 26.3 delta movement encoder.
    pub tracker: SpatialEntityTracker,
    /// Per-player Paper/Moonrise-style async chunk loader and rate-limited batch sender.
    pub chunk_loader: PlayerChunkLoaderManager,
    /// Consecutive ticks this dimension has had zero players and zero active tickets (vanilla `emptyTime`).
    pub empty_ticks: u32,
}

impl DimensionRuntime {
    /// Total queued scheduled ticks across both `block_ticks` and `fluid_ticks`.
    pub fn scheduled_tick_count(&self) -> usize {
        self.block_ticks.len() + self.fluid_ticks.len()
    }
}

/// Per-dimension runtime state owned by `ServerLevel`.
pub struct DimensionWorld {
    pub id: String,
    pub dimension_type: DimensionTypeDef,
    pub dimension_type_id: i32,
    pub sea_level: i32,
    pub is_flat: bool,
    pub spawn_pos: Vec3,
    pub chunks: Arc<ChunkManager>,
    /// Entity Activation Range distances and per-chunk entity cap of this dimension.
    pub entity_activation: EntityActivationConfig,
    /// Seconds a chunk may stay outside every player's view before it is unloaded.
    pub chunk_unload_delay_secs: u64,
    /// Per-dimension mutable simulation runtime (scheduled ticks, idle chunks, active furnaces, entity index).
    pub runtime: DimensionRuntime,
}

impl ServerLevel {
    /// Registers (or replaces) a dimension instance in this server.
    pub fn register_dimension(&mut self, world: DimensionWorld) {
        if world.id == DIM_OVERWORLD {
            self.chunks = Arc::clone(&world.chunks);
        }
        self.dimensions.insert(world.id.clone(), world);
    }

    pub fn dimension(&self, id: &str) -> Option<&DimensionWorld> {
        self.dimensions.get(id)
    }

    pub fn entity_dimension(&self, entity_id: EntityId) -> String {
        self.entities
            .dimension(entity_id)
            .unwrap_or_else(|| DIM_OVERWORLD.to_owned())
    }

    pub fn chunks_for_dimension(&self, dim_id: &str) -> Arc<ChunkManager> {
        self.dimensions
            .get(dim_id)
            .map(|d| Arc::clone(&d.chunks))
            .unwrap_or_else(|| Arc::clone(&self.chunks))
    }

    pub fn chunks_for_entity(&self, entity_id: EntityId) -> Arc<ChunkManager> {
        let dim = self.entity_dimension(entity_id);
        self.chunks_for_dimension(&dim)
    }

    /// Saves dirty chunks in this `ServerLevel`'s locally owned dimensions only.
    pub async fn save_local_dimensions(&self) -> crate::world::Result<usize> {
        let mut total = 0;
        let mut saved_overworld = false;
        for (id, dim) in &self.dimensions {
            if id == DIM_OVERWORLD {
                saved_overworld = true;
            }
            total += dim.chunks.save_dirty_chunks().await?;
        }
        if !saved_overworld && self.dimensions.is_empty() {
            total += self.chunks.save_dirty_chunks().await?;
        }
        Ok(total)
    }

    /// Saves dirty chunks across every registered dimension (fanning out via `ServerCoordinator`
    /// in multi-dimension Actor mode so `/save-all` flushes all 3 dimensions concurrently without deadlock).
    pub async fn save_all_dimensions(&self) -> crate::world::Result<usize> {
        let local = self.save_local_dimensions().await?;
        if let Some(coord_tx) = &self.coordinator_tx {
            let exclude_dim = self.dimensions.keys().next().cloned().unwrap_or_default();
            let (tx, rx) = tokio::sync::oneshot::channel();
            if coord_tx
                .send(super::CoordinatorEvent::SaveAll {
                    exclude_dim,
                    reply: tx,
                })
                .is_ok()
                && let Ok(remote) = rx.await
            {
                return Ok(local + remote);
            }
        }
        Ok(local)
    }

    /// Shuts down background region I/O threads for every registered dimension.
    pub fn shutdown_all_dimensions(&self) {
        for dim in self.dimensions.values() {
            dim.chunks.shutdown();
        }
        self.chunks.shutdown();
    }

    pub fn broadcast_in_dimension(&self, dim_id: &str, pkt: OutboundPacket) {
        self.net.broadcast_in_dimension(&self.entities, dim_id, pkt);
    }

    /// Sends `pkt` to every player of `dim_id` whose chunk view (plus one chunk of margin for
    /// in-flight streaming) contains `pos`.
    pub fn broadcast_chunk_in_dimension(&self, dim_id: &str, pos: ChunkPos, pkt: OutboundPacket) {
        self.net
            .broadcast_chunk_in_dimension(&self.entities, dim_id, pos, pkt);
    }

    pub fn broadcast_within_range_in_dimension(
        &self,
        dim_id: &str,
        origin: Vec3,
        excluded: EntityId,
        range_sq: f64,
        pkt: OutboundPacket,
    ) {
        self.net.broadcast_within_range_in_dimension(
            &self.entities,
            dim_id,
            origin,
            excluded,
            range_sq,
            pkt,
        );
    }

    pub(super) fn schedule_dim_tick(
        &mut self,
        dim_id: &str,
        pos: BlockPos,
        kind: TickKind,
        delay: u64,
        priority: TickPriority,
    ) {
        if let Some(dim) = self.dimensions.get_mut(dim_id) {
            let queue = match kind {
                TickKind::Fluid => &mut dim.runtime.fluid_ticks,
                TickKind::Redstone | TickKind::Block => &mut dim.runtime.block_ticks,
            };
            queue.schedule(pos, kind, self.current_tick, delay, priority);
        }
    }

    /// Queues a deduplicated block event for `dim_id` to execute in the `run_block_events` phase.
    pub fn queue_block_event(&mut self, dim_id: &str, event: BlockEvent) -> bool {
        self.dimensions
            .get_mut(dim_id)
            .is_some_and(|dim| dim.runtime.block_events.push(event))
    }

    pub(super) fn mark_furnace_active(&mut self, dim_id: &str, pos: BlockPos) {
        if let Some(dim) = self.dimensions.get_mut(dim_id) {
            dim.runtime.active_furnaces.insert(pos);
        }
    }

    pub(super) fn unmark_furnace_active(&mut self, dim_id: &str, pos: BlockPos) {
        if let Some(dim) = self.dimensions.get_mut(dim_id) {
            dim.runtime.active_furnaces.remove(&pos);
        }
    }

    /// Reconciles per-dimension `runtime.entity_ids` partitions with `self.entities`.
    pub fn sync_dimension_entity_partitions(&mut self) {
        for dim in self.dimensions.values_mut() {
            dim.runtime.entity_ids.clear();
        }
        for ident in self
            .entities
            .query::<&crate::entity::EntityIdentity>()
            .iter()
        {
            if let Some(dim) = self.dimensions.get_mut(&ident.dimension) {
                dim.runtime.entity_ids.insert(ident.id);
            }
        }
    }

    /// Returns the partitioned entity ID set for `dim_id`, if registered.
    pub fn dimension_entity_ids(&self, dim_id: &str) -> Option<&HashSet<EntityId>> {
        self.dimensions.get(dim_id).map(|d| &d.runtime.entity_ids)
    }

    /// Transfers a player to `target_dim` at `target_pos` (or the dimension's default spawn),
    /// sending the complete vanilla MC 26.3 `ClientboundRespawnPacket` + chunk reload sequence.
    pub async fn transfer_player_dimension(
        &mut self,
        entity_id: EntityId,
        target_dim: &str,
        target_pos: Option<Vec3>,
    ) -> bool {
        self.transfer_player_with_arrival(entity_id, target_dim, PortalArrival::Direct(target_pos))
            .await
    }

    async fn transfer_player_with_arrival(
        &mut self,
        entity_id: EntityId,
        target_dim: &str,
        arrival: PortalArrival,
    ) -> bool {
        let mut target_dim = target_dim;
        let mut arrival = arrival;
        let mut respawn_yaw = None;
        if matches!(arrival, PortalArrival::EndExit)
            && let Some((dim, pos, yaw)) = self
                .with_player(entity_id, |p| p.respawn_point.clone())
                .flatten()
            && let Some(world) = self.dimensions.get(&dim)
            && let Some(stand) = end_exit_spawn(&world.chunks, &dim, pos).await
        {
            target_dim = if dim == DIM_THE_NETHER {
                DIM_THE_NETHER
            } else {
                DIM_OVERWORLD
            };
            arrival = PortalArrival::Direct(Some(stand));
            respawn_yaw = Some(yaw);
        }
        let Some((
            target_dim_type_id,
            target_sea_level,
            target_is_flat,
            default_spawn,
            target_chunks,
        )) = self.dimensions.get(target_dim).map(|d| {
            (
                d.dimension_type_id,
                d.sea_level,
                d.is_flat,
                d.spawn_pos,
                Arc::clone(&d.chunks),
            )
        })
        else {
            // Multi-dimension Actor mode: delegate cross-dimension transfer to ServerCoordinator.
            if let Some(coord_tx) = &self.coordinator_tx {
                let from_dim = self.entity_dimension(entity_id).to_owned();
                if from_dim != target_dim {
                    let _ = coord_tx.send(super::CoordinatorEvent::RequestTransfer {
                        entity_id,
                        from_dim,
                        target_dim: target_dim.to_owned(),
                        arrival,
                    });
                    if let Some(player) = self.entities.player_mut(entity_id) {
                        player.portal_cooldown = PORTAL_COOLDOWN_TICKS;
                    }
                    return true;
                }
            }
            return false;
        };

        let dest_pos = match arrival {
            PortalArrival::Direct(pos) => pos.unwrap_or(default_spawn),
            PortalArrival::NetherPortal(pos) => self.nether_portal_arrival(target_dim, pos).await,
            PortalArrival::EndEntry => self.prepare_end_entry().await,
            PortalArrival::EndExit => default_spawn,
        };
        let dest_chunk = dest_pos.block_pos().chunk_pos();

        let Some((old_dim, player_uuid, entity_type_id, game_mode, view_distance, yaw, pitch)) = ({
            let mut q = self.entities.query_one::<(
                &crate::entity::EntityIdentity,
                &crate::entity::Transform,
                &crate::entity::PlayerState,
            )>(entity_id);
            q.get().ok().map(|(ident, tf, p)| {
                (
                    ident.dimension.clone(),
                    ident.uuid,
                    ident.entity_type_id,
                    p.game_mode,
                    p.view_distance,
                    respawn_yaw.unwrap_or(tf.yaw),
                    tf.pitch,
                )
            })
        }) else {
            return false;
        };

        // 1. Despawn from old dimension viewers and despawn old-dimension entities from this client
        if old_dim != target_dim {
            let remove_self = OutboundPacket::new(
                ids::PLAY_CB_REMOVE_ENTITIES,
                encode_remove_entities(&[entity_id]),
            );
            let mut old_dim_entity_ids = Vec::new();
            for other in self
                .entities
                .query::<&crate::entity::EntityIdentity>()
                .iter()
            {
                if other.id == entity_id || other.dimension != old_dim {
                    continue;
                }
                old_dim_entity_ids.push(other.id);
                if let Some(other_tx) = self.net.get(other.id) {
                    let _ = other_tx.send(remove_self.clone());
                }
            }
            if !old_dim_entity_ids.is_empty() {
                self.send_to(
                    entity_id,
                    OutboundPacket::new(
                        ids::PLAY_CB_REMOVE_ENTITIES,
                        encode_remove_entities(&old_dim_entity_ids),
                    ),
                );
            }
        }

        self.cancel_player_actions(entity_id);
        // 2. Update authoritative player state
        if let Some((ident, tf, vel, player)) = self.entities.query_one_mut::<(
            &mut crate::entity::EntityIdentity,
            &mut crate::entity::Transform,
            &mut crate::entity::Velocity,
            Option<&mut crate::entity::PlayerState>,
        )>(entity_id)
        {
            ident.dimension = target_dim.to_owned();
            tf.position = dest_pos;
            tf.yaw = yaw;
            tf.dirty = false;
            vel.0 = Vec3::ZERO;
            if let Some(p) = player {
                p.current_chunk = dest_chunk;
                p.portal_cooldown = PORTAL_COOLDOWN_TICKS;
            }
        }

        // 3. Send ClientboundRespawnPacket (keep attributes + metadata = 0x03)
        let Ok(dim_ident) = Identifier::parse(target_dim) else {
            return false;
        };
        let respawn = ClientboundRespawnPacket {
            dimension_type_id: target_dim_type_id,
            dimension: dim_ident.clone(),
            hashed_seed: obfuscate_seed(self.level_data.seed),
            game_type: game_mode as u8,
            previous_game_type: game_mode as i8,
            is_debug: false,
            is_flat: target_is_flat,
            portal_cooldown: PORTAL_COOLDOWN_TICKS as i32,
            sea_level: target_sea_level,
            data_to_keep: 0x03,
        };
        self.send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_RESPAWN, respawn.encode()),
        );

        // 4. Send target dimension spawn, chunk load start, center, chunks, and position sync
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_SET_DEFAULT_SPAWN_POSITION,
                encode_set_default_spawn_position(&dim_ident, default_spawn.block_pos(), 0.0, 0.0),
            ),
        );
        self.send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_GAME_EVENT, encode_game_event(13, 0.0)),
        );
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
                encode_set_chunk_cache_center(dest_chunk.x, dest_chunk.z),
            ),
        );

        if let Some(old_dim_world) = self.dimensions.get_mut(&old_dim) {
            old_dim_world.runtime.chunk_loader.remove_player(entity_id);
        }

        if let Some(dim) = self.dimensions.get_mut(target_dim) {
            // Keep portal arrival area loaded for 15 seconds (300 ticks) even if player leaves.
            dim.runtime.tickets.add_ticket(
                TicketKind::Portal,
                dest_chunk,
                2,
                1,
                Some(300),
                self.current_tick,
            );
            // Stream target dimension chunks asynchronously without blocking the tick loop.
            dim.runtime.chunk_loader.add_player(
                entity_id,
                dest_chunk,
                view_distance.clamp(0, 16),
                HashSet::new(),
            );
            dim.runtime.chunk_loader.tick(&target_chunks, &self.net);
        }

        let tp_id = self.next_teleport_id();
        let pos_pkt = ClientboundPlayerPositionPacket {
            teleport_id: tp_id,
            position: dest_pos,
            delta_movement: Vec3::ZERO,
            yaw,
            pitch,
            relative_flags: 0,
        };
        self.send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_PLAYER_POSITION, pos_pkt.encode()),
        );
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_SET_TIME,
                encode_set_time(self.current_tick as i64, self.day_time, 1.0),
            ),
        );
        self.sync_inventory(entity_id);

        // 5. Spawn entities in the target dimension to this player and vice versa
        if old_dim != target_dim {
            let spawn_self = OutboundPacket::new(
                ids::PLAY_CB_ADD_ENTITY,
                encode_add_entity(
                    entity_id,
                    player_uuid,
                    entity_type_id as i32,
                    dest_pos,
                    yaw,
                    pitch,
                ),
            );
            let mut target_spawns = Vec::new();
            for (other, tf) in self
                .entities
                .query::<(&crate::entity::EntityIdentity, &crate::entity::Transform)>()
                .iter()
            {
                if other.id == entity_id || other.dimension != target_dim {
                    continue;
                }
                target_spawns.push(OutboundPacket::new(
                    ids::PLAY_CB_ADD_ENTITY,
                    encode_add_entity(
                        other.id,
                        other.uuid,
                        other.entity_type_id as i32,
                        tf.position,
                        tf.yaw,
                        tf.pitch,
                    ),
                ));
                if let Some(other_tx) = self.net.get(other.id) {
                    let _ = other_tx.send(spawn_self.clone());
                }
            }
            for pkt in target_spawns {
                self.send_to(entity_id, pkt);
            }
        }

        if target_dim == DIM_THE_END {
            self.sync_dragon_fight_to_player(entity_id);
        }

        true
    }

    /// Checks whether a player is standing inside a `minecraft:nether_portal` or
    /// `minecraft:end_portal` block and transfers them across dimensions when off cooldown.
    pub(super) async fn check_player_portal_trigger(&mut self, entity_id: EntityId) {
        let Some((cur_dim, pos, cooldown, is_blocked)) = ({
            let mut q = self.entities.query_one::<(
                &crate::entity::EntityIdentity,
                &crate::entity::Transform,
                Option<&crate::entity::LivingStats>,
                &crate::entity::PlayerState,
            )>(entity_id);
            q.get().ok().map(|(ident, tf, living, p)| {
                let blocked = living.is_some_and(|l| l.dead)
                    || p.game_mode == crate::entity::GameMode::Spectator;
                (
                    ident.dimension.clone(),
                    tf.position,
                    p.portal_cooldown,
                    blocked,
                )
            })
        }) else {
            return;
        };
        if cooldown > 0 || is_blocked {
            return;
        }

        let block_pos = pos.block_pos();
        let state_id = self.get_world_block_in(&cur_dim, block_pos).await;
        if state_id == 0 {
            return;
        }
        let Some(block_name) = GameRegistries::global().block_name_from_state(state_id) else {
            return;
        };

        let has_dim =
            |target: &str| self.dimensions.contains_key(target) || self.coordinator_tx.is_some();
        match block_name.as_str() {
            "minecraft:nether_portal" => {
                if cur_dim == DIM_OVERWORLD && has_dim(DIM_THE_NETHER) {
                    let scale = self
                        .dimensions
                        .get(DIM_THE_NETHER)
                        .map(|d| d.dimension_type.coordinate_scale)
                        .unwrap_or(8.0)
                        .max(1.0);
                    let dest = Vec3::new(pos.x / scale, pos.y.clamp(33.0, 118.0), pos.z / scale);
                    self.transfer_player_with_arrival(
                        entity_id,
                        DIM_THE_NETHER,
                        PortalArrival::NetherPortal(dest),
                    )
                    .await;
                } else if cur_dim == DIM_THE_NETHER && has_dim(DIM_OVERWORLD) {
                    let scale = self
                        .dimensions
                        .get(DIM_THE_NETHER)
                        .map(|d| d.dimension_type.coordinate_scale)
                        .unwrap_or(8.0)
                        .max(1.0);
                    let dest = Vec3::new(pos.x * scale, pos.y.clamp(-50.0, 200.0), pos.z * scale);
                    self.transfer_player_with_arrival(
                        entity_id,
                        DIM_OVERWORLD,
                        PortalArrival::NetherPortal(dest),
                    )
                    .await;
                }
            }
            "minecraft:end_portal" => {
                if cur_dim != DIM_THE_END && has_dim(DIM_THE_END) {
                    self.transfer_player_with_arrival(
                        entity_id,
                        DIM_THE_END,
                        PortalArrival::EndEntry,
                    )
                    .await;
                } else if cur_dim == DIM_THE_END && has_dim(DIM_OVERWORLD) {
                    self.transfer_player_with_arrival(
                        entity_id,
                        DIM_OVERWORLD,
                        PortalArrival::EndExit,
                    )
                    .await;
                }
            }
            _ => {}
        }
    }
}

/// Resolves an End exit without consuming a respawn anchor charge.
pub(super) async fn end_exit_spawn(
    chunks: &ChunkManager,
    dim: &str,
    spawn: BlockPos,
) -> Option<Vec3> {
    let blocks = GameRegistries::global();
    let read = |pos: BlockPos| async move {
        let chunk = chunks.get_or_load_chunk(pos.chunk_pos()).await.ok()?;
        let (x, _, z) = pos.section_local();
        Some(
            chunk
                .read()
                .ok()?
                .get_block(usize::from(x), pos.y, usize::from(z)),
        )
    };
    let state = read(spawn).await?;
    let name = blocks.block_name_from_state(state)?;
    let is_bed = dim == DIM_OVERWORLD && name.ends_with("_bed");
    let is_anchor = dim == DIM_THE_NETHER
        && name == "minecraft:respawn_anchor"
        && crate::core::BlockStateTable::global()
            .properties(state)
            .iter()
            .any(|(key, value)| key == "charges" && value != "0");
    if !is_bed && !is_anchor {
        return None;
    }
    let air = |state| {
        blocks.block_name_from_state(state).is_some_and(|name| {
            matches!(
                name.as_str(),
                "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
            )
        })
    };
    let table = crate::world::BlockLightTable::global();
    for dy in [0, -1, 1] {
        for (dx, dz) in [
            (1, 0),
            (-1, 0),
            (0, 1),
            (0, -1),
            (1, 1),
            (-1, 1),
            (1, -1),
            (-1, -1),
        ] {
            let pos = spawn.offset(dx, dy, dz);
            if read(pos).await.is_some_and(air)
                && read(pos.offset(0, 1, 0)).await.is_some_and(air)
                && read(pos.offset(0, -1, 0))
                    .await
                    .is_some_and(|state| table.is_solid_render(state))
            {
                return Some(Vec3::new(
                    f64::from(pos.x) + 0.5,
                    f64::from(pos.y),
                    f64::from(pos.z) + 0.5,
                ));
            }
        }
    }
    if is_bed
        && read(spawn.offset(0, 1, 0)).await.is_some_and(air)
        && read(spawn.offset(0, 2, 0)).await.is_some_and(air)
    {
        return Some(Vec3::new(
            f64::from(spawn.x) + 0.5,
            f64::from(spawn.y) + 0.5625,
            f64::from(spawn.z) + 0.5,
        ));
    }
    None
}

impl ServerLevel {
    pub(super) async fn prepare_end_entry(&mut self) -> Vec3 {
        let obsidian = GameRegistries::global()
            .block_state_id("minecraft:obsidian")
            .unwrap();
        let arrival = BlockPos::new(100, 49, 0);
        for dz in -2..=2 {
            for dx in -2..=2 {
                for dy in -1..=2 {
                    let state = if dy == -1 { obsidian } else { 0 };
                    self.set_world_block_in(DIM_THE_END, arrival.offset(dx, dy, dz), state)
                        .await;
                }
            }
        }
        Vec3::new(100.5, 49.0, 0.5)
    }

    /// Reuses a nearby portal when present. Otherwise builds a portal with a clear landing
    /// and a solid floor in the destination chunk.
    pub(super) async fn nether_portal_arrival(&mut self, dim: &str, target: Vec3) -> Vec3 {
        let table = crate::core::BlockStateTable::global();
        let ids = ["x", "z"].map(|axis| {
            table
                .state_id(
                    "minecraft:nether_portal",
                    &[("axis".to_owned(), axis.to_owned())],
                )
                .unwrap()
        });
        let obsidian = GameRegistries::global()
            .block_state_id("minecraft:obsidian")
            .unwrap();
        let chunks = self.chunks_for_dimension(dim);
        let block = target.block_pos();
        let center = block.chunk_pos();
        let Ok(handle) = chunks.get_or_load_chunk(center).await else {
            return self.dimensions[dim].spawn_pos;
        };
        let mut nearest = None;
        let mut shortest = i64::MAX;
        for dz in -2..=2 {
            for dx in -2..=2 {
                let pos = ChunkPos::new(center.x + dx, center.z + dz);
                let Some(chunk) = chunks.get_loaded_sync(pos) else {
                    continue;
                };
                let chunk = chunk.read().expect("chunk lock poisoned");
                for x in 0..16 {
                    for z in 0..16 {
                        for y in chunk.min_y() + 1..chunk.max_y() - 1 {
                            let state = chunk.get_block(x, y, z);
                            if !ids.contains(&state)
                                || chunk.get_block(x, y - 1, z) != obsidian
                                || chunk.get_block(x, y + 1, z) != state
                            {
                                continue;
                            }
                            let wx = pos.x * 16 + x as i32;
                            let wz = pos.z * 16 + z as i32;
                            let dx = i64::from(wx - block.x);
                            let dz = i64::from(wz - block.z);
                            let dy = i64::from(y - block.y);
                            let distance = dx * dx + dy * dy + dz * dz;
                            if distance < shortest {
                                shortest = distance;
                                nearest = Some(BlockPos::new(wx, y, wz));
                            }
                        }
                    }
                }
            }
        }
        let at = if let Some(portal) = nearest {
            portal
        } else {
            let (min, max) = {
                let chunk = handle.read().expect("chunk lock poisoned");
                (chunk.min_y() + 2, chunk.max_y() - 6)
            };
            let base = BlockPos::new(
                block.x.clamp(center.x * 16 + 2, center.x * 16 + 12),
                block.y.clamp(min, max),
                block.z.clamp(center.z * 16 + 2, center.z * 16 + 13),
            );
            for dx in -2..=3 {
                for dz in -2..=2 {
                    for dy in -1..=3 {
                        let state = if dy == -1
                            || dz == 0 && (dx == -1 || dx == 2 || dy == 3) && (-1..=2).contains(&dx)
                        {
                            obsidian
                        } else if dz == 0 && (0..=1).contains(&dx) && dy < 3 {
                            ids[0]
                        } else {
                            0
                        };
                        self.set_world_block_in(dim, base.offset(dx, dy, dz), state)
                            .await;
                    }
                }
            }
            base
        };
        Vec3::new(
            f64::from(at.x) + 0.5,
            f64::from(at.y),
            f64::from(at.z) + 0.5,
        )
    }
}
