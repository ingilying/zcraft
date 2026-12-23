//! Data-driven enchanting table generation backed by `data/minecraft/enchantment/*.json`
//! (Paper `EnchantmentHelper.selectEnchantment` / `EnchantmentMenu.getEnchantmentList`).

use crate::core::GameplayTables;
use crate::world::vanilla_registries::{
    EnchantmentDef, VanillaRegistries, enchantments_compatible, enchanting_table_enchantments,
};
use crate::world::TagRegistry;

use super::ItemStack;

/// Minimal `java.util.Random` (LCG) port for deterministic vanilla parity.
struct JavaRandom {
    seed: i64,
}

impl JavaRandom {
    fn new(seed: i64) -> Self {
        Self {
            seed: (seed ^ 0x5DEECE66D) & ((1i64 << 48) - 1),
        }
    }

    fn next(&mut self, bits: u32) -> i32 {
        self.seed = self
            .seed
            .wrapping_mul(0x5DEECE66D)
            .wrapping_add(0xB)
            & ((1i64 << 48) - 1);
        (self.seed >> (48 - bits)) as i32
    }

    fn next_int(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            return 0;
        }
        if (bound & -bound) == bound {
            return ((i64::from(bound) * i64::from(self.next(31))) >> 31) as i32;
        }
        loop {
            let bits = self.next(31);
            let val = bits % bound;
            if bits - val + (bound - 1) >= 0 {
                return val;
            }
        }
    }

    fn next_float(&mut self) -> f32 {
        self.next(24) as f32 / (1u32 << 24) as f32
    }
}

struct EnchantmentInstance<'a> {
    enchantment: &'a EnchantmentDef,
    level: u8,
}

/// Vanilla item enchantability values (`ToolMaterial` / `ArmorMaterials` / `.enchantable(...)`).
fn item_enchantability(item_name: &str) -> i32 {
    let short = item_name.strip_prefix("minecraft:").unwrap_or(item_name);
    if short == "book" {
        return 1;
    }
    // Armor first (chestplate etc.)
    for (prefix, value) in [
        ("leather_", 15),
        ("copper_", 8),
        ("chainmail_", 12),
        ("iron_", 9),
        ("golden_", 25),
        ("diamond_", 10),
        ("turtle_", 9),
        ("netherite_", 15),
        ("wolf_", 10),
    ] {
        if short.starts_with(prefix) && is_armor(short) {
            return value;
        }
    }
    if is_tool(short) || short.ends_with("_spear") || short.ends_with("_mace") || short == "mace" {
        for (prefix, value) in [
            ("wooden_", 15),
            ("stone_", 5),
            ("copper_", 13),
            ("iron_", 14),
            ("golden_", 22),
            ("diamond_", 10),
            ("netherite_", 15),
        ] {
            if short.starts_with(prefix) {
                return value;
            }
        }
        return 10;
    }
    match short {
        "bow" | "crossbow" | "fishing_rod" | "trident" | "brush" | "shears" | "flint_and_steel"
        | "shield" | "elytra" | "compass" | "recovery_compass" => 1,
        "mace" => 10,
        _ => 10,
    }
}

fn is_armor(short: &str) -> bool {
    short.ends_with("_helmet")
        || short.ends_with("_chestplate")
        || short.ends_with("_leggings")
        || short.ends_with("_boots")
        || short.ends_with("_horse_armor")
        || short.ends_with("_wolf_armor")
        || short == "turtle_helmet"
        || short == "elytra"
}

fn is_tool(short: &str) -> bool {
    short.ends_with("_sword")
        || short.ends_with("_pickaxe")
        || short.ends_with("_axe")
        || short.ends_with("_shovel")
        || short.ends_with("_hoe")
}

fn weighted_pick<'a>(rng: &mut JavaRandom, candidates: &[EnchantmentInstance<'a>]) -> Option<usize> {
    if candidates.is_empty() {
        return None;
    }
    let total: i32 = candidates
        .iter()
        .map(|c| c.enchantment.weight.max(1) as i32)
        .sum();
    if total <= 0 {
        return None;
    }
    let mut pick = rng.next_int(total);
    for (idx, candidate) in candidates.iter().enumerate() {
        pick -= candidate.enchantment.weight.max(1) as i32;
        if pick < 0 {
            return Some(idx);
        }
    }
    Some(candidates.len() - 1)
}

fn available_enchantments<'a>(
    cost: i32,
    item_name: &str,
    is_book: bool,
    source: &[&'a EnchantmentDef],
    tags: &TagRegistry,
) -> Vec<EnchantmentInstance<'a>> {
    let mut results = Vec::new();
    for enchantment in source {
        if !is_book && !enchantment.is_primary_item(item_name, tags) {
            continue;
        }
        for level in (1..=enchantment.max_level).rev() {
            if cost >= enchantment.min_cost_at(level) && cost <= enchantment.max_cost_at(level) {
                results.push(EnchantmentInstance { enchantment, level });
                break;
            }
        }
    }
    results
}

