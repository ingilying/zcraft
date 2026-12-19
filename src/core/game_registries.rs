//! Embedded static Minecraft 26.3 registries extracted from Paper (`data/generated/registries.json`).

use std::sync::OnceLock;

use serde::Deserialize;

use super::identifier::Identifier;
use super::registry::Registry;

/// Raw embedded `data/generated/registries.json` extracted from Paper 26.3.
pub const REGISTRIES_JSON: &str = include_str!("../../data/generated/registries.json");

#[derive(Debug, Deserialize)]
struct RawRegistries {
    entity_types: Vec<String>,
    blocks: Vec<String>,
    items: Vec<String>,
    biomes: Vec<String>,
}

/// Frozen static Minecraft 26.3 registries (`entity_type`, `block`, `item`, `biome`).
#[derive(Debug)]
pub struct GameRegistries {
    pub entity_types: Registry<()>,
    pub blocks: Registry<()>,
    pub items: Registry<()>,
    pub biomes: Registry<()>,
    player_entity_type_id: u32,
    item_entity_type_id: u32,
}

impl GameRegistries {
    /// Returns the process-wide frozen `GameRegistries` instance.
    pub fn global() -> &'static Self {
        static INSTANCE: OnceLock<GameRegistries> = OnceLock::new();
        INSTANCE.get_or_init(Self::load_embedded)
    }

    fn load_embedded() -> Self {
        let raw: RawRegistries =
            serde_json::from_str(REGISTRIES_JSON).expect("embedded registries.json must be valid");

        let entity_types = build_registry("minecraft:entity_type", &raw.entity_types);
        let blocks = build_registry("minecraft:block", &raw.blocks);
        let items = build_registry("minecraft:item", &raw.items);
        let biomes = build_registry("minecraft:worldgen/biome", &raw.biomes);

        let player_entity_type_id = entity_types
            .id_of(&Identifier::parse("minecraft:player").unwrap())
            .expect("minecraft:player must exist in entity_types");
        let item_entity_type_id = entity_types
            .id_of(&Identifier::parse("minecraft:item").unwrap())
            .expect("minecraft:item must exist in entity_types");

        Self {
            entity_types,
            blocks,
            items,
            biomes,
            player_entity_type_id,
            item_entity_type_id,
        }
    }

    /// Exact MC 26.3 `minecraft:player` entity type registry ID.
    pub fn player_entity_type_id(&self) -> u32 {
        self.player_entity_type_id
    }

    /// Exact MC 26.3 `minecraft:item` entity type registry ID.
    pub fn item_entity_type_id(&self) -> u32 {
        self.item_entity_type_id
    }

    pub fn block_id(&self, name: &str) -> Option<u32> {
        let ident = Identifier::parse(name).ok()?;
        self.blocks.id_of(&ident)
    }

    pub fn block_name(&self, id: u32) -> Option<String> {
        self.blocks.get_key_by_id(id).map(ToString::to_string)
    }

    pub fn item_id(&self, name: &str) -> Option<u32> {
        let ident = Identifier::parse(name).ok()?;
        self.items.id_of(&ident)
    }

    pub fn biome_id(&self, name: &str) -> Option<u32> {
        let ident = Identifier::parse(name).ok()?;
        self.biomes.id_of(&ident)
    }

    pub fn biome_name(&self, id: u32) -> Option<String> {
        self.biomes.get_key_by_id(id).map(ToString::to_string)
    }
}

fn build_registry(name: &str, keys: &[String]) -> Registry<()> {
    let mut reg = Registry::new(Identifier::parse(name).expect("valid registry name"));
    for key in keys {
        let ident = Identifier::parse(key).expect("valid vanilla identifier");
        reg.register(ident, ())
            .expect("unique vanilla registry key");
    }
    reg.freeze();
    reg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_all_mc_26_3_registries() {
        let regs = GameRegistries::global();
        assert_eq!(regs.entity_types.len(), 161);
        assert_eq!(regs.player_entity_type_id(), 159);
        assert_eq!(regs.item_entity_type_id(), 72);

        assert_eq!(regs.blocks.len(), 1286);
        assert_eq!(regs.block_id("minecraft:air"), Some(0));
        assert_eq!(regs.block_id("minecraft:stone"), Some(1));
        assert!(regs.block_id("minecraft:grass_block").is_some());
        assert!(regs.block_id("minecraft:diamond_ore").is_some());

        assert_eq!(regs.items.len(), 1658);
        assert_eq!(regs.item_id("minecraft:air"), Some(0));
        assert!(regs.item_id("minecraft:diamond_pickaxe").is_some());

        assert_eq!(regs.biomes.len(), 67);
        assert_eq!(regs.biome_id("minecraft:plains"), Some(0));
        assert!(regs.biome_id("minecraft:cherry_grove").is_some());
    }
}
