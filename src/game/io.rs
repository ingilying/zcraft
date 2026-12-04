//! Outbound synchronization primitives and read-only snapshots forming the
//! boundary between the `bevy_ecs` Game Engine and the Play Network IO layer.
//!
//! One-shot and tick-end diff packets flow directly through the generic
//! audience-routing variants (`SendPacket`, `BroadcastToViewers`,
//! `BroadcastToChunk`, `BroadcastGlobal`, `BroadcastSystemChat`) so adding new
//! gameplay features never requires growing an intermediate translation enum.
pub use super::events::GameInput;
use crate::{
    config::GameMode,
    game::{Inventory, ItemStack, Player},
    protocol::{Clientbound, packets::play_entities::EntityPose},
    world::{BlockPos, WorldMutation},
};
use uuid::Uuid;

/// Protocol-agnostic open container state tracked on a player entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerKind {
    Chest(BlockPos),
    CraftingTable {
        grid: [Option<ItemStack>; 9],
        output: Option<ItemStack>,
    },
    Furnace(BlockPos),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenContainer {
    pub window_id: u8,
    pub kind: ContainerKind,
    pub state_id: i32,
}

/// Read-only snapshot of an active item drop entity (for joining/respawning players).
#[derive(Debug, Clone, PartialEq)]
pub struct DropSnapshot {
    pub id: i32,
    pub uuid: Uuid,
    pub position: [f64; 3],
    pub velocity: [f64; 3],
    pub stack: ItemStack,
}

/// Read-only snapshot of a player entity for command/query callers.
#[derive(Debug, Clone)]
pub struct PlayerSnapshot {
    pub entity_id: i32,
    pub uuid: Uuid,
    pub name: String,
    pub game_mode: GameMode,
    pub position: [f64; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
    pub pose: EntityPose,
    pub respawn_point: Option<BlockPos>,
}

/// AOI synchronization updates for non-player tracked world entities.
#[derive(Debug)]
pub enum WorldEntitySync {
    SpawnItemDrop {
        id: i32,
        uuid: Uuid,
        position: [f64; 3],
        velocity: [f64; 3],
        stack: ItemStack,
    },
    PatchItemDrop {
        id: i32,
        stack: ItemStack,
    },
    SpawnMob {
        id: i32,
        uuid: Uuid,
        entity_type: i32,
        tracking_range_chunks: i32,
        position: [f64; 3],
        yaw: f32,
        pitch: f32,
        velocity: [f64; 3],
        health: f32,
    },
    PatchMobMeta {
        id: i32,
        on_fire: bool,
        health: f32,
    },
    Move {
        id: i32,
        position: [f64; 3],
        yaw: f32,
        pitch: f32,
        on_ground: bool,
        velocity: [f64; 3],
    },
    Event {
        entity_id: i32,
        packet: Box<Clientbound>,
    },
    Remove(Vec<i32>),
}

/// Outbound synchronization operations emitted by the ECS Game Engine.
#[derive(Debug)]
pub enum GameOutput {
    // --- Generic protocol packet routing (covers all one-shot and auto-diff packets) ---
    SendPacket {
        uuid: Uuid,
        packet: Box<Clientbound>,
    },
    BroadcastToViewers {
        uuid: Uuid,
        include_self: bool,
        packet: Box<Clientbound>,
    },
    BroadcastToChunk {
        chunk: [i32; 2],
        packet: Box<Clientbound>,
    },
    BroadcastGlobal(Box<Clientbound>),
    BroadcastSystemChat(String),

    // --- Spatial / AOI / transport-control primitives requiring `Players` index state ---
    WorldMutated {
        mutation: WorldMutation,
        /// Optional `(actor, center_chunk, sequence)` delivering `BlockAck` atomically.
        ack: Option<(Uuid, [i32; 2], i32)>,
    },
    BlockCorrected {
        player: Uuid,
        corrections: Vec<(BlockPos, i32)>,
        sequence: i32,
    },
    PlayerPoseUpdated {
        uuid: Uuid,
        pose: EntityPose,
    },
    PlayerGameModeChanged {
        uuid: Uuid,
        mode: GameMode,
    },
    PlayerTeleported {
        uuid: Uuid,
        position: [f64; 3],
        yaw: f32,
        pitch: f32,
    },
    PlayerRespawned {
        uuid: Uuid,
        spawn: [f64; 3],
        game_mode: GameMode,
        health: f32,
        food: i32,
        saturation: f32,
        missing_bed: bool,
        inventory: Box<Inventory>,
    },
    WorldEntity(WorldEntitySync),
    /// Persist a departing player's authoritative state outside the game-loop thread.
    PersistPlayer {
        player: Box<Player>,
        inventory: Box<Inventory>,
    },
    /// Request non-blocking background load of persisted entities for a newly-active chunk.
    LoadChunkEntities {
        chunk: [i32; 2],
    },
    /// Persist (or clear if empty) living mobs unloaded from an inactive chunk.
    PersistChunkEntities {
        chunk: [i32; 2],
        mobs: Vec<crate::world::SavedMob>,
    },
}
