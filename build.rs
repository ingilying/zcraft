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
    gen_gameplay_properties(
        &assets.join("gameplay_properties.json"),
        &assets.join("registries.json"),
        &format!("{out_dir}/gameplay_properties.rs"),
    );
    gen_biome_parameters(
        &assets.join("biome_parameters.json"),
        &assets.join("registries.json"),
        &format!("{out_dir}/biome_parameters.rs"),
    );
    gen_embedded_worldgen_pack(
        Path::new("assets/vanilla/26.3/data"),
        &format!("{out_dir}/embedded_worldgen.zlib"),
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
        ("TOP_FULL", "top_full"),
        ("REDSTONE_CONDUCTOR", "redstone_conductor"),
        ("SOLID_RENDER", "solid_render"),
        ("REPLACEABLE", "replaceable"),
        ("FACE_STURDY_UP", "face_sturdy_up"),
        ("PATHFINDABLE_LAND", "pathfindable_land"),
        ("COLLISION_NONEMPTY", "collision_nonempty"),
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

fn gen_gameplay_properties(path: &Path, registries_path: &Path, out_path: &str) {
    let raw = read_json(path);
    let registries = read_json(registries_path);
    let mut out = String::new();

    for (name, key) in [
        ("DATA_COMPONENT_TYPES", "data_component_types"),
        ("MENUS", "menus"),
        ("BLOCK_ENTITY_TYPES", "block_entity_types"),
        ("MOB_EFFECTS", "mob_effects"),
        ("SOUND_EVENTS", "sound_events"),
        ("POTIONS", "potions"),
        ("PARTICLE_TYPES", "particle_types"),
    ] {
        write_static_str_array(&mut out, name, &str_list(&raw[key]));
    }
    let enchantments = registries["synchronized_registries"]
        .as_array()
        .and_then(|entries| {
            entries
                .iter()
                .find(|e| e["registry"].as_str() == Some("minecraft:enchantment"))
        })
        .map(|e| str_list(&e["entries"]))
        .unwrap_or_default();
    write_static_str_array(&mut out, "ENCHANTMENTS", &enchantments);

    let items = raw["items"].as_array().expect("items");
    let int_array = |name: &str, values: Vec<String>| {
        format!(
            "pub static {name}: &[{}] = &[{}];\n",
            if values.iter().any(|v| v.contains('.')) {
                "f32"
            } else {
                "u32"
            },
            values.join(", ")
        )
    };
    let mut max_stack = Vec::new();
    let mut max_damage = Vec::new();
    let mut fuel = Vec::new();
    let mut attack_damage = Vec::new();
    let mut attack_speed = Vec::new();
    let mut armor = Vec::new();
    let mut toughness = Vec::new();
    let mut equip_slot = Vec::new();
    let mut nutrition = Vec::new();
    let mut saturation = Vec::new();
    let mut eat_ticks = Vec::new();
    let mut tool_default_speed = Vec::new();
    let mut tool_damage_per_block = Vec::new();
    let mut tool_rules = Vec::new();
    for item in items {
        max_stack.push(item["max_stack"].as_u64().unwrap_or(64).to_string());
        max_damage.push(item["max_damage"].as_u64().unwrap_or(0).to_string());
        fuel.push(item["fuel"].as_u64().unwrap_or(0).to_string());
        let f = |v: &Value| -> String {
            match v.as_f64() {
                Some(n) => {
                    let mut s = format!("{n:?}");
                    if !s.contains('.') {
                        s.push_str(".0");
                    }
                    s
                }
                None => "0.0".to_owned(),
            }
        };
        attack_damage.push(f(&item["attack_damage"]));
        attack_speed.push(f(&item["attack_speed"]));
        armor.push(f(&item["armor"]));
        toughness.push(f(&item["toughness"]));
        equip_slot.push(item["equip_slot"].as_u64().unwrap_or(255).to_string());
        nutrition.push(item["nutrition"].as_u64().unwrap_or(0).to_string());
        saturation.push(f(&item["saturation"]));
        eat_ticks.push(item["eat_ticks"].as_u64().unwrap_or(0).to_string());
        match &item["tool"] {
            Value::Null => {
                tool_default_speed.push("1.0".to_owned());
                tool_damage_per_block.push("0".to_owned());
                tool_rules.push("&[]".to_owned());
            }
            tool => {
                tool_default_speed.push(f(&tool["default_speed"]));
                tool_damage_per_block
                    .push(tool["damage_per_block"].as_u64().unwrap_or(1).to_string());
                let rules = tool["rules"].as_array().expect("tool rules");
                let mut parts = Vec::new();
                for rule in rules {
                    let blocks = rule["blocks"]
                        .as_array()
                        .expect("rule blocks")
                        .iter()
                        .map(|b| format!("{:?}", b.as_str().expect("block name")))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let speed = match rule["speed"].as_f64() {
                        Some(v) => format!("Some({v:?}f32)"),
                        None => "None".to_owned(),
                    };
                    let correct = match rule["correct"].as_bool() {
                        Some(v) => format!("Some({v})"),
                        None => "None".to_owned(),
                    };
                    parts.push(format!(
                        "ToolRule {{ blocks: &[{blocks}], speed: {speed}, correct_for_drops: {correct} }}"
                    ));
                }
                tool_rules.push(format!("&[{}]", parts.join(", ")));
            }
        }
    }
    let u32_array = |name: &str, values: Vec<String>| {
        format!("pub static {name}: &[u32] = &[{}];\n", values.join(", "))
    };
    let f32_array = |name: &str, values: Vec<String>| {
        format!("pub static {name}: &[f32] = &[{}];\n", values.join(", "))
    };
    let u8_array = |name: &str, values: Vec<String>| {
        format!("pub static {name}: &[u8] = &[{}];\n", values.join(", "))
    };
    let u16_array = |name: &str, values: Vec<String>| {
        format!("pub static {name}: &[u16] = &[{}];\n", values.join(", "))
    };
    let _ = int_array;
    out.push_str(&u8_array("ITEM_MAX_STACK", max_stack));
    out.push_str(&u16_array("ITEM_MAX_DAMAGE", max_damage));
    out.push_str(&u32_array("ITEM_FUEL_TICKS", fuel));
    out.push_str(&f32_array("ITEM_ATTACK_DAMAGE", attack_damage));
    out.push_str(&f32_array("ITEM_ATTACK_SPEED", attack_speed));
    out.push_str(&f32_array("ITEM_ARMOR", armor));
    out.push_str(&f32_array("ITEM_ARMOR_TOUGHNESS", toughness));
    out.push_str(&u8_array("ITEM_EQUIP_SLOT", equip_slot));
    out.push_str(&u8_array("ITEM_NUTRITION", nutrition));
    out.push_str(&f32_array("ITEM_SATURATION", saturation));
    out.push_str(&u16_array("ITEM_EAT_TICKS", eat_ticks));
    out.push_str(&f32_array("ITEM_TOOL_DEFAULT_SPEED", tool_default_speed));
    out.push_str(&u8_array(
        "ITEM_TOOL_DAMAGE_PER_BLOCK",
        tool_damage_per_block,
    ));
    let _ = writeln!(out, "pub static ITEM_TOOL_RULES: &[&[ToolRule]] = &[");
    for rules in &tool_rules {
        let _ = writeln!(out, "    {rules},");
    }
    out.push_str("];\n");

    let states = raw["total_block_states"].as_u64().expect("states") as usize;
    let speeds = raw["destroy_speed"].as_array().expect("destroy_speed");
    let requires = raw["requires_correct_tool"].as_array().expect("requires");
    let mut speed_values = Vec::with_capacity(states);
    for value in speeds.iter().take(states) {
        let v = value.as_f64().unwrap_or(-1.0);
        speed_values.push(format!("{v:?}f32"));
    }
    let requires_values: Vec<String> = requires
        .iter()
        .take(states)
        .map(|v| {
            if v.as_u64().unwrap_or(0) != 0 {
                "true".to_owned()
            } else {
                "false".to_owned()
            }
        })
        .collect();
    out.push_str(&f32_array("BLOCK_DESTROY_SPEED", speed_values));
    out.push_str(&format!(
        "pub static BLOCK_REQUIRES_CORRECT_TOOL: &[bool] = &[{}];\n",
        requires_values.join(", ")
    ));

    std::fs::write(out_path, out).expect("write gameplay_properties.rs");
}

fn gen_biome_parameters(path: &Path, registries_path: &Path, out_path: &str) {
    let raw = read_json(path);
    let regs = read_json(registries_path);
    let biome_ids: HashMap<String, u32> = str_list(&regs["biomes"])
        .into_iter()
        .enumerate()
        .map(|(i, name)| (name, i as u32))
        .collect();

    let mut out = String::with_capacity(512 * 1024);
    let dir = Path::new("assets/vanilla/26.3/data/minecraft/worldgen/biome");
    println!("cargo:rerun-if-changed={}", dir.display());
    out.push_str("pub static BIOME_WEATHER: &[(bool,f32)] = &[\n");
    for id in str_list(&regs["biomes"]) {
        let file = dir.join(format!("{}.json", id.trim_start_matches("minecraft:")));
        let biome = read_json(&file);
        let wet = biome["has_precipitation"]
            .as_bool()
            .expect("biome precipitation");
        let temp = biome["temperature"].as_f64().expect("biome temperature");
        let _ = writeln!(out, "({wet},{temp:?}f32),");
    }
    out.push_str("];\n");
    for (const_name, json_key) in [
        ("OVERWORLD_BIOME_PARAMS", "overworld"),
        ("NETHER_BIOME_PARAMS", "nether"),
    ] {
        let _ = writeln!(out, "pub static {const_name}: &[([i64; 13], u32)] = &[");
        for entry in raw[json_key].as_array().expect("biome param list") {
            let arr = entry.as_array().expect("entry array");
            let mut nums = [0i64; 13];
            for (dst, val) in nums.iter_mut().zip(arr.iter().take(13)) {
                *dst = val.as_i64().expect("i64");
            }
            let biome_name = arr[13].as_str().expect("biome name");
            let biome_id = *biome_ids
                .get(biome_name)
                .unwrap_or_else(|| panic!("unknown biome in biome_parameters.json: {biome_name}"));
            let _ = writeln!(out, "    ({nums:?}, {biome_id}),");
        }
        out.push_str("];\n");
    }

    let _ = writeln!(
        out,
        "#[allow(dead_code)]\npub static REFERENCE_SAMPLES: &[(&str, [i64; 6], &str)] = &["
    );
    if let Some(samples) = raw["reference_samples"].as_array() {
        for s in samples {
            let dim = s["dim"].as_str().expect("dim");
            let pt_arr = s["point"].as_array().expect("point");
            let pt = [
                pt_arr[0].as_i64().unwrap(),
                pt_arr[1].as_i64().unwrap(),
                pt_arr[2].as_i64().unwrap(),
                pt_arr[3].as_i64().unwrap(),
                pt_arr[4].as_i64().unwrap(),
                pt_arr[5].as_i64().unwrap(),
            ];
            let biome = s["biome"].as_str().expect("biome");
            let _ = writeln!(out, "    ({dim:?}, {pt:?}, {biome:?}),");
        }
    }
    out.push_str("];\n");

    std::fs::write(out_path, out).expect("write biome_parameters.rs");
}

/// Packs the vanilla MC 26.3 worldgen JSON directories needed by `VanillaOverworldPipeline`,
/// `JigsawPack`, and `BiomeSpawnTable` into a single Zlib-compressed archive embedded into
/// standalone release binaries (~250 KiB compressed).
fn gen_embedded_worldgen_pack(data_dir: &Path, out_path: &str) {
    use std::io::Write as _;

    use flate2::Compression;
    use flate2::write::ZlibEncoder;

    const SUBDIRS: &[&str] = &[
        "minecraft/worldgen/biome",
        "minecraft/worldgen/block_state_provider",
        "minecraft/worldgen/carver",
        "minecraft/worldgen/density_function",
        "minecraft/worldgen/feature",
        "minecraft/worldgen/flat_level_generator_preset",
        "minecraft/worldgen/material_condition",
        "minecraft/worldgen/material_rule",
        "minecraft/worldgen/multi_noise_biome_source_parameter_list",
        "minecraft/worldgen/noise",
        "minecraft/worldgen/noise_settings",
        "minecraft/worldgen/placed_feature",
        "minecraft/worldgen/processor_list",
        "minecraft/worldgen/structure",
        "minecraft/worldgen/structure_set",
        "minecraft/worldgen/template_pool",
        "minecraft/worldgen/world_preset",
    ];

    let mut files: Vec<(String, std::path::PathBuf)> = Vec::new();
    for sub in SUBDIRS {
        let dir = data_dir.join(sub);
        println!("cargo:rerun-if-changed={}", dir.display());
        if dir.is_dir() {
            collect_json_files(data_dir, &dir, &mut files);
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    encoder
        .write_all(&(files.len() as u32).to_le_bytes())
        .expect("write file count");
    for (rel, full) in &files {
        let content = std::fs::read(full)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", full.display()));
        encoder
            .write_all(&(rel.len() as u32).to_le_bytes())
            .expect("write path len");
        encoder.write_all(rel.as_bytes()).expect("write path");
        encoder
            .write_all(&(content.len() as u32).to_le_bytes())
            .expect("write content len");
        encoder.write_all(&content).expect("write content");
    }
    let compressed = encoder.finish().expect("finish zlib stream");
    std::fs::write(out_path, compressed).expect("write embedded_worldgen.zlib");
}

fn collect_json_files(root: &Path, dir: &Path, out: &mut Vec<(String, std::path::PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<std::path::PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_json_files(root, &path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("json")
            && let Ok(rel) = path.strip_prefix(root)
        {
            let normalized = rel.to_string_lossy().replace('\\', "/");
            out.push((normalized, path));
        }
    }
}
