//! Static Minecraft 26.3 registries extracted from Paper/Mojang
//! (`assets/generated/registries.json`, turned into Rust statics by `build.rs`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::identifier::Identifier;
use super::registry::Registry;
use crate::nbt::{NbtCompound, NbtTag};

/// Build-time generated registry tables (see `build.rs`).
mod generated {
    include!(concat!(env!("OUT_DIR"), "/registries.rs"));
}

/// A vanilla synchronized datapack registry sent during the Configuration phase.
#[derive(Debug, Clone)]
pub struct SynchronizedRegistry {
    pub registry: Identifier,
    pub entries: Vec<Identifier>,
    /// Encoded element payloads (network NBT) parallel to `entries`, when loaded from a
    /// runtime datapack. `None` means the element is not available and must be omitted if the
    /// client did not acknowledge the matching known pack.
    pub entry_nbt: Vec<Option<NbtTag>>,
}

/// A single tag (`#namespace:path` -> entry integer IDs) for `ClientboundUpdateTagsPacket`.
#[derive(Debug, Clone)]
pub struct RegistryTagEntry {
    pub id: Identifier,
    pub entries: Vec<i32>,
}

/// All vanilla tags belonging to one synchronized registry.
#[derive(Debug, Clone)]
pub struct SynchronizedRegistryTags {
    pub registry: Identifier,
    pub tags: Vec<RegistryTagEntry>,
}

/// Contiguous vanilla `BlockState` ID range for a single block (`[first_id, first_id + count)`).
#[derive(Debug, Clone, Copy)]
struct BlockStateRange {
    first_id: u32,
    count: u32,
    default_id: u32,
}

/// Frozen static Minecraft 26.3 registries (`entity_type`, `block`, `block_state`, `item`, `biome`,
/// and all Configuration-synchronized registries).
#[derive(Debug)]
pub struct GameRegistries {
    pub entity_types: Registry<()>,
    pub blocks: Registry<()>,
    pub items: Registry<()>,
    pub biomes: Registry<()>,
    block_states: Vec<BlockStateRange>,
    state_to_block: Vec<u16>,
    total_block_states: u32,
    synchronized_registries: Vec<SynchronizedRegistry>,
    synchronized_tags: Vec<SynchronizedRegistryTags>,
    player_entity_type_id: u32,
    item_entity_type_id: u32,
    water_state_range: (u32, u32),
    lava_state_range: (u32, u32),
}

