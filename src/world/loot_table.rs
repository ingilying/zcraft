//! Data-driven vanilla Minecraft loot table loader and roller
//! (`data/minecraft/loot_table/**/*.json`).

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::entity::ItemStack;
use crate::world::noise::Xoroshiro128PlusPlus;

/// A single item entry inside a loot pool.
#[derive(Debug, Clone)]
pub struct LootEntry {
    pub item_id: String,
    pub weight: u32,
    pub min_count: u8,
    pub max_count: u8,
}

/// A weighted pool rolled `min_rolls..=max_rolls` times.
#[derive(Debug, Clone)]
pub struct LootPool {
    pub min_rolls: u32,
    pub max_rolls: u32,
    pub entries: Vec<LootEntry>,
    pub total_weight: u32,
}

/// Parsed vanilla loot table (`data/minecraft/loot_table/<path>.json`).
#[derive(Debug, Clone, Default)]
pub struct LootTable {
    pub pools: Vec<LootPool>,
}

impl LootTable {
    /// Parses a vanilla MC 26.3 loot table JSON document.
    pub fn from_json_str(text: &str) -> Option<Self> {
        let root: serde_json::Value = serde_json::from_str(text).ok()?;
        let pools_arr = root.get("pools")?.as_array()?;
        let mut pools = Vec::with_capacity(pools_arr.len());

        for pool_val in pools_arr {
            let (min_rolls, max_rolls) = parse_int_range(pool_val.get("rolls"), 1, 1);
            let Some(entries_arr) = pool_val.get("entries").and_then(|v| v.as_array()) else {
                continue;
            };
            let mut entries = Vec::new();
            let mut total_weight = 0u32;

            for entry_val in entries_arr {
                if entry_val.get("type").and_then(|v| v.as_str()) != Some("minecraft:item") {
                    continue;
                }
                let Some(name) = entry_val.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let weight = entry_val
                    .get("weight")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1)
                    .max(1) as u32;
                let (min_count, max_count) = parse_count_modifier(entry_val);
                entries.push(LootEntry {
                    item_id: name.to_owned(),
                    weight,
                    min_count,
                    max_count,
                });
                total_weight = total_weight.saturating_add(weight);
            }

            if total_weight > 0 {
                pools.push(LootPool {
                    min_rolls,
                    max_rolls,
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
    // MC 26.3 uses `"modifier"` (object or array); older packs use `"functions"` (array)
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
            return (min.clamp(1, 64) as u8, max.clamp(1, 64) as u8);
        }
    }
    (1, 1)
}

/// Registry of parsed vanilla loot tables loaded from `<data_dir>/minecraft/loot_table/chests/`.
#[derive(Debug, Clone, Default)]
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

    /// Loads all chest loot tables under `<data_dir>/minecraft/loot_table/chests/`.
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

    pub fn get(&self, id: &str) -> Option<&LootTable> {
        self.tables.get(id)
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
    fn loads_real_vanilla_chest_loot_tables_if_present() {
        let data_dir =
            Path::new("Paper/paper-server/.gradle/caches/paperweight/mache/base/resources/data");
        if !data_dir.exists() {
            return;
        }
        let reg = LootTableRegistry::load_chests_from_datapack(data_dir);
        assert!(
            reg.len() >= 30,
            "expected >=30 chest loot tables, got {}",
            reg.len()
        );
        let village = reg
            .get("minecraft:chests/village/village_plains_house")
            .expect("village_plains_house loot table");
        assert!(!village.roll(42).is_empty());
    }
}
