//! Data-driven Minecraft Java 26.3 block loot table evaluator.
//!
//! All 982 official `data/minecraft/loot_table/blocks/*.json` definitions are
//! extracted from the pinned official 26.3 `server.jar` at build time and
//! zlib-compressed into `OUT_DIR/block_loot_tables.json.zlib`.
use super::{BlockStateDefinition, Item, ItemStack, registry};
use rand::Rng;
use serde::Deserialize;
use std::{collections::HashMap, io::Read, sync::LazyLock};

static BLOCK_LOOT_TABLES: LazyLock<HashMap<String, LootTable>> = LazyLock::new(|| {
    const COMPRESSED: &[u8] =
        include_bytes!(concat!(env!("OUT_DIR"), "/block_loot_tables.json.zlib"));
    let mut decoder = flate2::read::ZlibDecoder::new(COMPRESSED);
    let mut json = Vec::new();
    decoder
        .read_to_end(&mut json)
        .expect("compressed block loot tables must be valid");
    serde_json::from_slice(&json).expect("official block loot tables JSON must parse")
});

static ENTITY_LOOT_TABLES: LazyLock<HashMap<String, LootTable>> = LazyLock::new(|| {
    const COMPRESSED: &[u8] =
        include_bytes!(concat!(env!("OUT_DIR"), "/entity_loot_tables.json.zlib"));
    let mut decoder = flate2::read::ZlibDecoder::new(COMPRESSED);
    let mut json = Vec::new();
    decoder
        .read_to_end(&mut json)
        .expect("compressed entity loot tables must be valid");
    serde_json::from_slice(&json).expect("official entity loot tables JSON must parse")
});

#[derive(Debug, Deserialize)]
struct LootTable {
    #[serde(default)]
    pools: Vec<LootPool>,
}

