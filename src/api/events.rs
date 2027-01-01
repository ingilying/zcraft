//! Core gameplay and player events mirroring Paper / Bukkit events.

use uuid::Uuid;

use crate::core::{BlockPos, Vec3};
use crate::entity::{EntityId, ItemStack};

use super::bus::{Cancellable, Event};

/// Fired when a player joins the `Play` state.
#[derive(Debug, Clone)]
pub struct PlayerJoinEvent {
    pub entity_id: EntityId,
    pub uuid: Uuid,
    pub name: String,
    /// Optional system chat message broadcast to all online players when `Some`.
    pub join_message: Option<String>,
}

impl Event for PlayerJoinEvent {}

/// Fired when a player leaves the `Play` state.
#[derive(Debug, Clone)]
pub struct PlayerQuitEvent {
    pub entity_id: EntityId,
    pub uuid: Uuid,
    pub name: String,
    /// Optional system chat message broadcast to remaining players when `Some`.
    pub quit_message: Option<String>,
}

impl Event for PlayerQuitEvent {}

/// Fired when a player sends a chat message. Listeners may rewrite `message` / `format` or cancel.
#[derive(Debug, Clone)]
pub struct PlayerChatEvent {
    pub entity_id: EntityId,
    pub player_name: String,
    pub message: String,
    pub cancelled: bool,
}

impl Event for PlayerChatEvent {
    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

impl Cancellable for PlayerChatEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
    fn set_cancelled(&mut self, cancelled: bool) {
        self.cancelled = cancelled;
    }
}

/// Fired when a player moves to a new position. Cancelling teleports the player back to `from`.
#[derive(Debug, Clone)]
pub struct PlayerMoveEvent {
    pub entity_id: EntityId,
    pub from: Vec3,
    pub to: Vec3,
    pub cancelled: bool,
}

impl Event for PlayerMoveEvent {
    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

impl Cancellable for PlayerMoveEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
    fn set_cancelled(&mut self, cancelled: bool) {
        self.cancelled = cancelled;
    }
}

/// Fired before a player breaks a block. Cancelling prevents modification and rolls back the client.
#[derive(Debug, Clone)]
pub struct BlockBreakEvent {
    pub entity_id: EntityId,
    pub pos: BlockPos,
    pub previous_block: u32,
    pub cancelled: bool,
}

impl Event for BlockBreakEvent {
    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

impl Cancellable for BlockBreakEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
    fn set_cancelled(&mut self, cancelled: bool) {
        self.cancelled = cancelled;
    }
}

/// Fired before a player places a block. Listeners may alter `block_state_id` or cancel placement.
#[derive(Debug, Clone)]
pub struct BlockPlaceEvent {
    pub entity_id: EntityId,
    pub pos: BlockPos,
    pub block_state_id: u32,
    pub previous_block: u32,
    pub cancelled: bool,
}

impl Event for BlockPlaceEvent {
    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

impl Cancellable for BlockPlaceEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
    fn set_cancelled(&mut self, cancelled: bool) {
        self.cancelled = cancelled;
    }
}

/// Fired before a player command is executed. Listeners may rewrite `command` or cancel execution.
#[derive(Debug, Clone)]
pub struct PlayerCommandPreprocessEvent {
    pub entity_id: EntityId,
    pub command: String,
    pub cancelled: bool,
}

impl Event for PlayerCommandPreprocessEvent {
    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

impl Cancellable for PlayerCommandPreprocessEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
    fn set_cancelled(&mut self, cancelled: bool) {
        self.cancelled = cancelled;
    }
}

/// Fired before a player drops an item into the world.
#[derive(Debug, Clone)]
pub struct PlayerDropItemEvent {
    pub entity_id: EntityId,
    pub stack: ItemStack,
    pub cancelled: bool,
}

impl Event for PlayerDropItemEvent {
    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

impl Cancellable for PlayerDropItemEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
    fn set_cancelled(&mut self, cancelled: bool) {
        self.cancelled = cancelled;
    }
}

/// Fired before a player picks up a dropped `ItemEntity`.
#[derive(Debug, Clone)]
pub struct EntityPickupItemEvent {
    pub collector_id: EntityId,
    pub item_entity_id: EntityId,
    pub stack: ItemStack,
    pub cancelled: bool,
}

impl Event for EntityPickupItemEvent {
    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

impl Cancellable for EntityPickupItemEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
    fn set_cancelled(&mut self, cancelled: bool) {
        self.cancelled = cancelled;
    }
}

/// High-level damage source classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DamageKind {
    Fall,
    Melee,
    Generic,
    Starve,
    Drown,
    DryOut,
    Lava,
    InFire,
    OnFire,
    OutOfWorld,
    InWall,
    Cactus,
    SweetBerryBush,
    HotFloor,
    Freeze,
    FlyIntoWall,
    Explosion,
    LightningBolt,
    Cramming,
    Arrow,
    Trident,
    WindCharge,
    Magic,
}

/// Fired before damage is applied to a living entity. Listeners may alter `amount` or cancel.
#[derive(Debug, Clone)]
pub struct EntityDamageEvent {
    pub victim_id: EntityId,
    pub attacker_id: Option<EntityId>,
    pub kind: DamageKind,
    pub amount: f32,
    pub cancelled: bool,
}

impl Event for EntityDamageEvent {
    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

impl Cancellable for EntityDamageEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
    fn set_cancelled(&mut self, cancelled: bool) {
        self.cancelled = cancelled;
    }
}

/// Fired when a player's health reaches `0.0`.
#[derive(Debug, Clone)]
pub struct PlayerDeathEvent {
    pub entity_id: EntityId,
    pub player_name: String,
    pub killer_id: Option<EntityId>,
    pub death_message: Option<String>,
}

impl Event for PlayerDeathEvent {}

/// Fired when a dead player requests respawn. Listeners may override `respawn_pos`.
#[derive(Debug, Clone)]
pub struct PlayerRespawnEvent {
    pub entity_id: EntityId,
    pub respawn_pos: Vec3,
}

impl Event for PlayerRespawnEvent {}

/// Fired when a player opens an inventory/menu.
#[derive(Debug, Clone)]
pub struct InventoryOpenEvent {
    pub entity_id: EntityId,
    pub container_id: i32,
    pub cancelled: bool,
}

impl Event for InventoryOpenEvent {
    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

impl Cancellable for InventoryOpenEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
    fn set_cancelled(&mut self, cancelled: bool) {
        self.cancelled = cancelled;
    }
}

/// Fired when a player closes an inventory/menu.
#[derive(Debug, Clone)]
pub struct InventoryCloseEvent {
    pub entity_id: EntityId,
    pub container_id: i32,
}

impl Event for InventoryCloseEvent {}

/// Fired after a crafting recipe result is taken.
#[derive(Debug, Clone)]
pub struct CraftItemEvent {
    pub entity_id: EntityId,
    pub result: ItemStack,
    pub cancelled: bool,
}

impl Event for CraftItemEvent {
    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

impl Cancellable for CraftItemEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
    fn set_cancelled(&mut self, cancelled: bool) {
        self.cancelled = cancelled;
    }
}
