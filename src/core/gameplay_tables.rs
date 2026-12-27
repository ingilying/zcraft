//! Compile-time generated gameplay property tables for MC 26.3 (Phase 5 Step 1).

use std::sync::OnceLock;

#[allow(clippy::excessive_precision)]
mod generated {
    use super::ToolRule;
    include!(concat!(env!("OUT_DIR"), "/gameplay_properties.rs"));
}

/// A single `minecraft:tool` rule matching either direct block names or `#tag` entries.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToolRule {
    pub blocks: &'static [&'static str],
    pub speed: Option<f32>,
    pub correct_for_drops: Option<bool>,
}

impl ToolRule {
    /// Returns true when `block_name` matches this rule (direct name or block tag).
    pub fn matches(&self, block_name: &str) -> bool {
        self.blocks.iter().any(|entry| {
            if let Some(tag) = entry.strip_prefix('#') {
                crate::core::tags::TagRegistry::global().has_block_tag(tag, block_name)
            } else {
                *entry == block_name
            }
        })
    }
}

/// Resolved per-item defaults, backed by generated statics.
#[derive(Debug, Clone, Copy)]
pub struct ItemProps {
    pub max_stack_size: u8,
    pub max_damage: u16,
    pub fuel_ticks: u32,
    pub attack_damage: f32,
    pub attack_speed: f32,
    pub armor: f32,
    pub armor_toughness: f32,
    pub equip_slot: u8,
    pub nutrition: u8,
    pub saturation: f32,
    pub eat_ticks: u16,
    pub tool_default_speed: f32,
    pub tool_damage_per_block: u8,
    pub use_cooldown_ticks: u32,
    pub minimum_attack_charge: f32,
}

#[derive(serde::Deserialize, Default)]
struct ItemRuntimeFieldsJson {
    #[serde(default)]
    use_cooldown_ticks: u32,
    #[serde(default)]
    cooldown_group: Option<String>,
    #[serde(default)]
    minimum_attack_charge: f32,
}

#[derive(serde::Deserialize)]
struct GameplayPropertiesJson {
    items: Vec<ItemRuntimeFieldsJson>,
}

impl GameplayTables {
    fn item_extra(&self, item_id: u32) -> &'static ItemRuntimeFieldsJson {
        static EXTRAS: OnceLock<Vec<ItemRuntimeFieldsJson>> = OnceLock::new();
        let extras = EXTRAS.get_or_init(|| {
            let raw: GameplayPropertiesJson = serde_json::from_str(include_str!(
                "../../assets/generated/gameplay_properties.json"
            ))
            .expect("valid gameplay_properties.json");
            raw.items
        });
        extras.get(item_id as usize).unwrap_or_else(|| {
            static EMPTY: ItemRuntimeFieldsJson = ItemRuntimeFieldsJson {
                use_cooldown_ticks: 0,
                cooldown_group: None,
                minimum_attack_charge: 0.0,
            };
            &EMPTY
        })
    }
}

/// Frozen gameplay property tables compiled from `assets/generated/gameplay_properties.json`.
#[derive(Debug)]
pub struct GameplayTables;

