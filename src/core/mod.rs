//! Core types, constants, coordinates, identifiers, bitsets, and registries.
//!
//! Mirrors `net.minecraft.SharedConstants`, `net.minecraft.core`, and `net.minecraft.resources`.

pub mod block_states;
pub mod game_registries;
pub mod gameplay_tables;
pub mod identifier;
pub mod math;
pub mod registry;
pub mod tags;

use serde::{Deserialize, Serialize};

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
pub use tags::TagRegistry;

/// `u64` LSB-first bit vector matching `java.util.BitSet` wire representation.
pub type BitSet = BitVec<u64, Lsb0>;

/// Signed player profile property (e.g., `"textures"` skin/cape payload).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileProperty {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub signature: Option<String>,
}

/// Vanilla mob spawn categories and their per-289-chunk global caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MobCategory {
    Monster,
    Creature,
    Ambient,
    WaterCreature,
    UndergroundWaterCreature,
}

impl MobCategory {
    pub const fn base_cap(self) -> usize {
        match self {
            Self::Monster => 70,
            Self::Creature => 10,
            Self::Ambient => 15,
            Self::WaterCreature => 5,
            Self::UndergroundWaterCreature => 5,
        }
    }

    pub fn from_json_key(key: &str) -> Option<Self> {
        match key {
            "monster" => Some(Self::Monster),
            "creature" => Some(Self::Creature),
            "ambient" => Some(Self::Ambient),
            "water_creature" => Some(Self::WaterCreature),
            "underground_water_creature" => Some(Self::UndergroundWaterCreature),
            _ => None,
        }
    }

    /// Global cap for `eligible_chunks` active spawning chunks (`floor(base * chunks / 289)`).
    pub const fn cap_for_chunks(self, eligible_chunks: usize) -> usize {
        (self.base_cap() * eligible_chunks) / 289
    }
}

/// Target Minecraft version derived from Paper's `gradle.properties`.
pub const MC_VERSION: &str = "26.3";

/// Release network protocol version (`SharedConstants.RELEASE_NETWORK_PROTOCOL_VERSION`).
pub const PROTOCOL_VERSION: i32 = 777;

/// World save format data version (`SharedConstants.WORLD_VERSION`).
pub const WORLD_VERSION: i32 = 5023;

/// Default server tick rate (ticks per second).
pub const TICKS_PER_SECOND: u32 = 20;
