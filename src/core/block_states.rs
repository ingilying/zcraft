//! Per-`BlockState` property table of MC 26.3, extracted from the Paper server jar
//! (`tools/BlockStateDump.java`) and indexed by vanilla global `BlockState` ID.
//!
//! Used to persist and restore non-default block states (facing, lit, waterlogged, ...) in
//! Anvil chunk palettes and structure templates, which store `{id, properties}`.

/// Build-time generated block state property tables (see `build.rs`).
mod generated {
    include!(concat!(env!("OUT_DIR"), "/block_states.rs"));
}

/// Frozen block state property table of MC 26.3 (generated at build time from
/// `assets/generated/block_states.json`).
#[derive(Debug)]
pub struct BlockStateTable;

impl BlockStateTable {
    /// Returns the process-wide frozen `BlockStateTable`.
    #[inline]
    pub fn global() -> &'static Self {
        static INSTANCE: BlockStateTable = BlockStateTable;
        &INSTANCE
    }

    /// Returns `true` if `state_id` defines at least one block property.
    #[inline]
    pub fn has_any_properties(&self, state_id: u32) -> bool {
        generated::PROPS_BY_ID
            .get(state_id as usize)
            .is_some_and(|p| !p.is_empty())
    }

    /// Zero-allocation slice of static `(key_idx, value_idx)` pairs for `state_id`,
    /// decoded through [`Self::raw_properties`].
    #[inline]
    pub fn raw_properties(
        &self,
        state_id: u32,
    ) -> impl Iterator<Item = (&'static str, &'static str)> {
        generated::PROPS_BY_ID
            .get(state_id as usize)
            .copied()
            .unwrap_or(&[])
            .iter()
            .map(|&(k, v)| {
                (
                    generated::PROP_KEYS[k as usize],
                    generated::PROP_VALUES[v as usize],
                )
            })
    }

    /// Zero-allocation check for whether `state_id` has a property named `key`.
    #[inline]
    pub fn has_property_key(&self, state_id: u32, key: &str) -> bool {
        let Some(props) = generated::PROPS_BY_ID.get(state_id as usize) else {
            return false;
        };
        props
            .iter()
            .any(|&(k, _)| generated::PROP_KEYS[k as usize] == key)
    }

    /// Zero-allocation lookup of a single property's static string value on `state_id`.
    #[inline]
    pub fn get_property(&self, state_id: u32, key: &str) -> Option<&'static str> {
        let props = generated::PROPS_BY_ID.get(state_id as usize)?;
        props
            .iter()
            .find(|&&(k, _)| generated::PROP_KEYS[k as usize] == key)
            .map(|&(_, v)| generated::PROP_VALUES[v as usize])
    }

    /// Zero-allocation check for a single `key == value` property on `state_id`.
    #[inline]
    pub fn has_property(&self, state_id: u32, key: &str, value: &str) -> bool {
        let Some(props) = generated::PROPS_BY_ID.get(state_id as usize) else {
            return false;
        };
        props.iter().any(|&(k, v)| {
            generated::PROP_KEYS[k as usize] == key && generated::PROP_VALUES[v as usize] == value
        })
    }

    /// Zero-allocation `state.setValue(key, value)` returning `state_id` unchanged if `key` is
    /// absent, already equals `value`, or `value` is invalid.
    pub fn with_property(&self, state_id: u32, key: &str, value: &str) -> u32 {
        let Some(props) = generated::PROPS_BY_ID.get(state_id as usize) else {
            return state_id;
        };
        if props.is_empty() || props.len() > 16 {
            return state_id;
        }
        let mut pairs = [("", ""); 16];
        let mut found = false;
        for (i, &(k, v)) in props.iter().enumerate() {
            let ks = generated::PROP_KEYS[k as usize];
            let vs = generated::PROP_VALUES[v as usize];
            if ks == key {
                if vs == value {
                    return state_id;
                }
                pairs[i] = (ks, value);
                found = true;
            } else {
                pairs[i] = (ks, vs);
            }
        }
        if !found {
            return state_id;
        }
        let Some(name) =
            super::game_registries::GameRegistries::global().block_name_static_from_state(state_id)
        else {
            return state_id;
        };
        let slice = &mut pairs[..props.len()];
        slice.sort_unstable_by(|a, b| a.0.cmp(b.0));
        Self::lookup_sorted_exact(name, slice).unwrap_or(state_id)
    }

    /// Zero-allocation state lookup from borrowed `(key, value)` pairs applied on top of `name`'s
    /// default properties.
    pub fn state_id_from_str_pairs(&self, name: &str, properties: &[(&str, &str)]) -> Option<u32> {
        let index = generated::BLOCK_DEFAULTS
            .binary_search_by(|(block, _)| (*block).cmp(name))
            .ok()?;
        let default_props = generated::BLOCK_DEFAULTS[index].1;
        if default_props.len() > 16 {
            let owned: Vec<(String, String)> = properties
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            return self.state_id(name, &owned);
        }
        let mut merged = [("", ""); 16];
        for (i, &(k, v)) in default_props.iter().enumerate() {
            merged[i] = (
                generated::PROP_KEYS[k as usize],
                generated::PROP_VALUES[v as usize],
            );
        }
        let slice = &mut merged[..default_props.len()];
        for &(key, value) in properties {
            if let Some(slot) = slice.iter_mut().find(|(k, _)| *k == key) {
                slot.1 = value;
            }
        }
        slice.sort_unstable_by(|a, b| a.0.cmp(b.0));
        Self::lookup_sorted_exact(name, slice)
    }

    fn lookup_sorted_exact(name: &str, sorted_props: &[(&str, &str)]) -> Option<u32> {
        let mut buf = [0u8; 256];
        let mut len = 0usize;
        let mut push = |s: &str| -> Option<()> {
            let b = s.as_bytes();
            if len + b.len() > buf.len() {
                return None;
            }
            buf[len..len + b.len()].copy_from_slice(b);
            len += b.len();
            Some(())
        };
        push(name)?;
        push("|")?;
        for (i, &(k, v)) in sorted_props.iter().enumerate() {
            if i > 0 {
                push(",")?;
            }
            push(k)?;
            push("=")?;
            push(v)?;
        }
        let key_str = std::str::from_utf8(&buf[..len]).ok()?;
        generated::STATE_BY_KEY
            .binary_search_by(|(candidate, _)| (*candidate).cmp(key_str))
            .ok()
            .map(|i| generated::STATE_BY_KEY[i].1)
    }

    /// Full property map of a state (`key -> value`, sorted by key); empty for states without
    /// properties or unknown IDs.
    pub fn properties(&self, state_id: u32) -> Vec<(String, String)> {
        let Some(props) = generated::PROPS_BY_ID.get(state_id as usize) else {
            return Vec::new();
        };
        let mut out: Vec<(String, String)> = props
            .iter()
            .map(|&(k, v)| {
                (
                    generated::PROP_KEYS[k as usize].to_owned(),
                    generated::PROP_VALUES[v as usize].to_owned(),
                )
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Resolves the state ID of `name` with `properties` applied on top of the block's default
    /// state (unknown property keys are ignored, like vanilla's `NbtUtils.readBlockState`).
    /// Returns `None` for unknown blocks or impossible property combinations.
    pub fn state_id(&self, name: &str, properties: &[(String, String)]) -> Option<u32> {
        let index = generated::BLOCK_DEFAULTS
            .binary_search_by(|(block, _)| (*block).cmp(name))
            .ok()?;
        let default_props = generated::BLOCK_DEFAULTS[index].1;

        let mut merged: Vec<(String, String)> = default_props
            .iter()
            .map(|&(k, v)| {
                (
                    generated::PROP_KEYS[k as usize].to_owned(),
                    generated::PROP_VALUES[v as usize].to_owned(),
                )
            })
            .collect();
        for (key, value) in properties {
            if let Some(slot) = merged.iter_mut().find(|(k, _)| k == key) {
                slot.1 = value.clone();
            }
        }
        merged.sort();

        let mut key = String::with_capacity(name.len() + 32);
        key.push_str(name);
        key.push('|');
        for (i, (k, v)) in merged.iter().enumerate() {
            if i > 0 {
                key.push(',');
            }
            key.push_str(k);
            key.push('=');
            key.push_str(v);
        }

        generated::STATE_BY_KEY
            .binary_search_by(|(candidate, _)| (*candidate).cmp(key.as_str()))
            .ok()
            .map(|i| generated::STATE_BY_KEY[i].1)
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
        assert!(!table.has_property(stone, "waterlogged", "true"));
        assert!(!table.has_property(u32::MAX, "waterlogged", "true"));
        let stairs = table
            .state_id("minecraft:oak_stairs", &props(&[("waterlogged", "true")]))
            .expect("waterlogged oak_stairs exists");
        assert!(table.has_property(stairs, "waterlogged", "true"));
        assert!(!table.has_property(stairs, "waterlogged", "false"));
    }
}