impl GameplayTables {
    pub fn global() -> &'static Self {
        static INSTANCE: GameplayTables = GameplayTables;
        &INSTANCE
    }

    pub fn item_props(&self, item_id: u32) -> ItemProps {
        let i = item_id as usize;
        let extra = self.item_extra(item_id);
        ItemProps {
            max_stack_size: generated::ITEM_MAX_STACK.get(i).copied().unwrap_or(64),
            max_damage: generated::ITEM_MAX_DAMAGE.get(i).copied().unwrap_or(0),
            fuel_ticks: generated::ITEM_FUEL_TICKS.get(i).copied().unwrap_or(0),
            attack_damage: generated::ITEM_ATTACK_DAMAGE.get(i).copied().unwrap_or(2.0),
            attack_speed: generated::ITEM_ATTACK_SPEED.get(i).copied().unwrap_or(4.0),
            armor: generated::ITEM_ARMOR.get(i).copied().unwrap_or(0.0),
            armor_toughness: generated::ITEM_ARMOR_TOUGHNESS
                .get(i)
                .copied()
                .unwrap_or(0.0),
            equip_slot: generated::ITEM_EQUIP_SLOT.get(i).copied().unwrap_or(0xFF),
            nutrition: generated::ITEM_NUTRITION.get(i).copied().unwrap_or(0),
            saturation: generated::ITEM_SATURATION.get(i).copied().unwrap_or(0.0),
            eat_ticks: generated::ITEM_EAT_TICKS.get(i).copied().unwrap_or(0),
            tool_default_speed: generated::ITEM_TOOL_DEFAULT_SPEED
                .get(i)
                .copied()
                .unwrap_or(1.0),
            tool_damage_per_block: generated::ITEM_TOOL_DAMAGE_PER_BLOCK
                .get(i)
                .copied()
                .unwrap_or(0),
            use_cooldown_ticks: extra.use_cooldown_ticks,
            minimum_attack_charge: extra.minimum_attack_charge,
        }
    }

    pub fn item_max_stack(&self, item_id: u32) -> u8 {
        self.item_props(item_id).max_stack_size
    }

    pub fn item_max_damage(&self, item_id: u32) -> u16 {
        self.item_props(item_id).max_damage
    }

    pub fn item_fuel_ticks(&self, item_id: u32) -> u32 {
        self.item_props(item_id).fuel_ticks
    }

    pub fn item_attack_damage(&self, item_id: u32) -> f32 {
        self.item_props(item_id).attack_damage
    }

    pub fn item_attack_speed(&self, item_id: u32) -> f32 {
        self.item_props(item_id).attack_speed
    }

    pub fn item_armor(&self, item_id: u32) -> f32 {
        self.item_props(item_id).armor
    }

    pub fn item_nutrition(&self, item_id: u32) -> u8 {
        self.item_props(item_id).nutrition
    }

    pub fn item_saturation(&self, item_id: u32) -> f32 {
        self.item_props(item_id).saturation
    }

    pub fn item_eat_ticks(&self, item_id: u32) -> u16 {
        self.item_props(item_id).eat_ticks
    }

    pub fn item_equip_slot(&self, item_id: u32) -> u8 {
        self.item_props(item_id).equip_slot
    }

    pub fn item_use_cooldown_ticks(&self, item_id: u32) -> u32 {
        self.item_extra(item_id).use_cooldown_ticks
    }

    pub fn item_cooldown_group_override(&self, item_id: u32) -> Option<&'static str> {
        self.item_extra(item_id).cooldown_group.as_deref()
    }

    pub fn item_minimum_attack_charge(&self, item_id: u32) -> f32 {
        self.item_extra(item_id).minimum_attack_charge
    }

    pub fn tool_rules(&self, item_id: u32) -> &'static [ToolRule] {
        generated::ITEM_TOOL_RULES
            .get(item_id as usize)
            .copied()
            .unwrap_or(&[])
    }

    /// Mining speed for `item_id` against `block_name`, following vanilla `Tool.getMiningSpeed`
    /// (first matching rule that defines a speed wins).
    pub fn mining_speed(&self, item_id: u32, block_name: &str) -> f32 {
        for rule in self.tool_rules(item_id) {
            if let Some(rule_speed) = rule.speed
                && rule.matches(block_name)
            {
                return rule_speed;
            }
        }
        self.item_props(item_id).tool_default_speed
    }

    /// Whether `item_id` is correct for drops on `block_name` (first matching rule with a
    /// `correct_for_drops` value wins, matching `Tool.isCorrectForDrops`).
    pub fn correct_for_drops(&self, item_id: u32, block_name: &str) -> bool {
        for rule in self.tool_rules(item_id) {
            if let Some(value) = rule.correct_for_drops
                && rule.matches(block_name)
            {
                return value;
            }
        }
        false
    }

    pub fn item_damage_per_block(&self, item_id: u32) -> u8 {
        self.item_props(item_id).tool_damage_per_block
    }

    pub fn block_destroy_speed(&self, state_id: u32) -> f32 {
        generated::BLOCK_DESTROY_SPEED
            .get(state_id as usize)
            .copied()
            .unwrap_or(-1.0)
    }

    pub fn block_requires_correct_tool(&self, state_id: u32) -> bool {
        generated::BLOCK_REQUIRES_CORRECT_TOOL
            .get(state_id as usize)
            .copied()
            .unwrap_or(false)
    }

    pub fn total_block_states(&self) -> usize {
        generated::BLOCK_DESTROY_SPEED.len()
    }

    pub fn registry_id(names: &'static [&'static str], name: &str) -> Option<u32> {
        names.binary_search(&name).ok().map(|i| i as u32)
    }

    pub fn data_component_type_id(&self, name: &str) -> Option<u32> {
        // Registry order is not sorted, use linear lookup.
        generated::DATA_COMPONENT_TYPES
            .iter()
            .position(|candidate| *candidate == name)
            .map(|i| i as u32)
    }

    pub fn data_component_type_name(&self, id: u32) -> Option<&'static str> {
        generated::DATA_COMPONENT_TYPES.get(id as usize).copied()
    }

    pub fn menu_type_id(&self, name: &str) -> Option<u32> {
        generated::MENUS
            .iter()
            .position(|candidate| *candidate == name)
            .map(|i| i as u32)
    }

    pub fn menu_type_name(&self, id: u32) -> Option<&'static str> {
        generated::MENUS.get(id as usize).copied()
    }

    pub fn block_entity_type_id(&self, name: &str) -> Option<u32> {
        generated::BLOCK_ENTITY_TYPES
            .iter()
            .position(|candidate| *candidate == name)
            .map(|i| i as u32)
    }

    pub fn mob_effect_id(&self, name: &str) -> Option<u32> {
        generated::MOB_EFFECTS
            .iter()
            .position(|candidate| *candidate == name)
            .map(|i| i as u32)
    }

    pub fn sound_event_id(&self, name: &str) -> Option<u32> {
        generated::SOUND_EVENTS
            .iter()
            .position(|candidate| *candidate == name)
            .map(|i| i as u32)
    }

    pub fn particle_type_id(&self, name: &str) -> Option<u32> {
        generated::PARTICLE_TYPES
            .iter()
            .position(|candidate| *candidate == name)
            .map(|i| i as u32)
    }

    pub fn potion_id(&self, name: &str) -> Option<u32> {
        generated::POTIONS
            .iter()
            .position(|candidate| *candidate == name)
            .map(|i| i as u32)
    }

    pub fn potion_name(&self, id: u32) -> Option<&'static str> {
        generated::POTIONS.get(id as usize).copied()
    }

    pub fn enchantment_id(&self, name: &str) -> Option<u32> {
        generated::ENCHANTMENTS
            .iter()
            .position(|candidate| *candidate == name)
            .map(|i| i as u32)
    }

    pub fn enchantment_name(&self, id: u32) -> Option<&'static str> {
        generated::ENCHANTMENTS.get(id as usize).copied()
    }

    pub fn sync_registry_names(&self) -> &'static [&'static str] {
        generated::ENCHANTMENTS
    }
}

