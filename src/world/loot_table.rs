//! Data-driven vanilla Minecraft loot table loader and roller
//! (`data/minecraft/loot_table/{chests,blocks,entities}/**/*.json`).

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::entity::ItemStack;
use crate::world::noise::Xoroshiro128PlusPlus;

/// Generated loot entry row (see `examples/asset_codegen.rs`).
pub struct LootEntryStatic {
    pub item_id: &'static str,
    pub weight: u32,
    pub min_count: u8,
    pub max_count: u8,
}

pub struct LootPoolStatic {
    pub min_rolls: u32,
    pub max_rolls: u32,
    pub chance: f64,
    pub entries: &'static [LootEntryStatic],
}

pub struct LootTableStatic {
    pub id: &'static str,
    pub pools: &'static [LootPoolStatic],
}

include!("../generated/loot_tables.rs");

/// A single item entry inside a loot pool.
#[derive(Debug, Clone, PartialEq)]
pub struct LootEntry {
    pub item_id: String,
    pub weight: u32,
    pub min_count: u8,
    pub max_count: u8,
}

/// A weighted pool rolled `min_rolls..=max_rolls` times with optional drop `chance`.
#[derive(Debug, Clone, PartialEq)]
pub struct LootPool {
    pub min_rolls: u32,
    pub max_rolls: u32,
    pub chance: f64,
    pub entries: Vec<LootEntry>,
    pub total_weight: u32,
}

/// Parsed vanilla loot table (`data/minecraft/loot_table/<path>.json`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LootTable {
    pub pools: Vec<LootPool>,
}

impl LootTable {
    /// Parses a vanilla MC 26.3 loot table JSON document (chests, blocks, or entities).
    pub fn from_json_str(text: &str) -> Option<Self> {
        let root: serde_json::Value = serde_json::from_str(text).ok()?;
        let pools_arr = root.get("pools")?.as_array()?;
        let mut pools = Vec::with_capacity(pools_arr.len());

        for pool_val in pools_arr {
            let Some(chance) = eval_pool_condition(
                pool_val
                    .get("condition")
                    .or_else(|| pool_val.get("conditions")),
            ) else {
                continue;
            };
            let (min_rolls, max_rolls) = parse_int_range(pool_val.get("rolls"), 1, 1);
            let Some(entries_arr) = pool_val.get("entries").and_then(|v| v.as_array()) else {
                continue;
            };
            let mut entries = Vec::new();
            let mut total_weight = 0u32;

            for entry_val in entries_arr {
                if let Some(entry) = parse_entry(entry_val) {
                    total_weight = total_weight.saturating_add(entry.weight);
                    entries.push(entry);
                }
            }

            if total_weight > 0 {
                pools.push(LootPool {
                    min_rolls,
                    max_rolls,
                    chance,
                    entries,
                    total_weight,
                });
            }
        }

        Some(Self { pools })
    }

    /// Deterministically rolls this loot table into concrete `ItemStack`s.
    pub fn roll(&self, seed: u64) -> Vec<ItemStack> {
        let mut rng = Xoroshiro128PlusPlus::from_seed(seed as i64);
        let mut out = Vec::new();

        for pool in &self.pools {
            if pool.total_weight == 0 {
                continue;
            }
            if pool.chance < 1.0 && rng.next_f64() >= pool.chance {
                continue;
            }
            let roll_span = pool.max_rolls.saturating_sub(pool.min_rolls) + 1;
            let rolls = pool.min_rolls + rng.next_u32_bounded(roll_span);

            for _ in 0..rolls {
                let mut pick = rng.next_u32_bounded(pool.total_weight);
                for entry in &pool.entries {
                    if pick < entry.weight {
                        let c_span = u32::from(entry.max_count.saturating_sub(entry.min_count)) + 1;
                        let count = (u32::from(entry.min_count) + rng.next_u32_bounded(c_span))
                            .min(64) as u8;
                        if count > 0
                            && let Some(stack) = ItemStack::from_name(&entry.item_id, count)
                        {
                            out.push(stack);
                        }
                        break;
                    }
                    pick -= entry.weight;
                }
            }
        }

        out
    }
}

