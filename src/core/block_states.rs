//! Per-`BlockState` property table of MC 26.3, extracted from the Paper server jar
//! (`tools/BlockStateDump.java`) and indexed by vanilla global `BlockState` ID.
//!
//! Used to persist and restore non-default block states (facing, lit, waterlogged, ...) in
//! Anvil chunk palettes and structure templates, which store `{id, properties}`.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;

/// Embedded `data/generated/block_states.json` (only states differing from their block's
/// default state are listed; defaults come from `registries.json`).
const BLOCK_STATES_JSON: &str = include_str!("../../data/generated/block_states.json");

#[derive(Debug, Deserialize)]
struct RawTable {
    total_block_states: u32,
    blocks: Vec<RawBlock>,
}

#[derive(Debug, Deserialize)]
struct RawBlock {
    name: String,
    default: u32,
    #[serde(default)]
    default_properties: String,
    #[serde(default)]
    states: Vec<(u32, String)>,
}

/// Interned property key / value strings.
#[derive(Debug, Default)]
struct Interner {
    values: Vec<String>,
    map: HashMap<String, u16>,
}

impl Interner {
    fn intern(&mut self, value: &str) -> u16 {
        if let Some(&id) = self.map.get(value) {
            return id;
        }
        let id = self.values.len() as u16;
        self.values.push(value.to_owned());
        self.map.insert(value.to_owned(), id);
        id
    }

    fn get(&self, id: u16) -> &str {
        self.values
            .get(id as usize)
            .map(String::as_str)
            .unwrap_or("")
    }
}

/// Frozen block state property table.
#[derive(Debug)]
pub struct BlockStateTable {
    interner: Interner,
    /// Interned `(key, value)` pairs per state ID (empty for states without properties).
    props_by_id: Vec<Vec<(u16, u16)>>,
    /// Canonical `name|k=v,k=v` -> state ID for every known state.
    by_key: HashMap<String, u32>,
    /// Interned default property map per block name.
    defaults: HashMap<String, Vec<(u16, u16)>>,
}

fn parse_properties(encoded: &str) -> Vec<(String, String)> {
    encoded
        .split(',')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            Some((key.to_owned(), value.to_owned()))
        })
        .collect()
}

fn canonical_key(name: &str, properties: &[(String, String)]) -> String {
    let mut sorted: Vec<&(String, String)> = properties.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut key = String::with_capacity(name.len() + 32);
    key.push_str(name);
    key.push('|');
    for (i, (k, v)) in sorted.iter().enumerate() {
        if i > 0 {
            key.push(',');
        }
        key.push_str(k);
        key.push('=');
        key.push_str(v);
    }
    key
}