impl GameplayTables {
    pub fn mob_effect_name(&self, id: u32) -> Option<&'static str> {
        generated::MOB_EFFECTS.get(id as usize).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::GameRegistries;

    fn item(name: &str) -> u32 {
        GameRegistries::global().item_id(name).unwrap()
    }

    #[test]
    fn item_props_match_vanilla() {
        let t = GameplayTables::global();
        let pick = t.item_props(item("minecraft:diamond_pickaxe"));
        assert_eq!(pick.max_stack_size, 1);
        assert_eq!(pick.max_damage, 1561);
        assert!(pick.attack_damage > 1.0);
        assert_eq!(t.item_props(item("minecraft:coal")).fuel_ticks, 1600);
        let beef = t.item_props(item("minecraft:cooked_beef"));
        assert_eq!(beef.nutrition, 8);
        assert_eq!(beef.eat_ticks, 32);
        assert_eq!(t.item_use_cooldown_ticks(item("minecraft:ender_pearl")), 20);
        assert_eq!(
            t.item_use_cooldown_ticks(item("minecraft:chorus_fruit")),
            20
        );
        assert_eq!(t.item_use_cooldown_ticks(item("minecraft:wind_charge")), 10);
        assert_eq!(
            t.item_minimum_attack_charge(item("minecraft:diamond_spear")),
            1.0
        );
        assert_eq!(
            t.item_minimum_attack_charge(item("minecraft:diamond_sword")),
            0.0
        );
    }

    #[test]
    fn block_state_props_match_vanilla() {
        let t = GameplayTables::global();
        let regs = GameRegistries::global();
        let obsidian = regs.block_state_id("minecraft:obsidian").unwrap();
        assert_eq!(t.block_destroy_speed(obsidian), 50.0);
        assert!(t.block_requires_correct_tool(obsidian));
        let bedrock = regs.block_state_id("minecraft:bedrock").unwrap();
        assert_eq!(t.block_destroy_speed(bedrock), -1.0);
    }

    #[test]
    fn tool_rules_and_registries_resolve() {
        let t = GameplayTables::global();
        let pick = item("minecraft:diamond_pickaxe");
        assert_eq!(t.mining_speed(pick, "minecraft:stone"), 8.0);
        assert!(t.correct_for_drops(pick, "minecraft:stone"));
        assert_eq!(t.data_component_type_id("minecraft:damage"), Some(3));
        assert_eq!(t.menu_type_id("minecraft:crafting"), Some(12));
        assert_eq!(t.sound_event_id("minecraft:entity.item.pickup"), Some(915));
    }
}
