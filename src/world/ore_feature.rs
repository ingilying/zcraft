#![allow(clippy::too_many_arguments)]
//! Exact Paper 26.3 data-driven `OreFeature` & `ScatteredOreFeature` placement
//! (`net.minecraft.world.level.levelgen.feature.{OreFeature, ScatteredOreFeature}`)
//! for Overworld (`step 6: UNDERGROUND_ORES`) and Nether (`step 7: UNDERGROUND_DECORATION`).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use serde_json::Value;

use crate::core::{ChunkPos, GameRegistries};

use super::chunk::Chunk;
use super::noise::{WorldgenRandom, biome_manager_quart, obfuscate_seed_sha256};
use super::overworld_decor::BiomeMask;

/// Exact Paper 26.3 `FeatureSorter.buildFeaturesPerStep` global indices for Overworld step 6 ores.
const OVERWORLD_STEP6_ORES: &[(i32, &str)] = &[
    (0, "minecraft:ore_dirt"),
    (1, "minecraft:ore_gravel"),
    (2, "minecraft:ore_granite_upper"),
    (3, "minecraft:ore_granite_lower"),
    (4, "minecraft:ore_diorite_upper"),
    (5, "minecraft:ore_diorite_lower"),
    (6, "minecraft:ore_andesite_upper"),
    (7, "minecraft:ore_andesite_lower"),
    (8, "minecraft:ore_tuff"),
    (9, "minecraft:ore_coal_upper"),
    (10, "minecraft:ore_coal_lower"),
    (11, "minecraft:ore_iron_upper"),
    (12, "minecraft:ore_iron_middle"),
    (13, "minecraft:ore_iron_small"),
    (14, "minecraft:ore_gold"),
    (15, "minecraft:ore_gold_lower"),
    (16, "minecraft:ore_redstone"),
    (17, "minecraft:ore_redstone_lower"),
    (18, "minecraft:ore_diamond"),
    (19, "minecraft:ore_diamond_medium"),
    (20, "minecraft:ore_diamond_large"),
    (21, "minecraft:ore_diamond_buried"),
    (22, "minecraft:ore_lapis"),
    (23, "minecraft:ore_lapis_buried"),
    (24, "minecraft:ore_copper_large"),
    (25, "minecraft:ore_copper"),
    (26, "minecraft:underwater_magma"),
    (27, "minecraft:ore_clay"),
    (28, "minecraft:ore_gold_extra"),
    (29, "minecraft:disk_grass"),
    (30, "minecraft:disk_sand"),
    (31, "minecraft:disk_clay"),
    (32, "minecraft:disk_gravel"),
    (33, "minecraft:ore_emerald"),
];

/// Exact Paper 26.3 `FeatureSorter.buildFeaturesPerStep` global indices for Overworld step 7
/// (`UNDERGROUND_DECORATION`) ore features handled by `OreFeature`.
const OVERWORLD_STEP7_ORES: &[(i32, &str)] = &[(6, "minecraft:ore_infested")];

/// Exact Paper 26.3 `FeatureSorter.buildFeaturesPerStep` global indices for Overworld step 8 springs.
const OVERWORLD_STEP8_SPRINGS: &[(i32, &str)] = &[
    (0, "minecraft:spring_water"),
    (1, "minecraft:spring_lava"),
    (2, "minecraft:spring_lava_frozen"),
];

/// Exact Paper 26.3 `FeatureSorter.buildFeaturesPerStep` global indices for Nether step 7 ores & springs.
const NETHER_STEP7_ORES: &[(i32, &str)] = &[
    (3, "minecraft:spring_open"),
    (11, "minecraft:ore_magma"),
    (13, "minecraft:ore_gold_deltas"),
    (14, "minecraft:ore_quartz_deltas"),
    (15, "minecraft:spring_closed"),
    (16, "minecraft:ore_soul_sand"),
    (17, "minecraft:ore_gravel_nether"),
    (18, "minecraft:ore_blackstone"),
    (19, "minecraft:ore_gold_nether"),
    (20, "minecraft:ore_quartz_nether"),
    (21, "minecraft:ore_ancient_debris_large"),
    (22, "minecraft:ore_debris_small"),
];

/// Exact Paper 26.3 `FeatureSorter.buildFeaturesPerStep` global indices for Nether step 9 springs.
const NETHER_STEP9_SPRINGS: &[(i32, &str)] = &[(0, "minecraft:spring_lava")];

fn sin_table() -> &'static [f32; 65536] {
    static TABLE: OnceLock<[f32; 65536]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0.0f32; 65536];
        for (i, slot) in t.iter_mut().enumerate() {
            *slot = ((i as f64) * std::f64::consts::PI * 2.0 / 65536.0).sin() as f32;
        }
        t
    })
}

#[inline]
fn mth_sin(v: f32) -> f32 {
    sin_table()[((v * 10430.378_f32) as i32 as usize) & 65535]
}

#[derive(Debug, Clone)]
enum RuleTest {
    BlockMatch(u32),
    TagMatch(Vec<u32>),
    HeightMatch {
        min_inclusive: i32,
        max_inclusive: i32,
    },
    Not(Box<RuleTest>),
    AnyOf(Vec<RuleTest>),
    AllOf(Vec<RuleTest>),
}

impl RuleTest {
    fn test(&self, state: u32, y: i32) -> bool {
        match self {
            Self::BlockMatch(id) => state == *id,
            Self::TagMatch(ids) => ids.contains(&state),
            Self::HeightMatch {
                min_inclusive,
                max_inclusive,
            } => y >= *min_inclusive && y <= *max_inclusive,
            Self::Not(inner) => !inner.test(state, y),
            Self::AnyOf(rules) => rules.iter().any(|r| r.test(state, y)),
            Self::AllOf(rules) => rules.iter().all(|r| r.test(state, y)),
        }
    }
}

#[derive(Debug, Clone)]
struct BlockReplacement {
    target: RuleTest,
    state: u32,
}

#[derive(Debug, Clone)]
enum IntProv {
    Const(i32),
    Uniform(i32, i32),
}

