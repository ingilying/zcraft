//! Item stacks and lightweight data components (`net.minecraft.world.item.ItemStack`).

use crate::core::GameRegistries;
use crate::nbt::{NbtCompound, NbtTag};
use crate::protocol::{PacketReader, PacketWriter, Result};

/// Default maximum stack size for standard Minecraft items.
pub const DEFAULT_MAX_STACK: u8 = 64;

/// Lightweight per-stack data components (`net.minecraft.core.component.DataComponentPatch`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ItemComponents {
    pub damage: Option<i32>,
    pub custom_name: Option<String>,
}

impl ItemComponents {
    /// Serializes the non-empty components to the vanilla `components` compound
    /// (`minecraft:damage`, `minecraft:custom_name`); `None` when nothing is set.
    pub fn to_nbt(&self) -> Option<NbtCompound> {
        if self.damage.is_none() && self.custom_name.is_none() {
            return None;
        }
        let mut tag = NbtCompound::new();
        if let Some(damage) = self.damage {
            tag.insert("minecraft:damage", NbtTag::Int(damage));
        }
        if let Some(name) = &self.custom_name {
            // Vanilla encodes a plain text component as a bare string
            tag.insert("minecraft:custom_name", NbtTag::String(name.clone()));
        }
        Some(tag)
    }

    /// Reads components from the vanilla `components` compound.
    pub fn from_nbt(tag: &NbtCompound) -> Self {
        let damage = tag.get_int("minecraft:damage");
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
        Self {
            damage,
            custom_name,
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
                custom_name: None,
            },
        }
    }

    pub fn new(item_id: u32, count: u8) -> Self {
        if item_id == 0 || count == 0 {
            return Self::empty();
        }
        Self {
            item_id,
            count: count.min(DEFAULT_MAX_STACK),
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
        Some(stack)
    }

    /// Resolves the corresponding block ID if this item is a placeable block item.
    pub fn as_block_state_id(&self) -> Option<u32> {
        if self.is_empty() {
            return None;
        }
        let regs = GameRegistries::global();
        let key = regs.items.get_key_by_id(self.item_id)?;
        regs.blocks.id_of(key)
    }

    /// Encodes this stack in MC 26.3 `ItemStack.OPTIONAL_STREAM_CODEC` format.
    pub fn encode_network(&self, w: &mut PacketWriter) {
        if self.is_empty() {
            w.write_varint(0);
            return;
        }
        w.write_varint(i32::from(self.count));
        w.write_varint(self.item_id as i32);
        // DataComponentPatch: 0 added components, 0 removed components
        w.write_varint(0);
        w.write_varint(0);
    }

    /// Decodes an `ItemStack` from MC 26.3 `ItemStack.OPTIONAL_STREAM_CODEC` format.
    pub fn decode_network(r: &mut PacketReader<'_>) -> Result<Self> {
        let count = r.read_varint()?;
        if count <= 0 {
            return Ok(Self::empty());
        }
        let item_id = r.read_varint()? as u32;
        let _added = r.read_varint()?;
        let _removed = r.read_varint()?;
        Ok(Self::new(item_id, count.min(i32::from(u8::MAX)) as u8))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_stack_split_and_network_roundtrip() {
        let mut stack = ItemStack::from_name("minecraft:stone", 10).unwrap();
        assert_eq!(stack.as_block_state_id(), Some(1));

        let taken = stack.split(4);
        assert_eq!(taken.count, 4);
        assert_eq!(stack.count, 6);

        let mut w = PacketWriter::new();
        stack.encode_network(&mut w);
        ItemStack::empty().encode_network(&mut w);

        let mut r = PacketReader::new(w.as_slice());
        assert_eq!(ItemStack::decode_network(&mut r).unwrap(), stack);
        assert!(ItemStack::decode_network(&mut r).unwrap().is_empty());
        assert_eq!(r.remaining(), 0);
    }
}
