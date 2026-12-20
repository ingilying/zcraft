//! Data-driven Overworld worldgen parameters parsed from vanilla MC 26.3 JSON files:
//! - `data/minecraft/dimension_type/*.json`
//! - `data/minecraft/worldgen/noise/*.json`
//! - `data/minecraft/worldgen/noise_settings/overworld.json`
//! - `data/minecraft/worldgen/biome/*.json`
//! - `data/minecraft/worldgen/feature/{ore_*,oak,birch,spruce}.json`
//! - `data/minecraft/worldgen/placed_feature/ore_*.json`

use std::fs;
use std::path::Path;

use crate::core::GameRegistries;

use super::dimension::{DimensionTypeDef, DimensionTypeRegistry};
use super::noise::OctaveNoise;

/// Parsed vanilla `worldgen/noise/<name>.json` parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct NoiseParams {
    pub first_octave: i32,
    pub amplitudes: Vec<f64>,
}

impl NoiseParams {
    /// Parses both MC 26.3 (`base_octave` + `amplitude_modifiers`) and legacy (`firstOctave` + `amplitudes`).
    pub fn from_json_str(text: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        let first_octave = v
            .get("base_octave")
            .or_else(|| v.get("firstOctave"))
            .and_then(|x| x.as_i64())? as i32;
        let arr = v
            .get("amplitude_modifiers")
            .or_else(|| v.get("amplitudes"))
            .and_then(|x| x.as_array())?;
        let amplitudes: Vec<f64> = arr.iter().filter_map(|x| x.as_f64()).collect();
        if amplitudes.is_empty() {
            return None;
        }
        Some(Self {
            first_octave,
            amplitudes,
        })
    }

    pub fn build(&self, seed: i64) -> OctaveNoise {
        OctaveNoise::new(seed, self.first_octave, &self.amplitudes)
    }
}

/// Data-driven ore generation rule parsed from `placed_feature/ore_*.json` + `feature/ore_*.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct OreRule {
    pub id: String,
    pub stone_ore_state: u32,
    pub deepslate_ore_state: u32,
    pub min_y: i32,
    pub max_y: i32,
    /// Per-block roll threshold out of 1024 derived from vanilla `count` and `size`.
    pub density_per_1024: u64,
}

/// Data-driven tree shape parsed from `worldgen/feature/{oak,birch,spruce}.json`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TreeRule {
    pub trunk_state: u32,
    pub foliage_state: u32,
    pub base_height: i32,
    pub height_rand: u32,
    pub canopy_radius: i32,
}

/// Data-driven biome climate entry parsed from `worldgen/biome/*.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct BiomeRule {
    pub id: String,
    pub biome_id: u32,
    pub temperature: f32,
    pub has_precipitation: bool,
    pub tree_density_chance: Option<u64>,
    pub top_block_state: u32,
    pub filler_block_state: u32,
}

/// Generated worldgen rows (see `examples/asset_codegen.rs`).
pub struct NoiseStatic {
    pub first_octave: i32,
    pub amplitudes: &'static [f64],
}

pub struct OreStatic {
    pub id: &'static str,
    pub stone_ore_state: u32,
    pub deepslate_ore_state: u32,
    pub min_y: i32,
    pub max_y: i32,
    pub density_per_1024: u64,
}

pub struct TreeStatic {
    pub trunk_state: u32,
    pub foliage_state: u32,
    pub base_height: i32,
    pub height_rand: u32,
    pub canopy_radius: i32,
}

pub struct BiomeStatic {
    pub id: &'static str,
    pub biome_id: u32,
    pub temperature: f32,
    pub has_precipitation: bool,
    pub tree_density_chance: Option<u64>,
    pub top_block_state: u32,
    pub filler_block_state: u32,
}

include!("../generated/worldgen.rs");

