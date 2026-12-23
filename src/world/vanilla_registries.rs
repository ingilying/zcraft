//! Data-driven vanilla registries that were previously only synchronized to clients:
//! enchantments, armor-trim patterns/materials, jukebox songs, goat-horn instruments,
//! painting variants, banner patterns, and decorated-pot patterns.

use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use serde_json::Value;

use super::recipe::Ingredient;
use super::recipe::IngredientStatic;
use super::tags::TagRegistry;

// Compile-time tables emitted by `cargo run --release --example asset_codegen`.
pub struct EnchantmentDefStatic {
    pub id: &'static str,
    pub max_level: u8,
    pub weight: u32,
    pub anvil_cost: u32,
    pub min_cost_base: f32,
    pub min_cost_per_level: f32,
    pub max_cost_base: f32,
    pub max_cost_per_level: f32,
    pub supported_items: super::recipe::IngredientStatic,
    pub primary_items: Option<super::recipe::IngredientStatic>,
    pub exclusive_set: Option<&'static str>,
    pub slots: &'static [&'static str],
}

pub struct TrimPatternStatic {
    pub id: &'static str,
    pub asset_id: &'static str,
    pub decal: bool,
}

pub struct TrimMaterialStatic {
    pub id: &'static str,
    pub asset_id: &'static str,
    pub color: i32,
}

pub struct JukeboxSongStatic {
    pub id: &'static str,
    pub comparator_output: u8,
    pub length_seconds: f32,
    pub sound_event: &'static str,
}

pub struct InstrumentStatic {
    pub id: &'static str,
    pub range: f32,
    pub use_duration: f32,
    pub sound_event: &'static str,
}

pub struct PaintingVariantStatic {
    pub id: &'static str,
    pub asset_id: &'static str,
    pub width: u8,
    pub height: u8,
}

pub struct BannerPatternStatic {
    pub id: &'static str,
    pub asset_id: &'static str,
    pub translation_key: &'static str,
}

pub struct DecoratedPotPatternStatic {
    pub id: &'static str,
    pub asset_id: &'static str,
}

include!("../generated/vanilla_registries.rs");

/// A parsed linear `LevelBasedValue`: `base + per_level_above_first * (level - 1)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LevelBasedValue {
    pub base: f32,
    pub per_level_above_first: f32,
}

impl LevelBasedValue {
    pub fn calculate(&self, level: u8) -> f32 {
        self.base + self.per_level_above_first * f32::from(level.saturating_sub(1))
    }
}

/// Parsed `data/minecraft/enchantment/<id>.json` definition.
#[derive(Debug, Clone, PartialEq)]
pub struct EnchantmentDef {
    pub id: String,
    pub max_level: u8,
    pub weight: u32,
    pub anvil_cost: u32,
    pub min_cost: LevelBasedValue,
    pub max_cost: LevelBasedValue,
    pub supported_items: Ingredient,
    pub primary_items: Option<Ingredient>,
    pub exclusive_set: Option<String>,
    pub slots: Vec<String>,
}

impl EnchantmentDef {
    pub fn min_cost_at(&self, level: u8) -> i32 {
        self.min_cost.calculate(level) as i32
    }

    pub fn max_cost_at(&self, level: u8) -> i32 {
        self.max_cost.calculate(level) as i32
    }

    pub fn is_supported_item(&self, item_name: &str, tags: &TagRegistry) -> bool {
        self.supported_items.matches(item_name, tags)
    }

    pub fn is_primary_item(&self, item_name: &str, tags: &TagRegistry) -> bool {
        if !self.is_supported_item(item_name, tags) {
            return false;
        }
        match &self.primary_items {
            Some(primary) => primary.matches(item_name, tags),
            None => true,
        }
    }

