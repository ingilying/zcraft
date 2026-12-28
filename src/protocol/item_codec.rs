//! MC 26.3 network wire codecs for `ItemStack` and `ItemComponents`
//! (`ItemStack.OPTIONAL_STREAM_CODEC` / `DELIMITED_STREAM_CODEC`).

use crate::core::GameplayTables;
use crate::entity::item::{BannerLayer, BannerPattern, DYES};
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

use crate::entity::aquatic;
const KNOWN_COMPONENTS: &[&str] = &[
    "minecraft:damage",
    "minecraft:max_damage",
    "minecraft:unbreakable",
    "minecraft:custom_name",
    "minecraft:enchantments",
    "minecraft:potion_contents",
    "minecraft:lore",
    "minecraft:stored_enchantments",
    "minecraft:dyed_color",
    "minecraft:banner_patterns",
    "minecraft:custom_data",
    "minecraft:bucket_entity_data",
    aquatic::SIZE,
    aquatic::AXOLOTL,
    aquatic::PATTERN,
    aquatic::BASE,
    aquatic::COLOR,
    "minecraft:max_stack_size",
    "minecraft:repair_cost",
    "minecraft:fireworks",
];

const FIREWORK_SHAPES: [&str; 5] = ["small_ball", "large_ball", "star", "creeper", "burst"];

fn write_fireworks(w: &mut PacketWriter, data: &NbtCompound) {
    w.write_varint(i32::from(
        data.get_byte("flight_duration").unwrap_or(0) as u8
    ));
    let effects = data.get_list("explosions").unwrap_or_default();
    w.write_varint(effects.len().min(256) as i32);
    for effect in effects.iter().take(256) {
        let empty = NbtCompound::new();
        let effect = if let NbtTag::Compound(c) = effect {
            c
        } else {
            &empty
        };
        let shape = effect.get_string("shape").unwrap_or("small_ball");
        w.write_varint(
            FIREWORK_SHAPES
                .iter()
                .position(|s| *s == shape)
                .unwrap_or_default() as i32,
        );
        for key in ["colors", "fade_colors"] {
            if let Some(NbtTag::IntArray(colors)) = effect.get(key) {
                w.write_varint(colors.len() as i32);
                for color in colors {
                    w.write_i32(*color);
                }
            } else {
                w.write_varint(0);
            }
        }
        for key in ["has_trail", "has_twinkle"] {
            w.write_bool(effect.get_byte(key).unwrap_or(0) != 0);
        }
    }
}

fn read_fireworks(r: &mut PacketReader<'_>) -> Result<NbtCompound> {
    let mut data = NbtCompound::new();
    let duration = r.read_varint()?;
    let count = r.read_varint()?;
    if !(0..=255).contains(&duration) || !(0..=256).contains(&count) {
        return Err(ProtocolError::InvalidData(
            "invalid fireworks component".into(),
        ));
    }
    data.insert("flight_duration", NbtTag::Byte(duration as i8));
    let mut effects = Vec::new();
    for _ in 0..count {
        let mut effect = NbtCompound::new();
        let shape = FIREWORK_SHAPES
            .get(r.read_varint()? as usize)
            .ok_or_else(|| ProtocolError::InvalidData("invalid firework shape".into()))?;
        effect.insert("shape", NbtTag::String((*shape).into()));
        for key in ["colors", "fade_colors"] {
            let n = r.read_varint()? as usize;
            if n > r.remaining() / 4 {
                return Err(ProtocolError::InvalidData(
                    "invalid firework color count".into(),
                ));
            }
            if n > 0 {
                effect.insert(
                    key,
                    NbtTag::IntArray((0..n).map(|_| r.read_i32()).collect::<Result<Vec<_>>>()?),
                );
            }
        }
        for key in ["has_trail", "has_twinkle"] {
            if r.read_bool()? {
                effect.insert(key, NbtTag::Byte(1));
            }
        }
        effects.push(NbtTag::Compound(effect));
    }
    if !effects.is_empty() {
        data.insert("explosions", NbtTag::List(effects));
    }
    Ok(data)
}