impl GameRegistries {
    /// Returns the process-wide frozen `GameRegistries` instance.
    #[inline]
    pub fn global() -> &'static Self {
        static INSTANCE: OnceLock<GameRegistries> = OnceLock::new();
        INSTANCE.get_or_init(Self::load_embedded)
    }

    fn load_embedded() -> Self {
        let entity_types = build_registry("minecraft:entity_type", generated::ENTITY_TYPES);
        let blocks = build_registry("minecraft:block", generated::BLOCKS);
        let items = build_registry("minecraft:item", generated::ITEMS);
        let biomes = build_registry("minecraft:worldgen/biome", generated::BIOMES);

        assert_eq!(
            generated::BLOCKS.len(),
            generated::BLOCK_STATE_RANGES.len(),
            "block state ranges must align 1:1 with blocks"
        );
        let block_states: Vec<BlockStateRange> = generated::BLOCK_STATE_RANGES
            .iter()
            .map(|&(first_id, count, default_id)| BlockStateRange {
                first_id,
                count,
                default_id,
            })
            .collect();
        let mut state_to_block = vec![u16::MAX; generated::TOTAL_BLOCK_STATES as usize];
        for (block_idx, range) in block_states.iter().enumerate() {
            let start = range.first_id as usize;
            let end = (start + range.count as usize).min(state_to_block.len());
            for slot in &mut state_to_block[start..end] {
                *slot = block_idx as u16;
            }
        }

        let synchronized_registries = generated::SYNCHRONIZED_REGISTRIES
            .iter()
            .map(|(registry, entries)| {
                let entries: Vec<Identifier> = entries
                    .iter()
                    .map(|e| Identifier::parse(e).expect("valid entry identifier"))
                    .collect();
                let entry_nbt = vec![None; entries.len()];
                SynchronizedRegistry {
                    registry: Identifier::parse(registry).expect("valid registry identifier"),
                    entries,
                    entry_nbt,
                }
            })
            .collect();

        let synchronized_tags = generated::SYNCHRONIZED_TAGS
            .iter()
            .map(|(registry, tags)| SynchronizedRegistryTags {
                registry: Identifier::parse(registry).expect("valid tag registry identifier"),
                tags: tags
                    .iter()
                    .map(|(id, entries)| RegistryTagEntry {
                        id: Identifier::parse(id).expect("valid tag identifier"),
                        entries: entries.to_vec(),
                    })
                    .collect(),
            })
            .collect();

        let player_entity_type_id = entity_types
            .id_of(&Identifier::parse("minecraft:player").unwrap())
            .expect("minecraft:player must exist in entity_types");
        let item_entity_type_id = entity_types
            .id_of(&Identifier::parse("minecraft:item").unwrap())
            .expect("minecraft:item must exist in entity_types");
        let range_of = |name: &str| -> (u32, u32) {
            blocks
                .id_of(&Identifier::parse(name).unwrap())
                .and_then(|id| block_states.get(id as usize))
                .map_or((0, 0), |r| (r.first_id, r.first_id + r.count))
        };
        let water_state_range = range_of("minecraft:water");
        let lava_state_range = range_of("minecraft:lava");

        Self {
            entity_types,
            blocks,
            items,
            biomes,
            block_states,
            state_to_block,
            total_block_states: generated::TOTAL_BLOCK_STATES,
            synchronized_registries,
            synchronized_tags,
            player_entity_type_id,
            item_entity_type_id,
            water_state_range,
            lava_state_range,
        }
    }

    /// Returns `true` if `state_id` is a fluid block state (`minecraft:water` or `minecraft:lava`).
    #[inline]
    pub fn is_fluid_state(&self, state_id: u32) -> bool {
        (state_id >= self.water_state_range.0 && state_id < self.water_state_range.1)
            || (state_id >= self.lava_state_range.0 && state_id < self.lava_state_range.1)
    }

    /// Exact MC 26.3 `minecraft:player` entity type registry ID.
    pub fn player_entity_type_id(&self) -> u32 {
        self.player_entity_type_id
    }

    /// Exact MC 26.3 `minecraft:item` entity type registry ID.
    pub fn item_entity_type_id(&self) -> u32 {
        self.item_entity_type_id
    }

    /// Total number of vanilla `BlockState` IDs (`35,723` in MC 26.3).
    pub fn total_block_states(&self) -> u32 {
        self.total_block_states
    }

    /// All Configuration-phase synchronized registries in vanilla order.
    pub fn synchronized_registries(&self) -> &[SynchronizedRegistry] {
        &self.synchronized_registries
    }

    /// All vanilla tags for synchronized datapack registries.
    pub fn synchronized_tags(&self) -> &[SynchronizedRegistryTags] {
        &self.synchronized_tags
    }

    /// Returns the block's registry ID (`0..1286`).
    pub fn block_id(&self, name: &str) -> Option<u32> {
        let ident = Identifier::parse(name).ok()?;
        self.blocks.id_of(&ident)
    }

    /// Returns the block's canonical identifier from its block registry ID (`0..1286`).
    pub fn block_name(&self, id: u32) -> Option<String> {
        self.blocks.get_key_by_id(id).map(ToString::to_string)
    }

    /// Returns `(first_state_id, state_count, default_state_id)` for a block name.
    pub fn block_state_range(&self, name: &str) -> Option<(u32, u32, u32)> {
        let block_idx = self.block_id(name)? as usize;
        self.block_states
            .get(block_idx)
            .map(|r| (r.first_id, r.count, r.default_id))
    }

    /// Returns the exact vanilla default `BlockState` global ID (`0..35723`) for a block name.
    pub fn block_state_id(&self, name: &str) -> Option<u32> {
        let block_idx = self.block_id(name)? as usize;
        self.block_states.get(block_idx).map(|r| r.default_id)
    }

    /// Zero-allocation O(1) lookup mapping a `BlockState` ID (`0..35723`) to its static block name.
    #[inline]
    pub fn block_name_static_from_state(&self, state_id: u32) -> Option<&'static str> {
        let block_idx = *self.state_to_block.get(state_id as usize)?;
        if block_idx == u16::MAX {
            return None;
        }
        generated::BLOCKS.get(block_idx as usize).copied()
    }

    /// Maps any vanilla `BlockState` global ID (`0..35723`) back to its owning block identifier.
    pub fn block_name_from_state(&self, state_id: u32) -> Option<String> {
        self.block_name_static_from_state(state_id)
            .map(str::to_owned)
    }

    pub fn item_id(&self, name: &str) -> Option<u32> {
        let ident = Identifier::parse(name).ok()?;
        self.items.id_of(&ident)
    }

    pub fn biome_id(&self, name: &str) -> Option<u32> {
        let ident = Identifier::parse(name).ok()?;
        self.biomes.id_of(&ident)
    }

    /// Zero-allocation O(1) lookup mapping a biome registry ID to its static identifier string.
    #[inline]
    pub fn biome_name_static(&self, id: u32) -> Option<&'static str> {
        generated::BIOMES.get(id as usize).copied()
    }

    pub fn biome_name(&self, id: u32) -> Option<String> {
        self.biome_name_static(id).map(str::to_owned)
    }
}

