//! Build-time code generation for the static vanilla tables under `assets/generated/`.
//!
//! Emits Rust statics into `$OUT_DIR` so the server does not parse JSON at startup:
//! - `registries.rs`: registry order, block state ID ranges, synchronized registries and tags
//! - `block_light.rs`: per-`BlockState` light emission / opacity / solidity
//! - `block_states.rs`: interned per-`BlockState` property tables with sorted lookup keys

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::Value;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/generated");

    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    let assets = Path::new("assets/generated");

    gen_registries(
        &assets.join("registries.json"),
        &format!("{out_dir}/registries.rs"),
    );
    gen_block_light(
        &assets.join("block_light.json"),
        &format!("{out_dir}/block_light.rs"),
    );
    gen_block_states(
        &assets.join("block_states.json"),
        &format!("{out_dir}/block_states.rs"),
    );
}

fn read_json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()))
}

fn str_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|v| v.as_str().expect("string").to_owned())
        .collect()
}

fn write_static_str_array(out: &mut String, name: &str, values: &[String]) {
    let _ = writeln!(out, "pub static {name}: &[&str] = &[");
    for value in values {
        let _ = writeln!(out, "    {value:?},");
    }
    out.push_str("];\n");
}

fn gen_registries(path: &Path, out_path: &str) {
    let raw = read_json(path);
    let mut out = String::new();

    let total = raw["total_block_states"]
        .as_u64()
        .expect("total_block_states");
    let _ = writeln!(out, "pub const TOTAL_BLOCK_STATES: u32 = {total};");

    for (name, key) in [
        ("ENTITY_TYPES", "entity_types"),
        ("BLOCKS", "blocks"),
        ("ITEMS", "items"),
        ("BIOMES", "biomes"),
    ] {
        write_static_str_array(&mut out, name, &str_list(&raw[key]));
    }

    let _ = writeln!(
        out,
        "pub static BLOCK_STATE_RANGES: &[(u32, u32, u32)] = &["
    );
    for range in raw["block_states"].as_array().expect("block_states") {
        let values: Vec<u64> = range
            .as_array()
            .expect("range")
            .iter()
            .map(|v| v.as_u64().expect("u32"))
            .collect();
        let _ = writeln!(out, "    ({}, {}, {}),", values[0], values[1], values[2]);
    }
    out.push_str("];\n");

    let _ = writeln!(
        out,
        "pub static SYNCHRONIZED_REGISTRIES: &[(&str, &[&str])] = &["
    );
    for registry in raw["synchronized_registries"]
        .as_array()
        .expect("synchronized_registries")
    {
        let name = registry["registry"].as_str().expect("registry name");
        let entries = str_list(&registry["entries"]);
        let _ = writeln!(out, "    ({name:?}, &[");
        for entry in &entries {
            let _ = writeln!(out, "        {entry:?},");
        }
        out.push_str("    ]),\n");
    }
    out.push_str("];\n");

    out.push_str("#[allow(clippy::type_complexity)]\n");
    let _ = writeln!(
        out,
        "pub static SYNCHRONIZED_TAGS: &[(&str, &[(&str, &[i32])])] = &["
    );
    for registry in raw["synchronized_tags"]
        .as_array()
        .expect("synchronized_tags")
    {
        let name = registry["registry"].as_str().expect("registry name");
        let _ = writeln!(out, "    ({name:?}, &[");
        for tag in registry["tags"].as_array().expect("tags") {
            let id = tag["id"].as_str().expect("tag id");
            let entries: Vec<i64> = tag["entries"]
                .as_array()
                .expect("entries")
                .iter()
                .map(|v| v.as_i64().expect("i32"))
                .collect();
            let joined = entries
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(out, "        ({id:?}, &[{joined}]),");
        }
        out.push_str("    ]),\n");
    }
    out.push_str("];\n");

    std::fs::write(out_path, out).expect("write registries.rs");
}

fn gen_block_light(path: &Path, out_path: &str) {
    let raw = read_json(path);
    let mut out = String::new();

    for (name, key) in [
        ("EMISSION", "emission"),
        ("DAMPENING", "dampening"),
        ("SOLID", "solid"),
    ] {
        let values: Vec<String> = raw[key]
            .as_array()
            .expect("array")
            .iter()
            .map(|v| v.to_string())
            .collect();
        let _ = writeln!(out, "pub static {name}: &[u8] = &[{}];", values.join(", "));
    }

    std::fs::write(out_path, out).expect("write block_light.rs");
}

