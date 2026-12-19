//! Single-owner 20 TPS `ServerLevel` actor (`net.minecraft.server.level.ServerLevel`).
//!
//! Owns all entities, gameplay state, and the synchronous `EventBus` lock-free inside the
//! 20 TPS tick loop. Async TCP connection tasks forward decoded inputs via `LevelHandle`
//! and receive outbound packets over per-player `mpsc` channels.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use tokio::time::{MissedTickBehavior, interval};
use tracing::debug;
use uuid::Uuid;

use crate::api::{
    BlockBreakEvent, BlockPlaceEvent, DamageKind, EntityDamageEvent, EntityPickupItemEvent,
    EventBus, PlayerChatEvent, PlayerCommandPreprocessEvent, PlayerDeathEvent, PlayerDropItemEvent,
    PlayerJoinEvent, PlayerMoveEvent, PlayerQuitEvent, PlayerRespawnEvent,
};
use crate::core::{
    BlockPos, ChunkPos, Direction, GameRegistries, Identifier, TICKS_PER_SECOND, Vec3,
};
use crate::entity::{
    Entity, EntityId, EntityKind, GameMode, ItemStack, MobKind, calculate_fall_damage, find_path,
    knockback_velocity,
};
use crate::protocol::packets::{
    ClientboundPlayerPositionPacket, ProfileProperty, encode_add_entity, encode_block_changed_ack,
    encode_block_update, encode_chunk_batch_finished, encode_container_set_content,
    encode_container_set_slot, encode_entity_position_sync, encode_forget_level_chunk,
    encode_player_info_add, encode_player_info_remove, encode_remove_entities, encode_respawn,
    encode_rotate_head, encode_set_chunk_cache_center, encode_set_entity_motion, encode_set_health,
    encode_system_chat, encode_take_item_entity, ids,
};
use crate::world::{
    BlockEntity, ChunkManager, LevelTicks, SimulationBlocks, TickKind, TickPriority,
    chunk_view_diff, evaluate_redstone_power,
};

use super::command::{CommandTree, execute_command, permission};
use super::tick::TickMetrics;

/// Default player spawn point above the superflat stone floor.
pub const SPAWN_POS: Vec3 = Vec3::new(0.5, -48.0, 0.5);

/// Default pickup delay (ticks) when a player drops an item (vanilla = 40 ticks / 2 seconds).
pub const PLAYER_DROP_PICKUP_DELAY: u16 = 40;

