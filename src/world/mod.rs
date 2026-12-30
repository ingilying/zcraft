//! Chunks, paletted containers, heightmaps, lighting, Anvil storage, scheduled ticks,
//! block entities, and async chunk management (`net.minecraft.world.level`).

pub mod anti_xray;
pub mod anvil;
pub mod aquifer;
pub mod block_collision;
pub mod block_entity;
pub mod block_transformer;
pub mod carver;
pub mod chunk;
pub mod climate;
pub mod damage_type;
pub mod density;
pub mod dimension;
pub mod end_portal;
pub mod error;
pub mod generator;
pub mod jigsaw;
pub mod level_data;
pub mod light;
pub mod loot_table;
pub mod manager;
pub mod material_rule;
pub mod mineshaft;
pub mod nether_end_gen;
pub mod nether_fortress;
pub mod nether_vegetation;
pub mod noise;
pub mod ore_feature;
pub mod overworld_decor;
pub mod overworld_features;
pub mod overworld_gen;
pub(crate) mod overworld_tree;
pub mod palette;
pub mod path_type;
pub mod placement;
pub mod recipe;
pub mod redstone;
pub mod region;
pub mod spawner;
mod stronghold;
pub mod structure;
pub mod tick_cache;
pub mod ticket;
pub mod ticks;
pub mod vanilla_registries;
pub mod worldgen_data;

pub use crate::core::tags;
pub use block_collision::BlockCollisionTable;
pub use path_type::BlockPathTypeTable;

pub use crate::core::TagRegistry;
pub use anti_xray::{AntiXrayConfig, AntiXrayEngine, AntiXrayMode};
pub use anvil::{AnvilIdMapper, RegionStorage, RegistryAnvilMapper, chunk_from_nbt, chunk_to_nbt};
pub use aquifer::AquiferConfig;
pub use block_entity::BlockEntity;
pub use block_transformer::BlockTransformerPack;
pub use chunk::{Chunk, ChunkSection, HeightmapType, OVERWORLD_MIN_Y, OVERWORLD_SECTIONS};
pub use climate::{ClimatePoint, ClimateRTree};
pub use damage_type::{DamageTypeDef, DamageTypeRegistry};
pub use density::{BeardifierBox, ChunkDensityContext, DensityArena, DensityDataPack, NodeId};
pub use dimension::{
    DIM_OVERWORLD, DIM_THE_END, DIM_THE_NETHER, DimensionNoiseSettings, DimensionTypeDef,
    DimensionTypeRegistry, VANILLA_DIMENSIONS, dimension_region_dir, normalize_dimension_id,
};
pub use error::{Result, WorldError};
pub use generator::{ChunkGenerator, SuperflatGenerator, VoidGenerator};
pub use jigsaw::{BoundingBox, JigsawPack, PlacedPiece, StructureStart, assemble_jigsaw_structure};
pub use level_data::LevelData;
pub use light::{
    BlockAccess, BlockLightTable, ChunkBlockView, ChunkLightData, DATA_LAYER_BYTES, DataLayer,
    LightWorld,
};
pub use loot_table::{
    LootCondition, LootContext, LootEntry, LootPool, LootTable, LootTableRegistry,
};
pub use manager::{ChunkHandle, ChunkManager, chunk_view_diff};
pub use material_rule::{CompiledMaterialRules, MaterialRuleDataPack, SurfaceContext};
pub use nether_end_gen::{EndChunkGenerator, NetherChunkGenerator};
pub use noise::{ImprovedNoise, OctaveNoise, Xoroshiro128PlusPlus};
pub use overworld_gen::{NoiseChunkGenerator, OVERWORLD_SEA_LEVEL};
pub use palette::{PackedLongArray, PaletteConfig, PalettedContainer};
pub use recipe::{
    BannerDuplicateRecipe, BrewingRecipe, DecoratedPotRecipe, DyeRecipe, ImbueRecipe, Ingredient,
    RecipeRegistry, ShapedRecipe, ShapelessRecipe, SmeltingRecipe, SmithingTransformRecipe,
    SmithingTrimRecipe, SpecialRecipe, SpecialRecipeKind, StonecuttingRecipe, TransmuteRecipe,
};
pub use redstone::{
    LAVA_TICK_DELAY, MAX_REDSTONE_POWER, SimulationBlocks, WATER_TICK_DELAY, compute_fluid_spread,
    evaluate_redstone_power,
};
pub use region::{RegionCompression, RegionFile};
pub use spawner::{
    BiomeSpawnTable, DespawnDecision, MobCategory, SpawnEntry, can_creature_spawn,
    can_monster_spawn, effective_sky_light, evaluate_despawn_sphere, is_slime_chunk,
    slime_chunk_seed,
};
pub use structure::{
    StructureBlock, StructureChest, StructureRegistry, StructureRotation, StructureRule,
    StructureTemplate,
};
pub use tick_cache::TickChunkCache;
pub use ticket::{ChunkLoadLevel, ChunkTicket, TicketKind, TicketManager};
pub use ticks::{
    ChunkTicks, LevelTicks, MAX_SCHEDULED_TICKS_PER_TICK, ScheduledTick, TickKind, TickPriority,
};
pub use vanilla_registries::{
    BannerPattern, DecoratedPotPattern, EnchantmentDef, Instrument, JukeboxSong, PaintingVariant,
    TrimMaterial, TrimPattern, VanillaRegistries,
};
pub use worldgen_data::{BiomeRule, NoiseParams, OreRule, OverworldDataPack, TreeRule};

/// Runtime-loaded gameplay data bundle (tags, crafting/smelting recipes, loot tables, damage types)
/// parsed from Mojang's official `data/minecraft/` directory.
#[derive(Debug, Clone, Default)]
pub struct GameplayDataPack {
    pub tags: TagRegistry,
    pub recipes: RecipeRegistry,
    pub loot_tables: LootTableRegistry,
    pub damage_types: DamageTypeRegistry,
    pub block_transformers: BlockTransformerPack,
    pub vanilla_registries: VanillaRegistries,
}

impl GameplayDataPack {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Builds every gameplay table from the compile-time generated vanilla assets.
    pub fn embedded() -> Self {
        let tags = TagRegistry::embedded();
        Self {
            recipes: RecipeRegistry::embedded(),
            loot_tables: LootTableRegistry::embedded(),
            damage_types: DamageTypeRegistry::embedded(),
            block_transformers: BlockTransformerPack::embedded(),
            vanilla_registries: VanillaRegistries::embedded(),
            tags,
        }
    }

    pub fn load_from_datapack(data_dir: impl AsRef<std::path::Path>) -> Self {
        let data_dir = data_dir.as_ref();
        let tags = TagRegistry::load_from_datapack(data_dir);
        let recipes = RecipeRegistry::load_from_datapack(data_dir);
        let loot_tables = LootTableRegistry::load_all_from_datapack(data_dir);
        let damage_types = DamageTypeRegistry::load_from_datapack(data_dir, &tags);
        let block_transformers = BlockTransformerPack::load_from_datapack(data_dir);
        let vanilla_registries = VanillaRegistries::load_from_datapack(data_dir);
        Self {
            tags,
            recipes,
            loot_tables,
            damage_types,
            block_transformers,
            vanilla_registries,
        }
    }
}
