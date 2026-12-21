//! MC 26.3 network wire codecs for `ItemStack` and `ItemComponents`
//! (`ItemStack.OPTIONAL_STREAM_CODEC` / `DELIMITED_STREAM_CODEC`).

use crate::core::GameplayTables;
use crate::entity::{ItemComponents, ItemStack};
use crate::nbt::{NbtCompound, NbtTag};

use super::codec::{PacketReader, PacketWriter};
use super::error::{ProtocolError, Result};

fn component_id(name: &str) -> u32 {
    GameplayTables::global()
        .data_component_type_id(name)
        .unwrap_or(u32::MAX)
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

impl ItemComponents {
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
                    encode_custom_name(w, name)?;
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
            w.write_varint(component_id(name) as i32);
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
                self.custom_name = decode_custom_name(r)?;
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

impl ItemStack {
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
        encode_custom_name(&mut tmp, "Excalibur").unwrap();
        w.write_varint(component_id("minecraft:custom_name") as i32);
        w.write_byte_array(tmp.as_slice());

        let mut r = PacketReader::new(w.as_slice());
        let decoded = ItemStack::decode_network_untrusted(&mut r).unwrap();
        assert_eq!(decoded.components.custom_name.as_deref(), Some("Excalibur"));
        assert_eq!(r.remaining(), 0);
    }
}
