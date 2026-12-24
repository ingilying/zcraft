#![allow(clippy::large_enum_variant)]
//! Block entities (`Chest`, `Sign`, `Furnace`) and Anvil NBT serialization
//! (`net.minecraft.world.level.block.entity`).

use std::collections::BTreeMap;

use crate::core::BlockPos;
use crate::entity::ItemStack;
use crate::nbt::{NbtCompound, NbtTag};

/// Core block entity variants persisted in Anvil `block_entities` lists.
#[derive(Debug, Clone, PartialEq)]
pub enum BlockEntity {
    Chest {
        /// Sparse slot map (`0..27`) -> `ItemStack`.
        items: BTreeMap<u8, ItemStack>,
    },
    Sign {
        front_lines: [String; 4],
        back_lines: [String; 4],
    },
    Furnace {
        burn_time: i16,
        cook_time: i16,
        /// `0 = input`, `1 = fuel`, `2 = output`.
        items: [ItemStack; 3],
    },
    Hopper {
        items: [ItemStack; 5],
    },
    BrewingStand {
        brew_time: i16,
        fuel: u8,
        /// `0..=2` bottles, `3` ingredient, `4` blaze powder fuel.
        items: [ItemStack; 5],
    },
    Beacon {
        primary_effect: Option<i32>,
        secondary_effect: Option<i32>,
    },
}

impl BlockEntity {
    pub fn into_item_contents(self) -> Vec<ItemStack> {
        match self {
            Self::Chest { items } => items.into_values().collect(),
            Self::Furnace { items, .. } => items.to_vec(),
            Self::Hopper { items } | Self::BrewingStand { items, .. } => items.to_vec(),
            Self::Sign { .. } | Self::Beacon { .. } => Vec::new(),
        }
    }

    pub fn new_chest() -> Self {
        Self::Chest {
            items: BTreeMap::new(),
        }
    }

    pub fn new_sign() -> Self {
        Self::Sign {
            front_lines: Default::default(),
            back_lines: Default::default(),
        }
    }

    pub fn new_furnace() -> Self {
        Self::Furnace {
            burn_time: 0,
            cook_time: 0,
            items: [ItemStack::empty(), ItemStack::empty(), ItemStack::empty()],
        }
    }

    pub fn new_hopper() -> Self {
        Self::Hopper {
            items: std::array::from_fn(|_| ItemStack::empty()),
        }
    }

    pub fn new_brewing_stand() -> Self {
        Self::BrewingStand {
            brew_time: 0,
            fuel: 0,
            items: std::array::from_fn(|_| ItemStack::empty()),
        }
    }

    pub fn new_beacon() -> Self {
        Self::Beacon {
            primary_effect: None,
            secondary_effect: None,
        }
    }