/// Runtime-loaded Configuration-phase synchronized registries & tags extracted from
/// Mojang's official `data/minecraft/` directory.
#[derive(Debug, Clone)]
pub struct RuntimeSynchronizedData {
    pub registries: Vec<SynchronizedRegistry>,
    pub tags: Vec<SynchronizedRegistryTags>,
}

/// Exact `RegistryDataLoader.SYNCHRONIZED_REGISTRIES` order in MC 26.3.
const SYNCHRONIZED_REGISTRY_PATHS: &[&str] = &[
    "worldgen/biome",
    "chat_type",
    "trim_pattern",
    "trim_material",
    "wolf_variant",
    "wolf_sound_variant",
    "pig_variant",
    "pig_sound_variant",
    "frog_variant",
    "cat_variant",
    "cat_sound_variant",
    "cow_sound_variant",
    "cow_variant",
    "chicken_sound_variant",
    "chicken_variant",
    "zombie_nautilus_variant",
    "painting_variant",
    "sulfur_cube_archetype",
    "dimension_type",
    "damage_type",
    "banner_pattern",
    "enchantment",
    "jukebox_song",
    "instrument",
    "test_environment",
    "test_instance",
    "dialog",
    "world_clock",
    "timeline",
    "decorated_pot_pattern",
    "block_transformer",
    "block_state_provider",
];

impl RuntimeSynchronizedData {
    /// Uses the embedded static fallback (used when no runtime datapack directory is mounted).
    pub fn from_embedded() -> Self {
        let g = GameRegistries::global();
        let mut tags = g.synchronized_tags().to_vec();
        tags.extend(build_static_registry_tags(
            super::tags::TagRegistry::global(),
            g,
        ));
        Self {
            registries: g.synchronized_registries().to_vec(),
            tags,
        }
    }