#[derive(Debug, Deserialize)]
struct LootPool {
    #[serde(default = "default_one")]
    rolls: NumberProvider,
    #[serde(default)]
    condition: Option<LootCondition>,
    #[serde(default)]
    conditions: Vec<LootCondition>,
    #[serde(default)]
    entries: Vec<LootEntry>,
    #[serde(default)]
    modifier: Option<ModifierField>,
    #[serde(default)]
    functions: Vec<LootFunction>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ModifierField {
    One(Box<LootFunction>),
    Many(Vec<LootFunction>),
}

impl ModifierField {
    fn as_slice(&self) -> &[LootFunction] {
        match self {
            Self::One(f) => std::slice::from_ref(f),
            Self::Many(v) => v.as_slice(),
        }
    }
}

fn default_one() -> NumberProvider {
    NumberProvider::Constant(1.0)
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum NumberProvider {
    Constant(f64),
    Typed(TypedNumberProvider),
}

#[derive(Debug, Deserialize)]
struct TypedNumberProvider {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    value: f64,
    #[serde(default)]
    min: f64,
    #[serde(default)]
    max: f64,
    #[serde(default)]
    n: f64,
    #[serde(default)]
    p: f64,
}

impl NumberProvider {
    fn sample_int(&self, rng: &mut impl Rng) -> i32 {
        match self {
            Self::Constant(v) => v.round() as i32,
            Self::Typed(t) => match t.kind.as_str() {
                "minecraft:constant" => t.value.round() as i32,
                "minecraft:binomial" => {
                    let mut count = 0i32;
                    let trials = t.n.round().max(0.0) as u32;
                    for _ in 0..trials {
                        if rng.r#gen::<f64>() < t.p {
                            count += 1;
                        }
                    }
                    count
                }
                // "minecraft:uniform" or implicit uniform
                _ => {
                    let lo = t.min.round() as i32;
                    let hi = t.max.round() as i32;
                    if hi <= lo { lo } else { rng.gen_range(lo..=hi) }
                }
            },
        }
    }
}

#[derive(Debug, Deserialize)]
struct LootEntry {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    value: Option<String>,
    #[serde(default = "default_weight")]
    weight: u32,
    #[serde(default)]
    condition: Option<LootCondition>,
    #[serde(default)]
    conditions: Vec<LootCondition>,
    #[serde(default)]
    modifier: Option<ModifierField>,
    #[serde(default)]
    functions: Vec<LootFunction>,
    #[serde(default)]
    children: Vec<LootEntry>,
}

fn default_weight() -> u32 {
    1
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum LootCondition {
    Ref(String),
    Obj(Box<LootConditionObj>),
}

#[derive(Debug, Deserialize)]
struct LootConditionObj {
    #[serde(rename = "type", alias = "condition")]
    condition: String,
    #[serde(default)]
    block: Option<String>,
    #[serde(default)]
    blocks: Option<serde_json::Value>,
    #[serde(default)]
    properties: HashMap<String, String>,
    #[serde(default)]
    state: HashMap<String, serde_json::Value>,
    #[serde(default)]
    predicate: Option<serde_json::Value>,
    #[serde(default)]
    entity: Option<String>,
    #[serde(default)]
    chance: Option<f64>,
    #[serde(default)]
    unenchanted_chance: Option<f64>,
    #[serde(default)]
    chances: Vec<f64>,
    #[serde(default)]
    term: Option<Box<LootCondition>>,
    #[serde(default)]
    terms: Vec<LootCondition>,
}

#[derive(Debug, Deserialize)]
struct LootFunction {
    #[serde(rename = "type", alias = "function")]
    function: String,
    #[serde(default)]
    condition: Option<LootCondition>,
    #[serde(default)]
    conditions: Vec<LootCondition>,
    #[serde(default)]
    count: Option<NumberProvider>,
    #[serde(default)]
    add: bool,
    #[serde(default)]
    limit: Option<LimitSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum LimitSpec {
    Int(i32),
    Range {
        #[serde(default)]
        min: Option<f64>,
        #[serde(default)]
        max: Option<f64>,
    },
}

struct EvalContext<'a> {
    block_name: Option<&'a str>,
    state: Option<&'a BlockStateDefinition>,
    tool_name: Option<&'a str>,
    on_fire: bool,
    killed_by_player: bool,
    is_baby: bool,
    depth: u8,
}

/// Evaluate the official Minecraft 26.3 block loot table for breaking a block
/// with `state` using optional held `tool_item`.
pub fn block_drops(state: i32, tool_item: Option<Item>) -> Vec<ItemStack> {
    let mut rng = rand::thread_rng();
    block_drops_with_rng(state, tool_item, &mut rng)
}

pub fn block_drops_with_rng(
    state: i32,
    tool_item: Option<Item>,
    rng: &mut impl Rng,
) -> Vec<ItemStack> {
    let Some((_, block_def, state_def)) = registry().state_by_id(state) else {
        return Vec::new();
    };
    let Some(table) = BLOCK_LOOT_TABLES.get(&block_def.name) else {
        return Vec::new();
    };
    let tool_name = tool_item.map(Item::name);
    let ctx = EvalContext {
        block_name: Some(&block_def.name),
        state: Some(state_def),
        tool_name,
        on_fire: false,
        killed_by_player: false,
        is_baby: false,
        depth: 0,
    };
    eval_table(table, &ctx, rng)
}

/// Evaluate the official Minecraft 26.3 entity loot table (e.g. `"minecraft:pig"` or `"pig"`).
pub fn entity_drops(entity_id: &str, on_fire: bool, killed_by_player: bool) -> Vec<ItemStack> {
    let mut rng = rand::thread_rng();
    entity_drops_with_rng(entity_id, on_fire, killed_by_player, &mut rng)
}

pub fn entity_drops_with_rng(
    entity_id: &str,
    on_fire: bool,
    killed_by_player: bool,
    rng: &mut impl Rng,
) -> Vec<ItemStack> {
    let short = entity_id.strip_prefix("minecraft:").unwrap_or(entity_id);
    let key = format!("minecraft:entities/{short}");
    let Some(table) = ENTITY_LOOT_TABLES.get(&key) else {
        return Vec::new();
    };
    let ctx = EvalContext {
        block_name: None,
        state: None,
        tool_name: None,
        on_fire,
        killed_by_player,
        is_baby: false,
        depth: 0,
    };
    eval_table(table, &ctx, rng)
}

fn eval_table(table: &LootTable, ctx: &EvalContext<'_>, rng: &mut impl Rng) -> Vec<ItemStack> {
    let mut drops = Vec::new();
    for pool in &table.pools {
        if !matches_conditions(pool.condition.as_ref(), &pool.conditions, ctx, rng) {
            continue;
        }
        let rolls = pool.rolls.sample_int(rng).max(0);
        for _ in 0..rolls {
            let mut pool_drops = Vec::new();
            eval_pool_entries(&pool.entries, ctx, rng, &mut pool_drops);
            for (mut item_name, mut count) in pool_drops {
                if let Some(m) = &pool.modifier {
                    apply_functions(m.as_slice(), ctx, rng, &mut item_name, &mut count);
                }
                apply_functions(&pool.functions, ctx, rng, &mut item_name, &mut count);
                push_item_drops(&item_name, count, &mut drops);
            }
        }
    }
    drops
}

fn eval_pool_entries(
    entries: &[LootEntry],
    ctx: &EvalContext<'_>,
    rng: &mut impl Rng,
    out: &mut Vec<(String, i32)>,
) {
    if entries.is_empty() {
        return;
    }
    if entries.len() == 1 {
        eval_entry(&entries[0], ctx, rng, out);
        return;
    }
    // Weighted random selection among entries whose top-level conditions pass.
    let mut eligible: Vec<(&LootEntry, u32)> = Vec::with_capacity(entries.len());
    let mut total_weight = 0u32;
    for entry in entries {
        if matches_conditions(entry.condition.as_ref(), &entry.conditions, ctx, rng) {
            let w = entry.weight.max(1);
            total_weight = total_weight.saturating_add(w);
            eligible.push((entry, w));
        }
    }
    if total_weight == 0 {
        return;
    }
    let mut pick = rng.gen_range(0..total_weight);
    for (entry, w) in eligible {
        if pick < w {
            eval_entry_unchecked(entry, ctx, rng, out);
            return;
        }
        pick -= w;
    }
}

fn eval_entry(
    entry: &LootEntry,
    ctx: &EvalContext<'_>,
    rng: &mut impl Rng,
    out: &mut Vec<(String, i32)>,
) -> bool {
    if !matches_conditions(entry.condition.as_ref(), &entry.conditions, ctx, rng) {
        return false;
    }
    eval_entry_unchecked(entry, ctx, rng, out)
}

fn eval_entry_unchecked(
    entry: &LootEntry,
    ctx: &EvalContext<'_>,
    rng: &mut impl Rng,
    out: &mut Vec<(String, i32)>,
) -> bool {
    match entry.kind.as_str() {
        "minecraft:item" => {
            let Some(name) = &entry.name else {
                return false;
            };
            let mut item_name = name.clone();
            let mut count = 1i32;
            if let Some(m) = &entry.modifier {
                apply_functions(m.as_slice(), ctx, rng, &mut item_name, &mut count);
            }
            apply_functions(&entry.functions, ctx, rng, &mut item_name, &mut count);
            if count > 0 {
                out.push((item_name, count));
            }
            true
        }
        "minecraft:loot_table" => {
            if ctx.depth >= 4 {
                return false;
            }
            let Some(ref_id) = &entry.value else {
                return false;
            };
            let Some(sub_table) = ENTITY_LOOT_TABLES.get(ref_id) else {
                return false;
            };
            let sub_ctx = EvalContext {
                depth: ctx.depth + 1,
                ..*ctx
            };
            for stack in eval_table(sub_table, &sub_ctx, rng) {
                out.push((stack.item.name().to_string(), i32::from(stack.count)));
            }
            true
        }
        "minecraft:alternatives" => {
            for child in &entry.children {
                if eval_entry(child, ctx, rng, out) {
                    return true;
                }
            }
            false
        }
        "minecraft:sequence" => {
            let mut any = false;
            for child in &entry.children {
                if !eval_entry(child, ctx, rng, out) {
                    break;
                }
                any = true;
            }
            any
        }
        "minecraft:group" => {
            let mut any = false;
            for child in &entry.children {
                any |= eval_entry(child, ctx, rng, out);
            }
            any
        }
        // "minecraft:empty" or "minecraft:dynamic" (shulker contents handled separately)
        _ => true,
    }
}

fn matches_conditions(
    single: Option<&LootCondition>,
    conds: &[LootCondition],
    ctx: &EvalContext<'_>,
    rng: &mut impl Rng,
) -> bool {
    single.is_none_or(|c| eval_condition(c, ctx, rng))
        && conds.iter().all(|c| eval_condition(c, ctx, rng))
}

fn eval_condition(cond: &LootCondition, ctx: &EvalContext<'_>, rng: &mut impl Rng) -> bool {
    match cond {
        LootCondition::Ref(name) => match name.as_str() {
            "minecraft:tool/can_silk_touch" => false,
            "minecraft:tool/can_shear" => ctx.tool_name == Some("minecraft:shears"),
            _ => false,
        },
        LootCondition::Obj(cond) => eval_condition_obj(cond, ctx, rng),
    }
}

fn eval_condition_obj(cond: &LootConditionObj, ctx: &EvalContext<'_>, rng: &mut impl Rng) -> bool {
    match cond.condition.as_str() {
        "minecraft:survives_explosion" => true,
        "minecraft:killed_by_player" => ctx.killed_by_player,
        "minecraft:entity_properties" => eval_entity_properties(cond, ctx),
        "minecraft:location_check" => true,
        "minecraft:block_state_property" | "minecraft:match_block" => {
            let (Some(block_name), Some(state)) = (ctx.block_name, ctx.state) else {
                return false;
            };
            if let Some(block) = &cond.block
                && block != block_name
            {
                return false;
            }
            if let Some(blocks) = &cond.blocks {
                let matched = match blocks {
                    serde_json::Value::String(s) => s == block_name,
                    serde_json::Value::Array(arr) => {
                        arr.iter().any(|v| v.as_str() == Some(block_name))
                    }
                    _ => true,
                };
                if !matched {
                    return false;
                }
            }
            let props_ok = cond
                .properties
                .iter()
                .all(|(k, v)| state.properties.get(k).map(String::as_str) == Some(v.as_str()));
            let state_ok = cond.state.iter().all(|(k, v)| {
                let Some(actual) = state.properties.get(k) else {
                    return false;
                };
                match v {
                    serde_json::Value::String(s) => actual == s,
                    serde_json::Value::Bool(b) => actual == if *b { "true" } else { "false" },
                    serde_json::Value::Number(n) => actual == &n.to_string(),
                    _ => false,
                }
            });
            props_ok && state_ok
        }
        "minecraft:match_tool" => eval_match_tool(cond.predicate.as_ref(), ctx.tool_name),
        "minecraft:random_chance" => {
            let chance = cond.chance.unwrap_or(0.0);
            rng.r#gen::<f64>() < chance
        }
        "minecraft:random_chance_with_enchanted_bonus" => {
            let chance = cond.unenchanted_chance.unwrap_or(0.0);
            rng.r#gen::<f64>() < chance
        }
        "minecraft:table_bonus" => {
            // Level 0 (no Fortune enchantment yet).
            let chance = cond.chances.first().copied().unwrap_or(0.0);
            rng.r#gen::<f64>() < chance
        }
        "minecraft:any_of" => cond.terms.iter().any(|t| eval_condition(t, ctx, rng)),
        "minecraft:all_of" => cond.terms.iter().all(|t| eval_condition(t, ctx, rng)),
        "minecraft:inverted" => cond
            .term
            .as_deref()
            .is_none_or(|t| !eval_condition(t, ctx, rng)),
        _ => false,
    }
}

fn eval_match_tool(predicate: Option<&serde_json::Value>, tool_name: Option<&str>) -> bool {
    let Some(pred) = predicate.and_then(|v| v.as_object()) else {
        return true;
    };
    // Enchantment predicates (e.g. minecraft:silk_touch) never match without enchantments.
    if let Some(sub) = pred.get("predicates").and_then(|v| v.as_object())
        && sub.contains_key("minecraft:enchantments")
    {
        return false;
    }
    if let Some(items) = pred.get("items") {
        let Some(held) = tool_name else {
            return false;
        };
        let matched = match items {
            serde_json::Value::String(s) => s == held,
            serde_json::Value::Array(arr) => arr.iter().any(|v| v.as_str() == Some(held)),
            _ => false,
        };
        if !matched {
            return false;
        }
    }
    true
}

fn eval_entity_properties(cond: &LootConditionObj, ctx: &EvalContext<'_>) -> bool {
    if ctx.block_name.is_some() {
        return true;
    }
    if cond.entity.as_deref().is_some_and(|e| e != "this") {
        // Attacker predicates (e.g. Fire Aspect enchantment) don't match without enchantments yet.
        return false;
    }
    let Some(pred) = cond.predicate.as_ref().and_then(|v| v.as_object()) else {
        return true;
    };
    if pred.contains_key("minecraft:vehicle") {
        return false;
    }
    if let Some(flags) = pred.get("minecraft:flags").and_then(|v| v.as_object()) {
        if let Some(want_fire) = flags.get("is_on_fire").and_then(|v| v.as_bool())
            && want_fire != ctx.on_fire
        {
            return false;
        }
        if let Some(want_baby) = flags.get("is_baby").and_then(|v| v.as_bool())
            && want_baby != ctx.is_baby
        {
            return false;
        }
    }
    if let Some(sheep) = pred
        .get("minecraft:type_specific/sheep")
        .and_then(|v| v.as_object())
        && let Some(sheared) = sheep.get("sheared").and_then(|v| v.as_bool())
        && sheared
    {
        return false;
    }
    if let Some(components) = pred.get("minecraft:components").and_then(|v| v.as_object())
        && let Some(color) = components
            .get("minecraft:sheep/color")
            .and_then(|v| v.as_str())
        && color != "white"
    {
        return false;
    }
    true
}

fn apply_functions(
    funcs: &[LootFunction],
    ctx: &EvalContext<'_>,
    rng: &mut impl Rng,
    item_name: &mut String,
    count: &mut i32,
) {
    for func in funcs {
        if !matches_conditions(func.condition.as_ref(), &func.conditions, ctx, rng) {
            continue;
        }
        match func.function.as_str() {
            "minecraft:furnace_smelt" => {
                if let Some(raw) = Item::by_name(item_name)
                    && let Some((cooked, _)) = super::match_smelting(ItemStack::new(raw, 1))
                {
                    *item_name = cooked.item.name().to_string();
                }
            }
            "minecraft:set_count" => {
                if let Some(provider) = &func.count {
                    let value = provider.sample_int(rng);
                    if func.add {
                        *count = count.saturating_add(value);
                    } else {
                        *count = value;
                    }
                }
            }
            "minecraft:limit_count" => {
                if let Some(limit) = &func.limit {
                    match limit {
                        LimitSpec::Int(max) => {
                            *count = (*count).min(*max);
                        }
                        LimitSpec::Range { min, max } => {
                            if let Some(min) = min {
                                *count = (*count).max(min.round() as i32);
                            }
                            if let Some(max) = max {
                                *count = (*count).min(max.round() as i32);
                            }
                        }
                    }
                }
            }
            // explosion_decay, copy_components, apply_bonus (no Fortune), copy_state
            _ => {}
        }
    }
}

fn push_item_drops(item_name: &str, mut count: i32, out: &mut Vec<ItemStack>) {
    if count <= 0 {
        return;
    }
    let Some(item) = Item::by_name(item_name) else {
        return;
    };
    let max_stack = i32::from(item.definition().max_stack.max(1));
    while count > 0 {
        let take = count.min(max_stack) as u8;
        if let Some(stack) = ItemStack::new(item, take) {
            out.push(stack);
        }
        count -= i32::from(take);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};
    use std::collections::BTreeMap;

    #[test]
    fn official_loot_tables_cover_all_blocks_and_evaluate_accurately() {
        assert_eq!(BLOCK_LOOT_TABLES.len(), 1201);
        let mut rng = StdRng::seed_from_u64(42);

        // Stone -> cobblestone
        let stone = crate::game::block_by_name("stone").unwrap().default_state;
        let drops = block_drops_with_rng(stone, None, &mut rng);
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].definition().name, "minecraft:cobblestone");

        // Grass block -> dirt
        let grass = crate::game::block_by_name("grass_block")
            .unwrap()
            .default_state;
        let drops = block_drops_with_rng(grass, None, &mut rng);
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].definition().name, "minecraft:dirt");

        // Glass without silk touch -> empty
        let glass = crate::game::block_by_name("glass").unwrap().default_state;
        assert!(block_drops_with_rng(glass, None, &mut rng).is_empty());

        // Coal ore -> coal
        let coal_ore = crate::game::block_by_name("coal_ore")
            .unwrap()
            .default_state;
        let drops = block_drops_with_rng(coal_ore, None, &mut rng);
        assert_eq!(drops[0].definition().name, "minecraft:coal");

        // Double oak slab -> 2 oak_slab
        let mut props = BTreeMap::new();
        props.insert("type".into(), "double".into());
        let double_slab = registry()
            .resolve_state("minecraft:oak_slab", &props)
            .unwrap();
        let drops = block_drops_with_rng(double_slab, None, &mut rng);
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].definition().name, "minecraft:oak_slab");
        assert_eq!(drops[0].count, 2);

        // Oak leaves with shears -> oak_leaves
        let shears = Item::by_name("shears").unwrap();
        let oak_leaves = crate::game::block_by_name("oak_leaves")
            .unwrap()
            .default_state;
        let drops = block_drops_with_rng(oak_leaves, Some(shears), &mut rng);
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].definition().name, "minecraft:oak_leaves");

        // Oak door: lower half drops door, upper half drops nothing
        let mut lower_props = BTreeMap::new();
        lower_props.insert("half".into(), "lower".into());
        let lower_door = registry()
            .resolve_state("minecraft:oak_door", &lower_props)
            .unwrap();
        let mut upper_props = BTreeMap::new();
        upper_props.insert("half".into(), "upper".into());
        let upper_door = registry()
            .resolve_state("minecraft:oak_door", &upper_props)
            .unwrap();
        assert_eq!(block_drops_with_rng(lower_door, None, &mut rng).len(), 1);
        assert!(block_drops_with_rng(upper_door, None, &mut rng).is_empty());
    }

    #[test]
    fn official_entity_loot_tables_smelt_on_fire_and_resolve_nested_sheep() {
        let mut rng = StdRng::seed_from_u64(42);
        assert!(ENTITY_LOOT_TABLES.len() >= 100);

        // Pig: raw porkchop normally, cooked_porkchop when on fire (via furnace_smelt).
        let raw_pig = entity_drops_with_rng("minecraft:pig", false, true, &mut rng);
        assert_eq!(raw_pig.len(), 1);
        assert_eq!(raw_pig[0].definition().name, "minecraft:porkchop");
        assert!((1..=3).contains(&raw_pig[0].count));

        let cooked_pig = entity_drops_with_rng("minecraft:pig", true, true, &mut rng);
        assert_eq!(cooked_pig.len(), 1);
        assert_eq!(cooked_pig[0].definition().name, "minecraft:cooked_porkchop");
        assert!((1..=3).contains(&cooked_pig[0].count));

        // Sheep: resolves nested `minecraft:entities/sheep/white` -> white_wool + mutton/cooked_mutton.
        let sheep = entity_drops_with_rng("minecraft:sheep", true, true, &mut rng);
        assert!(
            sheep
                .iter()
                .any(|s| s.definition().name == "minecraft:white_wool")
        );
        assert!(
            sheep
                .iter()
                .any(|s| s.definition().name == "minecraft:cooked_mutton")
        );

        // Zombie: drops rotten_flesh and occasionally rare player-kill drops (iron/carrot/potato).
        let mut saw_flesh = false;
        let mut saw_rare = false;
        for _ in 0..400 {
            for stack in entity_drops_with_rng("minecraft:zombie", false, true, &mut rng) {
                match stack.definition().name.as_str() {
                    "minecraft:rotten_flesh" => saw_flesh = true,
                    "minecraft:iron_ingot" | "minecraft:carrot" | "minecraft:potato" => {
                        saw_rare = true
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_flesh);
        assert!(saw_rare);
    }
}
