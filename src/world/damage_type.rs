//! Data-driven vanilla damage types (`data/minecraft/damage_type/*.json`).

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use super::tags::TagRegistry;

/// Generated damage type row (see `examples/asset_codegen.rs`).
pub struct DamageTypeStatic {
    pub id: &'static str,
    pub message_id: &'static str,
    pub exhaustion: f32,
    pub scaling: &'static str,
    pub bypasses_armor: bool,
    pub is_fire: bool,
    pub is_fall: bool,
    pub is_projectile: bool,
}

include!("../generated/damage_types.rs");

/// Parsed vanilla `data/minecraft/damage_type/<id>.json` + tag flags.
#[derive(Debug, Clone, PartialEq)]
pub struct DamageTypeDef {
    pub id: String,
    pub message_id: String,
    pub exhaustion: f32,
    pub scaling: String,
    pub bypasses_armor: bool,
    pub is_fire: bool,
    pub is_fall: bool,
    pub is_projectile: bool,
}

#[derive(Debug, Deserialize)]
struct RawDamageType {
    message_id: String,
    #[serde(default)]
    exhaustion: f32,
    #[serde(default)]
    scaling: String,
}

/// Registry of all vanilla damage types loaded from `<data_dir>/minecraft/damage_type/`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DamageTypeRegistry {
    types: HashMap<String, DamageTypeDef>,
}

impl DamageTypeRegistry {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Builds the registry from compile-time generated vanilla damage type tables.
    pub fn embedded() -> Self {
        let types = DAMAGE_TYPES
            .iter()
            .map(|d| {
                (
                    d.id.to_owned(),
                    DamageTypeDef {
                        id: d.id.to_owned(),
                        message_id: d.message_id.to_owned(),
                        exhaustion: d.exhaustion,
                        scaling: d.scaling.to_owned(),
                        bypasses_armor: d.bypasses_armor,
                        is_fire: d.is_fire,
                        is_fall: d.is_fall,
                        is_projectile: d.is_projectile,
                    },
                )
            })
            .collect();
        Self { types }
    }

    /// Iterates `(id, def)` for every loaded damage type.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &DamageTypeDef)> {
        self.types.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn load_from_datapack(data_dir: impl AsRef<Path>, tags: &TagRegistry) -> Self {
        let dir = data_dir.as_ref().join("minecraft/damage_type");
        let Ok(entries) = fs::read_dir(&dir) else {
            return Self::empty();
        };
        let mut types = HashMap::new();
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
                && let Ok(raw) = serde_json::from_str::<RawDamageType>(&text)
            {
                types.insert(
                    id.clone(),
                    DamageTypeDef {
                        message_id: raw.message_id,
                        exhaustion: raw.exhaustion,
                        scaling: raw.scaling,
                        bypasses_armor: tags.has_damage_tag("minecraft:bypasses_armor", &id),
                        is_fire: tags.has_damage_tag("minecraft:is_fire", &id),
                        is_fall: tags.has_damage_tag("minecraft:is_fall", &id),
                        is_projectile: tags.has_damage_tag("minecraft:is_projectile", &id),
                        id,
                    },
                );
            }
        }
        Self { types }
    }

    pub fn get(&self, id: &str) -> Option<&DamageTypeDef> {
        self.types.get(id)
    }

    pub fn len(&self) -> usize {
        self.types.len()
    }

    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_real_vanilla_damage_types_if_present() {
        let data_dir = Path::new("assets/vanilla/26.3/data");
        let tags = TagRegistry::load_from_datapack(data_dir);
        let reg = DamageTypeRegistry::load_from_datapack(data_dir, &tags);
        assert_eq!(reg, DamageTypeRegistry::embedded());
        assert!(
            reg.len() >= 40,
            "expected >=40 damage types, got {}",
            reg.len()
        );

        let fall = reg.get("minecraft:fall").unwrap();
        assert_eq!(fall.message_id, "fall");
        assert!(fall.is_fall);
        assert!(fall.bypasses_armor);

        let player_attack = reg.get("minecraft:player_attack").unwrap();
        assert_eq!(player_attack.message_id, "player");
        assert!(player_attack.exhaustion > 0.0);
    }
}
