//! Data-driven biome & structure natural mob spawn tables, category mob caps,
//! light-level spawn gates, and despawn sphere math (`net.minecraft.world.level.NaturalSpawner`).

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use crate::core::GameRegistries;

use super::noise::Xoroshiro128PlusPlus;

/// Vanilla mob spawn categories and their per-289-chunk global caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MobCategory {
    Monster,
    Creature,
    Ambient,
    WaterCreature,
    UndergroundWaterCreature,
}

impl MobCategory {
    pub const fn base_cap(self) -> usize {
        match self {
            Self::Monster => 70,
            Self::Creature => 10,
            Self::Ambient => 15,
            Self::WaterCreature => 5,
            Self::UndergroundWaterCreature => 5,
        }
    }

    pub fn from_json_key(key: &str) -> Option<Self> {
        match key {
            "monster" => Some(Self::Monster),
            "creature" => Some(Self::Creature),
            "ambient" => Some(Self::Ambient),
            "water_creature" => Some(Self::WaterCreature),
            "underground_water_creature" => Some(Self::UndergroundWaterCreature),
            _ => None,
        }
    }

    /// Global cap for `eligible_chunks` active spawning chunks (`floor(base * chunks / 289)`).
    pub const fn cap_for_chunks(self, eligible_chunks: usize) -> usize {
        (self.base_cap() * eligible_chunks) / 289
    }
}

/// A single weighted mob spawn entry parsed from MC 26.3 biome/structure JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnEntry {
    pub entity_type: String,
    pub weight: u32,
    pub min_count: u32,
    pub max_count: u32,
}

/// Decision returned by the despawn sphere check (`> 128` immediate, `32..=128` random after 600t).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DespawnDecision {
    Keep,
    DespawnImmediate,
    DespawnRandom,
}

/// Immediate despawn radius (128 blocks, squared = 16384).
pub const DESPAWN_IMMEDIATE_DIST_SQ: f64 = 128.0 * 128.0;
/// Random despawn inner radius (32 blocks, squared = 1024).
pub const DESPAWN_RANDOM_DIST_SQ: f64 = 32.0 * 32.0;
/// Minimum spawn distance from any player (24 blocks, squared = 576).
pub const MIN_SPAWN_PLAYER_DIST_SQ: f64 = 24.0 * 24.0;
/// Idle ticks before random despawn can trigger (30 seconds = 600 ticks).
pub const DESPAWN_IDLE_TICKS: u32 = 600;

/// Evaluates vanilla despawn sphere rules for a mob at `nearest_player_dist_sq`.
#[inline]
pub fn evaluate_despawn_sphere(
    nearest_player_dist_sq: f64,
    no_action_ticks: u32,
    persistent: bool,
    roll_800: u32,
) -> DespawnDecision {
    if persistent {
        return DespawnDecision::Keep;
    }
    if nearest_player_dist_sq > DESPAWN_IMMEDIATE_DIST_SQ {
        return DespawnDecision::DespawnImmediate;
    }
    if nearest_player_dist_sq > DESPAWN_RANDOM_DIST_SQ
        && no_action_ticks >= DESPAWN_IDLE_TICKS
        && roll_800 == 0
    {
        return DespawnDecision::DespawnRandom;
    }
    DespawnDecision::Keep
}

/// Computes effective sky light given raw block `sky_light` (`0..=15`) and `day_time`.
/// At noon (`day_time % 24000 == 6000`), darkening is `0`; at midnight (`18000`), darkening is `11`.
#[inline]
pub fn effective_sky_light(sky_light: u8, day_time: i64) -> u8 {
    let tod = day_time.rem_euclid(24_000);
    let darkening: u8 = if (13_000..=23_000).contains(&tod) {
        11
    } else if (12_000..13_000).contains(&tod) {
        (((tod - 12_000) * 11) / 1000) as u8
    } else if tod > 23_000 {
        (((24_000 - tod) * 11) / 1000) as u8
    } else {
        0
    };
    sky_light.saturating_sub(darkening)
}

/// Whether a hostile `Monster` is allowed to spawn at this light level.
/// Overworld monsters require `block_light == 0` AND `effective_sky_light <= 7` (dark cave or night).
#[inline]
pub fn can_monster_spawn(
    block_light: u8,
    sky_light: u8,
    day_time: i64,
    is_overworld: bool,
) -> bool {
    if is_overworld {
        block_light == 0 && effective_sky_light(sky_light, day_time) <= 7
    } else {
        block_light <= 7
    }
}

/// Whether a passive `Creature` can spawn on `ground_block_name` with `sky_light`.
#[inline]
pub fn can_creature_spawn(ground_block_name: &str, sky_light: u8) -> bool {
    ground_block_name == "minecraft:grass_block" && sky_light >= 9
}

