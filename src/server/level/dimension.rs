//! Multi-dimension world registry, cross-dimension `ClientboundRespawnPacket` teleportation,
//! and Nether/End portal triggers for `ServerLevel`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::core::{BlockPos, ChunkPos, GameRegistries, Identifier, Vec3};
use crate::entity::EntityId;
use crate::protocol::packets::{
    ClientboundRespawnPacket, encode_game_event, encode_set_chunk_cache_center,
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
/// `NetherPortal` carries the destination position and the source portal axis (`"x"` / `"z"`).
#[derive(Debug, Clone, Copy)]
pub enum PortalArrival {
    Direct(Option<Vec3>),
    NetherPortal(Vec3, &'static str),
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

/// Effective Paper Slime spawn settings for a dimension.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlimeSpawnConfig {
    pub all_chunks_are_slime_chunks: bool,
    pub seed: i64,
    pub surface_min_y: i32,
    pub surface_max_y: i32,
    pub chunk_max_y: i32,
}

impl Default for SlimeSpawnConfig {
    fn default() -> Self {
        Self {
            all_chunks_are_slime_chunks: false,
            seed: 987_234_911,
            surface_min_y: 50,
            surface_max_y: 70,
            chunk_max_y: 40,
        }
    }
}

/// Mutable per-dimension simulation state owned directly by a `DimensionWorld`.
#[derive(Debug, Default)]
pub struct DimensionRuntime {
    /// Paper chunks.prevent-moving-into-unloaded-chunks, off by default.
    pub prevent_moving_into_unloaded_chunks: bool,
    /// Both Paper movement checks are enabled by default.
    pub disable_player_movement_check: bool,
    pub disable_elytra_movement_check: bool,
    /// Paper `entities.behavior.spawner-nerfed-mobs-should-jump` (default `false`).
    pub spawner_nerfed_mobs_should_jump: bool,
    /// Paper Slime spawn settings (`entities.spawning.*` + `seed-slime`).
    pub slime_spawn: SlimeSpawnConfig,
    /// Paper `entities.behavior.phantoms-only-attack-insomniacs` (default `true`).
    pub phantoms_only_attack_insomniacs: Option<bool>,
    /// Paper `entities.behavior.player-insomnia-start-ticks` (default `72000`).
    pub player_insomnia_start_ticks: Option<i32>,
    /// Paper `entities.behavior.piglins-guard-chests` (default `true`).
    pub piglins_guard_chests: Option<bool>,
    pub zombies_target_turtle_eggs: Option<bool>,
    pub zombie_door_breaking_difficulties: Option<Vec<u8>>,
    /// Paper `entities.mob-effects.spiders-immune-to-poison-effect` (default `true`).
    pub spiders_immune_to_poison_effect: Option<bool>,
    /// Paper `entities.mob-effects.immune-to-wither-effect.wither-skeleton` (default `true`).
    pub wither_skeleton_immune_to_wither_effect: Option<bool>,
    /// Paper `entities.behavior.inactive-mob-goal-selector-throttle-rate` (default `None`).
    pub inactive_mob_goal_selector_throttle_rate: Option<u32>,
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
    pub(super) fn sync_player_ticket(&mut self, id: EntityId, center: ChunkPos, view: i32) {
        // Keep one extra ring loaded, as in the periodic idle sweep.
        self.tickets
            .upsert_player_ticket(id, center, view + 1, view.min(10));
    }

    pub(super) fn add_player_view(
        &mut self,
        id: EntityId,
        center: ChunkPos,
        view: i32,
        sent: HashSet<ChunkPos>,
    ) {
        self.sync_player_ticket(id, center, view);
        self.chunk_loader.add_player(id, center, view, sent);
    }

    pub(super) fn update_player_view(
        &mut self,
        id: EntityId,
        center: ChunkPos,
        view: i32,
        net: &super::PacketBroadcaster,
        tick: u64,
    ) {
        self.tickets
            .note_player_departure(id, Some((center, view + 1)), tick);
        self.sync_player_ticket(id, center, view);
        self.chunk_loader.update_player(id, center, view, net);
    }

    pub(super) fn remove_player_view(&mut self, id: EntityId, tick: u64) {
        self.tickets.note_player_departure(id, None, tick);
        self.tickets.remove_player_ticket(id);
        self.chunk_loader.remove_player(id);
    }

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
                TickKind::Fluid | TickKind::Water | TickKind::Lava => &mut dim.runtime.fluid_ticks,
                TickKind::Redstone | TickKind::Block | TickKind::CauldronDrip { .. } => {
                    &mut dim.runtime.block_ticks
                }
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
        if self.dimensions.len() == 1
            && let Some((id, dim)) = self.dimensions.iter_mut().next()
        {
            let ids = &mut dim.runtime.entity_ids;
            ids.clear();
            ids.extend(
                self.entities
                    .query::<&crate::entity::EntityIdentity>()
                    .iter()
                    .filter(|ident| ident.dimension == *id)
                    .map(|ident| ident.id),
            );
            return;
        }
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
            PortalArrival::NetherPortal(pos, axis) => {
                self.nether_portal_arrival(target_dim, pos, axis).await
            }
            PortalArrival::EndEntry => self.prepare_end_entry().await,
            PortalArrival::EndExit => default_spawn,
        };
        let dest_chunk = dest_pos.block_pos().chunk_pos();

        let Some((old_dim, game_mode, view_distance, yaw, pitch)) = ({
            let mut q = self.entities.query_one::<(
                &crate::entity::EntityIdentity,
                &crate::entity::Transform,
                &crate::entity::PlayerState,
            )>(entity_id);
            q.get().ok().map(|(ident, tf, p)| {
                (
                    ident.dimension.clone(),
                    p.game_mode,
                    p.view_distance,
                    respawn_yaw.unwrap_or(tf.yaw),
                    tf.pitch,
                )
            })
        }) else {
            return false;
        };

        // Clear cracks and hand metadata while the old observers are still registered.
        self.cancel_player_actions(entity_id);
        // 1. Untrack from old dimension so only former observers receive `RemoveEntities`
        if old_dim != target_dim {
            self.untrack_and_notify_removed(&old_dim, &[entity_id]);
        }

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
            old_dim_world
                .runtime
                .remove_player_view(entity_id, self.current_tick);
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
            dim.runtime.add_player_view(
                entity_id,
                dest_chunk,
                view_distance.clamp(0, 16),
                HashSet::new(),
            );
            dim.runtime.chunk_loader.tick(&target_chunks, &self.net);
        }

        self.send_player_position(entity_id, dest_pos, yaw, pitch);
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_SET_TIME,
                encode_set_time(self.current_tick as i64, self.day_time, 1.0),
            ),
        );
        self.sync_inventory(entity_id);

        // 5. Sync target dimension visibility via `SpatialEntityTracker` (visibility-scoped bundles)
        if old_dim != target_dim {
            self.sync_dimension_tracker(target_dim);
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
                    let y = self
                        .dimensions
                        .get(DIM_THE_NETHER)
                        .map(|d| {
                            let min = f64::from(d.dimension_type.min_y);
                            let max = f64::from(d.dimension_type.max_y().saturating_sub(1));
                            pos.y.clamp(min, max)
                        })
                        .unwrap_or(pos.y);
                    let dest = Vec3::new(pos.x / scale, y, pos.z / scale);
                    let axis = if crate::core::BlockStateTable::global()
                        .get_property(state_id, "axis")
                        == Some("z")
                    {
                        "z"
                    } else {
                        "x"
                    };
                    self.transfer_player_with_arrival(
                        entity_id,
                        DIM_THE_NETHER,
                        PortalArrival::NetherPortal(dest, axis),
                    )
                    .await;
                } else if cur_dim == DIM_THE_NETHER && has_dim(DIM_OVERWORLD) {
                    let scale = self
                        .dimensions
                        .get(DIM_THE_NETHER)
                        .map(|d| d.dimension_type.coordinate_scale)
                        .unwrap_or(8.0)
                        .max(1.0);
                    let y = self
                        .dimensions
                        .get(DIM_OVERWORLD)
                        .map(|d| {
                            let min = f64::from(d.dimension_type.min_y);
                            let max = f64::from(d.dimension_type.max_y().saturating_sub(1));
                            pos.y.clamp(min, max)
                        })
                        .unwrap_or(pos.y);
                    let dest = Vec3::new(pos.x * scale, y, pos.z * scale);
                    let axis = if crate::core::BlockStateTable::global()
                        .get_property(state_id, "axis")
                        == Some("z")
                    {
                        "z"
                    } else {
                        "x"
                    };
                    self.transfer_player_with_arrival(
                        entity_id,
                        DIM_OVERWORLD,
                        PortalArrival::NetherPortal(dest, axis),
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
    /// and a solid floor in the destination chunk, following Paper's `PortalForcer.createPortal`.
    pub(super) async fn nether_portal_arrival(
        &mut self,
        dim: &str,
        target: Vec3,
        source_axis: &'static str,
    ) -> Vec3 {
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
        let fallback = self
            .dimensions
            .get(dim)
            .map(|d| d.spawn_pos)
            .unwrap_or(target);

        let scale = self
            .dimensions
            .get(dim)
            .map_or(8., |d| d.dimension_type.coordinate_scale);
        let radius = portal_search_radius(dim, scale);
        let nearest = match nearby_portal(&chunks, block, radius, ids, obsidian).await {
            Ok(portal) => portal,
            Err(err) => {
                tracing::warn!(%err, "could not search existing portal chunks");
                return fallback;
            }
        };
        if let Some((portal, axis)) = nearest {
            // Only the destination and its immediate frame need to be live.
            let cp = portal.chunk_pos();
            for dx in -1..=1 {
                for dz in -1..=1 {
                    if chunks
                        .get_or_load_chunk(ChunkPos::new(cp.x + dx, cp.z + dz))
                        .await
                        .is_err()
                    {
                        return fallback;
                    }
                }
            }
            let handles = HashMap::new();
            let world = LoadedBlocks {
                handles: &handles,
                chunks: &chunks,
                motion_cache: HashMap::new(),
            };
            let state = world.state(portal);
            if !ids.contains(&state) {
                return fallback;
            }
            let mut min_along = if axis == "x" { portal.x } else { portal.z };
            let mut max_along = min_along;
            loop {
                let probe = if axis == "x" {
                    BlockPos::new(min_along - 1, portal.y, portal.z)
                } else {
                    BlockPos::new(portal.x, portal.y, min_along - 1)
                };
                if world.state(probe) != state {
                    break;
                }
                min_along -= 1;
            }
            loop {
                let probe = if axis == "x" {
                    BlockPos::new(max_along + 1, portal.y, portal.z)
                } else {
                    BlockPos::new(portal.x, portal.y, max_along + 1)
                };
                if world.state(probe) != state {
                    break;
                }
                max_along += 1;
            }
            let (center_pos, along_min, along_max, perp_min, perp_max) = if axis == "x" {
                (
                    Vec3::new(
                        f64::from(min_along + max_along + 1) / 2.0,
                        f64::from(portal.y),
                        f64::from(portal.z) + 0.5,
                    ),
                    f64::from(min_along) + 0.3,
                    f64::from(max_along + 1) - 0.3,
                    f64::from(portal.z) + 0.3,
                    f64::from(portal.z + 1) - 0.3,
                )
            } else {
                (
                    Vec3::new(
                        f64::from(portal.x) + 0.5,
                        f64::from(portal.y),
                        f64::from(min_along + max_along + 1) / 2.0,
                    ),
                    f64::from(min_along) + 0.3,
                    f64::from(max_along + 1) - 0.3,
                    f64::from(portal.x) + 0.3,
                    f64::from(portal.x + 1) - 0.3,
                )
            };
            return find_collision_free_portal_position(
                &world, center_pos, axis, along_min, along_max, perp_min, perp_max,
            );
        }

        let mut handles: HashMap<ChunkPos, crate::world::ChunkHandle> = HashMap::new();
        // Load every chunk needed for the ±16 block creation spiral and its frame margins,
        // one await at a time (never holding a chunk lock across await points).
        let min_cx = (block.x - 20) >> 4;
        let max_cx = (block.x + 20) >> 4;
        let min_cz = (block.z - 20) >> 4;
        let max_cz = (block.z + 20) >> 4;
        for cx in min_cx..=max_cx {
            for cz in min_cz..=max_cz {
                let cp = ChunkPos::new(cx, cz);
                if let Ok(handle) = chunks.get_or_load_chunk(cp).await {
                    handles.insert(cp, handle);
                }
            }
        }
        let Some(center_handle) = handles
            .get(&center)
            .cloned()
            .or_else(|| chunks.get_loaded_sync(center))
        else {
            return fallback;
        };
        let (min_y, max_y, logical_height) = {
            let chunk = center_handle.read().expect("chunk lock poisoned");
            let min_y = chunk.min_y();
            let max_y = chunk.max_y();
            let logical = self
                .dimensions
                .get(dim)
                .map(|d| d.dimension_type.logical_height)
                .unwrap_or(max_y - min_y);
            (min_y, max_y, logical)
        };
        let mut world = LoadedBlocks {
            handles: &handles,
            chunks: &chunks,
            motion_cache: HashMap::new(),
        };

        let axis = source_axis;
        let (dir, perp) = if axis == "x" {
            ((1, 0), (0, 1))
        } else {
            ((0, 1), (-1, 0))
        };
        let max_placeable_y = max_y.min(min_y + logical_height - 1);

        let mut closest_full: Option<(i64, BlockPos)> = None;
        let mut closest_partial: Option<(i64, BlockPos)> = None;
        for (cx, cz) in spiral_columns(block, 16) {
            let height = max_placeable_y.min(world.motion_blocking_y(cx, cz, min_y));
            let mut y = height;
            while y >= min_y {
                let pos = BlockPos::new(cx, y, cz);
                if can_portal_replace_block(world.state(pos)) {
                    let first_empty_y = y;
                    while y > min_y
                        && can_portal_replace_block(world.state(BlockPos::new(cx, y - 1, cz)))
                    {
                        y -= 1;
                    }
                    if y + 4 <= max_placeable_y {
                        let delta_y = first_empty_y - y;
                        if delta_y <= 0 || delta_y >= 3 {
                            let base = BlockPos::new(cx, y, cz);
                            if can_host_frame(&world, base, dir, perp, 0) {
                                let dx = i64::from(cx - block.x);
                                let dy = i64::from(y - block.y);
                                let dz = i64::from(cz - block.z);
                                let distance = dx * dx + dy * dy + dz * dz;
                                if can_host_frame(&world, base, dir, perp, -1)
                                    && can_host_frame(&world, base, dir, perp, 1)
                                    && closest_full.is_none_or(|(d, _)| distance < d)
                                {
                                    closest_full = Some((distance, base));
                                }
                                if closest_full.is_none()
                                    && closest_partial.is_none_or(|(d, _)| distance < d)
                                {
                                    closest_partial = Some((distance, base));
                                }
                            }
                        }
                    }
                }
                y -= 1;
            }
        }

        let base = if let Some((_, base)) = closest_full.or(closest_partial) {
            base
        } else {
            // Paper fallback: build at the clamped approximate y and clear a small platform.
            let max_start_y = max_placeable_y - 9;
            if max_start_y < min_y + 1 {
                return fallback;
            }
            let min_start_y = (min_y + 1).max(70).min(max_start_y);
            let base = BlockPos::new(
                block.x - dir.0,
                block.y.clamp(min_start_y, max_start_y),
                block.z - dir.1,
            );
            for box_offset in -1..2 {
                for width in 0..2 {
                    for height in -1..3 {
                        let pos = BlockPos::new(
                            base.x + dir.0 * width + perp.0 * box_offset,
                            base.y + height,
                            base.z + dir.1 * width + perp.1 * box_offset,
                        );
                        let state = if height < 0 { obsidian } else { 0 };
                        self.set_world_block_in(dim, pos, state).await;
                    }
                }
            }
            base
        };

        // Paper frame placement: 4x5 obsidian frame with a 2x3 portal interior matching axis.
        for width in -1..3 {
            for height in -1..4 {
                if width == -1 || width == 2 || height == -1 || height == 3 {
                    let pos = BlockPos::new(
                        base.x + dir.0 * width,
                        base.y + height,
                        base.z + dir.1 * width,
                    );
                    self.set_world_block_in(dim, pos, obsidian).await;
                }
            }
        }
        let portal_state = if axis == "x" { ids[0] } else { ids[1] };
        for width in 0..2 {
            for height in 0..3 {
                let pos = BlockPos::new(
                    base.x + dir.0 * width,
                    base.y + height,
                    base.z + dir.1 * width,
                );
                self.set_world_block_in(dim, pos, portal_state).await;
            }
        }

        let (center_pos, along_min, along_max, perp_min, perp_max) = if axis == "x" {
            (
                Vec3::new(
                    f64::from(base.x) + 1.0,
                    f64::from(base.y),
                    f64::from(base.z) + 0.5,
                ),
                f64::from(base.x) + 0.3,
                f64::from(base.x + 2) - 0.3,
                f64::from(base.z) + 0.3,
                f64::from(base.z + 1) - 0.3,
            )
        } else {
            (
                Vec3::new(
                    f64::from(base.x) + 0.5,
                    f64::from(base.y),
                    f64::from(base.z) + 1.0,
                ),
                f64::from(base.z) + 0.3,
                f64::from(base.z + 2) - 0.3,
                f64::from(base.x) + 0.3,
                f64::from(base.x + 1) - 0.3,
            )
        };
        find_collision_free_portal_position(
            &world, center_pos, axis, along_min, along_max, perp_min, perp_max,
        )
    }
}

struct LoadedBlocks<'a> {
    handles: &'a HashMap<ChunkPos, crate::world::ChunkHandle>,
    chunks: &'a crate::world::ChunkManager,
    motion_cache: HashMap<u32, bool>,
}

