//! Generated Java 26.3 gameplay metadata and indexed runtime queries.
use serde::Deserialize;
use std::{collections::HashMap, sync::LazyLock};

#[derive(Debug, Deserialize)]
struct RawGameData {
    format: u32,
    minecraft: String,
    protocol: i32,
    server_sha1: String,
    blocks: Vec<BlockDefinition>,
    states: Vec<BlockStateDefinition>,
    block_tags: HashMap<String, Vec<usize>>,
    items: Vec<ItemDefinition>,
    #[serde(default)]
    fuels: HashMap<String, u16>,
    #[serde(default)]
    craft_remainders: HashMap<String, String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct BlockDefinition {
    pub name: String,
    pub default_state: i32,
    pub first_state: usize,
    pub state_count: usize,
    pub properties: HashMap<String, Vec<String>>,
    pub item: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct BlockStateDefinition {
    pub id: i32,
    pub properties: HashMap<String, String>,
    pub hardness: f32,
    pub correct_tool: bool,
    pub air: bool,
    pub liquid: bool,
    pub occludes: bool,
    pub replaceable: bool,
    pub collision: bool,
    /// True when vanilla propagates skylight through this state.
    pub skylight: bool,
    /// Vanilla block-light emission level (0..=15).
    pub light_emission: u8,
    /// Vanilla light attenuation / opacity level (0..=15).
    pub light_block: u8,
}
#[derive(Debug, Clone, Deserialize)]
pub struct ToolRule {
    pub blocks: Vec<String>,
    pub speed: Option<f32>,
    pub correct_for_drops: Option<bool>,
}
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct FoodProperties {
    pub nutrition: i32,
    pub saturation: f32,
    pub always_edible: bool,
    pub eat_ticks: u16,
}

/// Data-driven `minecraft:equippable` + armor attribute modifiers from official 26.3 item components.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct EquippableProperties {
    pub slot: String,
    pub defense: f32,
    pub toughness: f32,
    pub knockback_resistance: f32,
    pub equip_sound: String,
    pub swappable: bool,
    pub damage_on_hurt: bool,
}

/// Data-driven `minecraft:weapon` + mainhand combat attribute modifiers from official 26.3 item components.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct WeaponProperties {
    pub attack_damage: f32,
    pub attack_speed: f32,
    pub durability_cost: u32,
    #[serde(default)]
    pub disable_blocking_ticks: u16,
}

/// Vanilla 26.3 default item data components (`DataComponentMap`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ItemComponents {
    #[serde(default)]
    pub food: Option<FoodProperties>,
    #[serde(default)]
    pub equippable: Option<EquippableProperties>,
    #[serde(default)]
    pub weapon: Option<WeaponProperties>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ItemDefinition {
    pub name: String,
    pub id: i32,
    pub max_stack: u8,
    pub max_damage: u32,
    pub tool_rules: Vec<ToolRule>,
    pub block: Option<usize>,
    #[serde(default)]
    pub components: ItemComponents,
}