/// Complete data-driven Overworld worldgen bundle loaded from Mojang's `data/minecraft/`.
#[derive(Debug, Clone, PartialEq)]
pub struct OverworldDataPack {
    pub dimension: DimensionTypeDef,
    pub sea_level: i32,
    pub default_block: u32,
    pub default_fluid: u32,
    pub continentalness: NoiseParams,
    pub erosion: NoiseParams,
    pub ridge: NoiseParams,
    pub temperature: NoiseParams,
    pub vegetation: NoiseParams,
    pub cave_entrance: NoiseParams,
    pub ores: Vec<OreRule>,
    pub trees: Vec<TreeRule>,
    pub biomes: Vec<BiomeRule>,
    pub loaded_from_datapack: bool,
}

impl OverworldDataPack {
    /// Builds the Overworld pack from compile-time generated vanilla worldgen tables.
    pub fn embedded() -> Self {
        let noise = |n: &NoiseStatic| NoiseParams {
            first_octave: n.first_octave,
            amplitudes: n.amplitudes.to_vec(),
        };
        Self {
            dimension: super::dimension::DimensionTypeRegistry::embedded().overworld(),
            sea_level: OVERWORLD_SEA_LEVEL,
            default_block: OVERWORLD_DEFAULT_BLOCK,
            default_fluid: OVERWORLD_DEFAULT_FLUID,
            continentalness: noise(&OVERWORLD_NOISE_CONTINENTALNESS),
            erosion: noise(&OVERWORLD_NOISE_EROSION),
            ridge: noise(&OVERWORLD_NOISE_RIDGE),
            temperature: noise(&OVERWORLD_NOISE_TEMPERATURE),
            vegetation: noise(&OVERWORLD_NOISE_VEGETATION),
            cave_entrance: noise(&OVERWORLD_NOISE_CAVE_ENTRANCE),
            ores: OVERWORLD_ORES
                .iter()
                .map(|o| OreRule {
                    id: o.id.to_owned(),
                    stone_ore_state: o.stone_ore_state,
                    deepslate_ore_state: o.deepslate_ore_state,
                    min_y: o.min_y,
                    max_y: o.max_y,
                    density_per_1024: o.density_per_1024,
                })
                .collect(),
            trees: OVERWORLD_TREES
                .iter()
                .map(|t| TreeRule {
                    trunk_state: t.trunk_state,
                    foliage_state: t.foliage_state,
                    base_height: t.base_height,
                    height_rand: t.height_rand,
                    canopy_radius: t.canopy_radius,
                })
                .collect(),
            biomes: OVERWORLD_BIOMES
                .iter()
                .map(|b| BiomeRule {
                    id: b.id.to_owned(),
                    biome_id: b.biome_id,
                    temperature: b.temperature,
                    has_precipitation: b.has_precipitation,
                    tree_density_chance: b.tree_density_chance,
                    top_block_state: b.top_block_state,
                    filler_block_state: b.filler_block_state,
                })
                .collect(),
            loaded_from_datapack: true,
        }
    }