/// Interns block state property keys and values into `u16` IDs.
struct Interner {
    keys: Vec<String>,
    key_ids: HashMap<String, u16>,
    values: Vec<String>,
    value_ids: HashMap<String, u16>,
}

impl Interner {
    fn new() -> Self {
        Self {
            keys: Vec::new(),
            key_ids: HashMap::new(),
            values: Vec::new(),
            value_ids: HashMap::new(),
        }
    }

    fn key(&mut self, key: &str) -> u16 {
        if let Some(id) = self.key_ids.get(key) {
            return *id;
        }
        let id = self.keys.len() as u16;
        self.keys.push(key.to_owned());
        self.key_ids.insert(key.to_owned(), id);
        id
    }

    fn value(&mut self, value: &str) -> u16 {
        if let Some(id) = self.value_ids.get(value) {
            return *id;
        }
        let id = self.values.len() as u16;
        self.values.push(value.to_owned());
        self.value_ids.insert(value.to_owned(), id);
        id
    }

    fn parse(&mut self, encoded: &str) -> Vec<(u16, u16)> {
        encoded
            .split(',')
            .filter(|pair| !pair.is_empty())
            .filter_map(|pair| {
                let (key, value) = pair.split_once('=')?;
                Some((self.key(key), self.value(value)))
            })
            .collect()
    }

    /// Canonical `name|k=v,k=v` lookup key (properties sorted by key).
    fn canonical(&self, name: &str, props: &[(u16, u16)]) -> String {
        let mut sorted: Vec<(String, String)> = props
            .iter()
            .map(|&(k, v)| {
                (
                    self.keys[k as usize].clone(),
                    self.values[v as usize].clone(),
                )
            })
            .collect();
        sorted.sort();
        let joined = sorted
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(",");
        format!("{name}|{joined}")
    }
}

fn gen_block_states(path: &Path, out_path: &str) {
    let raw = read_json(path);
    let total = raw["total_block_states"]
        .as_u64()
        .expect("total_block_states") as usize;
    let mut interner = Interner::new();

    let mut props_by_id: Vec<Vec<(u16, u16)>> = vec![Vec::new(); total];
    let mut defaults: Vec<(String, Vec<(u16, u16)>)> = Vec::new();
    let mut by_key: Vec<(String, u32)> = Vec::new();

    for block in raw["blocks"].as_array().expect("blocks") {
        let name = block["name"].as_str().expect("block name").to_owned();
        let default_id = block["default"].as_u64().expect("default id") as usize;
        let default_props = interner.parse(block["default_properties"].as_str().unwrap_or(""));
        if let Some(slot) = props_by_id.get_mut(default_id) {
            *slot = default_props.clone();
        }
        by_key.push((interner.canonical(&name, &default_props), default_id as u32));
        defaults.push((name.clone(), default_props));

        if let Some(states) = block["states"].as_array() {
            for state in states {
                let entry = state.as_array().expect("state entry");
                let state_id = entry[0].as_u64().expect("state id") as usize;
                let props = interner.parse(entry[1].as_str().expect("properties"));
                if let Some(slot) = props_by_id.get_mut(state_id) {
                    *slot = props.clone();
                }
                by_key.push((interner.canonical(&name, &props), state_id as u32));
            }
        }
    }

    defaults.sort_by(|a, b| a.0.cmp(&b.0));
    by_key.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = String::new();
    write_static_str_array(&mut out, "PROP_KEYS", &interner.keys);
    write_static_str_array(&mut out, "PROP_VALUES", &interner.values);

    let _ = writeln!(out, "pub static PROPS_BY_ID: &[&[(u16, u16)]] = &[");
    for props in &props_by_id {
        if props.is_empty() {
            out.push_str("    &[],\n");
        } else {
            let joined = props
                .iter()
                .map(|(k, v)| format!("({k}, {v})"))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(out, "    &[{joined}],");
        }
    }
    out.push_str("];\n");

    let _ = writeln!(
        out,
        "pub static BLOCK_DEFAULTS: &[(&str, &[(u16, u16)])] = &["
    );
    for (name, props) in &defaults {
        let joined = props
            .iter()
            .map(|(k, v)| format!("({k}, {v})"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(out, "    ({name:?}, &[{joined}]),");
    }
    out.push_str("];\n");

    let _ = writeln!(out, "pub static STATE_BY_KEY: &[(&str, u32)] = &[");
    for (key, id) in &by_key {
        let _ = writeln!(out, "    ({key:?}, {id}),");
    }
    out.push_str("];\n");

    std::fs::write(out_path, out).expect("write block_states.rs");
}
