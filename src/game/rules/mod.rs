//! Data-driven Java 26.3 gameplay core. Protocol IDs live at the edge;
//! generated definitions and shared behaviors replace per-item handler branches.
mod behavior;
pub mod combat;
pub mod containers;
mod data;
mod inventory;
mod items;
mod loot;
pub mod mobs;
mod placement;
mod player;
mod recipes;

pub use behavior::{BlockBehavior, InteractionResult, ItemBehavior, block_behavior, item_behavior};
pub use combat::{
    ArmorSlot, ArmorStats, DamageCause, WeaponStats, armor_durability_damage, armor_stats,
    attack_strength_scale, damage_after_armor, knockback_velocity, scale_attack_damage,
    weapon_stats,
};
pub use data::{
    BlockDefinition, BlockStateDefinition, FoodProperties, GameRegistry, ItemComponents,
    ItemDefinition, ToolRule, block_by_name, block_by_state, blocks, item_by_id, item_by_name,
    items, registry,
};
pub use inventory::{ClickOutcome, ClickResult, Inventory, InventoryClick, SLOT_COUNT};
pub use items::{Hand, Item, ItemStack};
pub use loot::{block_drops, block_drops_with_rng, entity_drops, entity_drops_with_rng};
pub use mobs::{MobCategory, MobKind, MobStats};
pub use placement::{
    PlacementContext, PlacementResult, is_solid_support, paired_block_pos, required_support_offset,
    resolve_placement, resolve_stairs_shape,
};
pub use player::{
    CREATIVE_BLOCK_REACH, HURT_INVULNERABILITY_TICKS, PLAYER_EYE_HEIGHT, PLAYER_HALF_WIDTH,
    PLAYER_HEIGHT, Player, SURVIVAL_BLOCK_REACH,
};
pub use recipes::{container_remainder, fuel_burn_ticks, match_crafting, match_smelting};

/// Data-driven food component from `assets/protocol/777/game_data.json`.
pub fn food_properties(item: Item) -> Option<FoodProperties> {
    item.definition().components.food
}

pub const AIR_STATE: i32 = 0;
pub const STONE_STATE: i32 = 1;
pub const GRASS_BLOCK_STATE: i32 = 9;
pub const DIRT_STATE: i32 = 10;
pub const BEDROCK_STATE: i32 = 88;
pub const GLASS_STATE: i32 = 661;