/// Evaluates static pool/entry conditions for standard (non-silk-touch, normal-entity) drops.
/// Returns `None` if the condition is unsatisfied, or `Some(probability)` in `(0.0, 1.0]`.
fn eval_pool_condition(cond: Option<&serde_json::Value>) -> Option<f64> {
    let Some(c) = cond else {
        return Some(1.0);
    };
    if let Some(s) = c.as_str() {
        if s.contains("silk_touch") || s.contains("shears") {
            return None;
        }
        return Some(1.0);
    }
    if let Some(arr) = c.as_array() {
        let mut prob = 1.0;
        for item in arr {
            prob *= eval_pool_condition(Some(item))?;
        }
        return Some(prob);
    }
    let ty = c
        .get("type")
        .or_else(|| c.get("condition"))
        .and_then(|v| v.as_str())?;
    match ty {
        "minecraft:survives_explosion" | "minecraft:killed_by_player" => Some(1.0),
        "minecraft:random_chance" => c.get("chance").and_then(|v| v.as_f64()),
        "minecraft:random_chance_with_enchanted_bonus" => {
            c.get("unenchanted_chance").and_then(|v| v.as_f64())
        }
        "minecraft:all_of" => {
            let mut prob = 1.0;
            if let Some(terms) = c.get("terms").and_then(|v| v.as_array()) {
                for t in terms {
                    prob *= eval_pool_condition(Some(t))?;
                }
            }
            Some(prob)
        }
        // Skip conditional silk-touch / entity-vehicle / special-variant entries by default
        "minecraft:entity_properties"
        | "minecraft:match_tool"
        | "minecraft:block_state_property" => None,
        _ => Some(1.0),
    }
}

fn parse_entry(entry_val: &serde_json::Value) -> Option<LootEntry> {
    let ty = entry_val.get("type").and_then(|v| v.as_str())?;
    if ty == "minecraft:alternatives" {
        let children = entry_val.get("children")?.as_array()?;
        for child in children {
            if let Some(parsed) = parse_entry(child) {
                return Some(parsed);
            }
        }
        return None;
    }
    if ty != "minecraft:item" {
        return None;
    }
    // Respect entry-level condition (e.g. silk_touch or entity_properties)
    eval_pool_condition(
        entry_val
            .get("condition")
            .or_else(|| entry_val.get("conditions")),
    )?;

    let name = entry_val.get("name")?.as_str()?;
    let weight = entry_val
        .get("weight")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .max(1) as u32;
    let (min_count, max_count) = parse_count_modifier(entry_val);
    Some(LootEntry {
        item_id: name.to_owned(),
        weight,
        min_count,
        max_count,
    })
}

fn parse_int_range(
    val: Option<&serde_json::Value>,
    default_min: u32,
    default_max: u32,
) -> (u32, u32) {
    let Some(v) = val else {
        return (default_min, default_max);
    };
    if let Some(n) = v.as_u64() {
        let n = n as u32;
        return (n, n);
    }
    if let Some(n) = v.as_f64() {
        let n = n.max(0.0).round() as u32;
        return (n, n);
    }
    let min = v
        .get("min")
        .and_then(|x| x.as_f64())
        .map(|x| x.max(0.0).round() as u32)
        .unwrap_or(default_min);
    let max = v
        .get("max")
        .and_then(|x| x.as_f64())
        .map(|x| x.max(0.0).round() as u32)
        .unwrap_or(min.max(default_max));
    (min, max.max(min))
}

fn parse_count_modifier(entry: &serde_json::Value) -> (u8, u8) {
    let mut mods: Vec<&serde_json::Value> = Vec::new();
    if let Some(m) = entry.get("modifier") {
        if let Some(arr) = m.as_array() {
            mods.extend(arr);
        } else {
            mods.push(m);
        }
    }
    if let Some(arr) = entry.get("functions").and_then(|v| v.as_array()) {
        mods.extend(arr);
    }
    for m in mods {
        let ty = m
            .get("type")
            .or_else(|| m.get("function"))
            .and_then(|v| v.as_str());
        if ty == Some("minecraft:set_count") {
            let (min, max) = parse_int_range(m.get("count"), 1, 1);
            return (min.min(64) as u8, max.min(64) as u8);
        }
    }
    (1, 1)
}

