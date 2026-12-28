//! Data-driven vanilla `dimension_type/*.json` definitions
//! (`net.minecraft.world.level.dimension.DimensionType`).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::chunk::{OVERWORLD_MIN_Y, OVERWORLD_SECTIONS};

/// Canonical vanilla dimension identifiers (`net.minecraft.world.level.Level`).
pub const DIM_OVERWORLD: &str = "minecraft:overworld";
pub const DIM_THE_NETHER: &str = "minecraft:the_nether";
pub const DIM_THE_END: &str = "minecraft:the_end";

/// All built-in vanilla dimensions in canonical order.
pub const VANILLA_DIMENSIONS: [&str; 3] = [DIM_OVERWORLD, DIM_THE_NETHER, DIM_THE_END];

/// Normalizes user/command aliases (`overworld`, `nether`, `the_nether`, `end`, `the_end`, or full
/// `minecraft:*` identifiers) into a canonical dimension ID.
pub fn normalize_dimension_id(input: &str) -> Option<&'static str> {
    match input.trim().to_ascii_lowercase().as_str() {
        "overworld" | "minecraft:overworld" => Some(DIM_OVERWORLD),
        "nether" | "the_nether" | "minecraft:the_nether" => Some(DIM_THE_NETHER),
        "end" | "the_end" | "minecraft:the_end" => Some(DIM_THE_END),
        _ => None,
    }
}

/// Returns the vanilla/Paper Anvil `.mca` region directory for `dim_id` under `world_dir`:
/// - `minecraft:overworld` -> `<world_dir>/region`
/// - `minecraft:the_nether` -> `<world_dir>/DIM-1/region`
/// - `minecraft:the_end` -> `<world_dir>/DIM1/region`
pub fn dimension_region_dir(world_dir: &Path, dim_id: &str) -> PathBuf {
    match dim_id {
        DIM_OVERWORLD => world_dir.join("region"),
        DIM_THE_NETHER => world_dir.join("DIM-1").join("region"),
        DIM_THE_END => world_dir.join("DIM1").join("region"),
        other => {
            let safe = other.replace(':', "_");
            world_dir.join(safe).join("region")
        }
    }
}

/// Generated dimension type / noise settings rows (see `examples/asset_codegen.rs`).
pub struct DimensionTypeStatic {
    pub id: &'static str,
    pub min_y: i32,
    pub height: i32,
    pub logical_height: i32,
    pub has_skylight: bool,
    pub has_ceiling: bool,
    pub water_evaporates: bool,
    pub coordinate_scale: f64,
    pub ambient_light: f32,
    pub default_clock: Option<&'static str>,
}

pub struct DimensionNoiseSettingsStatic {
    pub name: &'static str,
    pub sea_level: i32,
    pub default_block: &'static str,
    pub default_fluid: &'static str,
    pub min_y: i32,
    pub height: i32,
}

include!("../generated/dimension.rs");

/// Basic noise-settings parameters parsed from `worldgen/noise_settings/<name>.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DimensionNoiseSettings {
    pub sea_level: i32,
    pub default_block: String,
    pub default_fluid: String,
    pub min_y: i32,
    pub height: i32,
}

impl DimensionNoiseSettings {
    pub fn nether_default() -> Self {
        Self {
            sea_level: 32,
            default_block: "minecraft:netherrack".to_owned(),
            default_fluid: "minecraft:lava".to_owned(),
            min_y: 0,
            height: 128,
        }
    }

    pub fn end_default() -> Self {
        Self {
            sea_level: 0,
            default_block: "minecraft:end_stone".to_owned(),
            default_fluid: "minecraft:air".to_owned(),
            min_y: 0,
            height: 128,
        }
    }

    /// Compile-time generated vanilla noise settings (`"nether"` / `"end"` / `"overworld"`).
    pub fn embedded(name: &str) -> Option<Self> {
        DIMENSION_NOISE_SETTINGS
            .iter()
            .find(|s| s.name == name)
            .map(|s| Self {
                sea_level: s.sea_level,
                default_block: s.default_block.to_owned(),
                default_fluid: s.default_fluid.to_owned(),
                min_y: s.min_y,
                height: s.height,
            })
    }

