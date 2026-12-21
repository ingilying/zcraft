//! Deterministic enchanting table enchantment generation (Phase 5 Step 10).

use crate::core::{GameRegistries, GameplayTables};

use super::ItemStack;

fn push_enchant(list: &mut Vec<(u16, u8)>, name: &str, level: u8) {
    let Some(id) = GameplayTables::global().enchantment_id(name) else {
        return;
    };
    let id = id as u16;
    if let Some(existing) = list.iter_mut().find(|(e, _)| *e == id) {
        existing.1 = existing.1.max(level);
    } else {
        list.push((id, level));
    }
}

/// Generates enchantments for `stack` at the given XP `cost` and enchanting seed.
pub fn enchant_item(stack: &ItemStack, cost: i16, seed: i32, button: i32) -> Vec<(u16, u8)> {
    let mut out = Vec::new();
    let name = GameRegistries::global()
        .items
        .get_key_by_id(stack.item_id)
        .map(ToString::to_string)
        .unwrap_or_default();
    let high = cost >= 25;
    let mid = cost >= 15;
    if name.ends_with("_pickaxe")
        || name.ends_with("_axe")
        || name.ends_with("_shovel")
        || name.ends_with("_hoe")
    {
        push_enchant(
            &mut out,
            "minecraft:efficiency",
            if high {
                5
            } else if mid {
                4
            } else {
                3
            },
        );
        push_enchant(
            &mut out,
            "minecraft:unbreaking",
            if high {
                3
            } else if mid {
                2
            } else {
                1
            },
        );
        if button == 2 && high {
            if seed & 1 == 0 {
                push_enchant(&mut out, "minecraft:fortune", 3);
            } else {
                push_enchant(&mut out, "minecraft:silk_touch", 1);
            }
        }
    } else if name.ends_with("_sword") {
        push_enchant(
            &mut out,
            "minecraft:sharpness",
            if high {
                5
            } else if mid {
                4
            } else {
                2
            },
        );
        push_enchant(
            &mut out,
            "minecraft:unbreaking",
            if high {
                3
            } else if mid {
                2
            } else {
                1
            },
        );
        if button == 2 && high {
            push_enchant(&mut out, "minecraft:looting", 3);
        } else if mid {
            push_enchant(&mut out, "minecraft:knockback", 2);
        }
    } else if name.ends_with("_helmet")
        || name.ends_with("_chestplate")
        || name.ends_with("_leggings")
        || name.ends_with("_boots")
    {
        push_enchant(
            &mut out,
            "minecraft:protection",
            if high {
                4
            } else if mid {
                3
            } else {
                2
            },
        );
        push_enchant(&mut out, "minecraft:unbreaking", if high { 3 } else { 2 });
        if name.ends_with("_boots") && mid {
            push_enchant(&mut out, "minecraft:feather_falling", 4);
        }
    } else if name == "minecraft:bow" {
        push_enchant(
            &mut out,
            "minecraft:power",
            if high {
                5
            } else if mid {
                3
            } else {
                1
            },
        );
        if high {
            push_enchant(&mut out, "minecraft:unbreaking", 3);
            push_enchant(&mut out, "minecraft:punch", 2);
        }
    } else {
        push_enchant(&mut out, "minecraft:unbreaking", if high { 3 } else { 2 });
        push_enchant(&mut out, "minecraft:mending", 1);
    }
    out.sort_by_key(|(id, _)| *id);
    out
}