impl BlockStateTable {
    /// Returns the process-wide frozen `BlockStateTable`.
    pub fn global() -> &'static Self {
        static INSTANCE: OnceLock<BlockStateTable> = OnceLock::new();
        INSTANCE.get_or_init(Self::load_embedded)
    }

    fn load_embedded() -> Self {
        let raw: RawTable = serde_json::from_str(BLOCK_STATES_JSON)
            .expect("embedded block_states.json must be valid");
        let total = raw.total_block_states as usize;

        let mut interner = Interner::default();
        let mut props_by_id: Vec<Vec<(u16, u16)>> = vec![Vec::new(); total];
        let mut by_key: HashMap<String, u32> = HashMap::new();
        let mut defaults: HashMap<String, Vec<(u16, u16)>> = HashMap::new();

        for block in &raw.blocks {
            let default_props = parse_properties(&block.default_properties);
            let interned_default: Vec<(u16, u16)> = default_props
                .iter()
                .map(|(k, v)| (interner.intern(k), interner.intern(v)))
                .collect();
            by_key.insert(canonical_key(&block.name, &default_props), block.default);
            if let Some(slot) = props_by_id.get_mut(block.default as usize) {
                *slot = interned_default.clone();
            }
            defaults.insert(block.name.clone(), interned_default);

            for (state_id, encoded) in &block.states {
                let props = parse_properties(encoded);
                let interned: Vec<(u16, u16)> = props
                    .iter()
                    .map(|(k, v)| (interner.intern(k), interner.intern(v)))
                    .collect();
                by_key.insert(canonical_key(&block.name, &props), *state_id);
                if let Some(slot) = props_by_id.get_mut(*state_id as usize) {
                    *slot = interned;
                }
            }
        }

        Self {
            interner,
            props_by_id,
            by_key,
            defaults,
        }
    }

    /// Full property map of a state (`key -> value`, sorted by key); empty for states without
    /// properties or unknown IDs.
    pub fn properties(&self, state_id: u32) -> Vec<(String, String)> {
        self.props_by_id
            .get(state_id as usize)
            .map(|props| {
                let mut out: Vec<(String, String)> = props
                    .iter()
                    .map(|&(k, v)| {
                        (
                            self.interner.get(k).to_owned(),
                            self.interner.get(v).to_owned(),
                        )
                    })
                    .collect();
                out.sort_by(|a, b| a.0.cmp(&b.0));
                out
            })
            .unwrap_or_default()
    }

    /// Resolves the state ID of `name` with `properties` applied on top of the block's default
    /// state (unknown property keys are ignored, like vanilla's `NbtUtils.readBlockState`).
    /// Returns `None` for unknown blocks or impossible property combinations.
    pub fn state_id(&self, name: &str, properties: &[(String, String)]) -> Option<u32> {
        let default_props = self.defaults.get(name)?;
        let mut merged: Vec<(String, String)> = default_props
            .iter()
            .map(|&(k, v)| {
                (
                    self.interner.get(k).to_owned(),
                    self.interner.get(v).to_owned(),
                )
            })
            .collect();
        for (key, value) in properties {
            if let Some(slot) = merged.iter_mut().find(|(k, _)| k == key) {
                slot.1 = value.clone();
            }
        }
        self.by_key.get(&canonical_key(name, &merged)).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::GameRegistries;

    fn props(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn default_and_non_default_states_resolve() {
        let table = BlockStateTable::global();
        let registries = GameRegistries::global();
        let default = registries.block_state_id("minecraft:oak_log").unwrap();

        assert_eq!(table.properties(default), props(&[("axis", "y")]));
        assert_eq!(
            table.state_id("minecraft:oak_log", &[]),
            Some(default),
            "no properties must resolve to the default state"
        );

        let x = table
            .state_id("minecraft:oak_log", &props(&[("axis", "x")]))
            .expect("axis=x state exists");
        assert_ne!(x, default);
        assert_eq!(table.properties(x), props(&[("axis", "x")]));
    }

    #[test]
    fn partial_and_unknown_properties_behave_like_vanilla() {
        let table = BlockStateTable::global();
        // Only one of furnace's two properties given: the other keeps its default
        let lit = table
            .state_id("minecraft:furnace", &props(&[("lit", "true")]))
            .expect("furnace lit state exists");
        assert_eq!(
            table.properties(lit),
            props(&[("facing", "north"), ("lit", "true")])
        );

        // Unknown keys are ignored
        let default = GameRegistries::global()
            .block_state_id("minecraft:oak_log")
            .unwrap();
        assert_eq!(
            table.state_id("minecraft:oak_log", &props(&[("nonsense", "1")])),
            Some(default)
        );

        // Unknown block / impossible value
        assert_eq!(table.state_id("minecraft:not_a_block", &[]), None);
        assert_eq!(
            table.state_id("minecraft:oak_log", &props(&[("axis", "diagonal")])),
            None
        );
    }

    #[test]
    fn states_without_properties_have_empty_maps() {
        let table = BlockStateTable::global();
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        assert!(table.properties(stone).is_empty());
        assert!(table.properties(u32::MAX).is_empty());
    }
}