pub struct GameRegistry {
    raw: RawGameData,
    block_names: HashMap<String, usize>,
    item_names: HashMap<String, usize>,
    item_ids: Vec<Option<usize>>,
    state_ids: Vec<Option<(usize, usize)>>,
    fuels: HashMap<i32, u16>,
    craft_remainders: HashMap<i32, i32>,
}
impl GameRegistry {
    fn load() -> Self {
        const COMPRESSED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/game_data.json.zlib"));
        let mut decoder = flate2::read::ZlibDecoder::new(COMPRESSED);
        let mut json = Vec::new();
        std::io::Read::read_to_end(&mut decoder, &mut json)
            .expect("compressed game data must be valid");
        let raw: RawGameData =
            serde_json::from_slice(&json).expect("generated game data must be valid");
        assert_eq!(
            (raw.format, raw.minecraft.as_str(), raw.protocol),
            (1, "26.3", 777)
        );
        assert_eq!(raw.server_sha1, "33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c");
        let block_names = raw
            .blocks
            .iter()
            .enumerate()
            .map(|(i, v)| (v.name.clone(), i))
            .collect();
        let item_names: HashMap<String, usize> = raw
            .items
            .iter()
            .enumerate()
            .map(|(i, v)| (v.name.clone(), i))
            .collect();
        let mut item_ids =
            vec![None; raw.items.iter().map(|v| v.id).max().unwrap_or(0) as usize + 1];
        for (index, item) in raw.items.iter().enumerate() {
            item_ids[item.id as usize] = Some(index)
        }
        let mut state_ids =
            vec![None; raw.states.iter().map(|v| v.id).max().unwrap_or(0) as usize + 1];
        for (block_index, block) in raw.blocks.iter().enumerate() {
            let states = &raw.states[block.first_state..block.first_state + block.state_count];
            for (offset, state) in states.iter().enumerate() {
                state_ids[state.id as usize] = Some((block_index, offset));
            }
        }
        assert!(item_ids.iter().all(Option::is_some));
        assert!(state_ids.iter().all(Option::is_some));
        let fuels = raw
            .fuels
            .iter()
            .filter_map(|(name, &ticks)| {
                item_names.get(name).map(|&idx| (raw.items[idx].id, ticks))
            })
            .collect();
        let craft_remainders = raw
            .craft_remainders
            .iter()
            .filter_map(|(name, rem_name)| {
                let src = raw.items[*item_names.get(name)?].id;
                let dst = raw.items[*item_names.get(rem_name)?].id;
                Some((src, dst))
            })
            .collect();
        Self {
            raw,
            block_names,
            item_names,
            item_ids,
            state_ids,
            fuels,
            craft_remainders,
        }
    }
    pub fn fuel_ticks(&self, item: super::Item) -> Option<u16> {
        self.fuels.get(&item.wire_id()).copied()
    }
    pub fn craft_remainder(&self, item: super::Item) -> Option<super::Item> {
        let rem_id = *self.craft_remainders.get(&item.wire_id())?;
        super::Item::from_wire_id(rem_id)
    }
    pub fn blocks(&self) -> &[BlockDefinition] {
        &self.raw.blocks
    }
    pub fn states(&self) -> &[BlockStateDefinition] {
        &self.raw.states
    }
    pub fn items(&self) -> &[ItemDefinition] {
        &self.raw.items
    }
    pub fn block_by_name(&self, name: &str) -> Option<(usize, &BlockDefinition)> {
        let name = qualified(name);
        let i = *self.block_names.get(name.as_ref())?;
        Some((i, &self.raw.blocks[i]))
    }
    pub fn item_by_name(&self, name: &str) -> Option<&ItemDefinition> {
        let name = qualified(name);
        self.item_names
            .get(name.as_ref())
            .map(|&i| &self.raw.items[i])
    }
    pub fn item_by_id(&self, id: i32) -> Option<&ItemDefinition> {
        usize::try_from(id)
            .ok()
            .and_then(|id| self.item_ids.get(id))
            .copied()
            .flatten()
            .map(|i| &self.raw.items[i])
    }
    pub fn state_by_id(&self, id: i32) -> Option<(usize, &BlockDefinition, &BlockStateDefinition)> {
        let (block, offset) = usize::try_from(id)
            .ok()
            .and_then(|id| self.state_ids.get(id))
            .copied()
            .flatten()?;
        let definition = &self.raw.blocks[block];
        Some((
            block,
            definition,
            &self.raw.states[definition.first_state + offset],
        ))
    }
    pub fn default_state(&self, block: usize) -> Option<i32> {
        self.raw.blocks.get(block).map(|v| v.default_state)
    }
    pub fn resolve_state(
        &self,
        name: &str,
        overrides: &std::collections::BTreeMap<String, String>,
    ) -> Option<i32> {
        let (block_index, block) = self.block_by_name(name)?;
        let (_, _, default) = self.state_by_id(block.default_state)?;
        let mut properties = default.properties.clone();
        for (key, value) in overrides {
            if !block
                .properties
                .get(key)
                .is_some_and(|values| values.contains(value))
            {
                return None;
            }
            properties.insert(key.clone(), value.clone());
        }
        let states = &self.raw.states[block.first_state..block.first_state + block.state_count];
        let state = states.iter().find(|state| state.properties == properties)?;
        debug_assert_eq!(self.state_by_id(state.id)?.0, block_index);
        Some(state.id)
    }
    fn selector_matches(&self, block: usize, selector: &str) -> bool {
        if let Some(tag) = selector.strip_prefix('#') {
            self.raw
                .block_tags
                .get(tag)
                .is_some_and(|members| members.binary_search(&block).is_ok())
        } else {
            self.raw
                .blocks
                .get(block)
                .is_some_and(|value| value.name == selector)
        }
    }
    pub fn tool_speed(&self, item: Option<super::Item>, block: usize) -> f32 {
        let Some(item) = item.map(super::Item::definition) else {
            return 1.0;
        };
        for rule in &item.tool_rules {
            if rule.blocks.iter().any(|v| self.selector_matches(block, v))
                && let Some(speed) = rule.speed
            {
                return speed;
            }
        }
        1.0
    }
    pub fn correct_for_drops(&self, item: Option<super::Item>, block: usize) -> bool {
        let Some(item) = item.map(super::Item::definition) else {
            return false;
        };
        for rule in &item.tool_rules {
            if rule.blocks.iter().any(|v| self.selector_matches(block, v))
                && let Some(correct) = rule.correct_for_drops
            {
                return correct;
            }
        }
        false
    }
    /// Project policy: blocks in a vanilla mineable tool tag require a matching
    /// tool; tier gates come from vanilla's incorrect-tool rules.
    pub fn can_mine(
        &self,
        item: Option<super::Item>,
        block: usize,
        state: &BlockStateDefinition,
    ) -> bool {
        if state.hardness < 0.0 {
            return false;
        }
        let tagged = [
            "minecraft:mineable/pickaxe",
            "minecraft:mineable/shovel",
            "minecraft:mineable/axe",
            "minecraft:mineable/hoe",
        ]
        .iter()
        .any(|tag| {
            self.raw
                .block_tags
                .get(*tag)
                .is_some_and(|v| v.binary_search(&block).is_ok())
        });
        !tagged
            || (self.tool_speed(item, block) > 1.0
                && (!state.correct_tool || self.correct_for_drops(item, block)))
    }
    pub fn block_tags(&self) -> &HashMap<String, Vec<usize>> {
        &self.raw.block_tags
    }
}
fn qualified(name: &str) -> std::borrow::Cow<'_, str> {
    if name.contains(':') {
        name.into()
    } else {
        format!("minecraft:{name}").into()
    }
}
pub static GAME: LazyLock<GameRegistry> = LazyLock::new(GameRegistry::load);
pub fn registry() -> &'static GameRegistry {
    &GAME
}
pub fn blocks() -> &'static [BlockDefinition] {
    registry().blocks()
}
pub fn items() -> &'static [ItemDefinition] {
    registry().items()
}
pub fn block_by_name(name: &str) -> Option<&'static BlockDefinition> {
    registry().block_by_name(name).map(|(_, v)| v)
}
pub fn block_by_state(state: i32) -> Option<&'static BlockStateDefinition> {
    registry().state_by_id(state).map(|(_, _, v)| v)
}
pub fn item_by_name(name: &str) -> Option<&'static ItemDefinition> {
    registry().item_by_name(name)
}
pub fn item_by_id(id: i32) -> Option<&'static ItemDefinition> {
    registry().item_by_id(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generated_registry_is_complete_and_tool_rules_resolve() {
        assert_eq!(registry().blocks().len(), 1286);
        assert_eq!(registry().states().len(), 35723);
        assert_eq!(registry().items().len(), 1658);
        let (stone_i, stone) = registry().block_by_name("stone").unwrap();
        let state = registry().state_by_id(stone.default_state).unwrap().2;
        let wood = crate::game::Item::by_name("wooden_pickaxe").unwrap();
        assert_eq!(registry().tool_speed(Some(wood), stone_i), 2.0);
        assert!(registry().can_mine(Some(wood), stone_i, state));
        let dirt_i = registry().block_by_name("dirt").unwrap().0;
        assert!(!registry().can_mine(Some(wood), dirt_i, registry().state_by_id(10).unwrap().2));
        assert_eq!(
            registry()
                .item_by_name("diamond_pickaxe")
                .unwrap()
                .max_damage,
            1561
        );
    }
}