    pub fn matches_slot(&self, slot: &str) -> bool {
        self.slots.iter().any(|s| match s.as_str() {
            "any" => true,
            "hand" => slot == "mainhand" || slot == "offhand",
            "armor" => matches!(slot, "head" | "chest" | "legs" | "feet"),
            other => other == slot,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrimPattern {
    pub id: String,
    pub asset_id: String,
    pub decal: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrimMaterial {
    pub id: String,
    pub asset_id: String,
    pub color: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JukeboxSong {
    pub id: String,
    pub comparator_output: u8,
    pub length_seconds: f32,
    pub sound_event: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Instrument {
    pub id: String,
    pub range: f32,
    pub use_duration: f32,
    pub sound_event: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PaintingVariant {
    pub id: String,
    pub asset_id: String,
    pub width: u8,
    pub height: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BannerPattern {
    pub id: String,
    pub asset_id: String,
    pub translation_key: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecoratedPotPattern {
    pub id: String,
    pub asset_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VanillaRegistries {
    pub enchantments: Vec<EnchantmentDef>,
    pub trim_patterns: Vec<TrimPattern>,
    pub trim_materials: Vec<TrimMaterial>,
    pub jukebox_songs: Vec<JukeboxSong>,
    pub instruments: Vec<Instrument>,
    pub painting_variants: Vec<PaintingVariant>,
    pub banner_patterns: Vec<BannerPattern>,
    pub decorated_pot_patterns: Vec<DecoratedPotPattern>,
}

impl Default for VanillaRegistries {
    fn default() -> Self {
        Self {
            enchantments: Vec::new(),
            trim_patterns: Vec::new(),
            trim_materials: Vec::new(),
            jukebox_songs: Vec::new(),
            instruments: Vec::new(),
            painting_variants: Vec::new(),
            banner_patterns: Vec::new(),
            decorated_pot_patterns: Vec::new(),
        }
    }
}

impl VanillaRegistries {
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<VanillaRegistries> = OnceLock::new();
        GLOBAL.get_or_init(Self::embedded)
    }

    pub fn empty() -> Self {
        Self::default()
    }

    pub fn embedded() -> Self {
        Self {
            enchantments: ENCHANTMENTS
                .iter()
                .map(|e| EnchantmentDef {
                    id: e.id.to_owned(),
                    max_level: e.max_level,
                    weight: e.weight,
                    anvil_cost: e.anvil_cost,
                    min_cost: LevelBasedValue {
                        base: e.min_cost_base,
                        per_level_above_first: e.min_cost_per_level,
                    },
                    max_cost: LevelBasedValue {
                        base: e.max_cost_base,
                        per_level_above_first: e.max_cost_per_level,
                    },
                    supported_items: e.supported_items.build(),
                    primary_items: e.primary_items.as_ref().map(|i| i.build()),
                    exclusive_set: e.exclusive_set.map(str::to_owned),
                    slots: e.slots.iter().map(|s| (*s).to_owned()).collect(),
                })
                .collect(),
            trim_patterns: TRIM_PATTERNS
                .iter()
                .map(|t| TrimPattern {
                    id: t.id.to_owned(),
                    asset_id: t.asset_id.to_owned(),
                    decal: t.decal,
                })
                .collect(),
            trim_materials: TRIM_MATERIALS
                .iter()
                .map(|m| TrimMaterial {
                    id: m.id.to_owned(),
                    asset_id: m.asset_id.to_owned(),
                    color: m.color,
                })
                .collect(),
            jukebox_songs: JUKEBOX_SONGS
                .iter()
                .map(|s| JukeboxSong {
                    id: s.id.to_owned(),
                    comparator_output: s.comparator_output,
                    length_seconds: s.length_seconds,
                    sound_event: s.sound_event.to_owned(),
                })
                .collect(),
            instruments: INSTRUMENTS
                .iter()
                .map(|i| Instrument {
                    id: i.id.to_owned(),
                    range: i.range,
                    use_duration: i.use_duration,
                    sound_event: i.sound_event.to_owned(),
                })
                .collect(),
            painting_variants: PAINTING_VARIANTS
                .iter()
                .map(|p| PaintingVariant {
                    id: p.id.to_owned(),
                    asset_id: p.asset_id.to_owned(),
                    width: p.width,
                    height: p.height,
                })
                .collect(),
            banner_patterns: BANNER_PATTERNS
                .iter()
                .map(|b| BannerPattern {
                    id: b.id.to_owned(),
                    asset_id: b.asset_id.to_owned(),
                    translation_key: b.translation_key.to_owned(),
                })
                .collect(),
            decorated_pot_patterns: DECORATED_POT_PATTERNS
                .iter()
                .map(|p| DecoratedPotPattern {
                    id: p.id.to_owned(),
                    asset_id: p.asset_id.to_owned(),
                })
                .collect(),
        }
    }

    pub fn load_from_datapack(data_dir: impl AsRef<Path>) -> Self {
        let mc = data_dir.as_ref().join("minecraft");
        Self {
            enchantments: load_enchantments(&mc.join("enchantment")),
            trim_patterns: load_trim_patterns(&mc.join("trim_pattern")),
            trim_materials: load_trim_materials(&mc.join("trim_material")),
            jukebox_songs: load_jukebox_songs(&mc.join("jukebox_song")),
            instruments: load_instruments(&mc.join("instrument")),
            painting_variants: load_painting_variants(&mc.join("painting_variant")),
            banner_patterns: load_banner_patterns(&mc.join("banner_pattern")),
            decorated_pot_patterns: load_decorated_pot_patterns(&mc.join("decorated_pot_pattern")),
        }
    }

    pub fn enchantment(&self, id: &str) -> Option<&EnchantmentDef> {
        self.enchantments
            .iter()
            .find(|e| normalize(id) == e.id)
    }

    pub fn enchantment_by_index(&self, index: usize) -> Option<&EnchantmentDef> {
        self.enchantments.get(index)
    }

    pub fn trim_pattern(&self, id: &str) -> Option<&TrimPattern> {
        self.trim_patterns.iter().find(|p| normalize(id) == p.id)
    }

    pub fn trim_material(&self, id: &str) -> Option<&TrimMaterial> {
        self.trim_materials.iter().find(|m| normalize(id) == m.id)
    }

    pub fn jukebox_song(&self, id: &str) -> Option<&JukeboxSong> {
        self.jukebox_songs.iter().find(|s| normalize(id) == s.id)
    }

    pub fn instrument(&self, id: &str) -> Option<&Instrument> {
        self.instruments.iter().find(|i| normalize(id) == i.id)
    }

    pub fn painting_variant(&self, id: &str) -> Option<&PaintingVariant> {
        self.painting_variants
            .iter()
            .find(|p| normalize(id) == p.id)
    }

    pub fn banner_pattern(&self, id: &str) -> Option<&BannerPattern> {
        self.banner_patterns
            .iter()
            .find(|b| normalize(id) == b.id)
    }

    pub fn decorated_pot_pattern(&self, id: &str) -> Option<&DecoratedPotPattern> {
        self.decorated_pot_patterns
            .iter()
            .find(|p| normalize(id) == p.id)
    }
}

fn normalize(id: &str) -> String {
    if id.contains(':') {
        id.to_owned()
    } else {
        format!("minecraft:{id}")
    }
}

fn json_files(dir: &Path) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    collect(dir, dir, &mut out);
    out
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, Value)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(root, &path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("json")
            && let Ok(rel) = path.strip_prefix(root)
            && let Ok(text) = fs::read_to_string(&path)
            && let Ok(json) = serde_json::from_str::<Value>(&text)
        {
            let rel = rel
                .with_extension("")
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            out.push((format!("minecraft:{rel}"), json));
        }
    }
}

fn load_enchantments(dir: &Path) -> Vec<EnchantmentDef> {
    let mut files = json_files(dir);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
        .into_iter()
        .filter_map(|(id, json)| {
            let supported_items = Ingredient::from_json(json.get("supported_items")?)?;
            let primary_items = json
                .get("primary_items")
                .and_then(Ingredient::from_json);
            let slots = json
                .get("slots")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let lbv = |key: &str| -> LevelBasedValue {
                let Some(v) = json.get(key) else {
                    return LevelBasedValue {
                        base: 0.0,
                        per_level_above_first: 0.0,
                    };
                };
                if let Some(n) = v.as_f64() {
                    return LevelBasedValue {
                        base: n as f32,
                        per_level_above_first: 0.0,
                    };
                }
                LevelBasedValue {
                    base: v.get("base").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                    per_level_above_first: v
                        .get("per_level_above_first")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0) as f32,
                }
            };
            Some(EnchantmentDef {
                id,
                max_level: json.get("max_level")?.as_u64()?.clamp(1, 255) as u8,
                weight: json.get("weight").and_then(Value::as_u64).unwrap_or(1) as u32,
                anvil_cost: json.get("anvil_cost").and_then(Value::as_u64).unwrap_or(0) as u32,
                min_cost: lbv("min_cost"),
                max_cost: lbv("max_cost"),
                supported_items,
                primary_items,
                exclusive_set: json
                    .get("exclusive_set")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                slots,
            })
        })
        .collect()
}

fn load_trim_patterns(dir: &Path) -> Vec<TrimPattern> {
    let mut files = json_files(dir);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
        .into_iter()
        .filter_map(|(id, json)| {
            Some(TrimPattern {
                asset_id: json.get("asset_id")?.as_str()?.to_owned(),
                decal: json.get("decal").and_then(Value::as_bool).unwrap_or(false),
                id,
            })
        })
        .collect()
}

fn load_trim_materials(dir: &Path) -> Vec<TrimMaterial> {
    let mut files = json_files(dir);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
        .into_iter()
        .filter_map(|(id, json)| {
            let asset_id = json
                .get("palette_id")
                .and_then(Value::as_str)
                .or_else(|| json.get("asset_id").and_then(Value::as_str))?
                .to_owned();
            let color = json
                .get("description")
                .and_then(|d| d.get("color"))
                .and_then(Value::as_str)
                .and_then(parse_hex_color)
                .unwrap_or(0);
            Some(TrimMaterial {
                id,
                asset_id,
                color,
            })
        })
        .collect()
}

fn parse_hex_color(s: &str) -> Option<i32> {
    i32::from_str_radix(s.trim_start_matches('#'), 16).ok()
}

fn load_jukebox_songs(dir: &Path) -> Vec<JukeboxSong> {
    let mut files = json_files(dir);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
        .into_iter()
        .filter_map(|(id, json)| {
            Some(JukeboxSong {
                id,
                comparator_output: json
                    .get("comparator_output")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .clamp(0, 15) as u8,
                length_seconds: json
                    .get("length_in_seconds")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as f32,
                sound_event: json.get("sound_event")?.as_str()?.to_owned(),
            })
        })
        .collect()
}

fn load_instruments(dir: &Path) -> Vec<Instrument> {
    let mut files = json_files(dir);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
        .into_iter()
        .filter_map(|(id, json)| {
            Some(Instrument {
                id,
                range: json.get("range").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                use_duration: json
                    .get("use_duration")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as f32,
                sound_event: json.get("sound_event")?.as_str()?.to_owned(),
            })
        })
        .collect()
}

fn load_painting_variants(dir: &Path) -> Vec<PaintingVariant> {
    let mut files = json_files(dir);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
        .into_iter()
        .filter_map(|(id, json)| {
            Some(PaintingVariant {
                id,
                asset_id: json.get("asset_id")?.as_str()?.to_owned(),
                width: json
                    .get("width")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .clamp(1, 255) as u8,
                height: json
                    .get("height")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .clamp(1, 255) as u8,
            })
        })
        .collect()
}

fn load_banner_patterns(dir: &Path) -> Vec<BannerPattern> {
    let mut files = json_files(dir);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
        .into_iter()
        .filter_map(|(id, json)| {
            Some(BannerPattern {
                id,
                asset_id: json.get("asset_id")?.as_str()?.to_owned(),
                translation_key: json
                    .get("translation_key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect()
}

fn load_decorated_pot_patterns(dir: &Path) -> Vec<DecoratedPotPattern> {
    let mut files = json_files(dir);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
        .into_iter()
        .filter_map(|(id, json)| {
            Some(DecoratedPotPattern {
                id,
                asset_id: json.get("asset_id")?.as_str()?.to_owned(),
            })
        })
        .collect()
}

/// Maps the eleven vanilla trim-material items to their registry keys
/// (`Items.java` `.trimMaterial(...)` components).
pub fn trim_material_key_for_item(item_name: &str) -> Option<&'static str> {
    Some(match item_name {
        "minecraft:quartz" => "minecraft:quartz",
        "minecraft:iron_ingot" => "minecraft:iron",
        "minecraft:netherite_ingot" => "minecraft:netherite",
        "minecraft:redstone" => "minecraft:redstone",
        "minecraft:copper_ingot" => "minecraft:copper",
        "minecraft:gold_ingot" => "minecraft:gold",
        "minecraft:emerald" => "minecraft:emerald",
        "minecraft:diamond" => "minecraft:diamond",
        "minecraft:lapis_lazuli" => "minecraft:lapis",
        "minecraft:amethyst_shard" => "minecraft:amethyst",
        "minecraft:resin_brick" => "minecraft:resin",
        _ => return None,
    })
}

/// Enchanting-table eligible enchantment lookup helpers.
pub fn enchanting_table_enchantments<'a>(
    reg: &'a VanillaRegistries,
    tags: &TagRegistry,
) -> Vec<&'a EnchantmentDef> {
    reg.enchantments
        .iter()
        .filter(|e| tags.has_tag("enchantment", "minecraft:in_enchanting_table", &e.id))
        .collect()
}

/// Returns true when two enchantments may coexist on one item (`Enchantment.areCompatible`).
pub fn enchantments_compatible(
    reg: &VanillaRegistries,
    tags: &TagRegistry,
    a: &EnchantmentDef,
    b: &EnchantmentDef,
) -> bool {
    if a.id == b.id {
        return false;
    }
    let excludes = |x: &EnchantmentDef, y: &EnchantmentDef| {
        x.exclusive_set
            .as_deref()
            .is_some_and(|tag| tags.has_tag("enchantment", tag, &y.id))
    };
    !excludes(a, b) && !excludes(b, a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_registries_match_vanilla_datapack() {
        let data = Path::new("assets/vanilla/26.3/data");
        let loaded = VanillaRegistries::load_from_datapack(data);
        let embedded = VanillaRegistries::embedded();
        assert_eq!(loaded, embedded);
        assert_eq!(loaded.enchantments.len(), 43);
        assert_eq!(loaded.trim_patterns.len(), 18);
        assert_eq!(loaded.trim_materials.len(), 11);
        assert_eq!(loaded.jukebox_songs.len(), 22);
        assert_eq!(loaded.instruments.len(), 8);
        assert_eq!(loaded.painting_variants.len(), 51);
        assert_eq!(loaded.banner_patterns.len(), 43);
        assert_eq!(loaded.decorated_pot_patterns.len(), 23);
    }

    #[test]
    fn parses_enchantment_definitions_and_tags() {
        let reg = VanillaRegistries::global();
        let tags = TagRegistry::global();
        let sharpness = reg.enchantment("minecraft:sharpness").unwrap();
        assert_eq!(sharpness.max_level, 5);
        assert_eq!(sharpness.weight, 10);
        assert_eq!(sharpness.anvil_cost, 1);
        assert_eq!(sharpness.min_cost_at(1), 1);
        assert_eq!(sharpness.min_cost_at(5), 45);
        assert!(sharpness.is_primary_item("minecraft:diamond_sword", tags));
        assert!(!sharpness.is_primary_item("minecraft:diamond_helmet", tags));
        assert!(tags.has_tag(
            "enchantment",
            "minecraft:exclusive_set/damage",
            "minecraft:sharpness"
        ));
        let smite = reg.enchantment("minecraft:smite").unwrap();
        assert!(!enchantments_compatible(reg, tags, sharpness, smite));
        assert!(smite.is_primary_item("minecraft:diamond_sword", tags));
    }

    #[test]
    fn trim_material_items_map_to_registry_keys() {
        let reg = VanillaRegistries::global();
        assert_eq!(
            trim_material_key_for_item("minecraft:resin_brick"),
            Some("minecraft:resin")
        );
        assert!(reg.trim_material("minecraft:resin").is_some());
        assert_eq!(
            reg.trim_pattern("minecraft:bolt").unwrap().asset_id,
            "minecraft:bolt"
        );
    }
}
