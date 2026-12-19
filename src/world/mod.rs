//! Chunks, paletted containers, heightmaps, lighting, Anvil storage, scheduled ticks,
//! block entities, and async chunk management (`net.minecraft.world.level`).

pub mod anvil;
pub mod block_entity;
pub mod chunk;
pub mod error;
pub mod generator;
pub mod level_data;
pub mod light;
pub mod manager;
pub mod palette;
pub mod redstone;
pub mod region;
pub mod ticks;

pub use anvil::{AnvilIdMapper, RegionStorage, RegistryAnvilMapper, chunk_from_nbt, chunk_to_nbt};
pub use block_entity::BlockEntity;
pub use chunk::{Chunk, ChunkSection, HeightmapType, OVERWORLD_MIN_Y, OVERWORLD_SECTIONS};
pub use error::{Result, WorldError};
pub use generator::{ChunkGenerator, SuperflatGenerator, VoidGenerator};
pub use level_data::LevelData;
pub use light::{ChunkLightData, DATA_LAYER_BYTES, DataLayer};
pub use manager::{ChunkHandle, ChunkManager, chunk_view_diff};
pub use palette::{PackedLongArray, PaletteConfig, PalettedContainer};
pub use redstone::{
    LAVA_TICK_DELAY, MAX_REDSTONE_POWER, SimulationBlocks, WATER_TICK_DELAY, compute_fluid_spread,
    evaluate_redstone_power,
};
pub use region::{RegionCompression, RegionFile};
pub use ticks::{LevelTicks, ScheduledTick, TickKind, TickPriority};