impl LoadedBlocks<'_> {
    fn state(&self, pos: BlockPos) -> u32 {
        let cp = pos.chunk_pos();
        let Some(handle) = self
            .handles
            .get(&cp)
            .cloned()
            .or_else(|| self.chunks.get_loaded_sync(cp))
        else {
            return 0;
        };
        let (lx, _, lz) = pos.section_local();
        handle.read().expect("chunk lock poisoned").get_block(
            usize::from(lx),
            pos.y,
            usize::from(lz),
        )
    }

    /// Vanilla `MOTION_BLOCKING` height: one past the highest block that blocks motion or is a
    /// fluid (`blocks_motion_in_heightmap` tag or fluid state).
    fn motion_blocking_y(&mut self, x: i32, z: i32, fallback_min_y: i32) -> i32 {
        let cp = ChunkPos::new(x >> 4, z >> 4);
        let Some(handle) = self
            .handles
            .get(&cp)
            .cloned()
            .or_else(|| self.chunks.get_loaded_sync(cp))
        else {
            return fallback_min_y;
        };
        let chunk = handle.read().expect("chunk lock poisoned");
        let regs = GameRegistries::global();
        let tags = crate::core::TagRegistry::global();
        let lx = (x & 15) as usize;
        let lz = (z & 15) as usize;
        let min_y = chunk.min_y();
        for y in (min_y..chunk.max_y()).rev() {
            let state = chunk.get_block(lx, y, lz);
            if state == 0 {
                continue;
            }
            let fluid = regs.is_fluid_state(state);
            let motion = *self.motion_cache.entry(state).or_insert_with(|| {
                regs.block_name_static_from_state(state)
                    .is_some_and(|name| {
                        tags.has_block_tag("minecraft:blocks_motion_in_heightmap", name)
                    })
            });
            if fluid || motion {
                return y + 1;
            }
        }
        min_y
    }
}