    /// Dynamically loads all synchronized registries and tags directly from an extracted
    /// vanilla `data/` directory at runtime.
    pub fn load_from_datapack(data_dir: impl AsRef<Path>) -> Self {
        let mc_root = data_dir.as_ref().join("minecraft");
        if !mc_root.is_dir() {
            return Self::from_embedded();
        }

        let mut registries = Vec::new();
        let mut entry_maps: HashMap<String, HashMap<String, i32>> = HashMap::new();

        for &reg_path in SYNCHRONIZED_REGISTRY_PATHS {
            let dir = mc_root.join(reg_path);
            if !dir.is_dir() {
                continue;
            }
            let mut files = Vec::new();
            collect_json_files(&dir, &dir, &mut files);
            files.sort_by(|a, b| a.0.cmp(&b.0));
            if files.is_empty() {
                continue;
            }
            // Pin deterministic index 0 entries matching `GameRegistries`
            if reg_path == "dimension_type"
                && let Some(pos) = files.iter().position(|(n, _)| n == "minecraft:overworld")
            {
                let v = files.remove(pos);
                files.insert(0, v);
            }
            if reg_path == "worldgen/biome"
                && let Some(pos) = files.iter().position(|(n, _)| n == "minecraft:plains")
            {
                let v = files.remove(pos);
                files.insert(0, v);
            }

            let reg_id_str = format!("minecraft:{reg_path}");
            let mut id_map = HashMap::with_capacity(files.len());
            let mut entries = Vec::with_capacity(files.len());
            let mut entry_nbt = Vec::with_capacity(files.len());
            for (idx, (name, path)) in files.into_iter().enumerate() {
                if let Ok(ident) = Identifier::parse(&name) {
                    id_map.insert(name, idx as i32);
                    entries.push(ident);
                    let nbt = fs::read_to_string(&path)
                        .ok()
                        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                        .and_then(|json| json_to_nbt(&json));
                    entry_nbt.push(nbt);
                }
            }
            if let Ok(reg_ident) = Identifier::parse(&reg_id_str) {
                entry_maps.insert(reg_id_str, id_map);
                registries.push(SynchronizedRegistry {
                    registry: reg_ident,
                    entries,
                    entry_nbt,
                });
            }
        }

        if registries.is_empty() {
            return Self::from_embedded();
        }

        let tags_root = mc_root.join("tags");
        let mut tags = Vec::new();
        for reg in &registries {
            let rel = reg.registry.path();
            let tag_dir = tags_root.join(rel);
            if !tag_dir.is_dir() {
                continue;
            }
            let Some(id_map) = entry_maps.get(&reg.registry.to_string()) else {
                continue;
            };
            let mut raw_tags: HashMap<String, Vec<String>> = HashMap::new();
            collect_raw_tags(&tag_dir, &tag_dir, &mut raw_tags);

            let mut resolved_cache: HashMap<String, Vec<i32>> = HashMap::new();
            let mut tag_names: Vec<String> = raw_tags.keys().cloned().collect();
            tag_names.sort();

            let mut tag_entries = Vec::new();
            for tag_name in tag_names {
                let ids = resolve_tag_ids(
                    &tag_name,
                    &raw_tags,
                    id_map,
                    &mut resolved_cache,
                    &mut HashSet::new(),
                );
                if let Ok(id) = Identifier::parse(&tag_name) {
                    tag_entries.push(RegistryTagEntry { id, entries: ids });
                }
            }
            if !tag_entries.is_empty() {
                tags.push(SynchronizedRegistryTags {
                    registry: reg.registry.clone(),
                    tags: tag_entries,
                });
            }
        }

        let static_tags = super::tags::TagRegistry::load_from_datapack(&data_dir);
        tags.extend(build_static_registry_tags(
            &static_tags,
            GameRegistries::global(),
        ));

        Self { registries, tags }
    }

    /// Looks up the exact synchronized network index for a `minecraft:dimension_type` entry
    /// (e.g., `"minecraft:overworld"`, `"minecraft:the_nether"`, `"minecraft:the_end"`).
    /// Returns `0` (`minecraft:overworld`) if not found.
    pub fn dimension_type_id(&self, dim_type_id: &str) -> i32 {
        let Some(reg) = self.registries.iter().find(|r| {
            r.registry.namespace() == "minecraft" && r.registry.path() == "dimension_type"
        }) else {
            return 0;
        };
        let Ok(target) = Identifier::parse(dim_type_id) else {
            return 0;
        };
        reg.entries
            .iter()
            .position(|e| e == &target)
            .map(|idx| idx as i32)
            .unwrap_or(0)
    }
}

fn collect_json_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_json_files(root, &path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("json")
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel_posix = rel
                .with_extension("")
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            out.push((format!("minecraft:{rel_posix}"), path));
        }
    }
}

/// Converts a datapack JSON value into the network NBT form produced by `NbtOps`/codec
/// encoding. Numeric JSON values become `Int`/`Long`/`Double`; heterogeneous numeric arrays
/// are widened so the NBT list remains homogeneous.
fn json_to_nbt(value: &serde_json::Value) -> Option<NbtTag> {
    use serde_json::Value;
    match value {
        Value::Null => None,
        Value::Bool(b) => Some(NbtTag::Byte(i8::from(*b))),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if let Ok(i) = i32::try_from(i) {
                    Some(NbtTag::Int(i))
                } else {
                    Some(NbtTag::Long(i))
                }
            } else if let Some(u) = n.as_u64() {
                if let Ok(i) = i64::try_from(u) {
                    Some(NbtTag::Long(i))
                } else {
                    Some(NbtTag::Double(u as f64))
                }
            } else {
                n.as_f64().map(NbtTag::Double)
            }
        }
        Value::String(s) => Some(NbtTag::String(s.clone())),
        Value::Array(items) => {
            let mut out: Vec<NbtTag> = items.iter().filter_map(json_to_nbt).collect();
            normalize_numeric_list(&mut out);
            Some(NbtTag::List(out))
        }
        Value::Object(map) => {
            let mut compound = NbtCompound::new();
            for (key, val) in map {
                if let Some(tag) = json_to_nbt(val) {
                    compound.insert(key.clone(), tag);
                }
            }
            Some(NbtTag::Compound(compound))
        }
    }
}