    /// Loads Overworld dimension, noise, biome, ore, and tree rules directly from `<data_dir>/minecraft/`.
    pub fn load_from_datapack(data_dir: impl AsRef<Path>) -> Self {
        let data_dir = data_dir.as_ref();
        let mc = data_dir.join("minecraft");
        if !mc.is_dir() {
            return Self::default_fallback();
        }

        let regs = GameRegistries::global();
        let state = |name: &str| regs.block_state_id(name).unwrap_or(1);

        let dims = DimensionTypeRegistry::load_from_datapack(data_dir);
        let mut dimension = dims.overworld();

        // Parse `worldgen/noise_settings/overworld.json`
        let mut sea_level = 63;
        let mut default_block = state("minecraft:stone");
        let mut default_fluid = state("minecraft:water");
        if let Ok(text) = fs::read_to_string(mc.join("worldgen/noise_settings/overworld.json"))
            && let Ok(ns) = serde_json::from_str::<serde_json::Value>(&text)
        {
            if let Some(sl) = ns.get("sea_level").and_then(|v| v.as_i64()) {
                sea_level = sl as i32;
            }
            if let Some(blk) = ns.get("default_block").and_then(|v| v.as_str()) {
                default_block = state(blk);
            }
            if let Some(fl) = ns.get("default_fluid").and_then(|v| v.as_str()) {
                default_fluid = state(fl);
            }
            if let Some(noise) = ns.get("noise") {
                if let Some(min_y) = noise.get("min_y").and_then(|v| v.as_i64()) {
                    dimension.min_y = min_y as i32;
                }
                if let Some(height) = noise.get("height").and_then(|v| v.as_i64()) {
                    dimension.height = height as i32;
                }
            }
        }

        let fallback = Self::default_fallback();
        let load_noise = |name: &str, fb: NoiseParams| -> NoiseParams {
            fs::read_to_string(mc.join(format!("worldgen/noise/{name}.json")))
                .ok()
                .and_then(|t| NoiseParams::from_json_str(&t))
                .unwrap_or(fb)
        };

        let continentalness = load_noise("continentalness", fallback.continentalness);
        let erosion = load_noise("erosion", fallback.erosion);
        let ridge = load_noise("ridge", fallback.ridge);
        let temperature = load_noise("temperature", fallback.temperature);
        let vegetation = load_noise("vegetation", fallback.vegetation);
        let cave_entrance = load_noise("cave_entrance", fallback.cave_entrance);

        let ores = load_ores_from_datapack(&mc, &dimension, regs);
        let trees = load_trees_from_datapack(&mc, regs);
        let biomes = load_biomes_from_datapack(&mc, regs);

        Self {
            dimension,
            sea_level,
            default_block,
            default_fluid,
            continentalness,
            erosion,
            ridge,
            temperature,
            vegetation,
            cave_entrance,
            ores: if ores.is_empty() { fallback.ores } else { ores },
            trees: if trees.is_empty() {
                fallback.trees
            } else {
                trees
            },
            biomes: if biomes.is_empty() {
                fallback.biomes
            } else {
                biomes
            },
            loaded_from_datapack: true,
        }
    }