// NetherPortalBlock scales the 128-block search only when entering the Nether.
// Portal creation retains its independent 16-block radius.
fn portal_search_radius(dim: &str, scale: f64) -> i32 {
    if dim == DIM_THE_NETHER && scale.is_finite() && scale >= 1. {
        (128. / scale) as i32
    } else {
        128
    }
}

async fn nearby_portal(
    chunks: &ChunkManager,
    block: BlockPos,
    radius: i32,
    ids: [u32; 2],
    obsidian: u32,
) -> crate::world::Result<Option<(BlockPos, &'static str)>> {
    let mut nearest = None;
    let mut best = (i64::MAX, i32::MAX);
    let mut columns = Vec::new();
    for cz in ((block.z - radius) >> 4)..=((block.z + radius) >> 4) {
        columns.clear();
        for cx in ((block.x - radius) >> 4)..=((block.x + radius) >> 4) {
            columns.push(ChunkPos::new(cx, cz));
        }
        for handle in chunks.existing_for_search(&columns).await? {
            let chunk = handle.read().expect("chunk lock poisoned");
            for (index, section) in chunk.sections().iter().enumerate() {
                if !section.blocks().maybe_has(|s| ids.contains(&s)) {
                    continue;
                }
                let bottom = chunk.min_y() + index as i32 * 16;
                for x in 0..16 {
                    let wx = chunk.pos().x * 16 + x as i32;
                    if wx.abs_diff(block.x) > radius as u32 {
                        continue;
                    }
                    for z in 0..16 {
                        let wz = chunk.pos().z * 16 + z as i32;
                        if wz.abs_diff(block.z) > radius as u32 {
                            continue;
                        }
                        for y in bottom..bottom + 16 {
                            let state = chunk.get_block(x, y, z);
                            if !ids.contains(&state)
                                || chunk.get_block(x, y - 1, z) != obsidian
                                || chunk.get_block(x, y + 1, z) != state
                            {
                                continue;
                            }
                            let dist = [wx - block.x, wz - block.z, y - block.y]
                                .map(|d| i64::from(d).pow(2))
                                .into_iter()
                                .sum::<i64>();
                            if (dist, y) < best {
                                best = (dist, y);
                                nearest = Some((
                                    BlockPos::new(wx, y, wz),
                                    if state == ids[0] { "x" } else { "z" },
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(nearest)
}

fn can_portal_replace_block(state: u32) -> bool {
    if state == 0 {
        return true;
    }
    !GameRegistries::global().is_fluid_state(state)
        && crate::world::BlockLightTable::global().is_replaceable(state)
}

fn is_portal_floor_solid(state: u32) -> bool {
    if state == 0 || GameRegistries::global().is_fluid_state(state) {
        return false;
    }
    crate::world::BlockLightTable::global().is_solid(state)
}

fn can_host_frame(
    world: &LoadedBlocks<'_>,
    origin: BlockPos,
    dir: (i32, i32),
    perp: (i32, i32),
    offset: i32,
) -> bool {
    for width in -1..3 {
        for height in -1..4 {
            let pos = BlockPos::new(
                origin.x + dir.0 * width + perp.0 * offset,
                origin.y + height,
                origin.z + dir.1 * width + perp.1 * offset,
            );
            let state = world.state(pos);
            if height < 0 {
                if !is_portal_floor_solid(state) {
                    return false;
                }
            } else if !can_portal_replace_block(state) {
                return false;
            }
        }
    }
    true
}

fn spiral_columns(center: BlockPos, radius: i32) -> Vec<(i32, i32)> {
    let directions = [(1, 0), (0, 1), (-1, 0), (0, -1)];
    let mut out = Vec::with_capacity(((radius * 2 + 1) * (radius * 2 + 1)) as usize);
    let mut cursor_x = center.x;
    let mut cursor_z = center.z + 1;
    let legs = 4 * radius;
    let mut leg = -1i32;
    let mut leg_size = 0i32;
    let mut leg_index = 0i32;
    loop {
        let d = directions[((leg + 4) % 4) as usize];
        cursor_x += d.0;
        cursor_z += d.1;
        if leg_index >= leg_size {
            if leg >= legs {
                break;
            }
            leg += 1;
            leg_index = 0;
            leg_size = leg / 2 + 1;
        }
        leg_index += 1;
        out.push((cursor_x, cursor_z));
    }
    out
}

fn portal_collides(world: &LoadedBlocks<'_>, bottom_center: Vec3) -> bool {
    const HALF_WIDTH: f64 = 0.3;
    const HEIGHT: f64 = 1.8;
    let body = crate::core::Aabb::new(
        bottom_center.x - HALF_WIDTH,
        bottom_center.y,
        bottom_center.z - HALF_WIDTH,
        bottom_center.x + HALF_WIDTH,
        bottom_center.y + HEIGHT,
        bottom_center.z + HALF_WIDTH,
    );
    let min_x = body.min_x.floor() as i32;
    let max_x = (body.max_x - 1.0e-7).floor() as i32;
    let min_y = body.min_y.floor() as i32;
    let max_y = (body.max_y - 1.0e-7).floor() as i32;
    let min_z = body.min_z.floor() as i32;
    let max_z = (body.max_z - 1.0e-7).floor() as i32;
    let regs = GameRegistries::global();
    for x in min_x..=max_x {
        for y in min_y..=max_y {
            for z in min_z..=max_z {
                let pos = BlockPos::new(x, y, z);
                let state = world.state(pos);
                if state == 0 {
                    continue;
                }
                let name = regs.block_name_static_from_state(state).unwrap_or("");
                if let Some(block_box) =
                    crate::world::placement::block_collision_aabb(name, state, pos)
                    && body.intersects(&block_box)
                {
                    return true;
                }
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn find_collision_free_portal_position(
    world: &LoadedBlocks<'_>,
    center: Vec3,
    axis: &str,
    along_min: f64,
    along_max: f64,
    perp_min: f64,
    perp_max: f64,
) -> Vec3 {
    let (along, perp) = if axis == "x" {
        (center.x, center.z)
    } else {
        (center.z, center.x)
    };
    let mut candidates = Vec::new();
    for da in [0.0, 0.4, -0.4, 0.7, -0.7] {
        for dp in [0.0, 0.2, -0.2] {
            let a = (along + da).clamp(along_min, along_max);
            let p = (perp + dp).clamp(perp_min, perp_max);
            let pos = if axis == "x" {
                Vec3::new(a, center.y, p)
            } else {
                Vec3::new(p, center.y, a)
            };
            candidates.push(pos);
        }
    }
    candidates.sort_by(|a, b| {
        let da = (a.x - center.x).powi(2) + (a.z - center.z).powi(2);
        let db = (b.x - center.x).powi(2) + (b.z - center.z).powi(2);
        da.total_cmp(&db)
    });
    for candidate in candidates {
        if !portal_collides(world, candidate) {
            return candidate;
        }
    }
    center
}

#[cfg(test)]
mod portal_search_tests {
    use super::*;
    #[tokio::test]
    async fn scaled_search_reads_saved_portals_without_generating_the_search_square() {
        assert_eq!(portal_search_radius(DIM_THE_NETHER, 8.), 16);
        assert_eq!(portal_search_radius(DIM_OVERWORLD, 1.), 128);
        let dir = std::env::temp_dir().join(format!("zc_portal_{}", uuid::Uuid::new_v4()));
        let chunks = ChunkManager::with_region_dir(
            dir.clone(),
            Arc::new(crate::world::SuperflatGenerator::default()),
        )
        .unwrap();
        let regs = GameRegistries::global();
        let obsidian = regs.block_state_id("minecraft:obsidian").unwrap();
        let portal = regs.block_state_id("minecraft:nether_portal").unwrap();
        let origin = BlockPos::new(0, 80, 0);
        for x in [-128, 129] {
            let pos = BlockPos::new(x, 80, 0);
            let cp = pos.chunk_pos();
            let chunk = chunks.get_or_load_chunk(cp).await.unwrap();
            for (y, id) in [(79, obsidian), (80, portal), (81, portal)] {
                chunk
                    .write()
                    .unwrap()
                    .set_block((x & 15) as usize, y, 0, id);
            }
            chunks.unload_chunk(cp).await.unwrap();
        }
        let ids = [portal, portal];
        assert!(
            nearby_portal(&chunks, origin, 16, ids, obsidian)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            nearby_portal(&chunks, origin, 128, ids, obsidian)
                .await
                .unwrap(),
            Some((BlockPos::new(-128, 80, 0), "x"))
        );
        assert_eq!(chunks.loaded_chunk_count_sync(), 0);
        chunks.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