fn normalize_numeric_list(items: &mut [NbtTag]) {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum NumKind {
        Byte,
        Short,
        Int,
        Long,
        Float,
        Double,
    }
    let kind = |tag: &NbtTag| match tag {
        NbtTag::Byte(_) => Some(NumKind::Byte),
        NbtTag::Short(_) => Some(NumKind::Short),
        NbtTag::Int(_) => Some(NumKind::Int),
        NbtTag::Long(_) => Some(NumKind::Long),
        NbtTag::Float(_) => Some(NumKind::Float),
        NbtTag::Double(_) => Some(NumKind::Double),
        _ => None,
    };
    let mut widest = None;
    for tag in items.iter() {
        let Some(k) = kind(tag) else {
            return;
        };
        widest = Some(widest.map_or(k, |w: NumKind| w.max(k)));
    }
    let Some(widest) = widest else {
        return;
    };
    let as_f64 = |tag: &NbtTag| match tag {
        NbtTag::Byte(v) => f64::from(*v),
        NbtTag::Short(v) => f64::from(*v),
        NbtTag::Int(v) => f64::from(*v),
        NbtTag::Long(v) => *v as f64,
        NbtTag::Float(v) => f64::from(*v),
        NbtTag::Double(v) => *v,
        _ => 0.0,
    };
    for tag in items.iter_mut() {
        let current = kind(tag).unwrap();
        if current == widest {
            continue;
        }
        let v = as_f64(tag);
        *tag = match widest {
            NumKind::Byte => NbtTag::Byte(v as i8),
            NumKind::Short => NbtTag::Short(v as i16),
            NumKind::Int => NbtTag::Int(v as i32),
            NumKind::Long => NbtTag::Long(v as i64),
            NumKind::Float => NbtTag::Float(v as f32),
            NumKind::Double => NbtTag::Double(v),
        };
    }
}

fn collect_raw_tags(root: &Path, dir: &Path, out: &mut HashMap<String, Vec<String>>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_raw_tags(root, &path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("json")
            && let Ok(rel) = path.strip_prefix(root)
            && let Ok(text) = fs::read_to_string(&path)
            && let Ok(json) = serde_json::from_str::<serde_json::Value>(&text)
        {
            let rel_posix = rel
                .with_extension("")
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let mut values = Vec::new();
            if let Some(arr) = json.get("values").and_then(|v| v.as_array()) {
                for v in arr {
                    if let Some(s) = v
                        .as_str()
                        .or_else(|| v.get("id").and_then(|id| id.as_str()))
                    {
                        values.push(s.to_owned());
                    }
                }
            }
            out.insert(format!("minecraft:{rel_posix}"), values);
        }
    }
}

fn resolve_tag_ids(
    tag_name: &str,
    raw_tags: &HashMap<String, Vec<String>>,
    id_map: &HashMap<String, i32>,
    cache: &mut HashMap<String, Vec<i32>>,
    stack: &mut HashSet<String>,
) -> Vec<i32> {
    if let Some(cached) = cache.get(tag_name) {
        return cached.clone();
    }
    if !stack.insert(tag_name.to_owned()) {
        return Vec::new();
    }
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    if let Some(values) = raw_tags.get(tag_name) {
        for v in values {
            if let Some(sub) = v.strip_prefix('#') {
                for sub_id in resolve_tag_ids(sub, raw_tags, id_map, cache, stack) {
                    if seen.insert(sub_id) {
                        ids.push(sub_id);
                    }
                }
            } else if let Some(&eid) = id_map.get(v)
                && seen.insert(eid)
            {
                ids.push(eid);
            }
        }
    }
    stack.remove(tag_name);
    cache.insert(tag_name.to_owned(), ids.clone());
    ids
}

