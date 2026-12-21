#![allow(clippy::collapsible_if)]
//! Item stacks and lightweight data components (`net.minecraft.world.item.ItemStack`).

use crate::core::{GameRegistries, GameplayTables};
use crate::nbt::{NbtCompound, NbtTag};

/// Default maximum stack size for standard Minecraft items.
pub const DEFAULT_MAX_STACK: u8 = 64;

/// Lightweight per-stack data components (`net.minecraft.core.component.DataComponentPatch`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ItemComponents {
    pub damage: Option<i32>,
    pub max_damage: Option<i32>,
    pub unbreakable: bool,
    pub custom_name: Option<String>,
    /// `(enchantment_registry_id, level)` sorted by id.
    pub enchantments: Vec<(u16, u8)>,
    /// Optional primary potion registry ID name (e.g. `minecraft:water`).
    pub potion_id: Option<String>,
}

impl ItemComponents {
    pub fn is_empty(&self) -> bool {
        self.damage.is_none()
            && self.max_damage.is_none()
            && !self.unbreakable
            && self.custom_name.is_none()
            && self.enchantments.is_empty()
            && self.potion_id.is_none()
    }

    pub fn sorted_enchantments(&self) -> Vec<(u16, u8)> {
        let mut list = self.enchantments.clone();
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
        let mut enchantments = Vec::new();
        let tables = GameplayTables::global();
        if let Some(levels) = tag
            .get_compound("minecraft:enchantments")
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
            enchantments = ids.into_iter().map(|(id, l)| (id as u16, l)).collect();
        }
        let potion_id = tag
            .get("minecraft:potion_contents")
            .and_then(|value| match value {
                NbtTag::String(s) => Some(s.clone()),
                NbtTag::Compound(c) => c.get_string("potion").map(ToOwned::to_owned),
                _ => None,
            });
        Self {
            damage,
            max_damage,
            unbreakable,
            custom_name,
            enchantments,
            potion_id,
        }
    }
}

/// An item stack (`net.minecraft.world.item.ItemStack`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemStack {
    pub item_id: u32,
    pub count: u8,
    pub components: ItemComponents,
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
            components: ItemComponents {
                damage: None,
                max_damage: None,
                unbreakable: false,
                custom_name: None,
                enchantments: Vec::new(),
                potion_id: None,
            },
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
            components: ItemComponents::default(),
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

    /// Stack limit resolving component overrides first, then the generated gameplay table.
    pub fn max_stack_size(&self) -> u8 {
        if self.components.max_damage.is_some_and(|d| d > 0) {
            return 1;
        }
        GameplayTables::global().item_max_stack(self.item_id).max(1)
    }

    pub fn max_damage(&self) -> Option<i32> {
        self.components.max_damage.or_else(|| {
            let d = GameplayTables::global().item_max_damage(self.item_id);
            (d > 0).then_some(i32::from(d))
        })
    }

    pub fn can_stack_with(&self, other: &Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.item_id == other.item_id
            && self.components == other.components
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
            components: self.components.clone(),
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
        if let Some(components) = self.components.to_nbt() {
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
            stack.components = ItemComponents::from_nbt(components);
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
        custom.components.max_damage = Some(100);
        assert_eq!(custom.max_stack_size(), 1);
    }
}