    pub fn load_from_datapack(data_dir: impl AsRef<Path>, name: &str) -> Option<Self> {
        let path = data_dir
            .as_ref()
            .join("minecraft/worldgen/noise_settings")
            .join(format!("{name}.json"));
        let text = fs::read_to_string(path).ok()?;
        let val: serde_json::Value = serde_json::from_str(&text).ok()?;
        let sea_level = val.get("sea_level")?.as_i64()? as i32;
        let default_block = parse_block_name(val.get("default_block")?)?;
        let default_fluid = parse_block_name(val.get("default_fluid")?)?;
        let noise = val.get("noise")?;
        let min_y = noise.get("min_y")?.as_i64()? as i32;
        let height = noise.get("height")?.as_i64()? as i32;
        Some(Self {
            sea_level,
            default_block,
            default_fluid,
            min_y,
            height,
        })
    }
}

fn parse_block_name(v: &serde_json::Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        return Some(s.to_owned());
    }
    v.get("Name").and_then(|n| n.as_str()).map(str::to_owned)
}

/// Parsed vanilla `data/minecraft/dimension_type/<id>.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct DimensionTypeDef {
    pub id: String,
    pub min_y: i32,
    pub height: i32,
    pub logical_height: i32,
    pub has_skylight: bool,
    pub has_ceiling: bool,
    pub water_evaporates: bool,
    pub coordinate_scale: f64,
    pub ambient_light: f32,
    pub default_clock: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct DimensionAttributes {
    #[serde(default, rename = "minecraft:gameplay/water_evaporates")]
    water_evaporates: bool,
}

#[derive(Debug, Deserialize)]
struct RawDimensionType {
    #[serde(default)]
    attributes: DimensionAttributes,
    min_y: i32,
    height: i32,
    logical_height: i32,
    has_skylight: bool,
    has_ceiling: bool,
    coordinate_scale: f64,
    ambient_light: f32,
    #[serde(default)]
    default_clock: Option<String>,
}

impl DimensionTypeDef {
    pub fn overworld_default() -> Self {
        Self {
            id: DIM_OVERWORLD.to_owned(),
            min_y: OVERWORLD_MIN_Y,
            height: (OVERWORLD_SECTIONS as i32) * 16,
            logical_height: (OVERWORLD_SECTIONS as i32) * 16,
            has_skylight: true,
            has_ceiling: false,
            water_evaporates: false,
            coordinate_scale: 1.0,
            ambient_light: 0.0,
            default_clock: Some("minecraft:overworld".to_owned()),
        }
    }

    pub fn nether_default() -> Self {
        Self {
            id: DIM_THE_NETHER.to_owned(),
            min_y: 0,
            height: 256,
            logical_height: 128,
            has_skylight: false,
            has_ceiling: true,
            water_evaporates: true,
            coordinate_scale: 8.0,
            ambient_light: 0.1,
            default_clock: None,
        }
    }

    pub fn end_default() -> Self {
        Self {
            id: DIM_THE_END.to_owned(),
            min_y: 0,
            height: 256,
            logical_height: 256,
            has_skylight: true,
            has_ceiling: false,
            water_evaporates: false,
            coordinate_scale: 1.0,
            ambient_light: 0.25,
            default_clock: None,
        }
    }

    pub fn from_json_str(id: impl Into<String>, text: &str) -> Option<Self> {
        let raw: RawDimensionType = serde_json::from_str(text).ok()?;
        Some(Self {
            id: id.into(),
            min_y: raw.min_y,
            height: raw.height,
            logical_height: raw.logical_height,
            has_skylight: raw.has_skylight,
            has_ceiling: raw.has_ceiling,
            water_evaporates: raw.attributes.water_evaporates,
            coordinate_scale: raw.coordinate_scale,
            ambient_light: raw.ambient_light,
            default_clock: raw.default_clock,
        })
    }

    /// Number of 16-block vertical chunk sections in this dimension.
    #[inline]
    pub fn section_count(&self) -> usize {
        (self.height.max(16) / 16) as usize
    }

