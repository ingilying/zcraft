//! Data-driven Minecraft tag registry (`data/minecraft/tags/{block,item,entity_type,damage_type}/`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

/// Generated flattened tag tables (see `examples/asset_codegen.rs`).
pub struct TagTableStatic {
    pub name: &'static str,
    pub members: &'static [&'static str],
}

include!("../generated/tags.rs");

/// Recursive resolved tag lookup tables for blocks, items, entity types, and damage types.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagRegistry {
    block_tags: HashMap<String, HashSet<String>>,
    item_tags: HashMap<String, HashSet<String>>,
    entity_tags: HashMap<String, HashSet<String>>,
    damage_tags: HashMap<String, HashSet<String>>,
}

impl TagRegistry {
    /// Embedded vanilla tag registry used by server-side gameplay queries.
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<TagRegistry> = OnceLock::new();
        GLOBAL.get_or_init(Self::embedded)
    }

    pub fn empty() -> Self {
        Self::default()
    }

    /// Builds the registry from compile-time generated vanilla tag tables (no file I/O, no
    /// nested-tag resolution at runtime).
    pub fn embedded() -> Self {
        fn category(tables: &[TagTableStatic]) -> HashMap<String, HashSet<String>> {
            tables
                .iter()
                .map(|t| {
                    (
                        t.name.to_owned(),
                        t.members.iter().map(|m| (*m).to_owned()).collect(),
                    )
                })
                .collect()
        }
        Self {
            block_tags: category(BLOCK_TAGS),
            item_tags: category(ITEM_TAGS),
            entity_tags: category(ENTITY_TAGS),
            damage_tags: category(DAMAGE_TAGS),
        }
    }

    /// Loads and recursively resolves all `block`, `item`, `entity_type`, and `damage_type` tags
    /// from an extracted vanilla `data/` directory.
    pub fn load_from_datapack(data_dir: impl AsRef<Path>) -> Self {
        let tags_root = data_dir.as_ref().join("minecraft/tags");
        if !tags_root.is_dir() {
            return Self::empty();
        }
        Self {
            block_tags: load_category(&tags_root.join("block")),
            item_tags: load_category(&tags_root.join("item")),
            entity_tags: load_category(&tags_root.join("entity_type")),
            damage_tags: load_category(&tags_root.join("damage_type")),
        }
    }

    pub fn has_block_tag(&self, tag: &str, block_id: &str) -> bool {
        self.block_tags
            .get(strip_hash(tag))
            .is_some_and(|set| set.contains(block_id))
    }

    pub fn has_item_tag(&self, tag: &str, item_id: &str) -> bool {
        self.item_tags
            .get(strip_hash(tag))
            .is_some_and(|set| set.contains(item_id))
    }

    pub fn has_entity_tag(&self, tag: &str, entity_id: &str) -> bool {
        self.entity_tags
            .get(strip_hash(tag))
            .is_some_and(|set| set.contains(entity_id))
    }

    pub fn has_damage_tag(&self, tag: &str, damage_id: &str) -> bool {
        self.damage_tags
            .get(strip_hash(tag))
            .is_some_and(|set| set.contains(damage_id))
    }

    pub fn item_tag_members(&self, tag: &str) -> Option<&HashSet<String>> {
        self.item_tags.get(strip_hash(tag))
    }

    pub fn block_tags_map(&self) -> &HashMap<String, HashSet<String>> {
        &self.block_tags
    }

    pub fn item_tags_map(&self) -> &HashMap<String, HashSet<String>> {
        &self.item_tags
    }

    pub fn entity_tags_map(&self) -> &HashMap<String, HashSet<String>> {
        &self.entity_tags
    }

    pub fn block_tag_count(&self) -> usize {
        self.block_tags.len()
    }

    pub fn item_tag_count(&self) -> usize {
        self.item_tags.len()
    }

    pub fn entity_tag_count(&self) -> usize {
        self.entity_tags.len()
    }

    pub fn damage_tag_count(&self) -> usize {
        self.damage_tags.len()
    }

    /// All block tags (`#minecraft:...` -> member block IDs).
    pub fn block_tags(&self) -> &HashMap<String, HashSet<String>> {
        &self.block_tags
    }

    pub fn item_tags(&self) -> &HashMap<String, HashSet<String>> {
        &self.item_tags
    }

    pub fn entity_tags(&self) -> &HashMap<String, HashSet<String>> {
        &self.entity_tags
    }

    pub fn damage_tags(&self) -> &HashMap<String, HashSet<String>> {
        &self.damage_tags
    }

    pub fn is_empty(&self) -> bool {
        self.block_tags.is_empty()
            && self.item_tags.is_empty()
            && self.entity_tags.is_empty()
            && self.damage_tags.is_empty()
    }
}