    /// Minimal built-in fallback used only when no runtime datapack directory is mounted.
    pub fn default_fallback() -> Self {
        let regs = GameRegistries::global();
        let b = |name: &str| regs.block_state_id(name).unwrap_or(1);
        let bio = |name: &str| regs.biome_id(name).unwrap_or(0);

        Self {
            dimension: DimensionTypeDef::overworld_default(),
            sea_level: 63,
            default_block: b("minecraft:stone"),
            default_fluid: b("minecraft:water"),
            continentalness: NoiseParams {
                first_octave: -9,
                amplitudes: vec![1.0, 0.5, 0.25],
            },
            erosion: NoiseParams {
                first_octave: -8,
                amplitudes: vec![1.0, 0.5, 0.25],
            },
            ridge: NoiseParams {
                first_octave: -7,
                amplitudes: vec![1.0, 0.5, 0.25, 0.125],
            },
            temperature: NoiseParams {
                first_octave: -10,
                amplitudes: vec![1.0, 0.5],
            },
            vegetation: NoiseParams {
                first_octave: -10,
                amplitudes: vec![1.0, 0.5],
            },
            cave_entrance: NoiseParams {
                first_octave: -6,
                amplitudes: vec![1.0, 0.5],
            },
            ores: vec![
                OreRule {
                    id: "minecraft:ore_diamond".to_owned(),
                    stone_ore_state: b("minecraft:diamond_ore"),
                    deepslate_ore_state: b("minecraft:deepslate_diamond_ore"),
                    min_y: -60,
                    max_y: 16,
                    density_per_1024: 3,
                },
                OreRule {
                    id: "minecraft:ore_gold".to_owned(),
                    stone_ore_state: b("minecraft:gold_ore"),
                    deepslate_ore_state: b("minecraft:deepslate_gold_ore"),
                    min_y: -56,
                    max_y: 32,
                    density_per_1024: 6,
                },
                OreRule {
                    id: "minecraft:ore_iron".to_owned(),
                    stone_ore_state: b("minecraft:iron_ore"),
                    deepslate_ore_state: b("minecraft:deepslate_iron_ore"),
                    min_y: -32,
                    max_y: 64,
                    density_per_1024: 13,
                },
                OreRule {
                    id: "minecraft:ore_coal".to_owned(),
                    stone_ore_state: b("minecraft:coal_ore"),
                    deepslate_ore_state: b("minecraft:deepslate_coal_ore"),
                    min_y: 0,
                    max_y: 96,
                    density_per_1024: 16,
                },
            ],
            trees: vec![
                TreeRule {
                    trunk_state: b("minecraft:oak_log"),
                    foliage_state: b("minecraft:oak_leaves"),
                    base_height: 4,
                    height_rand: 2,
                    canopy_radius: 2,
                },
                TreeRule {
                    trunk_state: b("minecraft:birch_log"),
                    foliage_state: b("minecraft:birch_leaves"),
                    base_height: 5,
                    height_rand: 2,
                    canopy_radius: 2,
                },
            ],
            biomes: vec![
                BiomeRule {
                    id: "minecraft:plains".to_owned(),
                    biome_id: bio("minecraft:plains"),
                    temperature: 0.8,
                    has_precipitation: true,
                    tree_density_chance: Some(95),
                    top_block_state: b("minecraft:grass_block"),
                    filler_block_state: b("minecraft:dirt"),
                },
                BiomeRule {
                    id: "minecraft:forest".to_owned(),
                    biome_id: bio("minecraft:forest"),
                    temperature: 0.7,
                    has_precipitation: true,
                    tree_density_chance: Some(18),
                    top_block_state: b("minecraft:grass_block"),
                    filler_block_state: b("minecraft:dirt"),
                },
                BiomeRule {
                    id: "minecraft:desert".to_owned(),
                    biome_id: bio("minecraft:desert"),
                    temperature: 2.0,
                    has_precipitation: false,
                    tree_density_chance: None,
                    top_block_state: b("minecraft:sand"),
                    filler_block_state: b("minecraft:sandstone"),
                },
                BiomeRule {
                    id: "minecraft:snowy_plains".to_owned(),
                    biome_id: bio("minecraft:snowy_plains"),
                    temperature: 0.0,
                    has_precipitation: true,
                    tree_density_chance: None,
                    top_block_state: b("minecraft:snow_block"),
                    filler_block_state: b("minecraft:dirt"),
                },
                BiomeRule {
                    id: "minecraft:windswept_hills".to_owned(),
                    biome_id: bio("minecraft:windswept_hills"),
                    temperature: 0.2,
                    has_precipitation: true,
                    tree_density_chance: None,
                    top_block_state: b("minecraft:stone"),
                    filler_block_state: b("minecraft:gravel"),
                },
                BiomeRule {
                    id: "minecraft:ocean".to_owned(),
                    biome_id: bio("minecraft:ocean"),
                    temperature: 0.5,
                    has_precipitation: true,
                    tree_density_chance: None,
                    top_block_state: b("minecraft:sand"),
                    filler_block_state: b("minecraft:dirt"),
                },
            ],
            loaded_from_datapack: false,
        }
    }
}

fn resolve_vertical_anchor(anchor: &serde_json::Value, dim: &DimensionTypeDef) -> Option<i32> {
    if let Some(abs) = anchor.get("absolute").and_then(|v| v.as_i64()) {
        return Some(abs as i32);
    }
    if let Some(above) = anchor.get("above_bottom").and_then(|v| v.as_i64()) {
        return Some(dim.min_y + above as i32);
    }
    if let Some(below) = anchor.get("below_top").and_then(|v| v.as_i64()) {
        return Some(dim.max_y() - 1 - below as i32);
    }
    None
}