    #[inline]
    pub fn max_y(&self) -> i32 {
        self.min_y + self.height
    }
}

/// Collection of `DimensionTypeDef`s loaded from `<data_dir>/minecraft/dimension_type/`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DimensionTypeRegistry {
    dims: HashMap<String, DimensionTypeDef>,
}

impl DimensionTypeRegistry {
    /// Builds the registry from compile-time generated vanilla dimension types.
    pub fn embedded() -> Self {
        let dims = DIMENSION_TYPES
            .iter()
            .map(|d| {
                (
                    d.id.to_owned(),
                    DimensionTypeDef {
                        id: d.id.to_owned(),
                        min_y: d.min_y,
                        height: d.height,
                        logical_height: d.logical_height,
                        has_skylight: d.has_skylight,
                        has_ceiling: d.has_ceiling,
                        water_evaporates: d.water_evaporates,
                        coordinate_scale: d.coordinate_scale,
                        ambient_light: d.ambient_light,
                        default_clock: d.default_clock.map(ToOwned::to_owned),
                    },
                )
            })
            .collect();
        Self { dims }
    }

    pub fn load_from_datapack(data_dir: impl AsRef<Path>) -> Self {
        let dir = data_dir.as_ref().join("minecraft/dimension_type");
        let Ok(entries) = fs::read_dir(&dir) else {
            return Self::default();
        };
        let mut dims = HashMap::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let id = format!("minecraft:{stem}");
            if let Ok(text) = fs::read_to_string(&path)
                && let Some(def) = DimensionTypeDef::from_json_str(&id, &text)
            {
                dims.insert(id, def);
            }
        }
        Self { dims }
    }

    pub fn get(&self, id: &str) -> Option<&DimensionTypeDef> {
        self.dims.get(id)
    }

    /// Iterates `(id, def)` for every loaded dimension type.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &DimensionTypeDef)> {
        self.dims.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn overworld(&self) -> DimensionTypeDef {
        self.dims
            .get(DIM_OVERWORLD)
            .cloned()
            .unwrap_or_else(DimensionTypeDef::overworld_default)
    }

    pub fn nether(&self) -> DimensionTypeDef {
        self.dims
            .get(DIM_THE_NETHER)
            .cloned()
            .unwrap_or_else(DimensionTypeDef::nether_default)
    }

    pub fn the_end(&self) -> DimensionTypeDef {
        self.dims
            .get(DIM_THE_END)
            .cloned()
            .unwrap_or_else(DimensionTypeDef::end_default)
    }

    pub fn len(&self) -> usize {
        self.dims.len()
    }

    pub fn is_empty(&self) -> bool {
        self.dims.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_real_vanilla_dimension_types_if_present() {
        let data_dir = Path::new("assets/vanilla/26.3/data");
        let reg = DimensionTypeRegistry::load_from_datapack(data_dir);
        assert_eq!(reg, DimensionTypeRegistry::embedded());
        for name in ["overworld", "nether", "end"] {
            assert_eq!(
                DimensionNoiseSettings::embedded(name),
                DimensionNoiseSettings::load_from_datapack(data_dir, name)
            );
        }
        assert!(reg.len() >= 3);
        assert!(reg.nether().water_evaporates);
        assert!(!reg.overworld().water_evaporates);
        assert!(!reg.the_end().water_evaporates);

        let overworld = reg.get("minecraft:overworld").unwrap();
        assert_eq!(overworld.min_y, -64);
        assert_eq!(overworld.height, 384);
        assert_eq!(overworld.section_count(), 24);
        assert!(overworld.has_skylight);
        assert!(!overworld.has_ceiling);

        let nether = reg.get("minecraft:the_nether").unwrap();
        assert_eq!(nether.min_y, 0);
        assert_eq!(nether.height, 256);
        assert_eq!(nether.section_count(), 16);
        assert!(nether.has_ceiling);
        assert!((nether.coordinate_scale - 8.0).abs() < 1e-6);

        let end = reg.get("minecraft:the_end").unwrap();
        assert_eq!(end.min_y, 0);
        assert_eq!(end.height, 256);
    }
}
