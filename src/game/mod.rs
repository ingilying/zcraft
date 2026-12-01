//! Authoritative `bevy_ecs` game simulation and data-driven Minecraft 26.3
//! gameplay rules, isolated from network IO, sockets, and protocol framing.
pub mod components;
mod engine;
pub mod events;
pub mod io;
mod level;
pub mod resources;
pub mod rules;
pub mod runtime;
mod systems;
#[cfg(test)]
mod tests;

pub use engine::GameEngine;
pub use io::{
    ContainerKind, DropSnapshot, GameInput, GameOutput, OpenContainer, PlayerSnapshot,
    WorldEntitySync,
};
pub use level::{ContainerScreen, ServerLevel};
pub use rules::*;
