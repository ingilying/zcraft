//! Data-driven tool block transformers (`data/minecraft/block_transformer/{axe,hoe,shovel}.json`).
//!
//! Mirrors Paper `net.minecraft.core.component.BlockTransformer` + `RuleBasedStateProvider` +
//! `CopyPropertiesProvider`: a tool applies an ordered list of transform datasets, each with a
//! rule-based block-state provider and optional face/damage/neighbour metadata.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use serde_json::Value;

use crate::core::{BlockStateTable, GameRegistries};

use super::tags::TagRegistry;

// ---- Compile-time tables (emitted by `examples/asset_codegen.rs`) -------------------------

pub struct BlockTransformerStatic {
    pub id: &'static str,
    pub data: &'static [BlockTransformDataStatic],
}

pub struct BlockTransformDataStatic {
    pub rules: &'static [BlockRuleStatic],
    pub fallback: Option<StateProviderStatic>,
    pub disallowed_faces: &'static [&'static str],
    pub item_damage_per_use: u32,
    pub update_from_neighbors: bool,
    pub sound: Option<&'static str>,
    pub loot: Option<&'static str>,
}

pub struct BlockRuleStatic {
    pub if_true: BlockPredicateStatic,
    pub then: StateProviderStatic,
}

pub enum BlockPredicateStatic {
    MatchingBlocks {
        blocks: &'static [&'static str],
        offset: [i32; 3],
    },
    MatchingBlockTag {
        tag: &'static str,
        offset: [i32; 3],
    },
    AllOf(&'static [BlockPredicateStatic]),
}

pub enum StateProviderStatic {
    Simple {
        id: &'static str,
        properties: &'static [(&'static str, &'static str)],
    },
    CopyProperties {
        id: &'static str,
        properties: &'static [(&'static str, &'static str)],
    },
}

include!("../generated/block_transformers.rs");