/// Compiled biome & structure natural mob spawn tables loaded from MC 26.3 JSONs.
#[derive(Debug, Clone, Default)]
pub struct BiomeSpawnTable {
    /// `biome_id -> category -> entries`
    pub by_biome: HashMap<u32, HashMap<MobCategory, Vec<SpawnEntry>>>,
    /// `structure_id -> category -> entries`
    pub structure_overrides: HashMap<String, HashMap<MobCategory, Vec<SpawnEntry>>>,
}

impl BiomeSpawnTable {
    /// Loads biome spawn tables (`attributes["minecraft:gameplay/natural_mob_spawns"]`) and
    /// structure `spawn_overrides` from `data_dir` (e.g. `assets/vanilla/26.3/data`).
    pub fn load_from_datapack(data_dir: &Path) -> Self {
        let mut table = Self::default();
        let regs = GameRegistries::global();

        let biome_dir = data_dir.join("minecraft/worldgen/biome");
        if let Ok(entries) = std::fs::read_dir(&biome_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let biome_name = format!("minecraft:{stem}");
                let Some(biome_id) = regs.biome_id(&biome_name) else {
                    continue;
                };
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(val) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(spawns_by_cat) = val
                    .get("attributes")
                    .and_then(|a| a.get("minecraft:gameplay/natural_mob_spawns"))
                    .and_then(|s| s.get("argument"))
                    .and_then(|a| a.get("spawns_by_category"))
                    .and_then(Value::as_object)
                {
                    let mut cat_map = HashMap::new();
                    for (cat_key, list_val) in spawns_by_cat {
                        let Some(cat) = MobCategory::from_json_key(cat_key) else {
                            continue;
                        };
                        let entries = parse_spawn_list(list_val);
                        if !entries.is_empty() {
                            cat_map.insert(cat, entries);
                        }
                    }
                    if !cat_map.is_empty() {
                        table.by_biome.insert(biome_id, cat_map);
                    }
                }
            }
        }

        let struct_dir = data_dir.join("minecraft/worldgen/structure");
        if let Ok(entries) = std::fs::read_dir(&struct_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(val) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(overrides) = val.get("spawn_overrides").and_then(Value::as_object) {
                    let mut cat_map = HashMap::new();
                    for (cat_key, ov) in overrides {
                        let Some(cat) = MobCategory::from_json_key(cat_key) else {
                            continue;
                        };
                        if let Some(spawns) = ov.get("spawns") {
                            let list = parse_spawn_list(spawns);
                            if !list.is_empty() {
                                cat_map.insert(cat, list);
                            }
                        }
                    }
                    if !cat_map.is_empty() {
                        table
                            .structure_overrides
                            .insert(format!("minecraft:{stem}"), cat_map);
                    }
                }
            }
        }

        table
    }

    /// Fallback default spawn table (plains overworld + nether wastes) when datapack files
    /// are unavailable in unit tests.
    pub fn default_fallback() -> Self {
        let mut table = Self::default();
        let regs = GameRegistries::global();
        let plains = regs.biome_id("minecraft:plains").unwrap_or(0);
        let mut cat_map = HashMap::new();
        cat_map.insert(
            MobCategory::Monster,
            vec![
                SpawnEntry {
                    entity_type: "minecraft:zombie".to_owned(),
                    weight: 95,
                    min_count: 1,
                    max_count: 4,
                },
                SpawnEntry {
                    entity_type: "minecraft:skeleton".to_owned(),
                    weight: 100,
                    min_count: 1,
                    max_count: 4,
                },
                SpawnEntry {
                    entity_type: "minecraft:creeper".to_owned(),
                    weight: 100,
                    min_count: 1,
                    max_count: 4,
                },
                SpawnEntry {
                    entity_type: "minecraft:spider".to_owned(),
                    weight: 100,
                    min_count: 1,
                    max_count: 4,
                },
                SpawnEntry {
                    entity_type: "minecraft:enderman".to_owned(),
                    weight: 10,
                    min_count: 1,
                    max_count: 2,
                },
            ],
        );
        cat_map.insert(
            MobCategory::Creature,
            vec![
                SpawnEntry {
                    entity_type: "minecraft:sheep".to_owned(),
                    weight: 12,
                    min_count: 2,
                    max_count: 4,
                },
                SpawnEntry {
                    entity_type: "minecraft:pig".to_owned(),
                    weight: 10,
                    min_count: 2,
                    max_count: 4,
                },
                SpawnEntry {
                    entity_type: "minecraft:chicken".to_owned(),
                    weight: 10,
                    min_count: 2,
                    max_count: 4,
                },
                SpawnEntry {
                    entity_type: "minecraft:cow".to_owned(),
                    weight: 8,
                    min_count: 2,
                    max_count: 4,
                },
            ],
        );
        table.by_biome.insert(plains, cat_map);
        table
    }

    /// Picks a weighted spawn entry for `(biome_id, active_structures, category)`.
    pub fn pick_spawn<'a>(
        &'a self,
        biome_id: u32,
        active_structures: &[&str],
        category: MobCategory,
        rng: &mut Xoroshiro128PlusPlus,
    ) -> Option<&'a SpawnEntry> {
        for &sid in active_structures {
            if let Some(list) = self
                .structure_overrides
                .get(sid)
                .and_then(|m| m.get(&category))
                && let Some(entry) = pick_weighted(list, rng)
            {
                return Some(entry);
            }
        }
        let list = self
            .by_biome
            .get(&biome_id)
            .and_then(|m| m.get(&category))?;
        pick_weighted(list, rng)
    }
}