/// Converts resolved static registry tags (`block`, `item`, `entity_type`, `fluid`) into
/// `ClientboundUpdateTagsPacket` payloads required by vanilla MC 26.3 clients during
/// Configuration (referenced by `dimension_type`, `enchantment`, `sulfur_cube_archetype`, etc.).
fn build_static_registry_tags(
    tag_reg: &super::tags::TagRegistry,
    g: &GameRegistries,
) -> Vec<SynchronizedRegistryTags> {
    let mut out = Vec::with_capacity(4);

    let convert = |reg_name: &str,
                   map: &HashMap<String, HashSet<String>>,
                   resolve: &dyn Fn(&str) -> Option<u32>|
     -> Option<SynchronizedRegistryTags> {
        let mut names: Vec<&String> = map.keys().collect();
        names.sort();
        let mut entries = Vec::with_capacity(names.len());
        for tag_name in names {
            let Ok(id) = Identifier::parse(tag_name) else {
                continue;
            };
            let mut ids: Vec<i32> = map[tag_name]
                .iter()
                .filter_map(|member| resolve(member).map(|v| v as i32))
                .collect();
            ids.sort_unstable();
            ids.dedup();
            entries.push(RegistryTagEntry { id, entries: ids });
        }
        if entries.is_empty() {
            None
        } else {
            Some(SynchronizedRegistryTags {
                registry: Identifier::parse(reg_name).expect("valid static registry name"),
                tags: entries,
            })
        }
    };

    if let Some(block_tags) = convert("minecraft:block", tag_reg.block_tags_map(), &|m| {
        g.block_id(m)
    }) {
        out.push(block_tags);
    }
    if let Some(item_tags) = convert("minecraft:item", tag_reg.item_tags_map(), &|m| g.item_id(m)) {
        out.push(item_tags);
    }
    if let Some(entity_tags) = convert("minecraft:entity_type", tag_reg.entity_tags_map(), &|m| {
        Identifier::parse(m)
            .ok()
            .and_then(|ident| g.entity_types.id_of(&ident))
    }) {
        out.push(entity_tags);
    }

    // MC 26.3 BuiltInRegistries.FLUID order: 0=empty, 1=flowing_water, 2=water, 3=flowing_lava, 4=lava
    let fluid_id = |name: &str| -> Option<i32> {
        match name {
            "minecraft:empty" => Some(0),
            "minecraft:flowing_water" => Some(1),
            "minecraft:water" => Some(2),
            "minecraft:flowing_lava" => Some(3),
            "minecraft:lava" => Some(4),
            _ => None,
        }
    };
    if let Some(fluid_map) = tag_reg.category_tags_map("fluid") {
        let mut names: Vec<&String> = fluid_map.keys().collect();
        names.sort();
        let entries: Vec<RegistryTagEntry> = names
            .into_iter()
            .filter_map(|tag_name| {
                let mut ids: Vec<i32> = fluid_map[tag_name]
                    .iter()
                    .filter_map(|member| fluid_id(member))
                    .collect();
                ids.sort_unstable();
                ids.dedup();
                Some(RegistryTagEntry {
                    id: Identifier::parse(tag_name).ok()?,
                    entries: ids,
                })
            })
            .collect();
        if !entries.is_empty() {
            out.push(SynchronizedRegistryTags {
                registry: Identifier::parse("minecraft:fluid").expect("valid fluid registry"),
                tags: entries,
            });
        }
    }

    out
}

