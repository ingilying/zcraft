//! Native Rust plugin and event API (counterpart to `paper-api`).

pub mod bus;
pub mod events;

pub use bus::{Cancellable, Event, EventBus, EventPriority};
pub use events::{
    BlockBreakEvent, BlockPlaceEvent, CraftItemEvent, DamageKind, EntityDamageEvent,
    EntityPickupItemEvent, InventoryCloseEvent, InventoryOpenEvent, PlayerChatEvent,
    PlayerCommandPreprocessEvent, PlayerDeathEvent, PlayerDropItemEvent, PlayerJoinEvent,
    PlayerMoveEvent, PlayerQuitEvent, PlayerRespawnEvent,
};
