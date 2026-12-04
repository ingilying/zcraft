//! Inbound `GameInput` domain actions and internal cross-system `bevy_ecs` messages.
use crate::{
    config::GameMode,
    game::{DamageCause, Inventory, InventoryClick, Item, ItemStack, MobKind, Player},
    world::{BlockPos, TimeSnapshot, WeatherEvent},
};
use bevy_ecs::prelude::{Entity, Message, Messages, World};
use std::{collections::HashSet, io, sync::mpsc::SyncSender};
use uuid::Uuid;

/// Inbound actions sent from Network IO or server commands into the ECS Game Engine.
/// Processed in strict FIFO arrival order inside `GamePhase::GameplayInputs`.
#[derive(Debug)]
pub enum GameInput {
    PlayerJoin {
        player: Box<Player>,
        inventory: Box<Inventory>,
    },
    PlayerLeave {
        uuid: Uuid,
        persist: bool,
        snapshot: Option<SyncSender<(Box<Player>, Box<Inventory>)>>,
    },
    PlayerChunkTracked {
        uuid: Uuid,
        chunk: [i32; 2],
    },
    PlayerChunksUntracked {
        uuid: Uuid,
        chunks: HashSet<[i32; 2]>,
    },
    PlayerTeleportConfirmed {
        uuid: Uuid,
    },
    ControlTeleport {
        uuid: Uuid,
        position: [f64; 3],
        yaw: Option<f32>,
        pitch: Option<f32>,
    },
    ControlGive {
        uuid: Uuid,
        item: Item,
        count: u32,
    },
    ControlSetGameMode {
        uuid: Uuid,
        mode: GameMode,
    },
    ControlSetBlock {
        pos: BlockPos,
        state: i32,
        reply: Option<SyncSender<bool>>,
    },
    ControlFillBlocks {
        from: BlockPos,
        to: BlockPos,
        state: i32,
        reply: Option<SyncSender<io::Result<usize>>>,
    },
    ControlSetDayTime {
        day_time: i64,
        reply: Option<SyncSender<TimeSnapshot>>,
    },
    ControlSetWeather {
        raining: bool,
        thundering: bool,
        duration: u32,
        reply: Option<SyncSender<Vec<WeatherEvent>>>,
    },
    PlayerMove {
        uuid: Uuid,
        position: Option<[f64; 3]>,
        rotation: Option<[f32; 2]>,
        on_ground: bool,
    },
    PlayerEntityAction {
        uuid: Uuid,
        action: i32,
    },
    PlayerArmAnimation {
        uuid: Uuid,
        hand: i32,
    },
    PlayerRespawn {
        uuid: Uuid,
    },
    PlayerDig {
        uuid: Uuid,
        action: i32,
        pos: BlockPos,
        face: u8,
        sequence: i32,
    },
    PlayerPlace {
        uuid: Uuid,
        pos: BlockPos,
        face: i32,
        hand: i32,
        hit: [f32; 3],
        sequence: i32,
    },
    PlayerUseItem {
        uuid: Uuid,
        hand: i32,
        sequence: i32,
    },
    PlayerSelectSlot {
        uuid: Uuid,
        slot: u8,
    },
    PlayerCreativeSlot {
        uuid: Uuid,
        slot: i16,
        /// `Some(stack_or_none)` if supported by the game registry, `None` if unsupported.
        item: Option<Option<ItemStack>>,
    },
    PlayerInventoryClick {
        uuid: Uuid,
        window: u8,
        state_id: i32,
        click: InventoryClick,
    },
    PlayerCloseWindow {
        uuid: Uuid,
        window_id: u8,
    },
    PlayerAttack {
        uuid: Uuid,
        target_entity_id: i32,
    },
    PlayerInteractEntity {
        uuid: Uuid,
        target_entity_id: i32,
        hand: i32,
        location: [f64; 3],
        sneaking: bool,
    },
    ControlAddXp {
        uuid: Uuid,
        points: i32,
    },
    ControlSummonMob {
        kind: MobKind,
        position: [f64; 3],
        yaw: f32,
        reply: Option<SyncSender<Option<i32>>>,
    },
    /// Asynchronously loaded living mobs for a newly-active chunk from `entities/r.<rx>.<rz>.mca`.
    ChunkEntitiesLoaded {
        chunk: [i32; 2],
        mobs: Vec<crate::world::SavedMob>,
    },
}

/// Unified damage message routed through `process_damage_system` (invulnerability,
/// armor mitigation & durability, knockback, hurt events/sounds, and death).
#[derive(Message, Debug, Clone)]
pub struct DamageMsg {
    pub target: Entity,
    pub amount: f32,
    pub cause: DamageCause,
}

/// Request to spawn a dropped item entity in the ECS world.
/// If `velocity` is `None`, vanilla random horizontal scatter is applied.
#[derive(Message, Debug, Clone, Copy)]
pub struct SpawnDropMsg {
    pub position: [f64; 3],
    pub velocity: Option<[f64; 3]>,
    pub stack: ItemStack,
    pub pickup_delay: u16,
}

impl SpawnDropMsg {
    pub fn scatter(position: [f64; 3], stack: ItemStack, pickup_delay: u16) -> Self {
        Self {
            position,
            velocity: None,
            stack,
            pickup_delay,
        }
    }

    pub fn with_velocity(
        position: [f64; 3],
        velocity: [f64; 3],
        stack: ItemStack,
        pickup_delay: u16,
    ) -> Self {
        Self {
            position,
            velocity: Some(velocity),
            stack,
            pickup_delay,
        }
    }
}

/// Register internal cross-system message buffers on `World`.
pub(crate) fn init_messages(ecs: &mut World) {
    ecs.init_resource::<Messages<SpawnDropMsg>>();
    ecs.init_resource::<Messages<DamageMsg>>();
}

/// Advance double-buffered message queues so consumed messages are reclaimed.
pub(crate) fn update_messages(ecs: &mut World) {
    ecs.resource_mut::<Messages<SpawnDropMsg>>().update();
    ecs.resource_mut::<Messages<DamageMsg>>().update();
}