fn build_registry(name: &str, keys: &[&str]) -> Registry<()> {
    let mut reg = Registry::new(Identifier::parse(name).expect("valid registry name"));
    for key in keys {
        let ident = Identifier::parse(key).expect("valid vanilla identifier");
        reg.register(ident, ())
            .expect("unique vanilla registry key");
    }
    reg.freeze();
    reg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_all_mc_26_3_registries() {
        let regs = GameRegistries::global();
        assert_eq!(regs.entity_types.len(), 161);
        assert_eq!(regs.player_entity_type_id(), 159);
        assert_eq!(regs.item_entity_type_id(), 72);

        assert_eq!(regs.blocks.len(), 1286);
        assert_eq!(regs.total_block_states(), 35_723);
        assert_eq!(regs.block_state_id("minecraft:air"), Some(0));
        assert_eq!(regs.block_state_id("minecraft:stone"), Some(1));
        assert_eq!(regs.block_state_id("minecraft:grass_block"), Some(9));
        assert_eq!(regs.block_state_id("minecraft:dirt"), Some(10));
        assert_eq!(regs.block_state_id("minecraft:bedrock"), Some(88));
        assert_eq!(regs.block_state_id("minecraft:water"), Some(89));
        assert_eq!(
            regs.block_name_from_state(9).as_deref(),
            Some("minecraft:grass_block")
        );
        assert_eq!(
            regs.block_name_from_state(88).as_deref(),
            Some("minecraft:bedrock")
        );

        assert_eq!(regs.items.len(), 1658);
        assert_eq!(regs.item_id("minecraft:air"), Some(0));
        assert_eq!(regs.item_id("minecraft:stone"), Some(1));
        assert!(regs.item_id("minecraft:diamond_pickaxe").is_some());

        assert_eq!(regs.biomes.len(), 67);
        assert_eq!(regs.biome_id("minecraft:plains"), Some(0));
        assert!(regs.biome_id("minecraft:cherry_grove").is_some());

        assert_eq!(regs.synchronized_registries().len(), 31);
    }

    #[test]
    fn synchronized_data_includes_static_registry_tags_for_vanilla_client() {
        let synced = RuntimeSynchronizedData::from_embedded();
        let find_reg = |name: &str| {
            synced
                .tags
                .iter()
                .find(|r| r.registry.to_string() == name)
                .unwrap_or_else(|| panic!("missing static registry tags for {name}"))
        };

        let block = find_reg("minecraft:block");
        assert!(block.tags.len() >= 250);
        assert!(
            block
                .tags
                .iter()
                .any(|t| t.id.to_string() == "minecraft:infiniburn_overworld"
                    && !t.entries.is_empty()),
            "dimension_type requires #minecraft:infiniburn_overworld"
        );

        let item = find_reg("minecraft:item");
        assert!(item.tags.len() >= 180);
        assert!(
            item.tags
                .iter()
                .any(|t| t.id.to_string() == "minecraft:enchantable/sharp_weapon"
                    && !t.entries.is_empty()),
            "enchantment requires #minecraft:enchantable/sharp_weapon"
        );
        assert!(
            item.tags.iter().any(
                |t| t.id.to_string() == "minecraft:sulfur_cube_archetype/bouncy"
                    && !t.entries.is_empty()
            ),
            "sulfur_cube_archetype requires #minecraft:sulfur_cube_archetype/bouncy"
        );

        let entity = find_reg("minecraft:entity_type");
        assert!(entity.tags.len() >= 40);

        let fluid = find_reg("minecraft:fluid");
        assert!(
            fluid
                .tags
                .iter()
                .any(|t| t.id.to_string() == "minecraft:water" && t.entries == vec![1, 2])
        );
        assert!(
            fluid
                .tags
                .iter()
                .any(|t| t.id.to_string() == "minecraft:lava" && t.entries == vec![3, 4])
        );
    }

    #[test]
    fn datapack_synchronized_entries_retain_network_nbt() {
        let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/vanilla/26.3/data");
        let synced = RuntimeSynchronizedData::load_from_datapack(&data_dir);
        let dim = synced
            .registries
            .iter()
            .find(|r| r.registry.to_string() == "minecraft:dimension_type")
            .expect("dimension_type");
        assert_eq!(dim.entry_nbt.len(), dim.entries.len());
        let idx = dim
            .entries
            .iter()
            .position(|e| e.to_string() == "minecraft:overworld")
            .unwrap();
        let Some(NbtTag::Compound(root)) = &dim.entry_nbt[idx] else {
            panic!("expected overworld NBT compound");
        };
        assert!(root.get_compound("attributes").is_some());
        let biome = synced
            .registries
            .iter()
            .find(|r| r.registry.to_string() == "minecraft:worldgen/biome")
            .expect("biome");
        assert!(biome.entry_nbt.iter().all(|n| n.is_some()));
        for reg in &synced.registries {
            assert_eq!(reg.entry_nbt.len(), reg.entries.len());
            let entries: Vec<_> = reg
                .entries
                .iter()
                .zip(&reg.entry_nbt)
                .map(|(id, nbt)| (id.clone(), nbt.clone()))
                .collect();
            crate::protocol::packets::encode_registry_data(&reg.registry, &entries)
                .unwrap_or_else(|e| panic!("encode {} failed: {e}", reg.registry));
        }
    }
}