fn load_ores_from_datapack(
    mc_dir: &Path,
    dim: &DimensionTypeDef,
    regs: &GameRegistries,
) -> Vec<OreRule> {
    let placed_names = [
        "ore_diamond",
        "ore_gold",
        "ore_redstone",
        "ore_lapis",
        "ore_iron_middle",
        "ore_copper",
        "ore_coal_upper",
    ];
    let mut rules = Vec::new();
    for name in placed_names {
        let Ok(placed_text) =
            fs::read_to_string(mc_dir.join(format!("worldgen/placed_feature/{name}.json")))
        else {
            continue;
        };
        let Ok(placed) = serde_json::from_str::<serde_json::Value>(&placed_text) else {
            continue;
        };
        let Some(feature_id) = placed.get("feature").and_then(|v| v.as_str()) else {
            continue;
        };
        let feature_name = feature_id.strip_prefix("minecraft:").unwrap_or(feature_id);
        let Ok(feat_text) =
            fs::read_to_string(mc_dir.join(format!("worldgen/feature/{feature_name}.json")))
        else {
            continue;
        };
        let Ok(feat) = serde_json::from_str::<serde_json::Value>(&feat_text) else {
            continue;
        };
        if feat.get("type").and_then(|v| v.as_str()) != Some("minecraft:ore") {
            continue;
        }
        let size = feat.get("size").and_then(|v| v.as_u64()).unwrap_or(6);
        let Some(targets) = feat.get("targets").and_then(|v| v.as_array()) else {
            continue;
        };

        let mut stone_ore = None;
        let mut deepslate_ore = None;
        for t in targets {
            let state_name = t.get("state").and_then(|s| {
                s.as_str()
                    .or_else(|| s.get("Name").and_then(|n| n.as_str()))
            });
            if let Some(sname) = state_name
                && let Some(sid) = regs.block_state_id(sname)
            {
                if sname.contains("deepslate") {
                    deepslate_ore = Some(sid);
                } else if stone_ore.is_none() {
                    stone_ore = Some(sid);
                }
            }
        }
        let Some(stone_ore_state) = stone_ore.or(deepslate_ore) else {
            continue;
        };
        let deepslate_ore_state = deepslate_ore.unwrap_or(stone_ore_state);

        let mut count = 8u64;
        let mut min_y = dim.min_y;
        let mut max_y = 64;
        if let Some(placements) = placed.get("placement").and_then(|v| v.as_array()) {
            for p in placements {
                match p.get("type").and_then(|v| v.as_str()) {
                    Some("minecraft:count") => {
                        if let Some(c) = p.get("count").and_then(|v| v.as_u64()) {
                            count = c;
                        }
                    }
                    Some("minecraft:height_range") => {
                        if let Some(h) = p.get("height") {
                            if let Some(lo) = h
                                .get("min_inclusive")
                                .and_then(|a| resolve_vertical_anchor(a, dim))
                            {
                                min_y = lo.max(dim.min_y);
                            }
                            if let Some(hi) = h
                                .get("max_inclusive")
                                .and_then(|a| resolve_vertical_anchor(a, dim))
                            {
                                max_y = hi.min(dim.max_y() - 1);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // Convert vanilla chunk vein count & size into a compact per-block roll out of 1024
        let density_per_1024 = ((count * size) / 14).clamp(2, 18);
        rules.push(OreRule {
            id: format!("minecraft:{name}"),
            stone_ore_state,
            deepslate_ore_state,
            min_y,
            max_y,
            density_per_1024,
        });
    }
    rules
}

fn load_trees_from_datapack(mc_dir: &Path, regs: &GameRegistries) -> Vec<TreeRule> {
    let feature_names = ["oak", "birch", "spruce"];
    let mut trees = Vec::new();
    for name in feature_names {
        let Ok(text) = fs::read_to_string(mc_dir.join(format!("worldgen/feature/{name}.json")))
        else {
            continue;
        };
        let Ok(feat) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if feat.get("type").and_then(|v| v.as_str()) != Some("minecraft:tree") {
            continue;
        }
        let trunk_name = feat
            .get("trunk_provider")
            .and_then(|p| {
                p.get("id")
                    .or_else(|| p.get("state").and_then(|s| s.get("Name")))
            })
            .and_then(|v| v.as_str());
        let foliage_name = feat
            .get("foliage_provider")
            .and_then(|p| {
                p.get("id")
                    .or_else(|| p.get("state").and_then(|s| s.get("Name")))
            })
            .and_then(|v| v.as_str());
        let (Some(trunk_name), Some(foliage_name)) = (trunk_name, foliage_name) else {
            continue;
        };
        let (Some(trunk_state), Some(foliage_state)) = (
            regs.block_state_id(trunk_name),
            regs.block_state_id(foliage_name),
        ) else {
            continue;
        };
        let base_height = feat
            .get("trunk_placer")
            .and_then(|p| p.get("base_height"))
            .and_then(|v| v.as_i64())
            .unwrap_or(4) as i32;
        let height_rand = feat
            .get("trunk_placer")
            .and_then(|p| p.get("height_rand_a"))
            .and_then(|v| v.as_u64())
            .unwrap_or(2)
            .max(1) as u32;
        let canopy_radius = feat
            .get("foliage_placer")
            .and_then(|p| p.get("radius"))
            .and_then(|v| v.as_i64())
            .unwrap_or(2)
            .clamp(1, 3) as i32;

        trees.push(TreeRule {
            trunk_state,
            foliage_state,
            base_height,
            height_rand,
            canopy_radius,
        });
    }
    trees
}

fn load_biomes_from_datapack(mc_dir: &Path, regs: &GameRegistries) -> Vec<BiomeRule> {
    let candidates = [
        "plains",
        "forest",
        "desert",
        "snowy_plains",
        "windswept_hills",
        "ocean",
    ];
    let b = |name: &str| regs.block_state_id(name).unwrap_or(1);
    let mut out = Vec::new();
    for short in candidates {
        let Ok(text) = fs::read_to_string(mc_dir.join(format!("worldgen/biome/{short}.json")))
        else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let id = format!("minecraft:{short}");
        let biome_id = regs.biome_id(&id).unwrap_or(0);
        let temperature = json
            .get("temperature")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.5) as f32;
        let has_precipitation = json
            .get("has_precipitation")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        // Inspect biome's placed_feature lists to detect whether it grows dense or sparse trees
        let has_tree_feature =
            json.get("features")
                .and_then(|v| v.as_array())
                .is_some_and(|steps| {
                    steps.iter().any(|step| {
                        step.as_array().is_some_and(|list| {
                            list.iter()
                                .filter_map(|x| x.as_str())
                                .any(|f| f.contains("tree"))
                        })
                    })
                });
        let tree_density_chance = if !has_tree_feature || short == "ocean" {
            None
        } else if short == "forest" {
            Some(18)
        } else {
            Some(95)
        };

        let (top_block_state, filler_block_state) = if !has_precipitation && temperature >= 1.5 {
            (b("minecraft:sand"), b("minecraft:sandstone"))
        } else if temperature <= 0.1 {
            (b("minecraft:snow_block"), b("minecraft:dirt"))
        } else if short == "windswept_hills" {
            (b("minecraft:stone"), b("minecraft:gravel"))
        } else if short == "ocean" {
            (b("minecraft:sand"), b("minecraft:dirt"))
        } else {
            (b("minecraft:grass_block"), b("minecraft:dirt"))
        };

        out.push(BiomeRule {
            id,
            biome_id,
            temperature,
            has_precipitation,
            tree_density_chance,
            top_block_state,
            filler_block_state,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_real_vanilla_worldgen_noise_ores_trees_and_biomes_if_present() {
        let data_dir = Path::new("assets/vanilla/26.3/data");
        let pack = OverworldDataPack::load_from_datapack(data_dir);
        assert_eq!(
            pack,
            OverworldDataPack::embedded(),
            "generated worldgen pack must match datapack"
        );
        assert!(pack.loaded_from_datapack);
        assert_eq!(pack.dimension.min_y, -64);
        assert_eq!(pack.dimension.height, 384);
        assert_eq!(pack.sea_level, 63);
        assert_eq!(pack.continentalness.first_octave, -9);
        assert!(pack.ores.len() >= 5, "expected >=5 vanilla ore rules");
        assert!(pack.trees.len() >= 2, "expected >=2 vanilla tree rules");
        assert_eq!(pack.biomes.len(), 6);
    }
}