fn pick_weighted<'a>(
    entries: &'a [SpawnEntry],
    rng: &mut Xoroshiro128PlusPlus,
) -> Option<&'a SpawnEntry> {
    let total: u32 = entries.iter().map(|e| e.weight).sum();
    if total == 0 {
        return None;
    }
    let mut roll = rng.next_u32_bounded(total);
    for e in entries {
        if roll < e.weight {
            return Some(e);
        }
        roll -= e.weight;
    }
    entries.last()
}

fn parse_spawn_list(val: &Value) -> Vec<SpawnEntry> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(entity_type) = item.get("type").and_then(Value::as_str) else {
            continue;
        };
        let weight = item.get("weight").and_then(Value::as_u64).unwrap_or(1) as u32;
        let (min_count, max_count) = if let Some(count_val) = item.get("count") {
            if let Some(n) = count_val.as_u64() {
                (1, n.max(1) as u32)
            } else if let Some(obj) = count_val.as_object() {
                let min_v = obj
                    .get("min_inclusive")
                    .and_then(Value::as_u64)
                    .unwrap_or(1) as u32;
                let max_v = obj
                    .get("max_inclusive")
                    .and_then(Value::as_u64)
                    .unwrap_or(u64::from(min_v)) as u32;
                (min_v.max(1), max_v.max(min_v.max(1)))
            } else {
                (1, 4)
            }
        } else {
            let min_v = item.get("minCount").and_then(Value::as_u64).unwrap_or(1) as u32;
            let max_v = item
                .get("maxCount")
                .and_then(Value::as_u64)
                .unwrap_or(u64::from(min_v)) as u32;
            (min_v.max(1), max_v.max(min_v.max(1)))
        };
        out.push(SpawnEntry {
            entity_type: entity_type.to_owned(),
            weight,
            min_count,
            max_count,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_vanilla_26_3_biome_and_structure_spawn_tables() {
        let data_dir = Path::new("assets/vanilla/26.3/data");
        if !data_dir.exists() {
            return;
        }
        let table = BiomeSpawnTable::load_from_datapack(data_dir);
        assert!(table.by_biome.len() >= 40);
        let plains = GameRegistries::global()
            .biome_id("minecraft:plains")
            .unwrap();
        let monsters = &table.by_biome[&plains][&MobCategory::Monster];
        assert!(
            monsters
                .iter()
                .any(|e| e.entity_type == "minecraft:creeper")
        );
        assert!(monsters.iter().any(|e| e.entity_type == "minecraft:zombie"));
        // Fortress structure override must include blaze
        let fortress = &table.structure_overrides["minecraft:fortress"][&MobCategory::Monster];
        assert!(fortress.iter().any(|e| e.entity_type == "minecraft:blaze"));
    }

    #[test]
    fn light_gates_and_despawn_sphere_match_vanilla_rules() {
        // Daytime open sky: no monsters; dark cave (sky=0, block=0): monsters allowed
        assert!(!can_monster_spawn(0, 15, 6000, true));
        assert!(can_monster_spawn(0, 0, 6000, true));
        // Torch blocks monster spawning even in a dark cave or at night
        assert!(!can_monster_spawn(1, 0, 6000, true));
        assert!(!can_monster_spawn(1, 15, 18000, true));
        // Midnight open sky: monsters allowed when block_light == 0
        assert!(can_monster_spawn(0, 15, 18000, true));

        // Despawn sphere
        assert_eq!(
            evaluate_despawn_sphere(130.0 * 130.0, 0, false, 1),
            DespawnDecision::DespawnImmediate
        );
        assert_eq!(
            evaluate_despawn_sphere(130.0 * 130.0, 0, true, 1),
            DespawnDecision::Keep
        );
        assert_eq!(
            evaluate_despawn_sphere(50.0 * 50.0, 600, false, 0),
            DespawnDecision::DespawnRandom
        );
        assert_eq!(
            evaluate_despawn_sphere(20.0 * 20.0, 1000, false, 0),
            DespawnDecision::Keep
        );
    }
}
