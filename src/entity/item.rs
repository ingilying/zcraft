#![allow(clippy::collapsible_if)]
//! Item stacks and lightweight data components (`net.minecraft.world.item.ItemStack`).

use super::aquatic::AquaticVariants;
use crate::core::{GameRegistries, GameplayTables};
use crate::nbt::{NbtCompound, NbtTag};

pub(crate) const DYES: &[&str] = &[
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "light_gray",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

#[derive(Debug, Clone, PartialEq)]
pub struct BannerLayer {
    pub(crate) pattern: BannerPattern,
    pub(crate) color: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum BannerPattern {
    Registered(u32),
    Direct { asset: String, translation: String },
}

impl BannerLayer {
    pub(crate) fn registry() -> &'static [crate::core::Identifier] {
        GameRegistries::global()
            .synchronized_registries()
            .iter()
            .find(|r| r.registry.path() == "banner_pattern")
            .map_or(&[], |r| r.entries.as_slice())
    }

    fn read(layer: &NbtTag) -> Option<Self> {
        let NbtTag::Compound(layer) = layer else {
            return None;
        };
        let color = layer.get_string("color")?;
        let color = DYES.iter().position(|c| *c == color)? as u8;
        let pattern = match layer.get("pattern")? {
            NbtTag::String(name) => {
                let key = crate::core::Identifier::parse(name).ok()?;
                BannerPattern::Registered(Self::registry().iter().position(|id| *id == key)? as u32)
            }
            NbtTag::Compound(data) => BannerPattern::Direct {
                asset: data.get_string("asset_id")?.into(),
                translation: data.get_string("translation_key")?.into(),
            },
            _ => return None,
        };
        Some(Self { pattern, color })
    }

    fn write(&self) -> NbtTag {
        let mut layer = NbtCompound::new();
        layer.insert("color", NbtTag::String(DYES[self.color as usize].into()));
        let pattern = match &self.pattern {
            BannerPattern::Registered(id) => {
                NbtTag::String(Self::registry()[*id as usize].to_string())
            }
            BannerPattern::Direct { asset, translation } => {
                let mut tag = NbtCompound::new();
                tag.insert("asset_id", NbtTag::String(asset.clone()));
                tag.insert("translation_key", NbtTag::String(translation.clone()));
                NbtTag::Compound(tag)
            }
        };
        layer.insert("pattern", pattern);
        NbtTag::Compound(layer)
    }
}

/// Default maximum stack size for standard Minecraft items.
pub const DEFAULT_MAX_STACK: u8 = 64;

/// Lightweight per-stack data components (`net.minecraft.core.component.DataComponentPatch`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ItemComponents {
    pub damage: Option<i32>,
    pub max_damage: Option<i32>,
    pub unbreakable: bool,
    pub custom_name: Option<String>,
    /// `(enchantment_registry_id, level)` sorted by id.
    pub enchantments: Vec<(u16, u8)>,
    /// Optional primary potion registry ID name (e.g. `minecraft:water`).
    pub potion_id: Option<String>,
    /// Plain-text lore lines (`minecraft:lore`).
    pub lore: Vec<String>,
    /// Stored enchantments on enchanted books (`minecraft:stored_enchantments`), sorted by id.
    pub stored_enchantments: Vec<(u16, u8)>,
    /// Dyed leather armor RGB color (`minecraft:dyed_color`).
    pub dyed_color: Option<i32>,
    pub banner_patterns: Vec<BannerLayer>,
    /// Arbitrary custom NBT compound (`minecraft:custom_data`).
    pub custom_data: Option<NbtCompound>,
    /// Data carried by a captured mob, separate from generic item custom data.
    pub bucket_entity_data: Option<Box<NbtCompound>>,
    /// `minecraft:sulfur_cube_content` swallowed item on a sulfur cube bucket.
    pub sulfur_cube_content: Option<Box<ItemStack>>,
    pub aquatic_variants: AquaticVariants,
    /// Overridden max stack size (`minecraft:max_stack_size`, 1..=99).
    pub max_stack_size: Option<i32>,
    /// Anvil repair cost (`minecraft:repair_cost`).
    pub repair_cost: Option<i32>,
    /// Vanilla fireworks component, including optional explosion descriptions.
    pub fireworks: Option<Box<NbtCompound>>,
    /// Explicitly removed default component registry IDs (`DataComponentPatch` negative entries).
    pub removed_components: Vec<u32>,
    /// Lossless passthrough for unrecognized components received from untrusted/delimited codecs:
    /// `(component_type_id, raw_stream_codec_bytes)`.
    pub raw_unknown: Vec<(u32, Vec<u8>)>,
}