    pub fn id(&self) -> &'static str {
        match self {
            Self::Chest { .. } => "minecraft:chest",
            Self::Sign { .. } => "minecraft:sign",
            Self::Furnace { .. } => "minecraft:furnace",
            Self::Hopper { .. } => "minecraft:hopper",
            Self::BrewingStand { .. } => "minecraft:brewing_stand",
            Self::Beacon { .. } => "minecraft:beacon",
        }
    }

    /// Serializes this block entity to standard Anvil NBT (`id`, `x`, `y`, `z`, payload).
    pub fn to_nbt(&self, pos: BlockPos) -> NbtCompound {
        let mut tag = NbtCompound::new();
        tag.insert("id", NbtTag::String(self.id().to_owned()));
        tag.insert("x", NbtTag::Int(pos.x));
        tag.insert("y", NbtTag::Int(pos.y));
        tag.insert("z", NbtTag::Int(pos.z));

        match self {
            Self::Chest { items } => {
                let list = items
                    .iter()
                    .filter(|(_, s)| !s.is_empty())
                    .map(|(&slot, stack)| NbtTag::Compound(item_slot_to_nbt(slot, stack)))
                    .collect();
                tag.insert("Items", NbtTag::List(list));
            }
            Self::Sign {
                front_lines,
                back_lines,
            } => {
                tag.insert(
                    "front_text",
                    NbtTag::Compound(sign_side_to_nbt(front_lines)),
                );
                tag.insert("back_text", NbtTag::Compound(sign_side_to_nbt(back_lines)));
            }
            Self::Furnace {
                burn_time,
                cook_time,
                items,
            } => {
                tag.insert("lit_time_remaining", NbtTag::Short(*burn_time));
                tag.insert("cooking_time_spent", NbtTag::Short(*cook_time));
                let list = items
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| !s.is_empty())
                    .map(|(slot, stack)| NbtTag::Compound(item_slot_to_nbt(slot as u8, stack)))
                    .collect();
                tag.insert("Items", NbtTag::List(list));
            }
            Self::Hopper { items } => {
                let list = items
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| !s.is_empty())
                    .map(|(slot, stack)| NbtTag::Compound(item_slot_to_nbt(slot as u8, stack)))
                    .collect();
                tag.insert("Items", NbtTag::List(list));
            }
            Self::BrewingStand {
                brew_time,
                fuel,
                items,
            } => {
                tag.insert("BrewTime", NbtTag::Short(*brew_time));
                tag.insert("Fuel", NbtTag::Byte(*fuel as i8));
                let list = items
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| !s.is_empty())
                    .map(|(slot, stack)| NbtTag::Compound(item_slot_to_nbt(slot as u8, stack)))
                    .collect();
                tag.insert("Items", NbtTag::List(list));
            }
            Self::Beacon {
                primary_effect,
                secondary_effect,
            } => {
                if let Some(p) = primary_effect {
                    tag.insert("primary_effect", NbtTag::Int(*p));
                }
                if let Some(s) = secondary_effect {
                    tag.insert("secondary_effect", NbtTag::Int(*s));
                }
            }
        }
        tag
    }

    /// Deserializes a block entity from Anvil NBT, returning `(BlockPos, BlockEntity)`.
    pub fn from_nbt(tag: &NbtCompound) -> Option<(BlockPos, Self)> {
        let id = tag.get_string("id")?;
        let pos = BlockPos::new(tag.get_int("x")?, tag.get_int("y")?, tag.get_int("z")?);

        let entity = match id {
            "minecraft:chest" => {
                let mut items = BTreeMap::new();
                if let Some(list) = tag.get_list("Items") {
                    for entry in list {
                        if let NbtTag::Compound(c) = entry
                            && let Some((slot, stack)) = item_slot_from_nbt(c)
                        {
                            items.insert(slot, stack);
                        }
                    }
                }
                Self::Chest { items }
            }
            "minecraft:sign" => {
                let front_lines = tag
                    .get_compound("front_text")
                    .map(sign_side_from_nbt)
                    .unwrap_or_default();
                let back_lines = tag
                    .get_compound("back_text")
                    .map(sign_side_from_nbt)
                    .unwrap_or_default();
                Self::Sign {
                    front_lines,
                    back_lines,
                }
            }
            "minecraft:furnace" => {
                let burn_time = tag.get_short("lit_time_remaining").unwrap_or(0);
                let cook_time = tag.get_short("cooking_time_spent").unwrap_or(0);
                let mut items = [ItemStack::empty(), ItemStack::empty(), ItemStack::empty()];
                if let Some(list) = tag.get_list("Items") {
                    for entry in list {
                        if let NbtTag::Compound(c) = entry
                            && let Some((slot, stack)) = item_slot_from_nbt(c)
                            && (slot as usize) < 3
                        {
                            items[slot as usize] = stack;
                        }
                    }
                }
                Self::Furnace {
                    burn_time,
                    cook_time,
                    items,
                }
            }
            "minecraft:hopper" => {
                let mut items: [ItemStack; 5] = std::array::from_fn(|_| ItemStack::empty());
                if let Some(list) = tag.get_list("Items") {
                    for entry in list {
                        if let NbtTag::Compound(c) = entry
                            && let Some((slot, stack)) = item_slot_from_nbt(c)
                            && (slot as usize) < 5
                        {
                            items[slot as usize] = stack;
                        }
                    }
                }
                Self::Hopper { items }
            }
            "minecraft:brewing_stand" => {
                let brew_time = tag.get_short("BrewTime").unwrap_or(0);
                let fuel = tag.get_byte("Fuel").unwrap_or(0) as u8;
                let mut items: [ItemStack; 5] = std::array::from_fn(|_| ItemStack::empty());
                if let Some(list) = tag.get_list("Items") {
                    for entry in list {
                        if let NbtTag::Compound(c) = entry
                            && let Some((slot, stack)) = item_slot_from_nbt(c)
                            && (slot as usize) < 5
                        {
                            items[slot as usize] = stack;
                        }
                    }
                }
                Self::BrewingStand {
                    brew_time,
                    fuel,
                    items,
                }
            }
            "minecraft:beacon" => Self::Beacon {
                primary_effect: tag.get_int("primary_effect"),
                secondary_effect: tag.get_int("secondary_effect"),
            },
            _ => return None,
        };

        Some((pos, entity))
    }
}