fn strip_hash(tag: &str) -> &str {
    tag.strip_prefix('#').unwrap_or(tag)
}

fn load_category(dir: &Path) -> HashMap<String, HashSet<String>> {
    if !dir.is_dir() {
        return HashMap::new();
    }
    let mut raw: HashMap<String, Vec<String>> = HashMap::new();
    collect_raw_tag_files(dir, dir, &mut raw);

    let mut resolved: HashMap<String, HashSet<String>> = HashMap::with_capacity(raw.len());
    let keys: Vec<String> = raw.keys().cloned().collect();
    for key in keys {
        let mut stack = HashSet::new();
        resolve_tag(&key, &raw, &mut resolved, &mut stack);
    }
    resolved
}

fn collect_raw_tag_files(root: &Path, dir: &Path, out: &mut HashMap<String, Vec<String>>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_raw_tag_files(root, &path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("json")
            && let Ok(rel) = path.strip_prefix(root)
            && let Ok(text) = fs::read_to_string(&path)
            && let Ok(json) = serde_json::from_str::<serde_json::Value>(&text)
        {
            let posix = rel
                .with_extension("")
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let mut vals = Vec::new();
            if let Some(arr) = json.get("values").and_then(|v| v.as_array()) {
                for v in arr {
                    if let Some(s) = v
                        .as_str()
                        .or_else(|| v.get("id").and_then(|id| id.as_str()))
                    {
                        vals.push(s.to_owned());
                    }
                }
            }
            out.insert(format!("minecraft:{posix}"), vals);
        }
    }
}

fn resolve_tag(
    key: &str,
    raw: &HashMap<String, Vec<String>>,
    resolved: &mut HashMap<String, HashSet<String>>,
    stack: &mut HashSet<String>,
) -> HashSet<String> {
    if let Some(existing) = resolved.get(key) {
        return existing.clone();
    }
    if !stack.insert(key.to_owned()) {
        return HashSet::new();
    }
    let mut members = HashSet::new();
    if let Some(vals) = raw.get(key) {
        for v in vals {
            if let Some(sub) = v.strip_prefix('#') {
                members.extend(resolve_tag(sub, raw, resolved, stack));
            } else {
                members.insert(v.clone());
            }
        }
    }
    stack.remove(key);
    resolved.insert(key.to_owned(), members.clone());
    members
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_real_vanilla_tags_if_present() {
        let data_dir = Path::new("assets/vanilla/26.3/data");
        let tags = TagRegistry::load_from_datapack(data_dir);
        assert!(tags.block_tag_count() > 50);
        assert!(tags.item_tag_count() > 50);
        assert!(tags.has_item_tag("#minecraft:planks", "minecraft:oak_planks"));
        assert!(tags.has_item_tag("#minecraft:oak_logs", "minecraft:oak_log"));
        assert!(tags.has_block_tag("minecraft:mineable/pickaxe", "minecraft:stone"));
        assert!(tags.has_damage_tag("minecraft:is_fall", "minecraft:fall"));
    }

    #[test]
    fn embedded_tags_match_vanilla_datapack() {
        let tags = TagRegistry::embedded();
        assert!(tags.block_tag_count() > 50);
        assert!(tags.item_tag_count() > 50);
        assert!(tags.has_item_tag("#minecraft:planks", "minecraft:oak_planks"));
        assert!(tags.has_item_tag("#minecraft:oak_logs", "minecraft:oak_log"));
        assert!(tags.has_block_tag("minecraft:mineable/pickaxe", "minecraft:stone"));
        assert!(tags.has_damage_tag("minecraft:is_fall", "minecraft:fall"));
        assert_eq!(
            tags,
            TagRegistry::load_from_datapack("assets/vanilla/26.3/data")
        );
    }
}