/// Registry of parsed vanilla loot tables loaded from `<data_dir>/minecraft/loot_table/`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LootTableRegistry {
    tables: HashMap<String, LootTable>,
}

impl LootTableRegistry {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, id: impl Into<String>, table: LootTable) {
        self.tables.insert(id.into(), table);
    }

    /// Builds the registry from compile-time generated vanilla loot tables.
    pub fn embedded() -> Self {
        let tables = LOOT_TABLES
            .iter()
            .map(|t| {
                let pools: Vec<LootPool> = t
                    .pools
                    .iter()
                    .map(|p| {
                        let entries: Vec<LootEntry> = p
                            .entries
                            .iter()
                            .map(|e| LootEntry {
                                item_id: e.item_id.to_owned(),
                                weight: e.weight,
                                min_count: e.min_count,
                                max_count: e.max_count,
                            })
                            .collect();
                        let total_weight = entries.iter().map(|e| e.weight).sum();
                        LootPool {
                            min_rolls: p.min_rolls,
                            max_rolls: p.max_rolls,
                            chance: p.chance,
                            entries,
                            total_weight,
                        }
                    })
                    .collect();
                (t.id.to_owned(), LootTable { pools })
            })
            .collect();
        Self { tables }
    }

    /// Keeps only `minecraft:chests/...` tables (the subset structure chests use).
    pub fn chests_only(&self) -> Self {
        Self {
            tables: self
                .tables
                .iter()
                .filter(|(k, _)| k.starts_with("minecraft:chests/"))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }

    /// Iterates `(id, table)` for every loaded loot table.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &LootTable)> {
        self.tables.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Loads only chest loot tables (`loot_table/chests/`).
    pub fn load_chests_from_datapack(data_dir: impl AsRef<Path>) -> Self {
        let root = data_dir.as_ref().join("minecraft/loot_table");
        let chests_dir = root.join("chests");
        if !chests_dir.is_dir() {
            return Self::empty();
        }
        let mut tables = HashMap::new();
        collect_loot_tables(&root, &chests_dir, &mut tables);
        Self { tables }
    }

    /// Loads all chest, block, and entity loot tables from `<data_dir>/minecraft/loot_table/`.
    pub fn load_all_from_datapack(data_dir: impl AsRef<Path>) -> Self {
        let root = data_dir.as_ref().join("minecraft/loot_table");
        if !root.is_dir() {
            return Self::empty();
        }
        let mut tables = HashMap::new();
        for sub in ["chests", "blocks", "entities"] {
            let dir = root.join(sub);
            if dir.is_dir() {
                collect_loot_tables(&root, &dir, &mut tables);
            }
        }
        Self { tables }
    }

    pub fn get(&self, id: &str) -> Option<&LootTable> {
        self.tables.get(id)
    }

    /// Rolls vanilla block-break drops for a block identifier (e.g. `"minecraft:stone"` -> cobblestone).
    pub fn roll_block_drop(&self, block_id: &str, seed: u64) -> Vec<ItemStack> {
        let short = block_id.strip_prefix("minecraft:").unwrap_or(block_id);
        let key = format!("minecraft:blocks/{short}");
        self.tables
            .get(&key)
            .map(|t| t.roll(seed))
            .unwrap_or_default()
    }

    /// Rolls block drops honoring Silk Touch and Fortune enchantments on `tool`.
    pub fn roll_block_drop_with_tool(
        &self,
        block_id: &str,
        tool: &ItemStack,
        seed: u64,
    ) -> Vec<ItemStack> {
        if crate::entity::mining::enchantment_level(tool, "minecraft:silk_touch")
            .is_some_and(|level| level > 0)
            && let Some(mut stack) = ItemStack::from_name(block_id, 1)
        {
            return vec![stack.split(1)];
        }
        let mut drops = self.roll_block_drop(block_id, seed);
        if let Some(fortune) = crate::entity::mining::enchantment_level(tool, "minecraft:fortune")
            && fortune > 0
            && (block_id.contains("_ore") || block_id.contains("ancient_debris"))
        {
            let rng = &mut Xoroshiro128PlusPlus::from_seed(seed as i64);
            let bonus = (1 + rng.next_u32_bounded(u32::from(fortune))) as u8;
            if let Some(first) = drops.iter_mut().find(|s| !s.is_empty()) {
                first.count = first
                    .count
                    .saturating_add(bonus)
                    .min(first.max_stack_size());
            }
        }
        drops
    }

    /// Rolls vanilla entity-death drops for an entity identifier (e.g. `"minecraft:zombie"` -> rotten flesh).
    pub fn roll_entity_drop(&self, entity_id: &str, seed: u64) -> Vec<ItemStack> {
        let short = entity_id.strip_prefix("minecraft:").unwrap_or(entity_id);
        let key = format!("minecraft:entities/{short}");
        self.tables
            .get(&key)
            .map(|t| t.roll(seed))
            .unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.tables.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }
}