fn item_slot_to_nbt(slot: u8, stack: &ItemStack) -> NbtCompound {
    let mut c = stack.to_nbt();
    c.insert("Slot", NbtTag::Byte(slot as i8));
    c
}

fn item_slot_from_nbt(c: &NbtCompound) -> Option<(u8, ItemStack)> {
    let slot = c.get_byte("Slot")? as u8;
    let stack = ItemStack::from_nbt(c)?;
    Some((slot, stack))
}

fn sign_side_to_nbt(lines: &[String; 4]) -> NbtCompound {
    let mut c = NbtCompound::new();
    // All 4 entries must share the same NBT tag type (`TAG_String`) so binary `TAG_List`
    // serialization stays homogeneous even when only 1..=3 lines are non-empty; MC 26.3
    // `SignText.CODEC` (`ComponentSerialization.CODEC.listOf(4, 4)`) decodes plain strings
    // directly into literal `Component`s.
    let messages = lines.iter().cloned().map(NbtTag::String).collect();
    c.insert("messages", NbtTag::List(messages));
    c.insert("color", NbtTag::String("black".to_owned()));
    c.insert("has_glowing_text", NbtTag::Byte(0));
    c
}

fn sign_side_from_nbt(c: &NbtCompound) -> [String; 4] {
    let mut lines: [String; 4] = Default::default();
    if let Some(list) = c.get_list("messages") {
        for (i, item) in list.iter().take(4).enumerate() {
            match item {
                NbtTag::String(s) => lines[i] = s.clone(),
                NbtTag::Compound(comp) => {
                    lines[i] = comp.get_string("text").unwrap_or_default().to_owned();
                }
                _ => {}
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_entities_nbt_roundtrip() {
        let pos = BlockPos::new(10, 64, -5);

        let mut chest = BlockEntity::new_chest();
        if let BlockEntity::Chest { items } = &mut chest {
            items.insert(0, ItemStack::from_name("minecraft:diamond", 12).unwrap());
            items.insert(26, ItemStack::from_name("minecraft:stone", 64).unwrap());
        }
        assert_eq!(
            BlockEntity::from_nbt(&chest.to_nbt(pos)),
            Some((pos, chest))
        );

        let sign = BlockEntity::Sign {
            front_lines: [
                "Welcome".to_owned(),
                "to ZCraft".to_owned(),
                String::new(),
                String::new(),
            ],
            back_lines: Default::default(),
        };
        let sign_nbt = sign.to_nbt(pos);
        assert_eq!(BlockEntity::from_nbt(&sign_nbt), Some((pos, sign.clone())));
        // Binary network & Zlib NBT serialization must succeed even with mixed empty/non-empty lines.
        let mut net_bytes = Vec::new();
        crate::nbt::write_network_root(&mut net_bytes, Some(&NbtTag::Compound(sign_nbt.clone())))
            .expect("mixed-line sign must serialize to network NBT");
        let mut cursor = net_bytes.as_slice();
        let Some(NbtTag::Compound(decoded_net)) =
            crate::nbt::read_network_root(&mut cursor, &mut crate::nbt::NbtAccounter::unlimited())
                .unwrap()
        else {
            panic!("expected compound root");
        };
        assert_eq!(
            BlockEntity::from_nbt(&decoded_net),
            Some((pos, sign.clone()))
        );
        let zlib = crate::nbt::write_zlib_named_root("", &NbtTag::Compound(sign_nbt))
            .expect("mixed-line sign must serialize to compressed Anvil NBT");
        let (_, NbtTag::Compound(decoded_disk)) =
            crate::nbt::read_auto_named_root(&zlib, &mut crate::nbt::NbtAccounter::unlimited())
                .unwrap()
        else {
            panic!("expected compound root");
        };
        assert_eq!(BlockEntity::from_nbt(&decoded_disk), Some((pos, sign)));

        let furnace = BlockEntity::Furnace {
            burn_time: 200,
            cook_time: 45,
            items: [
                ItemStack::from_name("minecraft:raw_iron", 8).unwrap(),
                ItemStack::from_name("minecraft:coal", 4).unwrap(),
                ItemStack::from_name("minecraft:iron_ingot", 2).unwrap(),
            ],
        };
        assert_eq!(
            BlockEntity::from_nbt(&furnace.to_nbt(pos)),
            Some((pos, furnace))
        );
    }
}