impl ItemComponents {
    fn has_named_component(&self, name: &str) -> bool {
        match name {
            "minecraft:damage" => self.damage.is_some(),
            "minecraft:max_damage" => self.max_damage.is_some(),
            "minecraft:unbreakable" => self.unbreakable,
            "minecraft:custom_name" => self.custom_name.is_some(),
            "minecraft:enchantments" => !self.enchantments.is_empty(),
            "minecraft:potion_contents" => self.potion_id.is_some(),
            "minecraft:lore" => !self.lore.is_empty(),
            "minecraft:stored_enchantments" => !self.stored_enchantments.is_empty(),
            "minecraft:dyed_color" => self.dyed_color.is_some(),
            "minecraft:banner_patterns" => !self.banner_patterns.is_empty(),
            "minecraft:custom_data" => self.custom_data.is_some(),
            "minecraft:bucket_entity_data" => self.bucket_entity_data.is_some(),
            "minecraft:max_stack_size" => self.max_stack_size.is_some(),
            "minecraft:repair_cost" => self.repair_cost.is_some(),
            "minecraft:fireworks" => self.fireworks.is_some(),
            _ => self.aquatic_variants.get(name).is_some(),
        }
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
            "minecraft:lore" => {
                if self.lore.is_empty() {
                    Ok(false)
                } else {
                    w.write_varint(self.lore.len().min(256) as i32);
                    for line in self.lore.iter().take(256) {
                        encode_custom_name(w, line)?;
                    }
                    Ok(true)
                }
            }
            "minecraft:stored_enchantments" => {
                if self.stored_enchantments.is_empty() {
                    Ok(false)
                } else {
                    let sorted = self.sorted_stored_enchantments();
                    w.write_varint(sorted.len() as i32);
                    for (id, level) in sorted {
                        w.write_varint(i32::from(id));
                        w.write_varint(i32::from(level));
                    }
                    Ok(true)
                }
            }
            "minecraft:banner_patterns" => {
                w.write_varint(self.banner_patterns.len() as i32);
                for layer in &self.banner_patterns {
                    match &layer.pattern {
                        BannerPattern::Registered(id) => w.write_varint(*id as i32 + 1),
                        BannerPattern::Direct { asset, translation } => {
                            w.write_varint(0);
                            w.write_string(asset);
                            w.write_string(translation);
                        }
                    }
                    w.write_varint(layer.color.into());
                }
                Ok(true)
            }
            "minecraft:dyed_color" => {
                if let Some(rgb) = self.dyed_color {
                    w.write_i32(rgb);
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            "minecraft:custom_data" | "minecraft:bucket_entity_data" => {
                let value = if name == "minecraft:bucket_entity_data" {
                    self.bucket_entity_data.as_deref()
                } else {
                    self.custom_data.as_ref()
                };
                if let Some(custom) = value {
                    w.write_network_nbt(Some(&NbtTag::Compound(custom.clone())))?;
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            "minecraft:max_stack_size" => {
                if let Some(max_stack) = self.max_stack_size {
                    w.write_varint(max_stack.clamp(1, 99));
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            "minecraft:repair_cost" => {
                if let Some(cost) = self.repair_cost {
                    w.write_varint(cost.max(0));
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            "minecraft:fireworks" => {
                if let Some(data) = &self.fireworks {
                    write_fireworks(w, data);
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            _ => {
                if let Some(id) = self.aquatic_variants.get(name) {
                    w.write_varint(id);
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        }
    }

    fn encode_components(&self, w: &mut PacketWriter) -> Result<()> {
        let present: Vec<&str> = KNOWN_COMPONENTS
            .iter()
            .copied()
            .filter(|name| self.has_named_component(name))
            .collect();
        w.write_varint((present.len() + self.raw_unknown.len()) as i32);
        w.write_varint(self.removed_components.len() as i32);
        for name in present {
            w.write_varint(component_id(name) as i32);
            self.encode_component_value(name, w)?;
        }
        for (type_id, raw_bytes) in &self.raw_unknown {
            w.write_varint(*type_id as i32);
            w.write_raw_bytes(raw_bytes);
        }
        for &removed_id in &self.removed_components {
            w.write_varint(removed_id as i32);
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
            "minecraft:lore" => {
                let count = r.read_varint()?.clamp(0, 256) as usize;
                let mut lines = Vec::with_capacity(count);
                for _ in 0..count {
                    lines.push(decode_custom_name(r)?.unwrap_or_default());
                }
                self.lore = lines;
            }
            "minecraft:stored_enchantments" => {
                let count = r.read_varint()?.max(0) as usize;
                let mut list = Vec::with_capacity(count.min(256));
                for _ in 0..count {
                    let id = r.read_varint()?.clamp(0, u16::MAX as i32) as u16;
                    let level = r.read_varint()?.clamp(0, u8::MAX as i32) as u8;
                    list.push((id, level));
                }
                list.sort_by_key(|(id, _)| *id);
                self.stored_enchantments = list;
            }
            "minecraft:banner_patterns" => {
                let count = r.read_varint()?;
                if !(0..=256).contains(&count) {
                    return Err(ProtocolError::InvalidData(
                        "invalid banner layer count".into(),
                    ));
                }
                let mut layers = Vec::new();
                for _ in 0..count {
                    let id = r.read_varint()?;
                    let pattern = if id == 0 {
                        BannerPattern::Direct {
                            asset: r.read_string(32767)?,
                            translation: r.read_string(32767)?,
                        }
                    } else if id > 0 && id as usize <= BannerLayer::registry().len() {
                        BannerPattern::Registered((id - 1) as u32)
                    } else {
                        return Err(ProtocolError::InvalidData("invalid banner pattern".into()));
                    };
                    let color = r.read_varint()?;
                    if color as usize >= DYES.len() {
                        return Err(ProtocolError::InvalidData("invalid banner dye".into()));
                    }
                    layers.push(BannerLayer {
                        pattern,
                        color: color as u8,
                    });
                }
                self.banner_patterns = layers;
            }
            "minecraft:dyed_color" => {
                self.dyed_color = Some(r.read_i32()?);
            }
            "minecraft:custom_data" | "minecraft:bucket_entity_data" => {
                if let Some(NbtTag::Compound(comp)) = r.read_network_nbt()? {
                    if name == "minecraft:bucket_entity_data" {
                        self.bucket_entity_data = Some(Box::new(comp));
                    } else {
                        self.custom_data = Some(comp);
                    }
                }
            }
            "minecraft:max_stack_size" => {
                self.max_stack_size = Some(r.read_varint()?);
            }
            "minecraft:repair_cost" => {
                self.repair_cost = Some(r.read_varint()?);
            }
            "minecraft:fireworks" => self.fireworks = Some(Box::new(read_fireworks(r)?)),
            _ if aquatic::AquaticVariants::known(name) => {
                self.aquatic_variants.set(name, r.read_varint()?);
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
        if !self.has_components() {
            w.write_varint(0);
            w.write_varint(0);
            return;
        }
        let _ = self.components().encode_components(w);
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
        let comp = self.components();
        let tables = GameplayTables::global();
        let present: Vec<&str> = KNOWN_COMPONENTS
            .iter()
            .copied()
            .filter(|name| comp.has_named_component(name))
            .collect();
        w.write_varint((present.len() + comp.raw_unknown.len()) as i32);
        w.write_varint(comp.removed_components.len() as i32);
        for name in present {
            let mut tmp = PacketWriter::new();
            let _ = comp.encode_component_value(name, &mut tmp);
            w.write_varint(tables.data_component_type_id(name).unwrap_or(0) as i32);
            w.write_byte_array(tmp.as_slice());
        }
        for (type_id, raw_bytes) in &comp.raw_unknown {
            w.write_varint(*type_id as i32);
            w.write_byte_array(raw_bytes);
        }
        for &removed_id in &comp.removed_components {
            w.write_varint(removed_id as i32);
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
        if positive == 0 && negative == 0 {
            return Ok(stack);
        }
        let tables = GameplayTables::global();
        let comp = stack.components_mut();
        for _ in 0..positive {
            let type_id = r.read_varint()? as u32;
            let name = tables.data_component_type_name(type_id).ok_or_else(|| {
                ProtocolError::InvalidData(format!("unknown data component {type_id}"))
            })?;
            let handled = comp.decode_component_value(name, r)?;
            if !handled {
                return Err(ProtocolError::InvalidData(format!(
                    "unsupported data component {name}"
                )));
            }
        }
        for _ in 0..negative {
            let type_id = r.read_varint()? as u32;
            comp.removed_components.push(type_id);
        }
        Ok(stack)
    }

    /// Decodes the delimited untrusted variant used by `ServerboundSetCreativeModeSlot`.
    /// Unknown components are preserved verbatim in `raw_unknown` for lossless passthrough.
    pub fn decode_network_untrusted(r: &mut PacketReader<'_>) -> Result<Self> {
        let count = r.read_varint()?;
        if count <= 0 {
            return Ok(Self::empty());
        }
        let item_id = r.read_varint()? as u32;
        let positive = r.read_varint()?.max(0) as usize;
        let negative = r.read_varint()?.max(0) as usize;
        let mut stack = Self::new(item_id, count.min(i32::from(u8::MAX)) as u8);
        if positive == 0 && negative == 0 {
            return Ok(stack);
        }
        let tables = GameplayTables::global();
        let comp = stack.components_mut();
        for _ in 0..positive {
            let type_id = r.read_varint()? as u32;
            let len = r.read_varint()?;
            if len < 0 {
                return Err(ProtocolError::NegativeLength(len));
            }
            let bytes = r.read_bytes(len as usize)?;
            let Some(name) = tables.data_component_type_name(type_id) else {
                comp.raw_unknown.push((type_id, bytes));
                continue;
            };
            let mut sub = PacketReader::new(&bytes);
            if !comp.decode_component_value(name, &mut sub)? {
                comp.raw_unknown.push((type_id, bytes));
            }
        }
        for _ in 0..negative {
            let type_id = r.read_varint()? as u32;
            comp.removed_components.push(type_id);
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
        let comp = sword.components_mut();
        comp.damage = Some(42);
        comp.max_damage = Some(1561);
        comp.unbreakable = true;
        comp.custom_name = Some("Excalibur".to_owned());
        let sharpness = GameplayTables::global()
            .enchantment_id("minecraft:sharpness")
            .unwrap();
        comp.enchantments = vec![(sharpness as u16, 5)];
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
    fn untrusted_preserves_unknown_delimited_component_losslessly() {
        let sword = complex_sword();
        let mut w = PacketWriter::new();
        // count, item_id, positive=2, negative=1
        w.write_varint(1);
        w.write_varint(sword.item_id as i32);
        w.write_varint(2);
        w.write_varint(1);
        // Unknown future component with 3 byte payload
        w.write_varint(9999);
        w.write_byte_array(&[1, 2, 3]);
        // Known custom_name component
        let mut tmp = PacketWriter::new();
        encode_custom_name(&mut tmp, "Excalibur").unwrap();
        w.write_varint(component_id("minecraft:custom_name") as i32);
        w.write_byte_array(tmp.as_slice());
        // Removed component id
        let lore_id = component_id("minecraft:lore");
        w.write_varint(lore_id as i32);

        let mut r = PacketReader::new(w.as_slice());
        let decoded = ItemStack::decode_network_untrusted(&mut r).unwrap();
        assert_eq!(
            decoded.components().custom_name.as_deref(),
            Some("Excalibur")
        );
        assert_eq!(
            decoded.components().raw_unknown,
            vec![(9999, vec![1, 2, 3])]
        );
        assert_eq!(decoded.components().removed_components, vec![lore_id]);
        assert_eq!(r.remaining(), 0);

        // Re-encoding untrusted preserves both unknown bytes and removed components.
        let mut w2 = PacketWriter::new();
        decoded.encode_network_untrusted(&mut w2);
        let mut r2 = PacketReader::new(w2.as_slice());
        let decoded2 = ItemStack::decode_network_untrusted(&mut r2).unwrap();
        assert_eq!(decoded2, decoded);
        assert_eq!(r2.remaining(), 0);
    }

    #[test]
    fn rocket_duration_and_explosions_roundtrip() {
        let mut rocket = ItemStack::from_name("minecraft:firework_rocket", 1).unwrap();
        let mut data = NbtCompound::new();
        data.insert("flight_duration", NbtTag::Byte(3));
        let mut star = NbtCompound::new();
        star.insert("shape", NbtTag::String("star".into()));
        star.insert("colors", NbtTag::IntArray(vec![0xabcdef]));
        star.insert("has_trail", NbtTag::Byte(1));
        data.insert("explosions", NbtTag::List(vec![NbtTag::Compound(star)]));
        rocket.components_mut().fireworks = Some(Box::new(data));
        let mut w = PacketWriter::new();
        rocket.encode_network(&mut w);
        assert_eq!(
            ItemStack::decode_network_trusted(&mut PacketReader::new(w.as_slice())).unwrap(),
            rocket
        );
        let mut w = PacketWriter::new();
        rocket.encode_network_untrusted(&mut w);
        assert_eq!(
            ItemStack::decode_network_untrusted(&mut PacketReader::new(w.as_slice())).unwrap(),
            rocket
        );
        assert_eq!(ItemStack::from_nbt(&rocket.to_nbt()).unwrap(), rocket);
    }

    #[test]
    fn extended_components_roundtrip_trusted_untrusted_and_nbt() {
        let mut book = ItemStack::from_name("minecraft:leather_chestplate", 1).unwrap();
        let tables = GameplayTables::global();
        let mending = tables.enchantment_id("minecraft:mending").unwrap() as u16;
        let comp = book.components_mut();
        comp.lore = vec!["Forged in ZCraft".to_owned(), "MC 26.3".to_owned()];
        comp.stored_enchantments = vec![(mending, 1)];
        comp.dyed_color = Some(0x3366CC);
        comp.banner_patterns = vec![
            BannerLayer {
                pattern: BannerPattern::Registered(2),
                color: 5,
            },
            BannerLayer {
                pattern: BannerPattern::Direct {
                    asset: "minecraft:stripe".into(),
                    translation: "stripe".into(),
                },
                color: 12,
            },
        ];
        let mut custom = NbtCompound::new();
        custom.insert("zcraft_tag", NbtTag::Int(777));
        comp.custom_data = Some(custom);
        let mut fish = NbtCompound::new();
        fish.insert("Health", NbtTag::Float(2.5));
        comp.bucket_entity_data = Some(Box::new(fish));
        for (name, value) in [
            (aquatic::SIZE, 2),
            (aquatic::AXOLOTL, 4),
            (aquatic::PATTERN, 0x501),
            (aquatic::BASE, 14),
            (aquatic::COLOR, 8),
        ] {
            assert!(comp.aquatic_variants.set(name, value));
        }
        assert!(!comp.aquatic_variants.set(aquatic::PATTERN, 2));
        assert_eq!(
            comp.to_nbt().unwrap().get_string(aquatic::PATTERN),
            Some("clayfish")
        );
        comp.max_stack_size = Some(16);
        comp.repair_cost = Some(3);
        comp.removed_components = vec![component_id("minecraft:attribute_modifiers")];

        let mut w = PacketWriter::new();
        book.encode_network(&mut w);
        let mut r = PacketReader::new(w.as_slice());
        assert_eq!(ItemStack::decode_network_trusted(&mut r).unwrap(), book);
        assert_eq!(r.remaining(), 0);

        let mut w = PacketWriter::new();
        book.encode_network_untrusted(&mut w);
        let mut r = PacketReader::new(w.as_slice());
        assert_eq!(ItemStack::decode_network_untrusted(&mut r).unwrap(), book);
        assert_eq!(r.remaining(), 0);

        let nbt = book.to_nbt();
        assert_eq!(ItemStack::from_nbt(&nbt).unwrap(), book);
    }
}