impl IntProv {
    fn sample(&self, rng: &mut WorldgenRandom) -> i32 {
        match *self {
            Self::Const(v) => v,
            Self::Uniform(min, max) => {
                min + rng.next_u32_bounded((max - min + 1).max(1) as u32) as i32
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum HeightAnchor {
    Absolute(i32),
    AboveBottom(i32),
    BelowTop(i32),
}

impl HeightAnchor {
    fn resolve(self, min_y: i32, height: i32) -> i32 {
        match self {
            Self::Absolute(y) => y,
            Self::AboveBottom(off) => min_y + off,
            Self::BelowTop(off) => min_y + height - 1 - off,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum HeightRange {
    Uniform {
        min: HeightAnchor,
        max: HeightAnchor,
    },
    Trapezoid {
        min: HeightAnchor,
        max: HeightAnchor,
        plateau: i32,
    },
    VeryBiasedToBottom {
        min: HeightAnchor,
        max: HeightAnchor,
        inner: i32,
    },
}

impl HeightRange {
    fn sample(&self, rng: &mut WorldgenRandom, min_y: i32, height: i32) -> i32 {
        let next_inclusive = |rng: &mut WorldgenRandom, lo: i32, hi: i32| -> i32 {
            if lo >= hi {
                lo
            } else {
                lo + rng.next_u32_bounded((hi - lo + 1) as u32) as i32
            }
        };
        match *self {
            Self::Uniform { min, max } => {
                let lo = min.resolve(min_y, height);
                let hi = max.resolve(min_y, height);
                next_inclusive(rng, lo, hi)
            }
            Self::Trapezoid { min, max, plateau } => {
                let lo = min.resolve(min_y, height);
                let hi = max.resolve(min_y, height);
                if lo > hi {
                    return lo;
                }
                let range = hi - lo;
                if plateau >= range {
                    return next_inclusive(rng, lo, hi);
                }
                let plateau_start = (range - plateau) / 2;
                let plateau_end = range - plateau_start;
                lo + next_inclusive(rng, 0, plateau_end) + next_inclusive(rng, 0, plateau_start)
            }
            Self::VeryBiasedToBottom { min, max, inner } => {
                let lo = min.resolve(min_y, height);
                let hi = max.resolve(min_y, height);
                if hi - lo - inner < 0 {
                    return lo;
                }
                let upper = next_inclusive(rng, lo + inner, hi);
                let biased = next_inclusive(rng, lo, upper - 1);
                next_inclusive(rng, lo, biased - 1 + inner)
            }
        }
    }
}

#[derive(Debug, Clone)]
enum BlockPred {
    MatchingBlocks {
        offset: (i32, i32, i32),
        blocks: Vec<u32>,
    },
    MatchingFluids {
        offset: (i32, i32, i32),
        fluids: Vec<u32>,
    },
    Solid {
        offset: (i32, i32, i32),
    },
    Not(Box<BlockPred>),
    AnyOf(Vec<BlockPred>),
}

impl BlockPred {
    fn test(&self, world: &ChunkGrid3x3<'_>, x: i32, y: i32, z: i32) -> bool {
        match self {
            Self::MatchingBlocks { offset, blocks } => {
                let st = world.get_block(x + offset.0, y + offset.1, z + offset.2);
                blocks.contains(&st)
            }
            Self::MatchingFluids { offset, fluids } => {
                let st = world.get_block(x + offset.0, y + offset.1, z + offset.2);
                fluids.contains(&st)
            }
            Self::Solid { offset } => {
                let st = world.get_block(x + offset.0, y + offset.1, z + offset.2);
                st != 0 && !GameRegistries::global().is_fluid_state(st)
            }
            Self::Not(inner) => !inner.test(world, x, y, z),
            Self::AnyOf(preds) => preds.iter().any(|p| p.test(world, x, y, z)),
        }
    }
}

#[derive(Debug, Clone)]
enum DiskStateProv {
    Simple(u32),
    RuleBased {
        fallback: u32,
        rules: Vec<(BlockPred, u32)>,
    },
}

impl DiskStateProv {
    fn sample(&self, world: &ChunkGrid3x3<'_>, x: i32, y: i32, z: i32) -> u32 {
        match self {
            Self::Simple(st) => *st,
            Self::RuleBased { fallback, rules } => {
                for (pred, st) in rules {
                    if pred.test(world, x, y, z) {
                        return *st;
                    }
                }
                *fallback
            }
        }
    }
}

#[derive(Debug, Clone)]
enum PlacementMod {
    Count(IntProv),
    RarityFilter(u32),
    InSquare,
    HeightRange(HeightRange),
    OceanFloorHeightmap,
    SurfaceRelativeThreshold(i32),
    Offset(i32, i32, i32),
    BlockPredicateFilter(BlockPred),
    Biome,
}

#[derive(Debug, Clone)]
enum FeatureKind {
    Ore {
        scattered: bool,
        size: usize,
        discard_chance: f32,
        targets: Vec<BlockReplacement>,
    },
    Spring {
        fluid_state: u32,
        requires_block_below: bool,
        rock_count: u8,
        hole_count: u8,
        valid_blocks: Vec<u32>,
    },
    Disk {
        state_provider: DiskStateProv,
        target: BlockPred,
        radius: IntProv,
        half_height: i32,
    },
    UnderwaterMagma {
        floor_search_range: i32,
        placement_radius: i32,
        probability: f32,
        magma_state: u32,
        water_state: u32,
    },
}

#[derive(Debug, Clone)]
struct CompiledOreFeature {
    global_index: i32,
    step: i32,
    kind: FeatureKind,
    placements: Vec<PlacementMod>,
    biomes: BiomeMask,
}

/// Compiled data-driven ore, rock-blob, and spring features for Overworld and Nether.
#[derive(Debug, Clone, Default)]
pub struct OreFeaturePack {
    overworld: Vec<CompiledOreFeature>,
    overworld_by_step: [Vec<usize>; 11],
    nether: Vec<CompiledOreFeature>,
}

impl OreFeaturePack {
    pub fn load_from_datapack(data_dir: &Path) -> Self {
        let mc = data_dir.join("minecraft");
        let tags = load_block_tags(&mc.join("tags/block"));
        let biome_features = load_biome_feature_membership(&mc.join("worldgen/biome"));

        let mut overworld = compile_list(&mc, 6, OVERWORLD_STEP6_ORES, &tags, &biome_features);
        overworld.extend(compile_list(
            &mc,
            7,
            OVERWORLD_STEP7_ORES,
            &tags,
            &biome_features,
        ));
        overworld.extend(compile_list(
            &mc,
            8,
            OVERWORLD_STEP8_SPRINGS,
            &tags,
            &biome_features,
        ));
        let mut overworld_by_step: [Vec<usize>; 11] = std::array::from_fn(|_| Vec::new());
        for (idx, feat) in overworld.iter().enumerate() {
            if let Ok(s) = usize::try_from(feat.step)
                && s < overworld_by_step.len()
            {
                overworld_by_step[s].push(idx);
            }
        }
        let mut nether = compile_list(&mc, 7, NETHER_STEP7_ORES, &tags, &biome_features);
        nether.extend(compile_list(
            &mc,
            9,
            NETHER_STEP9_SPRINGS,
            &tags,
            &biome_features,
        ));
        Self {
            overworld,
            overworld_by_step,
            nether,
        }
    }

    /// Runs Overworld step 6 `OreFeature` rock blobs & ores over a 3x3 chunk grid centered on `center_pos`.
    pub fn apply_overworld_ores(
        &self,
        seed: i64,
        center_pos: ChunkPos,
        min_y: i32,
        height: i32,
        grid: &mut [Chunk],
    ) {
        apply_ore_list(&self.overworld, seed, center_pos, min_y, height, grid);
    }

    /// Runs Overworld ores/disks/springs of a single generation `step` (6, 7 or 8) for chunk `(cx, cz)`.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_overworld_step_chunk(
        &self,
        step: i32,
        seed: i64,
        center_pos: ChunkPos,
        min_y: i32,
        height: i32,
        grid: &mut [Chunk],
        ocean_floor_wg: &[i32],
        cx: i32,
        cz: i32,
    ) {
        let present = BiomeMask::from_grid(grid);
        let zoom_seed = obfuscate_seed_sha256(seed);
        self.apply_overworld_step_chunk_with_biomes(
            step,
            seed,
            zoom_seed,
            center_pos,
            min_y,
            height,
            grid,
            ocean_floor_wg,
            cx,
            cz,
            &present,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_overworld_step_chunk_with_biomes(
        &self,
        step: i32,
        seed: i64,
        zoom_seed: i64,
        center_pos: ChunkPos,
        min_y: i32,
        height: i32,
        grid: &mut [Chunk],
        ocean_floor_wg: &[i32],
        cx: i32,
        cz: i32,
        present_biomes: &BiomeMask,
    ) {
        let Ok(step_idx) = usize::try_from(step) else {
            return;
        };
        let Some(indices) = self.overworld_by_step.get(step_idx) else {
            return;
        };
        apply_ore_indices_single_chunk(
            &self.overworld,
            indices,
            seed,
            zoom_seed,
            center_pos,
            min_y,
            height,
            grid,
            ocean_floor_wg,
            cx,
            cz,
            present_biomes,
        );
    }

    /// Runs Nether step 7 `OreFeature` / `ScatteredOreFeature` over a 3x3 chunk grid centered on `center_pos`.
    pub fn apply_nether_ores(
        &self,
        seed: i64,
        center_pos: ChunkPos,
        min_y: i32,
        height: i32,
        grid: &mut [Chunk],
    ) {
        apply_ore_list(&self.nether, seed, center_pos, min_y, height, grid);
    }

    /// Runs Nether step 7/9 ores & springs for ONLY the center chunk `pos` inside a 3×3 grid.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_nether_ores_single_chunk(
        &self,
        seed: i64,
        pos: ChunkPos,
        min_y: i32,
        height: i32,
        grid_3x3: &mut [Chunk],
        ocean_floor_wg: &[i32],
    ) {
        if self.nether.is_empty() {
            return;
        }
        let present = BiomeMask::from_grid(grid_3x3);
        let zoom_seed = obfuscate_seed_sha256(seed);
        let (cave_air, void_air) = cave_and_void_air();
        let mut world = ChunkGrid3x3 {
            dim: 3,
            min_cx: pos.x - 1,
            min_cz: pos.z - 1,
            min_y,
            max_y: min_y + height - 1,
            zoom_seed,
            grid: grid_3x3,
            ocean_floor: Cow::Borrowed(ocean_floor_wg),
            cave_air,
            void_air,
        };
        let origin_x = pos.x * 16;
        let origin_z = pos.z * 16;
        let mut rng = WorldgenRandom::new_xoroshiro(0);
        let dec_seed = rng.set_decoration_seed(seed, origin_x, origin_z);
        for feat in &self.nether {
            if !feat.biomes.intersects(&present) {
                continue;
            }
            rng.set_feature_seed(dec_seed, feat.global_index, feat.step);
            eval_placements_dfs(
                &mut world,
                &mut rng,
                feat,
                0,
                (origin_x, min_y, origin_z),
                min_y,
                height,
            );
        }
    }
}

fn normalize_id(s: &str) -> String {
    if s.contains(':') {
        s.to_owned()
    } else {
        format!("minecraft:{s}")
    }
}

fn load_block_tags(tag_dir: &Path) -> HashMap<String, Vec<u32>> {
    let regs = GameRegistries::global();
    let mut map = HashMap::new();
    let Ok(entries) = std::fs::read_dir(tag_dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let mut states = Vec::new();
        if let Some(arr) = val.get("values").and_then(Value::as_array) {
            for item in arr {
                if let Some(name) = item.as_str()
                    && !name.starts_with('#')
                    && let Some(st) = regs.block_state_id(&normalize_id(name))
                {
                    states.push(st);
                }
            }
        }
        map.insert(format!("minecraft:{stem}"), states);
    }
    map
}

fn load_biome_feature_membership(biome_dir: &Path) -> HashMap<(i32, String), HashSet<u32>> {
    let regs = GameRegistries::global();
    let mut map: HashMap<(i32, String), HashSet<u32>> = HashMap::new();
    let Ok(entries) = std::fs::read_dir(biome_dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(biome_id) = regs.biome_id(&format!("minecraft:{stem}")) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if let Some(steps) = val.get("features").and_then(Value::as_array) {
            for (step_idx, step_val) in steps.iter().enumerate() {
                if let Some(arr) = step_val.as_array() {
                    for feat in arr {
                        if let Some(fid) = feat.as_str() {
                            map.entry((step_idx as i32, normalize_id(fid)))
                                .or_default()
                                .insert(biome_id);
                        }
                    }
                }
            }
        }
    }
    map
}

fn parse_anchor(val: &Value) -> HeightAnchor {
    if let Some(y) = val.get("absolute").and_then(Value::as_i64) {
        HeightAnchor::Absolute(y as i32)
    } else if let Some(y) = val.get("above_bottom").and_then(Value::as_i64) {
        HeightAnchor::AboveBottom(y as i32)
    } else if let Some(y) = val.get("below_top").and_then(Value::as_i64) {
        HeightAnchor::BelowTop(y as i32)
    } else {
        HeightAnchor::Absolute(0)
    }
}

fn parse_int_prov(val: &Value) -> IntProv {
    if let Some(n) = val.as_i64() {
        return IntProv::Const(n as i32);
    }
    let min = val
        .get("min_inclusive")
        .and_then(Value::as_i64)
        .unwrap_or(0) as i32;
    let max = val
        .get("max_inclusive")
        .and_then(Value::as_i64)
        .unwrap_or(min as i64) as i32;
    IntProv::Uniform(min, max)
}

fn parse_rule_test(val: &Value, tags: &HashMap<String, Vec<u32>>) -> Option<RuleTest> {
    let regs = GameRegistries::global();
    let ty = normalize_id(val.get("predicate_type")?.as_str()?);
    match ty.as_str() {
        "minecraft:block_match" => {
            let name = normalize_id(val.get("block")?.as_str()?);
            Some(RuleTest::BlockMatch(regs.block_state_id(&name)?))
        }
        "minecraft:tag_match" => {
            let tag = normalize_id(val.get("tag")?.as_str()?);
            Some(RuleTest::TagMatch(
                tags.get(&tag).cloned().unwrap_or_default(),
            ))
        }
        "minecraft:height_match" => Some(RuleTest::HeightMatch {
            min_inclusive: val
                .get("min_inclusive")
                .and_then(Value::as_i64)
                .unwrap_or(-2032) as i32,
            max_inclusive: val
                .get("max_inclusive")
                .and_then(Value::as_i64)
                .unwrap_or(2031) as i32,
        }),
        "minecraft:not" => Some(RuleTest::Not(Box::new(parse_rule_test(
            val.get("rule")?,
            tags,
        )?))),
        "minecraft:any_of" => {
            let rules = val
                .get("rules")?
                .as_array()?
                .iter()
                .filter_map(|r| parse_rule_test(r, tags))
                .collect();
            Some(RuleTest::AnyOf(rules))
        }
        "minecraft:all_of" => {
            let rules = val
                .get("rules")?
                .as_array()?
                .iter()
                .filter_map(|r| parse_rule_test(r, tags))
                .collect();
            Some(RuleTest::AllOf(rules))
        }
        _ => None,
    }
}

fn parse_offset(val: &Value) -> (i32, i32, i32) {
    if let Some(arr) = val.get("offset").and_then(Value::as_array)
        && arr.len() == 3
    {
        return (
            arr[0].as_i64().unwrap_or(0) as i32,
            arr[1].as_i64().unwrap_or(0) as i32,
            arr[2].as_i64().unwrap_or(0) as i32,
        );
    }
    (0, 0, 0)
}

fn parse_block_list(val: Option<&Value>) -> Vec<u32> {
    let regs = GameRegistries::global();
    let mut out = Vec::new();
    match val {
        Some(Value::String(s)) => {
            if let Some(st) = regs.block_state_id(&normalize_id(s)) {
                out.push(st);
            }
        }
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str()
                    && let Some(st) = regs.block_state_id(&normalize_id(s))
                {
                    out.push(st);
                }
            }
        }
        _ => {}
    }
    out
}

fn parse_block_pred(val: &Value) -> Option<BlockPred> {
    let ty = normalize_id(val.get("type")?.as_str()?);
    let offset = parse_offset(val);
    match ty.as_str() {
        "minecraft:matching_blocks" => Some(BlockPred::MatchingBlocks {
            offset,
            blocks: parse_block_list(val.get("blocks")),
        }),
        "minecraft:matching_fluids" => Some(BlockPred::MatchingFluids {
            offset,
            fluids: parse_block_list(val.get("fluids")),
        }),
        "minecraft:solid" => Some(BlockPred::Solid { offset }),
        "minecraft:not" => Some(BlockPred::Not(Box::new(parse_block_pred(
            val.get("predicate")?,
        )?))),
        "minecraft:any_of" => Some(BlockPred::AnyOf(
            val.get("predicates")?
                .as_array()?
                .iter()
                .filter_map(parse_block_pred)
                .collect(),
        )),
        _ => None,
    }
}

fn parse_simple_state(val: &Value) -> Option<u32> {
    let regs = GameRegistries::global();
    let name = val
        .get("id")
        .or_else(|| val.get("Name"))
        .and_then(Value::as_str)
        .or_else(|| val.as_str())?;
    regs.block_state_id(&normalize_id(name))
}

fn parse_disk_state_prov(val: &Value) -> Option<DiskStateProv> {
    let ty = val.get("type").and_then(Value::as_str).map(normalize_id);
    if ty.as_deref() == Some("minecraft:rule_based") {
        let fallback = val.get("fallback").and_then(parse_simple_state)?;
        let mut rules = Vec::new();
        if let Some(arr) = val.get("rules").and_then(Value::as_array) {
            for r in arr {
                if let (Some(pred), Some(st)) = (
                    r.get("if_true").and_then(parse_block_pred),
                    r.get("then").and_then(parse_simple_state),
                ) {
                    rules.push((pred, st));
                }
            }
        }
        Some(DiskStateProv::RuleBased { fallback, rules })
    } else {
        Some(DiskStateProv::Simple(parse_simple_state(val)?))
    }
}

fn compile_list(
    mc_dir: &Path,
    step: i32,
    entries: &[(i32, &str)],
    tags: &HashMap<String, Vec<u32>>,
    biome_features: &HashMap<(i32, String), HashSet<u32>>,
) -> Vec<CompiledOreFeature> {
    let regs = GameRegistries::global();
    let mut out = Vec::new();
    for &(global_index, pf_id) in entries {
        let pf_name = pf_id.strip_prefix("minecraft:").unwrap_or(pf_id);
        let pf_path = mc_dir.join(format!("worldgen/placed_feature/{pf_name}.json"));
        let Ok(pf_text) = std::fs::read_to_string(&pf_path) else {
            continue;
        };
        let Ok(pf_json) = serde_json::from_str::<Value>(&pf_text) else {
            continue;
        };
        let Some(feat_id) = pf_json.get("feature").and_then(Value::as_str) else {
            continue;
        };
        let feat_name = feat_id.strip_prefix("minecraft:").unwrap_or(feat_id);
        let feat_path = mc_dir.join(format!("worldgen/feature/{feat_name}.json"));
        let Ok(feat_text) = std::fs::read_to_string(&feat_path) else {
            continue;
        };
        let Ok(feat_json) = serde_json::from_str::<Value>(&feat_text) else {
            continue;
        };
        let feat_type = feat_json
            .get("type")
            .and_then(Value::as_str)
            .map(normalize_id)
            .unwrap_or_default();
        let kind = match feat_type.as_str() {
            "minecraft:ore" | "minecraft:scattered_ore" => {
                let scattered = feat_type == "minecraft:scattered_ore";
                let size = feat_json.get("size").and_then(Value::as_u64).unwrap_or(0) as usize;
                let discard_chance = feat_json
                    .get("discard_chance_on_air_exposure")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as f32;

                let mut targets = Vec::new();
                if let Some(arr) = feat_json.get("targets").and_then(Value::as_array) {
                    for t in arr {
                        let state_name = t.get("state").and_then(|s| {
                            s.as_str().or_else(|| s.get("Name").and_then(Value::as_str))
                        });
                        let Some(state_id) =
                            state_name.and_then(|n| regs.block_state_id(&normalize_id(n)))
                        else {
                            continue;
                        };
                        let Some(target) = t.get("target").and_then(|r| parse_rule_test(r, tags))
                        else {
                            continue;
                        };
                        targets.push(BlockReplacement {
                            target,
                            state: state_id,
                        });
                    }
                }
                FeatureKind::Ore {
                    scattered,
                    size,
                    discard_chance,
                    targets,
                }
            }
            "minecraft:spring_feature" => {
                let fluid_name = feat_json
                    .pointer("/state/id")
                    .and_then(Value::as_str)
                    .or_else(|| feat_json.pointer("/state/Name").and_then(Value::as_str))
                    .unwrap_or("minecraft:lava");
                let fluid_state = regs.block_state_id(&normalize_id(fluid_name)).unwrap_or(0);
                let requires_block_below = feat_json
                    .get("requires_block_below")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let rock_count = feat_json
                    .get("rock_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(4) as u8;
                let hole_count = feat_json
                    .get("hole_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(1) as u8;
                let mut valid_blocks = Vec::new();
                match feat_json.get("valid_blocks") {
                    Some(Value::String(s)) => {
                        if let Some(st) = regs.block_state_id(&normalize_id(s)) {
                            valid_blocks.push(st);
                        }
                    }
                    Some(Value::Array(arr)) => {
                        for item in arr {
                            if let Some(s) = item.as_str()
                                && let Some(st) = regs.block_state_id(&normalize_id(s))
                            {
                                valid_blocks.push(st);
                            }
                        }
                    }
                    _ => {}
                }
                FeatureKind::Spring {
                    fluid_state,
                    requires_block_below,
                    rock_count,
                    hole_count,
                    valid_blocks,
                }
            }
            "minecraft:disk" => {
                let Some(state_provider) = feat_json
                    .get("state_provider")
                    .and_then(parse_disk_state_prov)
                else {
                    continue;
                };
                let Some(target) = feat_json.get("target").and_then(parse_block_pred) else {
                    continue;
                };
                let radius = feat_json
                    .get("radius")
                    .map(parse_int_prov)
                    .unwrap_or(IntProv::Const(2));
                let half_height = feat_json
                    .get("half_height")
                    .and_then(Value::as_i64)
                    .unwrap_or(1) as i32;
                FeatureKind::Disk {
                    state_provider,
                    target,
                    radius,
                    half_height,
                }
            }
            "minecraft:underwater_magma" => {
                let floor_search_range = feat_json
                    .get("floor_search_range")
                    .and_then(Value::as_i64)
                    .unwrap_or(5) as i32;
                let placement_radius = feat_json
                    .get("placement_radius_around_floor")
                    .and_then(Value::as_i64)
                    .unwrap_or(1) as i32;
                let probability = feat_json
                    .get("placement_probability_per_valid_position")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.5) as f32;
                FeatureKind::UnderwaterMagma {
                    floor_search_range,
                    placement_radius,
                    probability,
                    magma_state: regs.block_state_id("minecraft:magma_block").unwrap_or(0),
                    water_state: regs.block_state_id("minecraft:water").unwrap_or(0),
                }
            }
            _ => continue,
        };

        let mut placements = Vec::new();
        if let Some(arr) = pf_json.get("placement").and_then(Value::as_array) {
            for p in arr {
                let pty = p
                    .get("type")
                    .and_then(Value::as_str)
                    .map(normalize_id)
                    .unwrap_or_default();
                match pty.as_str() {
                    "minecraft:count" => {
                        if let Some(c) = p.get("count") {
                            placements.push(PlacementMod::Count(parse_int_prov(c)));
                        }
                    }
                    "minecraft:rarity_filter" => {
                        let chance = p.get("chance").and_then(Value::as_u64).unwrap_or(1) as u32;
                        placements.push(PlacementMod::RarityFilter(chance.max(1)));
                    }
                    "minecraft:in_square" => placements.push(PlacementMod::InSquare),
                    "minecraft:height_range" => {
                        if let Some(h) = p.get("height") {
                            let hty = h
                                .get("type")
                                .and_then(Value::as_str)
                                .map(normalize_id)
                                .unwrap_or_default();
                            let min = h
                                .get("min_inclusive")
                                .map(parse_anchor)
                                .unwrap_or(HeightAnchor::Absolute(0));
                            let max = h
                                .get("max_inclusive")
                                .map(parse_anchor)
                                .unwrap_or(HeightAnchor::Absolute(0));
                            if hty == "minecraft:trapezoid" {
                                let plateau =
                                    h.get("plateau").and_then(Value::as_i64).unwrap_or(0) as i32;
                                placements.push(PlacementMod::HeightRange(
                                    HeightRange::Trapezoid { min, max, plateau },
                                ));
                            } else if hty == "minecraft:very_biased_to_bottom" {
                                let inner =
                                    h.get("inner").and_then(Value::as_i64).unwrap_or(1) as i32;
                                placements.push(PlacementMod::HeightRange(
                                    HeightRange::VeryBiasedToBottom { min, max, inner },
                                ));
                            } else {
                                placements.push(PlacementMod::HeightRange(HeightRange::Uniform {
                                    min,
                                    max,
                                }));
                            }
                        }
                    }
                    "minecraft:heightmap" => {
                        placements.push(PlacementMod::OceanFloorHeightmap);
                    }
                    "minecraft:surface_relative_threshold_filter" => {
                        let max_inc =
                            p.get("max_inclusive").and_then(Value::as_i64).unwrap_or(0) as i32;
                        placements.push(PlacementMod::SurfaceRelativeThreshold(max_inc));
                    }
                    "minecraft:offset" => {
                        let ox = p.get("x").and_then(Value::as_i64).unwrap_or(0) as i32;
                        let oy = p.get("y").and_then(Value::as_i64).unwrap_or(0) as i32;
                        let oz = p.get("z").and_then(Value::as_i64).unwrap_or(0) as i32;
                        placements.push(PlacementMod::Offset(ox, oy, oz));
                    }
                    "minecraft:block_predicate_filter" => {
                        if let Some(pred) = p.get("predicate").and_then(parse_block_pred) {
                            placements.push(PlacementMod::BlockPredicateFilter(pred));
                        }
                    }
                    "minecraft:biome" => placements.push(PlacementMod::Biome),
                    _ => {}
                }
            }
        }

        let biomes = biome_features
            .get(&(step, normalize_id(pf_id)))
            .cloned()
            .unwrap_or_default();

        out.push(CompiledOreFeature {
            global_index,
            step,
            kind,
            placements,
            biomes: BiomeMask::from_set(&biomes),
        });
    }
    out
}

#[inline]
fn cave_and_void_air() -> (u32, u32) {
    static IDS: OnceLock<(u32, u32)> = OnceLock::new();
    *IDS.get_or_init(|| {
        let regs = GameRegistries::global();
        (
            regs.block_state_id("minecraft:cave_air").unwrap_or(0),
            regs.block_state_id("minecraft:void_air").unwrap_or(0),
        )
    })
}

struct ChunkGrid3x3<'a> {
    dim: i32,
    min_cx: i32,
    min_cz: i32,
    min_y: i32,
    max_y: i32,
    zoom_seed: i64,
    grid: &'a mut [Chunk],
    /// Cached `OCEAN_FLOOR_WG` heightmap (`y + 1` of highest non-air, non-fluid block) for `(dim*16)x(dim*16)`.
    ocean_floor: Cow<'a, [i32]>,
    cave_air: u32,
    void_air: u32,
}

impl<'a> ChunkGrid3x3<'a> {
    fn new(
        seed: i64,
        center_pos: ChunkPos,
        min_y: i32,
        height: i32,
        grid: &'a mut [Chunk],
    ) -> Self {
        let dim = (grid.len() as f64).sqrt().round() as i32;
        let half = dim / 2;
        let min_cx = center_pos.x - half;
        let min_cz = center_pos.z - half;
        let max_y = min_y + height - 1;
        let zoom_seed = obfuscate_seed_sha256(seed);
        let ocean_floor = snapshot_ocean_floor_wg(min_y, height, grid);
        let (cave_air, void_air) = cave_and_void_air();
        Self {
            dim,
            min_cx,
            min_cz,
            min_y,
            max_y,
            zoom_seed,
            grid,
            ocean_floor: Cow::Owned(ocean_floor),
            cave_air,
            void_air,
        }
    }

    #[inline]
    fn in_bounds(&self, wx: i32, wy: i32, wz: i32) -> bool {
        if wy < self.min_y || wy > self.max_y {
            return false;
        }
        let cx = wx.div_euclid(16) - self.min_cx;
        let cz = wz.div_euclid(16) - self.min_cz;
        (0..self.dim).contains(&cx) && (0..self.dim).contains(&cz)
    }

    #[inline]
    fn get_block(&self, wx: i32, wy: i32, wz: i32) -> u32 {
        if wy < self.min_y || wy > self.max_y {
            return 0;
        }
        let cx = wx.div_euclid(16) - self.min_cx;
        let cz = wz.div_euclid(16) - self.min_cz;
        if !(0..self.dim).contains(&cx) || !(0..self.dim).contains(&cz) {
            return 0;
        }
        self.grid[(cz * self.dim + cx) as usize].get_block(
            wx.rem_euclid(16) as usize,
            wy,
            wz.rem_euclid(16) as usize,
        )
    }

    #[inline]
    fn set_block(&mut self, wx: i32, wy: i32, wz: i32, st: u32) {
        if wy < self.min_y || wy > self.max_y {
            return;
        }
        let cx = wx.div_euclid(16) - self.min_cx;
        let cz = wz.div_euclid(16) - self.min_cz;
        if (0..self.dim).contains(&cx) && (0..self.dim).contains(&cz) {
            self.grid[(cz * self.dim + cx) as usize].set_block(
                wx.rem_euclid(16) as usize,
                wy,
                wz.rem_euclid(16) as usize,
                st,
            );
        }
    }

    /// Exact Paper `BiomeManager.getBiome(x, y, z)` Voronoi zoom lookup.
    #[inline]
    fn get_biome(&self, wx: i32, wy: i32, wz: i32) -> u32 {
        let (qx, qy, qz) = biome_manager_quart(self.zoom_seed, wx, wy, wz);
        let cx = ((qx >> 2) - self.min_cx).clamp(0, self.dim - 1);
        let cz = ((qz >> 2) - self.min_cz).clamp(0, self.dim - 1);
        let min_qy = self.min_y >> 2;
        let max_qy = self.max_y >> 2;
        let rel_qy = (qy.clamp(min_qy, max_qy) - min_qy) as usize;
        let sec_idx = rel_qy >> 2;
        self.grid[(cz * self.dim + cx) as usize].sections()[sec_idx].get_biome(
            (qx & 3) as usize,
            rel_qy & 3,
            (qz & 3) as usize,
        )
    }

    #[inline]
    fn ocean_floor_y(&self, wx: i32, wz: i32) -> i32 {
        let side = self.dim * 16;
        let gx = wx - self.min_cx * 16;
        let gz = wz - self.min_cz * 16;
        if (0..side).contains(&gx) && (0..side).contains(&gz) {
            self.ocean_floor[(gz as usize) * (side as usize) + (gx as usize)]
        } else {
            self.min_y
        }
    }

    #[inline]
    fn is_air_state(st: u32, cave_air: u32, void_air: u32) -> bool {
        st == 0 || st == cave_air || st == void_air
    }

    #[inline]
    fn is_adjacent_to_air(&self, wx: i32, wy: i32, wz: i32) -> bool {
        Self::is_air_state(self.get_block(wx, wy - 1, wz), self.cave_air, self.void_air)
            || Self::is_air_state(self.get_block(wx, wy + 1, wz), self.cave_air, self.void_air)
            || Self::is_air_state(self.get_block(wx, wy, wz - 1), self.cave_air, self.void_air)
            || Self::is_air_state(self.get_block(wx, wy, wz + 1), self.cave_air, self.void_air)
            || Self::is_air_state(self.get_block(wx - 1, wy, wz), self.cave_air, self.void_air)
            || Self::is_air_state(self.get_block(wx + 1, wy, wz), self.cave_air, self.void_air)
    }
}

fn can_place_ore(
    world: &ChunkGrid3x3<'_>,
    rng: &mut WorldgenRandom,
    discard_chance: f32,
    target: &BlockReplacement,
    state: u32,
    wx: i32,
    wy: i32,
    wz: i32,
) -> bool {
    if !target.target.test(state, wy) {
        return false;
    }
    let skip_air =
        discard_chance <= 0.0 || (discard_chance < 1.0 && rng.next_f32() >= discard_chance);
    skip_air || !world.is_adjacent_to_air(wx, wy, wz)
}

fn place_feature_at(
    world: &mut ChunkGrid3x3<'_>,
    rng: &mut WorldgenRandom,
    feat: &CompiledOreFeature,
    ox: i32,
    oy: i32,
    oz: i32,
) {
    match &feat.kind {
        FeatureKind::Spring {
            fluid_state,
            requires_block_below,
            rock_count,
            hole_count,
            valid_blocks,
        } => {
            if !world.in_bounds(ox, oy, oz) {
                return;
            }
            if !valid_blocks.contains(&world.get_block(ox, oy + 1, oz)) {
                return;
            }
            if *requires_block_below && !valid_blocks.contains(&world.get_block(ox, oy - 1, oz)) {
                return;
            }
            let cur = world.get_block(ox, oy, oz);
            if cur != 0 && !valid_blocks.contains(&cur) {
                return;
            }
            let neighbors = [
                world.get_block(ox - 1, oy, oz),
                world.get_block(ox + 1, oy, oz),
                world.get_block(ox, oy, oz - 1),
                world.get_block(ox, oy, oz + 1),
                world.get_block(ox, oy - 1, oz),
            ];
            let rocks = neighbors
                .iter()
                .filter(|s| valid_blocks.contains(s))
                .count() as u8;
            let holes = neighbors.iter().filter(|&&s| s == 0).count() as u8;
            if rocks == *rock_count && holes == *hole_count {
                world.set_block(ox, oy, oz, *fluid_state);
            }
        }
        FeatureKind::Ore {
            scattered,
            size,
            discard_chance,
            targets,
        } => {
            place_ore_vein(
                world,
                rng,
                *scattered,
                *size,
                *discard_chance,
                targets,
                ox,
                oy,
                oz,
            );
        }
        FeatureKind::Disk {
            state_provider,
            target,
            radius,
            half_height,
        } => {
            let top = oy + *half_height;
            let bottom = oy - *half_height - 1;
            let r = radius.sample(rng);
            for z in (oz - r)..=(oz + r) {
                for x in (ox - r)..=(ox + r) {
                    let xd = x - ox;
                    let zd = z - oz;
                    if xd * xd + zd * zd <= r * r {
                        for y in ((bottom + 1)..=top).rev() {
                            if world.in_bounds(x, y, z) && target.test(world, x, y, z) {
                                let st = state_provider.sample(world, x, y, z);
                                world.set_block(x, y, z, st);
                            }
                        }
                    }
                }
            }
        }
        FeatureKind::UnderwaterMagma {
            floor_search_range,
            placement_radius,
            probability,
            magma_state,
            water_state,
        } => {
            if !world.in_bounds(ox, oy, oz) || world.get_block(ox, oy, oz) != *water_state {
                return;
            }
            let mut floor_y = None;
            for step in 1..*floor_search_range {
                let yy = oy - step;
                if yy < world.min_y {
                    break;
                }
                if world.get_block(ox, yy, oz) != *water_state {
                    floor_y = Some(yy);
                    break;
                }
            }
            let Some(fy) = floor_y else {
                return;
            };
            let cave_air = world.cave_air;
            let void_air = world.void_air;
            let is_water_or_air =
                |s: u32| s == *water_state || ChunkGrid3x3::is_air_state(s, cave_air, void_air);
            let is_full_solid =
                |s: u32| !is_water_or_air(s) && !GameRegistries::global().is_fluid_state(s);
            let r = *placement_radius;
            for z in (oz - r)..=(oz + r) {
                for y in (fy - r)..=(fy + r) {
                    for x in (ox - r)..=(ox + r) {
                        if rng.next_f32() < *probability
                            && world.in_bounds(x, y, z)
                            && !is_water_or_air(world.get_block(x, y, z))
                            && is_full_solid(world.get_block(x, y - 1, z))
                            && is_full_solid(world.get_block(x + 1, y, z))
                            && is_full_solid(world.get_block(x - 1, y, z))
                            && is_full_solid(world.get_block(x, y, z + 1))
                            && is_full_solid(world.get_block(x, y, z - 1))
                        {
                            world.set_block(x, y, z, *magma_state);
                        }
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn place_ore_vein(
    world: &mut ChunkGrid3x3<'_>,
    rng: &mut WorldgenRandom,
    scattered: bool,
    size: usize,
    discard_chance: f32,
    targets: &[BlockReplacement],
    ox: i32,
    oy: i32,
    oz: i32,
) {
    if scattered {
        let tries = rng.next_u32_bounded((size + 1) as u32) as usize;
        for i in 0..tries {
            let max_d = i.min(7) as f32;
            let dx = ((rng.next_f32() - rng.next_f32()) * max_d).round() as i32;
            let dy = ((rng.next_f32() - rng.next_f32()) * max_d).round() as i32;
            let dz = ((rng.next_f32() - rng.next_f32()) * max_d).round() as i32;
            let tx = ox + dx;
            let ty = oy + dy;
            let tz = oz + dz;
            if !world.in_bounds(tx, ty, tz) {
                continue;
            }
            let st = world.get_block(tx, ty, tz);
            for t in targets {
                if can_place_ore(world, rng, discard_chance, t, st, tx, ty, tz) {
                    world.set_block(tx, ty, tz, t.state);
                    break;
                }
            }
        }
        return;
    }

    if size == 0 {
        return;
    }
    let dir = rng.next_f32() * std::f32::consts::PI;
    let spread_xy = (size as f32) / 8.0;
    let max_radius = (((size as f32) / 16.0 * 2.0 + 1.0) / 2.0).ceil() as i32;
    let sin_d = f64::from(dir).sin() * f64::from(spread_xy);
    let cos_d = f64::from(dir).cos() * f64::from(spread_xy);
    let x0 = f64::from(ox) + sin_d;
    let x1 = f64::from(ox) - sin_d;
    let z0 = f64::from(oz) + cos_d;
    let z1 = f64::from(oz) - cos_d;
    let y0 = f64::from(oy + rng.next_u32_bounded(3) as i32 - 2);
    let y1 = f64::from(oy + rng.next_u32_bounded(3) as i32 - 2);
    let x_start = ox - (spread_xy.ceil() as i32) - max_radius;
    let y_start = oy - 2 - max_radius;
    let z_start = oz - (spread_xy.ceil() as i32) - max_radius;
    let size_xz = 2 * ((spread_xy.ceil() as i32) + max_radius);
    let size_y = 2 * (2 + max_radius);

    let mut below_surface = false;
    'probe: for xp in x_start..=(x_start + size_xz) {
        for zp in z_start..=(z_start + size_xz) {
            if y_start <= world.ocean_floor_y(xp, zp) {
                below_surface = true;
                break 'probe;
            }
        }
    }
    if !below_surface {
        return;
    }

    let mut data = vec![0.0f64; size * 4];
    for i in 0..size {
        let step = (i as f32) / (size as f32);
        let t = f64::from(step);
        let xx = x0 + t * (x1 - x0);
        let yy = y0 + t * (y1 - y0);
        let zz = z0 + t * (z1 - z0);
        let ss = rng.next_f64() * (size as f64) / 16.0;
        let r = ((f64::from(mth_sin(std::f32::consts::PI * step)) + 1.0) * ss + 1.0) / 2.0;
        data[i * 4] = xx;
        data[i * 4 + 1] = yy;
        data[i * 4 + 2] = zz;
        data[i * 4 + 3] = r;
    }

    for i1 in 0..(size - 1) {
        if data[i1 * 4 + 3] <= 0.0 {
            continue;
        }
        for i2 in (i1 + 1)..size {
            if data[i2 * 4 + 3] <= 0.0 {
                continue;
            }
            let dx = data[i1 * 4] - data[i2 * 4];
            let dy = data[i1 * 4 + 1] - data[i2 * 4 + 1];
            let dz = data[i1 * 4 + 2] - data[i2 * 4 + 2];
            let dr = data[i1 * 4 + 3] - data[i2 * 4 + 3];
            if dr * dr > dx * dx + dy * dy + dz * dz {
                if dr > 0.0 {
                    data[i2 * 4 + 3] = -1.0;
                } else {
                    data[i1 * 4 + 3] = -1.0;
                }
            }
        }
    }

    let bitset_len =
        ((size_xz.max(1) as usize) * (size_y.max(1) as usize) * (size_xz.max(1) as usize))
            .div_ceil(64);
    let mut tested = vec![0u64; bitset_len];

    for i in 0..size {
        let r = data[i * 4 + 3];
        if r < 0.0 {
            continue;
        }
        let xx = data[i * 4];
        let yy = data[i * 4 + 1];
        let zz = data[i * 4 + 2];
        let x_min = ((xx - r).floor() as i32).max(x_start);
        let y_min = ((yy - r).floor() as i32).max(y_start);
        let z_min = ((zz - r).floor() as i32).max(z_start);
        let x_max = ((xx + r).floor() as i32).max(x_min);
        let y_max = ((yy + r).floor() as i32).max(y_min);
        let z_max = ((zz + r).floor() as i32).max(z_min);

        for x in x_min..=x_max {
            let xd = (f64::from(x) + 0.5 - xx) / r;
            if xd * xd >= 1.0 {
                continue;
            }
            for y in y_min..=y_max {
                let yd = (f64::from(y) + 0.5 - yy) / r;
                if xd * xd + yd * yd >= 1.0 {
                    continue;
                }
                for z in z_min..=z_max {
                    let zd = (f64::from(z) + 0.5 - zz) / r;
                    if xd * xd + yd * yd + zd * zd >= 1.0 || !world.in_bounds(x, y, z) {
                        continue;
                    }
                    let bx = (x - x_start) as usize;
                    let by = (y - y_start) as usize;
                    let bz = (z - z_start) as usize;
                    let sxz = size_xz as usize;
                    let sy = size_y as usize;
                    let bit_idx = bx + by * sxz + bz * sxz * sy;
                    if bit_idx < tested.len() * 64 {
                        if (tested[bit_idx >> 6] & (1u64 << (bit_idx & 63))) != 0 {
                            continue;
                        }
                        tested[bit_idx >> 6] |= 1u64 << (bit_idx & 63);
                    }
                    let st = world.get_block(x, y, z);
                    for t in targets {
                        if can_place_ore(world, rng, discard_chance, t, st, x, y, z) {
                            world.set_block(x, y, z, t.state);
                            break;
                        }
                    }
                }
            }
        }
    }
}

/// Depth-first placement evaluation matching Java `Stream.flatMap` RNG consumption order bit-for-bit.
fn eval_placements_dfs(
    world: &mut ChunkGrid3x3<'_>,
    rng: &mut WorldgenRandom,
    feat: &CompiledOreFeature,
    pm_idx: usize,
    pos: (i32, i32, i32),
    min_y: i32,
    height: i32,
) {
    if pm_idx >= feat.placements.len() {
        place_feature_at(world, rng, feat, pos.0, pos.1, pos.2);
        return;
    }
    match &feat.placements[pm_idx] {
        PlacementMod::Count(prov) => {
            let n = prov.sample(rng).max(0) as usize;
            for _ in 0..n {
                eval_placements_dfs(world, rng, feat, pm_idx + 1, pos, min_y, height);
            }
        }
        PlacementMod::RarityFilter(chance) => {
            if rng.next_f32() < 1.0_f32 / (*chance as f32) {
                eval_placements_dfs(world, rng, feat, pm_idx + 1, pos, min_y, height);
            }
        }
        PlacementMod::InSquare => {
            let nx = pos.0 + rng.next_u32_bounded(16) as i32;
            let nz = pos.2 + rng.next_u32_bounded(16) as i32;
            eval_placements_dfs(world, rng, feat, pm_idx + 1, (nx, pos.1, nz), min_y, height);
        }
        PlacementMod::HeightRange(hr) => {
            let ny = hr.sample(rng, min_y, height);
            eval_placements_dfs(
                world,
                rng,
                feat,
                pm_idx + 1,
                (pos.0, ny, pos.2),
                min_y,
                height,
            );
        }
        PlacementMod::OceanFloorHeightmap => {
            let ny = world.ocean_floor_y(pos.0, pos.2);
            eval_placements_dfs(
                world,
                rng,
                feat,
                pm_idx + 1,
                (pos.0, ny, pos.2),
                min_y,
                height,
            );
        }
        PlacementMod::SurfaceRelativeThreshold(max_inc) => {
            if pos.1 <= world.ocean_floor_y(pos.0, pos.2) + max_inc {
                eval_placements_dfs(world, rng, feat, pm_idx + 1, pos, min_y, height);
            }
        }
        PlacementMod::Offset(dx, dy, dz) => {
            eval_placements_dfs(
                world,
                rng,
                feat,
                pm_idx + 1,
                (pos.0 + dx, pos.1 + dy, pos.2 + dz),
                min_y,
                height,
            );
        }
        PlacementMod::BlockPredicateFilter(pred) => {
            if pred.test(world, pos.0, pos.1, pos.2) {
                eval_placements_dfs(world, rng, feat, pm_idx + 1, pos, min_y, height);
            }
        }
        PlacementMod::Biome => {
            let b = world.get_biome(pos.0, pos.1, pos.2);
            if feat.biomes.contains(b) {
                eval_placements_dfs(world, rng, feat, pm_idx + 1, pos, min_y, height);
            }
        }
    }
}

/// Snapshots `OCEAN_FLOOR_WG` (`y + 1` of highest non-air, non-fluid block) across a square terrain grid.
pub fn snapshot_ocean_floor_wg(min_y: i32, height: i32, grid: &[Chunk]) -> Vec<i32> {
    let dim = (grid.len() as f64).sqrt().round() as usize;
    let max_y = min_y + height - 1;
    let regs = GameRegistries::global();
    let side = dim * 16;
    let mut ocean_floor = vec![min_y; side * side];
    for cz in 0..dim {
        for cx in 0..dim {
            let c = &grid[cz * dim + cx];
            let sections = c.sections();
            for lz in 0..16usize {
                for lx in 0..16usize {
                    let mut top = min_y;
                    'col: for (sec_idx, sec) in sections.iter().enumerate().rev() {
                        if sec.is_empty() {
                            continue;
                        }
                        let sec_base_y = min_y + (sec_idx as i32) * 16;
                        let top_ly = (max_y - sec_base_y).min(15);
                        if top_ly < 0 {
                            continue;
                        }
                        for ly in (0..=(top_ly as usize)).rev() {
                            let st = sec.get_block(lx, ly, lz);
                            if st != 0 && !regs.is_fluid_state(st) {
                                top = sec_base_y + ly as i32 + 1;
                                break 'col;
                            }
                        }
                    }
                    ocean_floor[(cz * 16 + lz) * side + (cx * 16 + lx)] = top;
                }
            }
        }
    }
    ocean_floor
}

#[allow(clippy::too_many_arguments)]
fn apply_ore_indices_single_chunk(
    all_features: &[CompiledOreFeature],
    indices: &[usize],
    seed: i64,
    zoom_seed: i64,
    center_pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid: &mut [Chunk],
    ocean_floor_wg: &[i32],
    cx: i32,
    cz: i32,
    present_biomes: &BiomeMask,
) {
    if indices.is_empty() {
        return;
    }
    let dim = (grid.len() as f64).sqrt().round() as i32;
    let half = dim / 2;
    let (cave_air, void_air) = cave_and_void_air();
    let mut world = ChunkGrid3x3 {
        dim,
        min_cx: center_pos.x - half,
        min_cz: center_pos.z - half,
        min_y,
        max_y: min_y + height - 1,
        zoom_seed,
        grid,
        ocean_floor: Cow::Borrowed(ocean_floor_wg),
        cave_air,
        void_air,
    };
    let origin_x = cx * 16;
    let origin_z = cz * 16;
    let mut rng = WorldgenRandom::new_xoroshiro(0);
    let dec_seed = rng.set_decoration_seed(seed, origin_x, origin_z);
    for &fi in indices {
        let feat = &all_features[fi];
        if !feat.biomes.intersects(present_biomes) {
            continue;
        }
        rng.set_feature_seed(dec_seed, feat.global_index, feat.step);
        eval_placements_dfs(
            &mut world,
            &mut rng,
            feat,
            0,
            (origin_x, min_y, origin_z),
            min_y,
            height,
        );
    }
}

fn apply_ore_list(
    features: &[CompiledOreFeature],
    seed: i64,
    center_pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid: &mut [Chunk],
) {
    if features.is_empty() {
        return;
    }
    let present_biomes = BiomeMask::from_grid(grid);
    let mut world = ChunkGrid3x3::new(seed, center_pos, min_y, height, grid);
    let min_cx = center_pos.x - 1;
    let min_cz = center_pos.z - 1;

    for dz in 0..3 {
        for dx in 0..3 {
            let cx = min_cx + dx;
            let cz = min_cz + dz;
            let origin_x = cx * 16;
            let origin_z = cz * 16;
            let mut rng = WorldgenRandom::new_xoroshiro(0);
            let dec_seed = rng.set_decoration_seed(seed, origin_x, origin_z);

            for feat in features {
                if !feat.biomes.intersects(&present_biomes) {
                    continue;
                }
                rng.set_feature_seed(dec_seed, feat.global_index, feat.step);
                eval_placements_dfs(
                    &mut world,
                    &mut rng,
                    feat,
                    0,
                    (origin_x, min_y, origin_z),
                    min_y,
                    height,
                );
            }
        }
    }
}