// ---- Runtime model -----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum BlockPredicate {
    MatchingBlocks {
        blocks: Vec<String>,
        offset: [i32; 3],
    },
    MatchingBlockTag {
        tag: String,
        offset: [i32; 3],
    },
    AllOf(Vec<BlockPredicate>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum StateProvider {
    Simple {
        id: String,
        properties: Vec<(String, String)>,
    },
    CopyProperties {
        id: String,
        properties: Vec<(String, String)>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockRule {
    pub if_true: BlockPredicate,
    pub then: StateProvider,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockTransformData {
    pub rules: Vec<BlockRule>,
    pub fallback: Option<StateProvider>,
    pub disallowed_faces: Vec<String>,
    pub item_damage_per_use: u32,
    pub update_from_neighbors: bool,
    pub sound: Option<String>,
    pub loot: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockTransformer {
    pub id: String,
    pub data: Vec<BlockTransformData>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BlockTransformerPack {
    transformers: HashMap<String, BlockTransformer>,
}

impl BlockTransformerPack {
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<BlockTransformerPack> = OnceLock::new();
        GLOBAL.get_or_init(Self::embedded)
    }

    pub fn empty() -> Self {
        Self::default()
    }

    pub fn embedded() -> Self {
        let mut transformers = HashMap::new();
        for static_t in BLOCK_TRANSFORMERS {
            let id = static_t.id.to_owned();
            let data = static_t
                .data
                .iter()
                .map(convert_data_static)
                .collect::<Vec<_>>();
            transformers.insert(
                id.clone(),
                BlockTransformer { id, data },
            );
        }
        Self { transformers }
    }

    pub fn load_from_datapack(data_dir: impl AsRef<Path>) -> Self {
        let dir = data_dir.as_ref().join("minecraft/block_transformer");
        let mut transformers = HashMap::new();
        let Ok(entries) = fs::read_dir(&dir) else {
            return Self::empty();
        };
        let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(json) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let id = format!("minecraft:{stem}");
            let Some(data) = parse_transformer(&json) else {
                continue;
            };
            transformers.insert(
                id.clone(),
                BlockTransformer { id, data },
            );
        }
        Self { transformers }
    }

    pub fn get(&self, id: &str) -> Option<&BlockTransformer> {
        let id = if id.contains(':') {
            id.to_owned()
        } else {
            format!("minecraft:{id}")
        };
        self.transformers.get(&id)
    }

    pub fn is_empty(&self) -> bool {
        self.transformers.is_empty()
    }

    pub fn iter_sorted(&self) -> Vec<&BlockTransformer> {
        let mut list: Vec<&BlockTransformer> = self.transformers.values().collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list
    }

    /// Resolves which transformer dataset applies to `tool_item_name` (axe/hoe/shovel suffix).
    pub fn for_tool(&self, tool_item_name: &str) -> Option<&[BlockTransformData]> {
        let short = tool_item_name.strip_prefix("minecraft:").unwrap_or(tool_item_name);
        let key = if short.ends_with("_axe") {
            "axe"
        } else if short.ends_with("_hoe") {
            "hoe"
        } else if short.ends_with("_shovel") {
            "shovel"
        } else {
            return None;
        };
        self.get(key).map(|t| t.data.as_slice())
    }
}

fn convert_predicate_static(p: &BlockPredicateStatic) -> BlockPredicate {
    match p {
        BlockPredicateStatic::MatchingBlocks { blocks, offset } => BlockPredicate::MatchingBlocks {
            blocks: blocks.iter().map(|b| (*b).to_owned()).collect(),
            offset: *offset,
        },
        BlockPredicateStatic::MatchingBlockTag { tag, offset } => BlockPredicate::MatchingBlockTag {
            tag: (*tag).to_owned(),
            offset: *offset,
        },
        BlockPredicateStatic::AllOf(list) => {
            BlockPredicate::AllOf(list.iter().map(convert_predicate_static).collect())
        }
    }
}

fn convert_state_static(p: &StateProviderStatic) -> StateProvider {
    let props = |list: &[(&'static str, &'static str)]| {
        list.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<Vec<_>>()
    };
    match p {
        StateProviderStatic::Simple { id, properties } => StateProvider::Simple {
            id: (*id).to_owned(),
            properties: props(properties),
        },
        StateProviderStatic::CopyProperties { id, properties } => StateProvider::CopyProperties {
            id: (*id).to_owned(),
            properties: props(properties),
        },
    }
}

fn convert_rule_static(r: &BlockRuleStatic) -> BlockRule {
    BlockRule {
        if_true: convert_predicate_static(&r.if_true),
        then: convert_state_static(&r.then),
    }
}

fn convert_data_static(d: &BlockTransformDataStatic) -> BlockTransformData {
    BlockTransformData {
        rules: d.rules.iter().map(convert_rule_static).collect(),
        fallback: d.fallback.as_ref().map(convert_state_static),
        disallowed_faces: d.disallowed_faces.iter().map(|s| (*s).to_owned()).collect(),
        item_damage_per_use: d.item_damage_per_use,
        update_from_neighbors: d.update_from_neighbors,
        sound: d.sound.map(str::to_owned),
        loot: d.loot.map(str::to_owned),
    }
}

fn parse_transformer(json: &Value) -> Option<Vec<BlockTransformData>> {
    let arr = json.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let provider = entry.get("block_state_provider")?;
        let rules = provider
            .get("rules")?
            .as_array()?
            .iter()
            .filter_map(parse_rule)
            .collect::<Vec<_>>();
        let fallback = provider
            .get("fallback")
            .and_then(parse_state_provider);
        let disallowed_faces = entry
            .get("disallowed_faces")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        out.push(BlockTransformData {
            rules,
            fallback,
            disallowed_faces,
            item_damage_per_use: entry
                .get("item_damage_per_use")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
            update_from_neighbors: entry
                .get("update_from_neighbors")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            sound: entry
                .get("sound")
                .and_then(Value::as_str)
                .map(str::to_owned),
            loot: entry
                .get("loot")
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
    }
    Some(out)
}

fn parse_rule(json: &Value) -> Option<BlockRule> {
    Some(BlockRule {
        if_true: parse_predicate(json.get("if_true")?)?,
        then: parse_state_provider(json.get("then")?)?,
    })
}

fn parse_offset(v: Option<&Value>) -> [i32; 3] {
    let Some(arr) = v.and_then(Value::as_array) else {
        return [0, 0, 0];
    };
    [
        arr.first().and_then(Value::as_i64).unwrap_or(0) as i32,
        arr.get(1).and_then(Value::as_i64).unwrap_or(0) as i32,
        arr.get(2).and_then(Value::as_i64).unwrap_or(0) as i32,
    ]
}

fn parse_predicate(json: &Value) -> Option<BlockPredicate> {
    let ty = json.get("type")?.as_str()?;
    let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
    match ty {
        "matching_blocks" => {
            let blocks_val = json.get("blocks")?;
            let blocks = match blocks_val {
                Value::String(s) => vec![s.clone()],
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect(),
                _ => return None,
            };
            Some(BlockPredicate::MatchingBlocks {
                blocks,
                offset: parse_offset(json.get("offset")),
            })
        }
        "matching_block_tag" => Some(BlockPredicate::MatchingBlockTag {
            tag: json.get("tag")?.as_str()?.to_owned(),
            offset: parse_offset(json.get("offset")),
        }),
        "all_of" => {
            let list = json
                .get("predicates")?
                .as_array()?
                .iter()
                .filter_map(parse_predicate)
                .collect();
            Some(BlockPredicate::AllOf(list))
        }
        _ => None,
    }
}

fn parse_properties(v: Option<&Value>) -> Vec<(String, String)> {
    let Some(obj) = v.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (k, v) in obj {
        let value = match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        out.push((k.clone(), value));
    }
    out
}

fn parse_state_provider(json: &Value) -> Option<StateProvider> {
    if let Some(ty) = json.get("type").and_then(Value::as_str) {
        if ty == "minecraft:copy_properties" {
            let source = json.get("source")?;
            let id = source.get("id").and_then(Value::as_str)?.to_owned();
            return Some(StateProvider::CopyProperties {
                id,
                properties: parse_properties(source.get("properties")),
            });
        }
    }
    if let Some(id) = json.get("id").and_then(Value::as_str) {
        return Some(StateProvider::Simple {
            id: id.to_owned(),
            properties: parse_properties(json.get("properties")),
        });
    }
    if let Some(s) = json.as_str() {
        return Some(StateProvider::Simple {
            id: s.to_owned(),
            properties: Vec::new(),
        });
    }
    None
}

/// Query environment needed to resolve one block-transform rule set.
pub struct TransformContext<'a> {
    pub current_state: u32,
    pub current_name: &'a str,
    pub current_props: &'a [(String, String)],
    /// State at `pos + [0, 1, 0]` (used by hoe/shovel predicates).
    pub above_state: u32,
    pub above_name: &'a str,
    /// Clicked face name (`down`, `up`, `north`, ...).
    pub clicked_face: &'a str,
}

/// Resolves the first matching transform dataset into a new block state ID.
/// Returns the transformed state along with the transformer's item damage per use.
pub fn apply_transformer(
    datas: &[BlockTransformData],
    ctx: &TransformContext<'_>,
    tags: &TagRegistry,
) -> Option<(u32, u32)> {
    let table = BlockStateTable::global();
    let regs = GameRegistries::global();
    for data in datas {
        if data
            .disallowed_faces
            .iter()
            .any(|f| f == ctx.clicked_face)
        {
            continue;
        }
        let provider = data
            .rules
            .iter()
            .find(|rule| predicate_matches(&rule.if_true, ctx, tags))
            .map(|rule| &rule.then)
            .or(data.fallback.as_ref());
        let Some(provider) = provider else {
            continue;
        };
        let Some(state) = resolve_provider(provider, ctx, &table, regs) else {
            continue;
        };
        if state != ctx.current_state {
            return Some((state, data.item_damage_per_use));
        }
    }
    None
}

fn predicate_matches(
    predicate: &BlockPredicate,
    ctx: &TransformContext<'_>,
    tags: &TagRegistry,
) -> bool {
    match predicate {
        BlockPredicate::MatchingBlocks { blocks, offset } => {
            let Some(name) = target_name(*offset, ctx) else {
                return false;
            };
            blocks.iter().any(|b| b == name)
        }
        BlockPredicate::MatchingBlockTag { tag, offset } => {
            let Some(name) = target_name(*offset, ctx) else {
                return false;
            };
            tags.has_block_tag(tag, name)
        }
        BlockPredicate::AllOf(list) => list.iter().all(|p| predicate_matches(p, ctx, tags)),
    }
}

fn target_name<'a>(offset: [i32; 3], ctx: &'a TransformContext<'a>) -> Option<&'a str> {
    match offset {
        [0, 1, 0] => Some(ctx.above_name),
        [0, 0, 0] => Some(ctx.current_name),
        _ => None,
    }
}

fn resolve_provider(
    provider: &StateProvider,
    ctx: &TransformContext<'_>,
    table: &BlockStateTable,
    regs: &GameRegistries,
) -> Option<u32> {
    match provider {
        StateProvider::Simple { id, properties } => {
            if properties.is_empty() {
                regs.block_state_id(id)
            } else {
                table
                    .state_id(id, properties)
                    .or_else(|| regs.block_state_id(id))
            }
        }
        StateProvider::CopyProperties { id, properties } => {
            let mut target_props = properties.clone();
            let base_state = if properties.is_empty() {
                regs.block_state_id(id)?
            } else {
                table
                    .state_id(id, properties)
                    .or_else(|| regs.block_state_id(id))?
            };
            let target_keys: Vec<String> = table
                .properties(base_state)
                .into_iter()
                .map(|(k, _)| k)
                .collect();
            for (key, value) in ctx.current_props {
                if target_keys.iter().any(|k| k == key)
                    && let Some(slot) = target_props.iter_mut().find(|(k, _)| k == key)
                {
                    slot.1 = value.clone();
                } else if target_keys.iter().any(|k| k == key) {
                    target_props.push((key.clone(), value.clone()));
                }
            }
            table
                .state_id(id, &target_props)
                .or(Some(base_state))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_block_transformers_match_datapack() {
        let data = Path::new("assets/vanilla/26.3/data");
        let loaded = BlockTransformerPack::load_from_datapack(data);
        let embedded = BlockTransformerPack::embedded();
        assert_eq!(loaded, embedded);
        assert!(loaded.get("axe").is_some());
        assert!(loaded.get("hoe").is_some());
        assert!(loaded.get("shovel").is_some());
        assert_eq!(loaded.get("axe").unwrap().data.len(), 7);
    }

    #[test]
    fn applies_axe_hoe_shovel_rules_from_data() {
        let pack = BlockTransformerPack::global();
        let tags = TagRegistry::global();
        let table = BlockStateTable::global();
        let regs = GameRegistries::global();
        let air = regs.block_state_id("minecraft:air").unwrap();

        let log = table
            .state_id("minecraft:oak_log", &[("axis".to_owned(), "x".to_owned())])
            .unwrap();
        let props = table.properties(log);
        let ctx = TransformContext {
            current_state: log,
            current_name: "minecraft:oak_log",
            current_props: &props,
            above_state: air,
            above_name: "minecraft:air",
            clicked_face: "up",
        };
        let (stripped, damage) =
            apply_transformer(pack.for_tool("minecraft:diamond_axe").unwrap(), &ctx, tags)
                .expect("axe strips oak_log");
        assert_eq!(damage, 1);
        assert_eq!(
            regs.block_name_from_state(stripped).as_deref(),
            Some("minecraft:stripped_oak_log")
        );
        assert!(
            table
                .properties(stripped)
                .iter()
                .any(|(k, v)| k == "axis" && v == "x")
        );

        let grass = regs.block_state_id("minecraft:grass_block").unwrap();
        let props = table.properties(grass);
        let ctx = TransformContext {
            current_state: grass,
            current_name: "minecraft:grass_block",
            current_props: &props,
            above_state: air,
            above_name: "minecraft:air",
            clicked_face: "up",
        };
        let (farmland, _) =
            apply_transformer(pack.for_tool("minecraft:iron_hoe").unwrap(), &ctx, tags)
                .expect("hoe tills grass");
        assert_eq!(
            regs.block_name_from_state(farmland).as_deref(),
            Some("minecraft:farmland")
        );
        let (path, _) =
            apply_transformer(pack.for_tool("minecraft:iron_shovel").unwrap(), &ctx, tags)
                .expect("shovel flattens grass");
        assert_eq!(
            regs.block_name_from_state(path).as_deref(),
            Some("minecraft:dirt_path")
        );
    }
}