fn collect_loot_tables(root: &Path, dir: &Path, out: &mut HashMap<String, LootTable>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_loot_tables(root, &path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("json")
            && let Ok(rel) = path.strip_prefix(root)
            && let Ok(text) = fs::read_to_string(&path)
            && let Some(table) = LootTable::from_json_str(&text)
        {
            let key = format!("minecraft:{}", rel.with_suffix_removed_posix());
            out.insert(key, table);
        }
    }
}

trait PathExt {
    fn with_suffix_removed_posix(&self) -> String;
}

impl PathExt for Path {
    fn with_suffix_removed_posix(&self) -> String {
        self.with_extension("")
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_rolls_vanilla_mc_26_3_chest_loot_table() {
        let json = r#"{
            "type": "minecraft:chest",
            "pools": [{
                "rolls": { "type": "minecraft:uniform", "min": 2, "max": 4 },
                "entries": [
                    {
                        "type": "minecraft:item",
                        "name": "minecraft:gold_nugget",
                        "weight": 3,
                        "modifier": {
                            "type": "minecraft:set_count",
                            "count": { "type": "minecraft:uniform", "min": 1, "max": 3 }
                        }
                    },
                    { "type": "minecraft:item", "name": "minecraft:bread", "weight": 2 }
                ]
            }]
        }"#;
        let table = LootTable::from_json_str(json).unwrap();
        let rolled = table.roll(12345);
        assert!((2..=4).contains(&rolled.len()));
        assert_eq!(rolled, table.roll(12345));
    }

    #[test]
    fn loads_real_vanilla_chest_block_and_entity_loot_tables_if_present() {
        let data_dir = Path::new("assets/vanilla/26.3/data");
        let reg = LootTableRegistry::load_all_from_datapack(data_dir);
        assert_eq!(
            reg,
            LootTableRegistry::embedded(),
            "generated loot tables must match datapack"
        );
        assert!(
            reg.len() >= 500,
            "expected >=500 loot tables, got {}",
            reg.len()
        );

        // Stone breaks into cobblestone (not stone, since silk_touch is skipped)
        let stone_drops = reg.roll_block_drop("minecraft:stone", 1);
        assert_eq!(
            stone_drops,
            vec![ItemStack::from_name("minecraft:cobblestone", 1).unwrap()]
        );

        // Diamond ore breaks into diamond
        let diamond_drops = reg.roll_block_drop("minecraft:diamond_ore", 1);
        assert_eq!(
            diamond_drops,
            vec![ItemStack::from_name("minecraft:diamond", 1).unwrap()]
        );

        // Zombie drops rotten flesh across seeds (never falsely dropping lava_chicken disc)
        let mut got_flesh = false;
        let flesh_id = crate::core::GameRegistries::global()
            .item_id("minecraft:rotten_flesh")
            .unwrap();
        for seed in 0..20 {
            for stack in reg.roll_entity_drop("minecraft:zombie", seed) {
                if stack.item_id == flesh_id {
                    got_flesh = true;
                }
            }
        }
        assert!(got_flesh, "expected zombie to drop rotten_flesh");
    }
}
