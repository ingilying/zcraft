//! Native Rust plugin and event API (counterpart to `paper-api`).

pub mod bus;
pub mod events;

pub use bus::{Cancellable, Event, EventBus, EventPriority};
pub use events::{
    BlockBreakEvent, BlockPlaceEvent, EntityPickupItemEvent, PlayerChatEvent,
    PlayerCommandPreprocessEvent, PlayerDropItemEvent, PlayerJoinEvent, PlayerMoveEvent,
    PlayerQuitEvent,
};