fn select_enchantments<'a>(
    rng: &mut JavaRandom,
    item_name: &str,
    enchantment_cost: i32,
    is_book: bool,
    source: &[&'a EnchantmentDef],
    vanilla: &'a VanillaRegistries,
    tags: &TagRegistry,
) -> Vec<EnchantmentInstance<'a>> {
    let mut cost = enchantment_cost;
    let enchantable = item_enchantability(item_name);
    cost += 1 + rng.next_int(enchantable / 4 + 1) + rng.next_int(enchantable / 4 + 1);
    let random_span = (rng.next_float() + rng.next_float() - 1.0) * 0.15;
    cost = (((cost as f32) + (cost as f32) * random_span).round() as i32).max(1);

    let mut available = available_enchantments(cost, item_name, is_book, source, tags);
    let mut results = Vec::new();
    if available.is_empty() {
        return results;
    }
    if let Some(idx) = weighted_pick(rng, &available) {
        results.push(EnchantmentInstance {
            enchantment: available[idx].enchantment,
            level: available[idx].level,
        });
    }
    let mut guard = 0;
    while rng.next_int(50) <= cost && guard < 64 {
        guard += 1;
        if let Some(last) = results.last() {
            let last_enchantment = last.enchantment;
            available.retain(|e| {
                enchantments_compatible(vanilla, tags, last_enchantment, e.enchantment)
            });
        }
        if available.is_empty() {
            break;
        }
        if let Some(idx) = weighted_pick(rng, &available) {
            results.push(EnchantmentInstance {
                enchantment: available[idx].enchantment,
                level: available[idx].level,
            });
        }
        cost /= 2;
    }
    results
}

/// Generates enchantments for `stack` at the given XP `cost` and enchanting seed.
pub fn enchant_item(stack: &ItemStack, cost: i16, seed: i32, button: i32) -> Vec<(u16, u8)> {
    let out = enchant_item_stack(stack, cost, seed, button);
    let mut list = if out
        .components
        .stored_enchantments
        .is_empty()
    {
        out.components.enchantments
    } else {
        out.components.stored_enchantments
    };
    list.sort_by_key(|(id, _)| *id);
    list
}

/// Applies vanilla enchanting-table results to a stack; books are converted to enchanted books
/// with `stored_enchantments` (Paper `EnchantmentHelper.enchantItem`).
pub fn enchant_item_stack(stack: &ItemStack, cost: i16, seed: i32, button: i32) -> ItemStack {
    enchant_item_stack_with(
        stack,
        cost,
        seed,
        button,
        VanillaRegistries::global(),
        TagRegistry::global(),
    )
}

pub fn enchant_item_stack_with(
    stack: &ItemStack,
    cost: i16,
    seed: i32,
    button: i32,
    vanilla: &VanillaRegistries,
    tags: &TagRegistry,
) -> ItemStack {
    let mut out = stack.clone();
    if out.is_empty() {
        return out;
    }
    let item_name = crate::core::GameRegistries::global()
        .items
        .get_key_by_id(out.item_id)
        .map(ToString::to_string)
        .unwrap_or_default();
    let is_book = item_name == "minecraft:book";
    let table_set = enchanting_table_enchantments(vanilla, tags);
    let mut rng = JavaRandom::new(i64::from(seed.wrapping_add(button)));
    let mut chosen = select_enchantments(
        &mut rng,
        &item_name,
        i32::from(cost).max(1),
        is_book,
        &table_set,
        vanilla,
        tags,
    );
    if is_book && chosen.len() > 1 {
        let idx = rng.next_int(chosen.len() as i32) as usize;
        chosen.remove(idx);
    }
    let tables = GameplayTables::global();
    let mut list: Vec<(u16, u8)> = Vec::new();
    for instance in chosen {
        let Some(id) = tables.enchantment_id(&instance.enchantment.id) else {
            continue;
        };
        list.push((id as u16, instance.level));
    }
    list.sort_by_key(|(id, _)| *id);
    if is_book {
        if let Some(mut book) = ItemStack::from_name("minecraft:enchanted_book", out.count) {
            book.components = out.components.clone();
            book.components.stored_enchantments = list;
            book.components.enchantments.clear();
            return book;
        }
    }
    out.components.enchantments = list;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enchanting_uses_vanilla_definitions_and_is_deterministic() {
        let pick = ItemStack::from_name("minecraft:diamond_pickaxe", 1).unwrap();
        let a = enchant_item_stack(&pick, 30, 12345, 2);
        let b = enchant_item_stack(&pick, 30, 12345, 2);
        assert_eq!(a, b);
        assert!(!a.components.enchantments.is_empty());
        let reg = VanillaRegistries::global();
        let tables = GameplayTables::global();
        let tags = TagRegistry::global();
        for &(id, level) in &a.components.enchantments {
            let name = tables.enchantment_name(u32::from(id)).unwrap();
            let def = reg.enchantment(name).unwrap();
            assert!(def.is_primary_item("minecraft:diamond_pickaxe", tags));
            assert!(level <= def.max_level);
        }
        for i in 0..a.components.enchantments.len() {
            for j in i + 1..a.components.enchantments.len() {
                let ni = tables
                    .enchantment_name(u32::from(a.components.enchantments[i].0))
                    .unwrap();
                let nj = tables
                    .enchantment_name(u32::from(a.components.enchantments[j].0))
                    .unwrap();
                assert!(enchantments_compatible(
                    reg,
                    tags,
                    reg.enchantment(ni).unwrap(),
                    reg.enchantment(nj).unwrap()
                ));
            }
        }
    }

    #[test]
    fn enchanted_books_store_enchantments_in_stored_component() {
        let book = ItemStack::from_name("minecraft:book", 1).unwrap();
        let out = enchant_item_stack(&book, 30, 7, 1);
        assert_eq!(
            crate::core::GameRegistries::global()
                .items
                .get_key_by_id(out.item_id)
                .map(ToString::to_string)
                .as_deref(),
            Some("minecraft:enchanted_book")
        );
        assert!(!out.components.stored_enchantments.is_empty());
        assert!(out.components.enchantments.is_empty());
    }
}