static EMPTY_ITEM_COMPONENTS: ItemComponents = ItemComponents::empty();

impl ItemComponents {
    pub const fn empty() -> Self {
        Self {
            damage: None,
            max_damage: None,
            unbreakable: false,
            custom_name: None,
            enchantments: Vec::new(),
            potion_id: None,
            lore: Vec::new(),
            stored_enchantments: Vec::new(),
            dyed_color: None,
            banner_patterns: Vec::new(),
            custom_data: None,
            bucket_entity_data: None,
            sulfur_cube_content: None,
            aquatic_variants: AquaticVariants::EMPTY,
            max_stack_size: None,
            repair_cost: None,
            fireworks: None,
            removed_components: Vec::new(),
            raw_unknown: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.damage.is_none()
            && self.max_damage.is_none()
            && !self.unbreakable
            && self.custom_name.is_none()
            && self.enchantments.is_empty()
            && self.potion_id.is_none()
            && self.lore.is_empty()
            && self.stored_enchantments.is_empty()
            && self.dyed_color.is_none()
            && self.banner_patterns.is_empty()
            && self.custom_data.is_none()
            && self.bucket_entity_data.is_none()
            && self.sulfur_cube_content.is_none()
            && self.aquatic_variants == AquaticVariants::EMPTY
            && self.max_stack_size.is_none()
            && self.repair_cost.is_none()
            && self.fireworks.is_none()
            && self.removed_components.is_empty()
            && self.raw_unknown.is_empty()
    }

    pub fn sorted_enchantments(&self) -> Vec<(u16, u8)> {
        let mut list = self.enchantments.clone();
        list.sort_by_key(|(id, _)| *id);
        list
    }

    pub fn sorted_stored_enchantments(&self) -> Vec<(u16, u8)> {
        let mut list = self.stored_enchantments.clone();
        list.sort_by_key(|(id, _)| *id);
        list
    }

    /// Serializes the non-empty components to the vanilla `components` compound.
    pub fn to_nbt(&self) -> Option<NbtCompound> {
        if self.is_empty() {
            return None;
        }
        let mut tag = NbtCompound::new();
        if let Some(damage) = self.damage {
            tag.insert("minecraft:damage", NbtTag::Int(damage));
        }
        if let Some(max_damage) = self.max_damage {
            tag.insert("minecraft:max_damage", NbtTag::Int(max_damage));
        }
        if self.unbreakable {
            tag.insert(
                "minecraft:unbreakable",
                NbtTag::Compound(NbtCompound::new()),
            );
        }
        if let Some(name) = &self.custom_name {
            if name.contains('"') || name.contains('\\') {
                let mut comp = NbtCompound::new();
                comp.insert("text", NbtTag::String(name.clone()));
                tag.insert("minecraft:custom_name", NbtTag::Compound(comp));
            } else {
                // Vanilla accepts a plain JSON/text component string.
                tag.insert("minecraft:custom_name", NbtTag::String(name.clone()));
            }
        }
        if !self.enchantments.is_empty() {
            // MC 26.3 ItemEnchantments.CODEC is an unbounded map of enchantment id -> level.
            let mut levels = NbtCompound::new();
            let tables = GameplayTables::global();
            for (id, level) in self.sorted_enchantments() {
                if let Some(name) = tables.enchantment_name(id as u32) {
                    levels.insert(name, NbtTag::Int(i32::from(level)));
                }
            }
            tag.insert("minecraft:enchantments", NbtTag::Compound(levels));
        }
        if let Some(potion) = &self.potion_id {
            tag.insert("minecraft:potion_contents", NbtTag::String(potion.clone()));
        }
        if !self.lore.is_empty() {
            let lines: Vec<NbtTag> = self
                .lore
                .iter()
                .map(|line| {
                    let mut comp = NbtCompound::new();
                    comp.insert("text", NbtTag::String(line.clone()));
                    NbtTag::Compound(comp)
                })
                .collect();
            tag.insert("minecraft:lore", NbtTag::List(lines));
        }
        if !self.stored_enchantments.is_empty() {
            let mut levels = NbtCompound::new();
            let tables = GameplayTables::global();
            for (id, level) in self.sorted_stored_enchantments() {
                if let Some(name) = tables.enchantment_name(id as u32) {
                    levels.insert(name, NbtTag::Int(i32::from(level)));
                }
            }
            tag.insert("minecraft:stored_enchantments", NbtTag::Compound(levels));
        }
        if !self.banner_patterns.is_empty() {
            tag.insert(
                "minecraft:banner_patterns",
                NbtTag::List(
                    self.banner_patterns
                        .iter()
                        .map(BannerLayer::write)
                        .collect(),
                ),
            );
        }
        if let Some(rgb) = self.dyed_color {
            tag.insert("minecraft:dyed_color", NbtTag::Int(rgb));
        }
        self.aquatic_variants.write(&mut tag);
        if let Some(data) = &self.bucket_entity_data {
            tag.insert(
                "minecraft:bucket_entity_data",
                NbtTag::Compound((**data).clone()),
            );
        }
        if let Some(content) = &self.sulfur_cube_content {
            tag.insert(
                "minecraft:sulfur_cube_content",
                NbtTag::Compound(content.to_nbt()),
            );
        }
        if let Some(custom) = &self.custom_data {
            tag.insert("minecraft:custom_data", NbtTag::Compound(custom.clone()));
        }
        if let Some(max_stack) = self.max_stack_size {
            tag.insert("minecraft:max_stack_size", NbtTag::Int(max_stack));
        }
        if let Some(data) = &self.fireworks {
            tag.insert("minecraft:fireworks", NbtTag::Compound((**data).clone()));
        }
        if let Some(cost) = self.repair_cost {
            tag.insert("minecraft:repair_cost", NbtTag::Int(cost));
        }
        for &removed_id in &self.removed_components {
            if let Some(name) = GameplayTables::global().data_component_type_name(removed_id) {
                tag.insert(format!("!{name}"), NbtTag::Compound(NbtCompound::new()));
            }
        }
        Some(tag)
    }

    /// Reads components from the vanilla `components` compound.
    pub fn from_nbt(tag: &NbtCompound) -> Self {
        let damage = tag.get_int("minecraft:damage");
        let max_damage = tag.get_int("minecraft:max_damage");
        let unbreakable = match tag.get("minecraft:unbreakable") {
            Some(NbtTag::Compound(_)) => true,
            Some(NbtTag::Byte(v)) => *v != 0,
            Some(NbtTag::Int(v)) => *v != 0,
            _ => false,
        };
        let custom_name = tag
            .get("minecraft:custom_name")
            .and_then(|value| match value {
                NbtTag::String(text) => Some(text.clone()),
                NbtTag::Compound(compound) => compound
                    .get_string("text")
                    .map(ToOwned::to_owned)
                    .or_else(|| compound.get_string("value").map(ToOwned::to_owned)),
                _ => None,
            });
        let tables = GameplayTables::global();
        let parse_enchantments = |key: &str| -> Vec<(u16, u8)> {
            if let Some(levels) = tag
                .get_compound(key)
                .map(|c| c.get_compound("levels").unwrap_or(c))
            {
                let mut ids: Vec<(u32, u8)> = Vec::new();
                for (name, value) in levels.iter() {
                    if let Some(id) = tables.enchantment_id(name) {
                        if let NbtTag::Int(level) = value {
                            ids.push((id, (*level).clamp(0, 255) as u8));
                        }
                    }
                }
                ids.sort_by_key(|(id, _)| *id);
                ids.into_iter().map(|(id, l)| (id as u16, l)).collect()
            } else {
                Vec::new()
            }
        };
        let enchantments = parse_enchantments("minecraft:enchantments");
        let stored_enchantments = parse_enchantments("minecraft:stored_enchantments");
        let potion_id = tag
            .get("minecraft:potion_contents")
            .and_then(|value| match value {
                NbtTag::String(s) => Some(s.clone()),
                NbtTag::Compound(c) => c.get_string("potion").map(ToOwned::to_owned),
                _ => None,
            });
        let lore = match tag.get("minecraft:lore") {
            Some(NbtTag::List(items)) => items
                .iter()
                .filter_map(|item| match item {
                    NbtTag::String(s) => Some(s.clone()),
                    NbtTag::Compound(c) => c
                        .get_string("text")
                        .map(ToOwned::to_owned)
                        .or_else(|| c.get_string("value").map(ToOwned::to_owned)),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let dyed_color = tag.get("minecraft:dyed_color").and_then(|v| match v {
            NbtTag::Int(rgb) => Some(*rgb),
            NbtTag::Compound(c) => c.get_int("rgb"),
            _ => None,
        });
        let custom_data = tag.get_compound("minecraft:custom_data").cloned();
        let max_stack_size = tag.get_int("minecraft:max_stack_size");
        let repair_cost = tag.get_int("minecraft:repair_cost");
        let mut removed_components = Vec::new();
        for (key, _) in tag.iter() {
            if let Some(comp_name) = key.strip_prefix('!') {
                if let Some(id) = tables.data_component_type_id(comp_name) {
                    removed_components.push(id);
                }
            }
        }
        removed_components.sort_unstable();
        Self {
            damage,
            max_damage,
            unbreakable,
            custom_name,
            enchantments,
            potion_id,
            lore,
            stored_enchantments,
            dyed_color,
            banner_patterns: tag
                .get_list("minecraft:banner_patterns")
                .unwrap_or_default()
                .iter()
                .filter_map(BannerLayer::read)
                .collect(),
            custom_data,
            aquatic_variants: AquaticVariants::read(tag),
            bucket_entity_data: tag
                .get_compound("minecraft:bucket_entity_data")
                .cloned()
                .map(Box::new),
            sulfur_cube_content: tag
                .get_compound("minecraft:sulfur_cube_content")
                .and_then(ItemStack::from_nbt)
                .map(Box::new),
            max_stack_size,
            repair_cost,
            fireworks: tag
                .get_compound("minecraft:fireworks")
                .cloned()
                .map(Box::new),
            removed_components,
            raw_unknown: Vec::new(),
        }
    }
}

/// An item stack (`net.minecraft.world.item.ItemStack`).
#[derive(Debug, Clone)]
pub struct ItemStack {
    pub item_id: u32,
    pub count: u8,
    components: Option<Box<ItemComponents>>,
}

impl PartialEq for ItemStack {
    fn eq(&self, other: &Self) -> bool {
        self.item_id == other.item_id
            && self.count == other.count
            && self.components() == other.components()
    }
}

impl Default for ItemStack {
    fn default() -> Self {
        Self::empty()
    }
}

impl ItemStack {
    pub const fn empty() -> Self {
        Self {
            item_id: 0,
            count: 0,
            components: None,
        }
    }

    pub fn new(item_id: u32, count: u8) -> Self {
        if item_id == 0 || count == 0 {
            return Self::empty();
        }
        let max = GameplayTables::global().item_max_stack(item_id).max(1);
        Self {
            item_id,
            count: count.min(max),
            components: None,
        }
    }

    /// Creates a stack by looking up `name` (e.g. `"minecraft:stone"`) in `GameRegistries`.
    pub fn from_name(name: &str, count: u8) -> Option<Self> {
        let id = GameRegistries::global().item_id(name)?;
        Some(Self::new(id, count))
    }

    pub fn is_empty(&self) -> bool {
        self.item_id == 0 || self.count == 0
    }

    /// Returns a read-only view of this stack's data components without allocating.
    pub fn components(&self) -> &ItemComponents {
        self.components.as_deref().unwrap_or(&EMPTY_ITEM_COMPONENTS)
    }

    /// Lazily allocates and returns mutable access to this stack's data components.
    pub fn components_mut(&mut self) -> &mut ItemComponents {
        self.components
            .get_or_insert_with(|| Box::new(ItemComponents::default()))
    }

    /// Replaces this stack's components, dropping the allocation if empty.
    pub fn set_components(&mut self, components: ItemComponents) {
        if components.is_empty() {
            self.components = None;
        } else {
            self.components = Some(Box::new(components));
        }
    }

    /// Copies components from `other`, avoiding heap allocation when `other` has none.
    pub fn clone_components_from(&mut self, other: &Self) {
        if other.has_components() {
            self.components = other.components.clone();
        } else {
            self.components = None;
        }
    }

    /// Whether this stack has any non-default data components.
    pub fn has_components(&self) -> bool {
        self.components.as_deref().is_some_and(|c| !c.is_empty())
    }

    /// Stack limit resolving component overrides first, then the generated gameplay table.
    pub fn max_stack_size(&self) -> u8 {
        if let Some(comp) = self.components.as_deref() {
            if let Some(override_max) = comp.max_stack_size {
                return override_max.clamp(1, 99) as u8;
            }
            if comp.max_damage.is_some_and(|d| d > 0) {
                return 1;
            }
        }
        GameplayTables::global().item_max_stack(self.item_id).max(1)
    }

    pub fn max_damage(&self) -> Option<i32> {
        self.components
            .as_deref()
            .and_then(|c| c.max_damage)
            .or_else(|| {
                let d = GameplayTables::global().item_max_damage(self.item_id);
                (d > 0).then_some(i32::from(d))
            })
    }

    pub fn can_stack_with(&self, other: &Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.item_id == other.item_id
            && self.components() == other.components()
    }

    /// Splits up to `amount` items off this stack and returns the removed portion.
    pub fn split(&mut self, amount: u8) -> Self {
        if self.is_empty() || amount == 0 {
            return Self::empty();
        }
        let taken = amount.min(self.count);
        self.count -= taken;
        let out = Self {
            item_id: self.item_id,
            count: taken,
            components: if self.has_components() {
                self.components.clone()
            } else {
                None
            },
        };
        if self.count == 0 {
            *self = Self::empty();
        }
        out
    }

    /// Serializes this stack to vanilla-shaped item NBT (`id`, `count`, optional `components`).
    pub fn to_nbt(&self) -> NbtCompound {
        let mut tag = NbtCompound::new();
        let name = GameRegistries::global()
            .items
            .get_key_by_id(self.item_id)
            .map(ToString::to_string)
            .unwrap_or_else(|| "minecraft:air".to_owned());
        tag.insert("id", NbtTag::String(name));
        tag.insert("count", NbtTag::Int(i32::from(self.count)));
        if let Some(components) = self.components.as_deref().and_then(ItemComponents::to_nbt) {
            tag.insert("components", NbtTag::Compound(components));
        }
        tag
    }

    /// Restores a stack from vanilla-shaped item NBT (`count` or legacy `Count`).
    pub fn from_nbt(tag: &NbtCompound) -> Option<Self> {
        let name = tag.get_string("id")?;
        let count = tag
            .get_int("count")
            .or_else(|| tag.get_byte("Count").map(i32::from))?
            .clamp(0, 255) as u8;
        let mut stack = ItemStack::from_name(name, count)?;
        if let Some(components) = tag.get_compound("components") {
            stack.set_components(ItemComponents::from_nbt(components));
        }
        if stack.count == 0 {
            return Some(Self::empty());
        }
        Some(stack)
    }

    /// Resolves the corresponding block ID if this item is a placeable block item.
    pub fn as_block_state_id(&self) -> Option<u32> {
        if self.is_empty() {
            return None;
        }
        let regs = GameRegistries::global();
        let key = regs.items.get_key_by_id(self.item_id)?;
        regs.block_state_id(&key.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_stack_uses_generated_table() {
        let sword = ItemStack::from_name("minecraft:diamond_sword", 64).unwrap();
        assert_eq!(sword.count, 1);
        assert_eq!(sword.max_stack_size(), 1);
        let pearl = ItemStack::from_name("minecraft:ender_pearl", 64).unwrap();
        assert_eq!(pearl.max_stack_size(), 16);
        assert_eq!(pearl.count, 16);
        let stone = ItemStack::from_name("minecraft:stone", 64).unwrap();
        assert_eq!(stone.max_stack_size(), 64);
        let mut custom = stone.clone();
        custom.components_mut().max_damage = Some(100);
        assert_eq!(custom.max_stack_size(), 1);
    }

    #[test]
    fn item_stack_is_compact_and_empty_components_equal_none() {
        assert!(
            std::mem::size_of::<ItemStack>() <= 24,
            "ItemStack should be boxed and <= 24 bytes, got {}",
            std::mem::size_of::<ItemStack>()
        );
        let a = ItemStack::from_name("minecraft:stone", 1).unwrap();
        let mut b = a.clone();
        let _ = b.components_mut();
        assert_eq!(a, b);
        assert!(a.can_stack_with(&b));
    }
}