/// Despawn age (ticks) for dropped items (vanilla = 6000 ticks / 5 minutes).
pub const ITEM_DESPAWN_AGE: u32 = 6000;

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
    connections: HashMap<EntityId, mpsc::UnboundedSender<OutboundPacket>>,
    pub chunks: Arc<ChunkManager>,
    pub events: EventBus,
    pub commands: CommandTree,
    pub ops: HashSet<String>,
    pub enforce_op: bool,
    pub ticks: LevelTicks,
    sim_blocks: SimulationBlocks,
    pub metrics: Arc<TickMetrics>,
    pub current_tick: u64,
    pub day_time: i64,
    next_entity_id: Arc<AtomicI32>,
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
        let level = Self {
            entities: HashMap::new(),
            connections: HashMap::new(),
            chunks,
            events: EventBus::new(),
            commands: CommandTree::build_default(),
            ops: HashSet::new(),
            enforce_op: false,
            ticks: LevelTicks::new(),
            sim_blocks: SimulationBlocks::load(),
            metrics,
            current_tick: 0,
            day_time: 1000,
            next_entity_id,
            next_teleport_id: 2,
            shutdown_tx,
            action_rx,
            pending_actions: Vec::new(),
        };
        (level, LevelHandle { tx })
    }

    pub fn add_op(&mut self, player_name: impl Into<String>) {
        self.ops.insert(player_name.into().to_ascii_lowercase());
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

        self.current_tick += 1;
        self.day_time += 1;
        self.process_scheduled_ticks().await;

        for entity in self.entities.values_mut() {
            if let Some(living) = &mut entity.living {
                living.invulnerable_ticks = living.invulnerable_ticks.saturating_sub(1);
            }
        }

        self.tick_item_entities();
        self.tick_mobs().await;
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
            LevelAction::PlayerSetCreativeSlot {
                entity_id,
                slot,
                stack,
            } => {
                self.handle_set_creative_slot(entity_id, slot, stack);
            }
            LevelAction::PlayerContainerClick {
                entity_id,
                container_id,
                slot,
                button,
                mode,
            } => {
                self.handle_container_click(entity_id, container_id, slot, button, mode);
            }
            LevelAction::PlayerDropItem { entity_id, all } => {
                self.handle_drop_item(entity_id, all);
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
            LevelAction::PlayerAttack {
                attacker_id,
                target_id,
            } => {
                self.handle_player_attack(attacker_id, target_id);
            }
            LevelAction::PlayerRespawn { entity_id } => {
                self.handle_player_respawn(entity_id);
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
            player.inventory.selected_hotbar = slot.min(8);
        }
    }

    fn handle_set_creative_slot(&mut self, entity_id: EntityId, slot: i16, stack: ItemStack) {
        let Some(entity) = self.entities.get_mut(&entity_id) else {
            return;
        };
        let pos = entity.transform.position;
        let Some(player) = entity.player.as_mut() else {
            return;
        };
        if player.game_mode != GameMode::Creative {
            return;
        }
        if slot == -1 {
            if !stack.is_empty() {
                self.spawn_item_entity(stack, pos, PLAYER_DROP_PICKUP_DELAY);
            }
            return;
        }
        if slot >= 0 && player.inventory.set(slot as usize, stack.clone()) {
            let state_id = player.inventory.next_state_id();
            let pkt = OutboundPacket::new(
                ids::PLAY_CB_CONTAINER_SET_SLOT,
                encode_container_set_slot(0, state_id, slot, &stack),
            );
            self.send_to(entity_id, pkt);
        }
    }

    fn handle_container_click(
        &mut self,
        entity_id: EntityId,
        container_id: i32,
        slot: i16,
        button: u8,
        mode: u8,
    ) {
        if container_id != 0 {
            return;
        }
        let Some(entity) = self.entities.get_mut(&entity_id) else {
            return;
        };
        let pos = entity.transform.position;
        let Some(player) = entity.player.as_mut() else {
            return;
        };
        let dropped = player.inventory.click_slot(slot, button, mode);
        let state_id = player.inventory.next_state_id();
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_CONTAINER_SET_CONTENT,
            encode_container_set_content(
                0,
                state_id,
                player.inventory.slots(),
                &player.inventory.carried,
            ),
        );
        self.send_to(entity_id, pkt);

        if !dropped.is_empty() {
            self.spawn_item_entity(dropped, pos, PLAYER_DROP_PICKUP_DELAY);
        }
    }

    fn handle_drop_item(&mut self, entity_id: EntityId, all: bool) {
        let (pos, dropped, slot_idx) = {
            let Some(entity) = self.entities.get_mut(&entity_id) else {
                return;
            };
            let pos = entity.transform.position;
            let Some(player) = entity.player.as_mut() else {
                return;
            };
            let slot_idx = player.inventory.selected_slot_index();
            let dropped = player.inventory.drop_selected(all);
            (pos, dropped, slot_idx)
        };

        if dropped.is_empty() {
            return;
        }

        let mut ev = PlayerDropItemEvent {
            entity_id,
            stack: dropped,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        if ev.cancelled {
            if let Some(player) = self
                .entities
                .get_mut(&entity_id)
                .and_then(|e| e.player.as_mut())
            {
                player.inventory.add_item(ev.stack);
                let state_id = player.inventory.next_state_id();
                let updated = player.inventory.get(slot_idx).clone();
                let pkt = OutboundPacket::new(
                    ids::PLAY_CB_CONTAINER_SET_SLOT,
                    encode_container_set_slot(0, state_id, slot_idx as i16, &updated),
                );
                self.send_to(entity_id, pkt);
            }
            return;
        }

        // Sync emptied/decremented slot to dropper and spawn ItemEntity in world
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            let state_id = player.inventory.next_state_id();
            let updated = player.inventory.get(slot_idx).clone();
            let pkt = OutboundPacket::new(
                ids::PLAY_CB_CONTAINER_SET_SLOT,
                encode_container_set_slot(0, state_id, slot_idx as i16, &updated),
            );
            self.send_to(entity_id, pkt);
        }

        self.spawn_item_entity(ev.stack, pos, PLAYER_DROP_PICKUP_DELAY);
    }

    /// Spawns a dropped `ItemEntity` in the world and broadcasts `AddEntity` to all players.
    pub fn spawn_item_entity(
        &mut self,
        stack: ItemStack,
        position: Vec3,
        pickup_delay_ticks: u16,
    ) -> EntityId {
        let id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
        let item_entity = Entity::new_item(id, stack, position, pickup_delay_ticks);
        let add_pkt = OutboundPacket::new(
            ids::PLAY_CB_ADD_ENTITY,
            encode_add_entity(
                id,
                item_entity.uuid,
                item_entity.entity_type_id as i32,
                position,
                0.0,
                0.0,
            ),
        );
        self.entities.insert(id, item_entity);
        self.broadcast(add_pkt);
        id
    }

    /// Spawns a passive or hostile mob and broadcasts `AddEntity` to all players.
    pub fn spawn_mob(&mut self, mob_kind: MobKind, position: Vec3) -> EntityId {
        let id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
        let mob = Entity::new_mob(id, mob_kind, position);
        let add_pkt = OutboundPacket::new(
            ids::PLAY_CB_ADD_ENTITY,
            encode_add_entity(id, mob.uuid, mob.entity_type_id as i32, position, 0.0, 0.0),
        );
        self.entities.insert(id, mob);
        self.broadcast(add_pkt);
        id
    }

    /// Sends the player's permission-filtered Brigadier `ClientboundCommandsPacket` (`id = 16`).
    pub fn send_commands_packet(&self, entity_id: EntityId) {
        let perm = self.player_permission(entity_id);
        let body = self.commands.encode_commands_packet(perm);
        self.send_to(entity_id, OutboundPacket::new(ids::PLAY_CB_COMMANDS, body));
    }

    /// Ticks mob AI: hostile mobs acquire nearby survival players, pathfind via A*,
    /// move along waypoints, and deal melee damage in range.
    async fn tick_mobs(&mut self) {
        let survival_players: Vec<(EntityId, Vec3)> = self
            .entities
            .values()
            .filter(|e| {
                e.player.as_ref().is_some_and(|p| {
                    matches!(p.game_mode, GameMode::Survival | GameMode::Adventure)
                }) && e.living.is_some_and(|l| !l.dead)
            })
            .map(|e| (e.id, e.transform.position))
            .collect();

        let mob_ids: Vec<EntityId> = self
            .entities
            .values()
            .filter(|e| e.kind == EntityKind::Mob)
            .map(|e| e.id)
            .collect();

        let mut melee_attacks = Vec::new();

        for mob_id in mob_ids {
            let (mob_kind, mob_pos, needs_repath) = {
                let Some(entity) = self.entities.get_mut(&mob_id) else {
                    continue;
                };
                let Some(mob) = entity.mob.as_mut() else {
                    continue;
                };
                mob.repath_cooldown = mob.repath_cooldown.saturating_sub(1);
                mob.attack_cooldown = mob.attack_cooldown.saturating_sub(1);
                (
                    mob.mob_kind,
                    entity.transform.position,
                    mob.repath_cooldown == 0 || mob.path_index >= mob.path.len(),
                )
            };

            if !mob_kind.is_hostile() {
                continue;
            }

            // Find nearest survival player within 16 blocks
            let nearest = survival_players
                .iter()
                .filter(|(_, p)| p.distance_squared(mob_pos) <= 256.0)
                .min_by(|(_, a), (_, b)| {
                    a.distance_squared(mob_pos)
                        .total_cmp(&b.distance_squared(mob_pos))
                })
                .copied();

            let Some((target_id, target_pos)) = nearest else {
                continue;
            };

            // Melee attack if within 1.5 blocks
            if mob_pos.distance_squared(target_pos) <= 2.25 {
                if let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                    && mob.attack_cooldown == 0
                {
                    mob.attack_cooldown = 20;
                    melee_attacks.push((mob_id, target_id, mob_kind.attack_damage()));
                }
                continue;
            }

            // Recompute A* path when cooldown elapsed
            if needs_repath {
                let start_block = mob_pos.block_pos();
                let goal_block = target_pos.block_pos();
                let mut walkable_cache = HashMap::new();
                for dx in -8..=8 {
                    for dz in -8..=8 {
                        let p = start_block.offset(dx, 0, dz);
                        let feet = self.get_world_block(p).await;
                        let head = self.get_world_block(p.offset(0, 1, 0)).await;
                        let ground = self.get_world_block(p.offset(0, -1, 0)).await;
                        walkable_cache.insert(p, feet == 0 && head == 0 && ground != 0);
                    }
                }
                if let Some(path) = find_path(start_block, goal_block, 128, |p| {
                    walkable_cache.get(&p).copied().unwrap_or(false)
                }) && let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                {
                    mob.target_entity = Some(target_id);
                    mob.path = path;
                    mob.path_index = 0;
                    mob.repath_cooldown = 10;
                }
            }

            // Step along current waypoint
            if let Some(entity) = self.entities.get_mut(&mob_id)
                && let Some(mob) = entity.mob.as_mut()
                && let Some(&wp) = mob.path.get(mob.path_index)
            {
                let wp_pos = Vec3::new(
                    f64::from(wp.x) + 0.5,
                    f64::from(wp.y),
                    f64::from(wp.z) + 0.5,
                );
                let dx = wp_pos.x - mob_pos.x;
                let dz = wp_pos.z - mob_pos.z;
                let dist = (dx * dx + dz * dz).sqrt();
                let speed = mob_kind.move_speed();
                let (next_pos, yaw) = if dist <= speed {
                    mob.path_index += 1;
                    (wp_pos, (-dx).atan2(dz).to_degrees() as f32)
                } else {
                    let next = Vec3::new(
                        mob_pos.x + dx / dist * speed,
                        wp_pos.y,
                        mob_pos.z + dz / dist * speed,
                    );
                    (next, (-dx).atan2(dz).to_degrees() as f32)
                };
                entity.set_transform(next_pos, Some(yaw), Some(0.0), true);
            }
        }

        for (mob_id, target_id, dmg) in melee_attacks {
            self.hurt(target_id, Some(mob_id), DamageKind::Melee, dmg);
        }
    }

    /// Advances dropped item timers, despawns expired items, and performs proximity pickup.
    fn tick_item_entities(&mut self) {
        let mut to_remove = Vec::new();
        let mut pickup_candidates = Vec::new();

        // Collect player positions once
        let players: Vec<(EntityId, Vec3)> = self
            .entities
            .values()
            .filter(|e| e.kind == EntityKind::Player)
            .map(|e| (e.id, e.transform.position))
            .collect();

        for entity in self.entities.values_mut() {
            let Some(item_data) = &mut entity.item else {
                continue;
            };
            item_data.age_ticks += 1;
            if item_data.age_ticks >= ITEM_DESPAWN_AGE {
                to_remove.push(entity.id);
                continue;
            }
            if item_data.pickup_delay_ticks > 0 {
                item_data.pickup_delay_ticks -= 1;
                continue;
            }
            let item_pos = entity.transform.position;
            if let Some(&(collector_id, _)) = players
                .iter()
                .find(|(_, p)| p.distance_squared(item_pos) <= 2.25)
            {
                pickup_candidates.push((entity.id, collector_id, item_data.stack.clone()));
            }
        }

        for (item_id, collector_id, stack) in pickup_candidates {
            let mut ev = EntityPickupItemEvent {
                collector_id,
                item_entity_id: item_id,
                stack,
                cancelled: false,
            };
            self.events.dispatch(&mut ev);
            if ev.cancelled {
                continue;
            }

            let original_count = ev.stack.count;
            let leftover = if let Some(player) = self
                .entities
                .get_mut(&collector_id)
                .and_then(|e| e.player.as_mut())
            {
                let rem = player.inventory.add_item(ev.stack);
                let state_id = player.inventory.next_state_id();
                let sync_pkt = OutboundPacket::new(
                    ids::PLAY_CB_CONTAINER_SET_CONTENT,
                    encode_container_set_content(
                        0,
                        state_id,
                        player.inventory.slots(),
                        &player.inventory.carried,
                    ),
                );
                self.send_to(collector_id, sync_pkt);
                rem
            } else {
                continue;
            };

            let picked = original_count.saturating_sub(leftover.count);
            if picked > 0 {
                self.broadcast(OutboundPacket::new(
                    ids::PLAY_CB_TAKE_ITEM_ENTITY,
                    encode_take_item_entity(item_id, collector_id, i32::from(picked)),
                ));
            }

            if leftover.is_empty() {
                to_remove.push(item_id);
            } else if let Some(item_data) = self
                .entities
                .get_mut(&item_id)
                .and_then(|e| e.item.as_mut())
            {
                item_data.stack = leftover;
            }
        }

        if !to_remove.is_empty() {
            for &id in &to_remove {
                self.entities.remove(&id);
            }
            self.broadcast(OutboundPacket::new(
                ids::PLAY_CB_REMOVE_ENTITIES,
                encode_remove_entities(&to_remove),
            ));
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

        // Track fall distance and apply fall damage on landing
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
        let Some(block_state_id) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| p.inventory.held_block_state())
        else {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    encode_block_changed_ack(sequence),
                ),
            );
            return;
        };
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

    fn handle_player_attack(&mut self, attacker_id: EntityId, target_id: EntityId) {
        if attacker_id == target_id {
            return;
        }
        let (Some(attacker_pos), Some(target_pos)) = (
            self.entities
                .get(&attacker_id)
                .map(|e| e.transform.position),
            self.entities.get(&target_id).map(|e| e.transform.position),
        ) else {
            return;
        };
        // Max vanilla melee reach check (6.0 blocks)
        if attacker_pos.distance_squared(target_pos) > 36.0 {
            return;
        }
        self.hurt(target_id, Some(attacker_id), DamageKind::Melee, 1.0);
    }

    /// Unified damage entry point (`ServerLevel.hurt`): checks invulnerability/game mode,
    /// dispatches `EntityDamageEvent`, applies health & knockback, and triggers death when `<= 0`.
    pub fn hurt(
        &mut self,
        victim_id: EntityId,
        attacker_id: Option<EntityId>,
        kind: DamageKind,
        amount: f32,
    ) -> bool {
        let (can_hurt, victim_pos) = match self.entities.get(&victim_id) {
            Some(e) => {
                let is_invuln_mode = e.player.as_ref().is_some_and(|p| {
                    matches!(p.game_mode, GameMode::Creative | GameMode::Spectator)
                });
                let living_ok = e
                    .living
                    .is_some_and(|l| !l.dead && l.invulnerable_ticks == 0);
                (!is_invuln_mode && living_ok, e.transform.position)
            }
            None => return false,
        };

        if !can_hurt || amount <= 0.0 {
            return false;
        }

        let mut ev = EntityDamageEvent {
            victim_id,
            attacker_id,
            kind,
            amount,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);
        if ev.cancelled || ev.amount <= 0.0 {
            return false;
        }

        let (new_health, food, saturation, died, player_name) = {
            let Some(entity) = self.entities.get_mut(&victim_id) else {
                return false;
            };
            let Some(living) = entity.living.as_mut() else {
                return false;
            };
            living.health = (living.health - ev.amount).max(0.0);
            living.invulnerable_ticks = 10; // 0.5s invulnerability frames
            let died = living.health <= 0.0;
            if died {
                living.dead = true;
            }
            let name = entity.player.as_ref().map(|p| p.name.clone());
            (living.health, living.food, living.saturation, died, name)
        };

        if player_name.is_some() {
            self.send_to(
                victim_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_HEALTH,
                    encode_set_health(new_health, food, saturation),
                ),
            );
        }

        if kind == DamageKind::Melee
            && let Some(aid) = attacker_id
            && let Some(attacker_pos) = self.entities.get(&aid).map(|e| e.transform.position)
        {
            let kb = knockback_velocity(attacker_pos, victim_pos, 0.4);
            if let Some(victim) = self.entities.get_mut(&victim_id) {
                victim.velocity = kb;
            }
            self.broadcast(OutboundPacket::new(
                ids::PLAY_CB_SET_ENTITY_MOTION,
                encode_set_entity_motion(victim_id, kb),
            ));
        }

        if died {
            if let Some(name) = player_name {
                let mut death_ev = PlayerDeathEvent {
                    entity_id: victim_id,
                    player_name: name.clone(),
                    killer_id: attacker_id,
                    death_message: Some(format!("{name} died")),
                };
                self.events.dispatch(&mut death_ev);
                if let Some(msg) = death_ev.death_message {
                    self.broadcast_system_chat(&msg);
                }
            } else {
                // Non-player living entity died -> despawn and broadcast RemoveEntities
                self.entities.remove(&victim_id);
                self.broadcast(OutboundPacket::new(
                    ids::PLAY_CB_REMOVE_ENTITIES,
                    encode_remove_entities(&[victim_id]),
                ));
            }
        }

        true
    }

    fn handle_player_respawn(&mut self, entity_id: EntityId) {
        let is_dead = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.living.as_ref())
            .is_some_and(|l| l.dead);
        if !is_dead {
            return;
        }

        let mut ev = PlayerRespawnEvent {
            entity_id,
            respawn_pos: SPAWN_POS,
        };
        self.events.dispatch(&mut ev);

        let game_mode_id = {
            let Some(entity) = self.entities.get_mut(&entity_id) else {
                return;
            };
            if let Some(living) = entity.living.as_mut() {
                living.health = living.max_health;
                living.food = 20;
                living.saturation = 5.0;
                living.fall_distance = 0.0;
                living.invulnerable_ticks = 0;
                living.dead = false;
            }
            entity.velocity = Vec3::ZERO;
            entity
                .player
                .as_ref()
                .map(|p| p.game_mode as u8)
                .unwrap_or(0)
        };

        if let Ok(overworld) = Identifier::parse("minecraft:overworld") {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_RESPAWN,
                    encode_respawn(&overworld, game_mode_id, 0),
                ),
            );
        }
        self.send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_SET_HEALTH, encode_set_health(20.0, 20, 5.0)),
        );

        let tp_id = self.next_teleport_id();
        let pos_pkt = ClientboundPlayerPositionPacket {
            teleport_id: tp_id,
            position: ev.respawn_pos,
            delta_movement: Vec3::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            relative_flags: 0,
        };
        self.send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_PLAYER_POSITION, pos_pkt.encode()),
        );
        self.handle_player_move(entity_id, ev.respawn_pos, Some(0.0), Some(0.0), true);
    }

    pub async fn get_world_block(&self, pos: BlockPos) -> u32 {
        let Ok(handle) = self.chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return 0;
        };
        let (lx, _, lz) = pos.section_local();
        handle
            .read()
            .await
            .get_block(usize::from(lx), pos.y, usize::from(lz))
    }

    pub async fn set_world_block(&mut self, pos: BlockPos, block_state_id: u32) {
        let Ok(handle) = self.chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return;
        };
        let (lx, _, lz) = pos.section_local();
        let changed = {
            let mut chunk = handle.write().await;
            let res = chunk.set_block(usize::from(lx), pos.y, usize::from(lz), block_state_id);
            if res.is_some() {
                sync_block_entity_for_block(&mut chunk, pos, block_state_id);
            }
            res.is_some()
        };

        if changed {
            self.broadcast(OutboundPacket::new(
                ids::PLAY_CB_BLOCK_UPDATE,
                encode_block_update(pos, block_state_id as i32),
            ));
            self.schedule_neighbor_updates(pos, block_state_id).await;
        }
    }

    async fn schedule_neighbor_updates(&mut self, pos: BlockPos, block_state_id: u32) {
        if let Some(delay) = self.sim_blocks.fluid_delay(block_state_id) {
            self.ticks.schedule(
                pos,
                TickKind::Fluid,
                self.current_tick,
                delay,
                TickPriority::Normal,
            );
        } else if block_state_id == 0 {
            // Newly opened air: wake adjacent fluids so they can flow into `pos`
            for dir in Direction::ALL {
                let nb = pos.relative(dir);
                let nb_id = self.get_world_block(nb).await;
                if let Some(delay) = self.sim_blocks.fluid_delay(nb_id) {
                    self.ticks.schedule(
                        nb,
                        TickKind::Fluid,
                        self.current_tick,
                        delay,
                        TickPriority::Normal,
                    );
                }
            }
        }

        if self.sim_blocks.is_redstone_component(block_state_id) || block_state_id == 0 {
            self.ticks.schedule(
                pos,
                TickKind::Redstone,
                self.current_tick,
                1,
                TickPriority::High,
            );
            for dir in Direction::ALL {
                let nb = pos.relative(dir);
                let nb_id = self.get_world_block(nb).await;
                if self.sim_blocks.is_redstone_component(nb_id) {
                    self.ticks.schedule(
                        nb,
                        TickKind::Redstone,
                        self.current_tick,
                        1,
                        TickPriority::High,
                    );
                }
            }
        }
    }

    async fn process_scheduled_ticks(&mut self) {
        let due = self.ticks.drain_due(self.current_tick, 256);
        for tick in due {
            match tick.kind {
                TickKind::Fluid => {
                    let cur_id = self.get_world_block(tick.pos).await;
                    if self.sim_blocks.fluid_delay(cur_id).is_none() {
                        continue;
                    }
                    let below = tick.pos.relative(Direction::Down);
                    if self.get_world_block(below).await == 0 {
                        self.set_world_block(below, cur_id).await;
                    } else {
                        for dir in [
                            Direction::North,
                            Direction::South,
                            Direction::West,
                            Direction::East,
                        ] {
                            let next = tick.pos.relative(dir);
                            if self.get_world_block(next).await == 0 {
                                self.set_world_block(next, cur_id).await;
                            }
                        }
                    }
                }
                TickKind::Redstone | TickKind::Block => {}
            }
        }
    }

    /// Evaluates redstone signal strength (`0..=15`) at `pos` using the currently loaded chunks.
    pub async fn redstone_power_at(&self, pos: BlockPos) -> u8 {
        // Snapshot the 31x31x31 neighborhood around `pos` so pure BFS runs synchronously
        let mut cache = HashMap::new();
        for dx in -15..=15 {
            for dz in -15..=15 {
                let p = pos.offset(dx, 0, dz);
                let b = self.get_world_block(p).await;
                if b != 0 {
                    cache.insert(p, b);
                }
            }
        }
        evaluate_redstone_power(&self.sim_blocks, pos, |p| {
            cache.get(&p).copied().unwrap_or(0)
        })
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

/// Synchronizes block entities in `chunk` when a block at `pos` changes.
fn sync_block_entity_for_block(
    chunk: &mut crate::world::Chunk,
    pos: BlockPos,
    block_state_id: u32,
) {
    let regs = GameRegistries::global();
    let Some(name) = regs.block_name(block_state_id) else {
        chunk.remove_block_entity(pos);
        return;
    };
    match name.as_str() {
        "minecraft:chest" | "minecraft:trapped_chest" => {
            chunk.set_block_entity(pos, BlockEntity::new_chest());
        }
        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => {
            chunk.set_block_entity(pos, BlockEntity::new_furnace());
        }
        n if n.ends_with("_sign") => {
            chunk.set_block_entity(pos, BlockEntity::new_sign());
        }
        _ => {
            chunk.remove_block_entity(pos);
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
