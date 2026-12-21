#![allow(clippy::collapsible_if)]
//! Item stacks and lightweight data components (`net.minecraft.world.item.ItemStack`).

use crate::core::{GameRegistries, GameplayTables};
use crate::nbt::{NbtCompound, NbtTag};
use crate::protocol::{PacketReader, PacketWriter, ProtocolError, Result};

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

    fn component_id(name: &str) -> u32 {
        GameplayTables::global()
            .data_component_type_id(name)
            .unwrap_or(u32::MAX)
    }

    fn sorted_enchantments(&self) -> Vec<(u16, u8)> {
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

    fn encode_custom_name(w: &mut PacketWriter, name: &str) -> Result<()> {
        let mut comp = NbtCompound::new();
        comp.insert("text", NbtTag::String(name.to_owned()));
        w.write_network_nbt(Some(&NbtTag::Compound(comp)))
    }

    fn decode_custom_name(r: &mut PacketReader<'_>) -> Result<Option<String>> {
        Ok(r.read_network_nbt()?.and_then(|tag| match tag {
            NbtTag::String(text) => Some(text),
            NbtTag::Compound(compound) => compound
                .get_string("text")
                .map(ToOwned::to_owned)
                .or_else(|| compound.get_string("value").map(ToOwned::to_owned)),
            _ => None,
        }))
    }

    fn encode_component_value(&self, name: &str, w: &mut PacketWriter) -> Result<bool> {
        match name {
            "minecraft:damage" => {
                if let Some(damage) = self.damage {
                    w.write_varint(damage);
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            "minecraft:max_damage" => {
                if let Some(max_damage) = self.max_damage {
                    w.write_varint(max_damage);
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            "minecraft:unbreakable" => Ok(self.unbreakable),
            "minecraft:custom_name" => {
                if let Some(name) = &self.custom_name {
                    Self::encode_custom_name(w, name)?;
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            "minecraft:enchantments" => {
                if self.enchantments.is_empty() {
                    Ok(false)
                } else {
                    let sorted = self.sorted_enchantments();
                    w.write_varint(sorted.len() as i32);
                    for (id, level) in sorted {
                        w.write_varint(i32::from(id));
                        w.write_varint(i32::from(level));
                    }
                    Ok(true)
                }
            }
            "minecraft:potion_contents" => {
                if let Some(potion) = &self.potion_id {
                    let tables = GameplayTables::global();
                    if let Some(id) = tables.potion_id(potion) {
                        w.write_bool(true);
                        w.write_varint(id as i32);
                    } else {
                        w.write_bool(false);
                    }
                    w.write_bool(false); // custom color
                    w.write_varint(0); // custom effects
                    w.write_bool(false); // custom name
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            _ => Ok(false),
        }
    }

    fn encode_components(&self, w: &mut PacketWriter) -> Result<()> {
        let present: Vec<&str> = [
            "minecraft:damage",
            "minecraft:max_damage",
            "minecraft:unbreakable",
            "minecraft:custom_name",
            "minecraft:enchantments",
            "minecraft:potion_contents",
        ]
        .into_iter()
        .filter(|name| match *name {
            "minecraft:damage" => self.damage.is_some(),
            "minecraft:max_damage" => self.max_damage.is_some(),
            "minecraft:unbreakable" => self.unbreakable,
            "minecraft:custom_name" => self.custom_name.is_some(),
            "minecraft:enchantments" => !self.enchantments.is_empty(),
            "minecraft:potion_contents" => self.potion_id.is_some(),
            _ => false,
        })
        .collect();
        w.write_varint(present.len() as i32);
        w.write_varint(0); // removed components
        for name in present {
            w.write_varint(Self::component_id(name) as i32);
            self.encode_component_value(name, w)?;
        }
        Ok(())
    }

    fn decode_component_value(&mut self, name: &str, r: &mut PacketReader<'_>) -> Result<bool> {
        match name {
            "minecraft:damage" => {
                self.damage = Some(r.read_varint()?);
            }
            "minecraft:max_damage" => {
                self.max_damage = Some(r.read_varint()?);
            }
            "minecraft:unbreakable" => {
                self.unbreakable = true;
            }
            "minecraft:custom_name" => {
                self.custom_name = Self::decode_custom_name(r)?;
            }
            "minecraft:enchantments" => {
                let count = r.read_varint()?.max(0) as usize;
                let mut list = Vec::with_capacity(count.min(256));
                for _ in 0..count {
                    let id = r.read_varint()?.clamp(0, u16::MAX as i32) as u16;
                    let level = r.read_varint()?.clamp(0, u8::MAX as i32) as u8;
                    list.push((id, level));
                }
                list.sort_by_key(|(id, _)| *id);
                self.enchantments = list;
            }
            "minecraft:potion_contents" => {
                let has_potion = r.read_bool()?;
                let potion = if has_potion {
                    let id = r.read_varint()?;
                    GameplayTables::global()
                        .potion_name(id as u32)
                        .map(ToOwned::to_owned)
                } else {
                    None
                };
                let _has_color = r.read_bool()?;
                if _has_color {
                    let _ = r.read_i32()?;
                }
                let effect_count = r.read_varint()?.max(0) as usize;
                for _ in 0..effect_count {
                    // MobEffectInstance stream codec is not needed for the lightweight component model;
                    // trusted traffic only emits empty lists. Consume the fields defensively if seen.
                    let _ = r.read_varint()?; // effect id
                    let _ = r.read_varint()?; // amplifier
                    let _ = r.read_varint()?; // duration
                    let _ = r.read_u8()?; // flags
                    let _ = r.read_bool()?; // hidden effect present
                }
                let _has_name = r.read_bool()?;
                if _has_name {
                    let _ = r.read_string(32767)?;
                }
                self.potion_id = potion;
            }
            _ => return Ok(false),
        }
        Ok(true)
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

    /// Encodes this stack in MC 26.3 trusted `ItemStack.OPTIONAL_STREAM_CODEC` format.
    pub fn encode_network(&self, w: &mut PacketWriter) {
        if self.is_empty() {
            w.write_varint(0);
            return;
        }
        w.write_varint(i32::from(self.count));
        w.write_varint(self.item_id as i32);
        let _ = self.components.encode_components(w);
    }

    /// Encodes the delimited untrusted variant (`DELIMITED_STREAM_CODEC`), each component value
    /// prefixed with its byte length.
    pub fn encode_network_untrusted(&self, w: &mut PacketWriter) {
        if self.is_empty() {
            w.write_varint(0);
            return;
        }
        w.write_varint(i32::from(self.count));
        w.write_varint(self.item_id as i32);
        let tables = GameplayTables::global();
        let present: Vec<&str> = [
            "minecraft:damage",
            "minecraft:max_damage",
            "minecraft:unbreakable",
            "minecraft:custom_name",
            "minecraft:enchantments",
            "minecraft:potion_contents",
        ]
        .into_iter()
        .filter(|name| match *name {
            "minecraft:damage" => self.components.damage.is_some(),
            "minecraft:max_damage" => self.components.max_damage.is_some(),
            "minecraft:unbreakable" => self.components.unbreakable,
            "minecraft:custom_name" => self.components.custom_name.is_some(),
            "minecraft:enchantments" => !self.components.enchantments.is_empty(),
            "minecraft:potion_contents" => self.components.potion_id.is_some(),
            _ => false,
        })
        .collect();
        w.write_varint(present.len() as i32);
        w.write_varint(0);
        for name in present {
            let mut tmp = PacketWriter::new();
            let _ = self.components.encode_component_value(name, &mut tmp);
            w.write_varint(tables.data_component_type_id(name).unwrap_or(0) as i32);
            w.write_byte_array(tmp.as_slice());
        }
    }

    /// Decodes an `ItemStack` from MC 26.3 trusted `OPTIONAL_STREAM_CODEC` format.
    pub fn decode_network_trusted(r: &mut PacketReader<'_>) -> Result<Self> {
        let count = r.read_varint()?;
        if count <= 0 {
            return Ok(Self::empty());
        }
        let item_id = r.read_varint()? as u32;
        let positive = r.read_varint()?.max(0) as usize;
        let negative = r.read_varint()?.max(0) as usize;
        let mut stack = Self::new(item_id, count.min(i32::from(u8::MAX)) as u8);
        let tables = GameplayTables::global();
        for _ in 0..positive {
            let type_id = r.read_varint()? as u32;
            let name = tables.data_component_type_name(type_id).ok_or_else(|| {
                ProtocolError::InvalidData(format!("unknown data component {type_id}"))
            })?;
            let handled = stack.components.decode_component_value(name, r)?;
            if !handled {
                return Err(ProtocolError::InvalidData(format!(
                    "unsupported data component {name}"
                )));
            }
        }
        for _ in 0..negative {
            let _type_id = r.read_varint()?;
        }
        Ok(stack)
    }

    /// Decodes the delimited untrusted variant used by `ServerboundSetCreativeModeSlot`.
    /// Unknown components are skipped by their byte-length prefix.
    pub fn decode_network_untrusted(r: &mut PacketReader<'_>) -> Result<Self> {
        let count = r.read_varint()?;
        if count <= 0 {
            return Ok(Self::empty());
        }
        let item_id = r.read_varint()? as u32;
        let positive = r.read_varint()?.max(0) as usize;
        let negative = r.read_varint()?.max(0) as usize;
        let mut stack = Self::new(item_id, count.min(i32::from(u8::MAX)) as u8);
        let tables = GameplayTables::global();
        for _ in 0..positive {
            let type_id = r.read_varint()? as u32;
            let len = r.read_varint()?;
            if len < 0 {
                return Err(ProtocolError::NegativeLength(len));
            }
            let bytes = r.read_bytes(len as usize)?;
            let Some(name) = tables.data_component_type_name(type_id) else {
                continue;
            };
            let mut sub = PacketReader::new(&bytes);
            let _ = stack.components.decode_component_value(name, &mut sub)?;
        }
        for _ in 0..negative {
            let _type_id = r.read_varint()?;
            // Removed component IDs have no length prefix.
        }
        Ok(stack)
    }

    /// Backwards-compatible alias for the trusted network decoder.
    pub fn decode_network(r: &mut PacketReader<'_>) -> Result<Self> {
        Self::decode_network_trusted(r)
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

    fn complex_sword() -> ItemStack {
        let mut sword = ItemStack::from_name("minecraft:diamond_sword", 1).unwrap();
        sword.components.damage = Some(42);
        sword.components.max_damage = Some(1561);
        sword.components.unbreakable = true;
        sword.components.custom_name = Some("Excalibur".to_owned());
        let sharpness = GameplayTables::global()
            .enchantment_id("minecraft:sharpness")
            .unwrap();
        sword.components.enchantments = vec![(sharpness as u16, 5)];
        sword
    }

    #[test]
    fn trusted_untrusted_and_nbt_roundtrip() {
        let sword = complex_sword();
        let mut w = PacketWriter::new();
        sword.encode_network(&mut w);
        let mut r = PacketReader::new(w.as_slice());
        assert_eq!(ItemStack::decode_network_trusted(&mut r).unwrap(), sword);

        let mut w = PacketWriter::new();
        sword.encode_network_untrusted(&mut w);
        let mut r = PacketReader::new(w.as_slice());
        assert_eq!(ItemStack::decode_network_untrusted(&mut r).unwrap(), sword);

        let nbt = sword.to_nbt();
        assert_eq!(ItemStack::from_nbt(&nbt).unwrap(), sword);
    }

    #[test]
    fn untrusted_skips_unknown_delimited_component() {
        let sword = complex_sword();
        let mut w = PacketWriter::new();
        // count, item_id, positive=2, negative=0
        w.write_varint(1);
        w.write_varint(sword.item_id as i32);
        w.write_varint(2);
        w.write_varint(0);
        // Unknown future component with 3 byte payload
        w.write_varint(9999);
        w.write_byte_array(&[1, 2, 3]);
        // Known custom_name component
        let mut tmp = PacketWriter::new();
        ItemComponents::encode_custom_name(&mut tmp, "Excalibur").unwrap();
        w.write_varint(ItemComponents::component_id("minecraft:custom_name") as i32);
        w.write_byte_array(tmp.as_slice());

        let mut r = PacketReader::new(w.as_slice());
        let decoded = ItemStack::decode_network_untrusted(&mut r).unwrap();
        assert_eq!(decoded.components.custom_name.as_deref(), Some("Excalibur"));
        assert_eq!(r.remaining(), 0);
    }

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
