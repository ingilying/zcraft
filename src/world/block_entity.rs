//! Block entities (`Chest`, `Sign`, `Furnace`) and Anvil NBT serialization
//! (`net.minecraft.world.level.block.entity`).

use std::collections::BTreeMap;

use crate::core::{BlockPos, GameRegistries};
use crate::entity::ItemStack;
use crate::nbt::{NbtCompound, NbtTag};

/// Core block entity variants persisted in Anvil `block_entities` lists.
#[derive(Debug, Clone, PartialEq, Eq)]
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
}

impl BlockEntity {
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

    pub fn id(&self) -> &'static str {
        match self {
            Self::Chest { .. } => "minecraft:chest",
            Self::Sign { .. } => "minecraft:sign",
            Self::Furnace { .. } => "minecraft:furnace",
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
            _ => return None,
        };

        Some((pos, entity))
    }
}

fn item_slot_to_nbt(slot: u8, stack: &ItemStack) -> NbtCompound {
    let mut c = NbtCompound::new();
    let name = GameRegistries::global()
        .items
        .get_key_by_id(stack.item_id)
        .map(ToString::to_string)
        .unwrap_or_else(|| "minecraft:air".to_owned());
    c.insert("Slot", NbtTag::Byte(slot as i8));
    c.insert("id", NbtTag::String(name));
    c.insert("count", NbtTag::Int(i32::from(stack.count)));
    c
}

fn item_slot_from_nbt(c: &NbtCompound) -> Option<(u8, ItemStack)> {
    let slot = c.get_byte("Slot")? as u8;
    let name = c.get_string("id")?;
    let count = c
        .get_int("count")
        .or_else(|| c.get_byte("Count").map(i32::from))?
        .clamp(0, 64) as u8;
    let stack = ItemStack::from_name(name, count)?;
    Some((slot, stack))
}

fn sign_side_to_nbt(lines: &[String; 4]) -> NbtCompound {
    let mut c = NbtCompound::new();
    c.insert(
        "messages",
        NbtTag::List(lines.iter().cloned().map(NbtTag::String).collect()),
    );
    c
}

fn sign_side_from_nbt(c: &NbtCompound) -> [String; 4] {
    let mut lines: [String; 4] = Default::default();
    if let Some(list) = c.get_list("messages") {
        for (i, item) in list.iter().take(4).enumerate() {
            if let NbtTag::String(s) = item {
                lines[i] = s.clone();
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
        assert_eq!(BlockEntity::from_nbt(&sign.to_nbt(pos)), Some((pos, sign)));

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
