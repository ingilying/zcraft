//! Core types, constants, coordinates, identifiers, bitsets, and registries.
//!
//! Mirrors `net.minecraft.SharedConstants`, `net.minecraft.core`, and `net.minecraft.resources`.

pub mod block_states;
pub mod game_registries;
pub mod gameplay_tables;
pub mod identifier;
pub mod math;
pub mod registry;

pub use bitvec::order::Lsb0;
pub use bitvec::vec::BitVec;
pub use block_states::BlockStateTable;
pub use game_registries::{
    GameRegistries, RegistryTagEntry, RuntimeSynchronizedData, SynchronizedRegistry,
    SynchronizedRegistryTags,
};
pub use gameplay_tables::{GameplayTables, ItemProps, ToolRule};
pub use identifier::{Identifier, IdentifierError};
pub use math::{Aabb, Axis, BlockPos, ChunkPos, Direction, SectionPos, Vec3};
pub use registry::{Registry, RegistryError};

/// `u64` LSB-first bit vector matching `java.util.BitSet` wire representation.
pub type BitSet = BitVec<u64, Lsb0>;

/// Target Minecraft version derived from Paper's `gradle.properties`.
pub const MC_VERSION: &str = "26.3";

/// Release network protocol version (`SharedConstants.RELEASE_NETWORK_PROTOCOL_VERSION`).
pub const PROTOCOL_VERSION: i32 = 777;

/// World save format data version (`SharedConstants.WORLD_VERSION`).
pub const WORLD_VERSION: i32 = 5023;

/// Default server tick rate (ticks per second).
pub const TICKS_PER_SECOND: u32 = 20;
