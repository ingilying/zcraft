//! MC 26.3 data-driven `MaterialRule` & `MaterialCondition` surface builder
//! (`assets/vanilla/26.3/data/minecraft/worldgen/{material_rule,material_condition}/`).
//!
//! Replaces solid stone columns with biome-accurate surface layers (grass, dirt, sand,
//! red sand, terracotta badlands bands, snow, podzol, mud), bedrock gradient at world bottom,
//! deepslate transition at `Y = 0..8`, and giant copper/iron ore veins.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde_json::Value;

use crate::core::GameRegistries;

use super::density::{ChunkDensityContext, DensityArena, DensityDataPack, NodeId};
use super::noise::{NormalNoise, VanillaPositionalRandom, coord_hash};
use super::overworld_decor::BiomeMask;

/// Raw JSON definitions of `worldgen/material_rule/` and `worldgen/material_condition/`.
#[derive(Debug, Clone, Default)]
pub struct MaterialRuleDataPack {
    pub rules: HashMap<String, Value>,
    pub conditions: HashMap<String, Value>,
}

impl MaterialRuleDataPack {
    pub fn load_from_datapack(data_dir: &Path) -> Self {
        let rule_dir = data_dir.join("minecraft/worldgen/material_rule");
        let cond_dir = data_dir.join("minecraft/worldgen/material_condition");
        let (rules, conditions) = rayon::join(
            || load_prefixed_json_map(&rule_dir),
            || load_prefixed_json_map(&cond_dir),
        );
        Self { rules, conditions }
    }
}

fn collect_json_paths(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_json_paths(&path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("json") {
            out.push(path);
        }
    }
}

fn load_prefixed_json_map(root: &Path) -> HashMap<String, Value> {
    if !root.is_dir() {
        return HashMap::new();
    }
    let mut paths = Vec::new();
    collect_json_paths(root, &mut paths);
    paths.sort();
    paths
        .into_par_iter()
        .filter_map(|path| {
            let rel = path.strip_prefix(root).ok()?;
            let text = std::fs::read_to_string(&path).ok()?;
            let val = serde_json::from_str::<Value>(&text).ok()?;
            let id = rel.with_extension("").to_string_lossy().replace('\\', "/");
            Some((format!("minecraft:{id}"), val))
        })
        .collect()
}

/// Compiled surface material rule.
#[derive(Debug, Clone)]
pub enum MaterialRule {
    Sequence(Vec<MaterialRule>),
    Condition {
        cond: MaterialCondition,
        then_run: Box<MaterialRule>,
    },
    Block(u32),
    Bandlands,
    OreVein {
        density: NodeId,
        y_range: Option<(i32, i32)>,
        toggle_bounds_skip: Option<(usize, NodeId, f32, f32)>,
        richness: NodeId,
        filler_gap: NodeId,
        ore_block: u32,
        raw_ore_block: u32,
        filler_block: u32,
        raw_ore_chance: f32,
        random_factory: VanillaPositionalRandom,
    },
}

/// Compiled surface material condition.
#[derive(Debug, Clone)]
pub enum MaterialCondition {
    AbovePreliminarySurface,
    StoneDepth {
        offset: i32,
        add_surface_depth: bool,
        secondary_depth_range: i32,
        ceiling: bool,
    },
    Water {
        offset: i32,
        surface_depth_multiplier: i32,
        add_stone_depth: bool,
    },
    YAbove {
        anchor_y: i32,
        surface_depth_multiplier: i32,
        add_stone_depth: bool,
    },
    VerticalGradient {
        true_at_and_below: i32,
        false_at_and_above: i32,
        random_factory: VanillaPositionalRandom,
    },
    Biome(BiomeMask),
    NoiseThreshold {
        noise_idx: u16,
        min_threshold: f64,
        max_threshold: f64,
        is_3d: bool,
    },
    Steep,
    Hole,
    Not(Box<MaterialCondition>),
}

/// Per-voxel surface evaluation context.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceContext {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub stone_depth_above: i32,
    pub stone_depth_below: i32,
    pub water_height: i32,
    pub surface_depth: i32,
    pub surface_secondary: f64,
    pub preliminary_surface: i32,
    pub steep: bool,
    pub biome_id: u32,
}

/// Compiled surface builder holding the root `MaterialRule`, noises, and terracotta band table.
#[derive(Debug, Clone)]
pub struct CompiledMaterialRules {
    root: MaterialRule,
    noises: Vec<NormalNoise>,
    terracotta_bands: [u32; 64],
}

impl CompiledMaterialRules {
    /// Compiles a named `material_rule` (e.g. `"minecraft:overworld"`) from `mat_pack`.
    pub fn compile(
        seed: i64,
        min_y: i32,
        max_y: i32,
        rule_id: &str,
        mat_pack: &MaterialRuleDataPack,
        df_pack: &DensityDataPack,
        arena: &mut DensityArena,
    ) -> Result<Self, String> {
        let mut noises = Vec::new();
        let mut noise_map = HashMap::new();
        let root_val = mat_pack
            .rules
            .get(&normalize_id(rule_id))
            .ok_or_else(|| format!("unknown material_rule: {rule_id}"))?;
        let root = compile_rule(
            seed,
            min_y,
            max_y,
            root_val,
            mat_pack,
            df_pack,
            arena,
            &mut noises,
            &mut noise_map,
        )?;

        let regs = GameRegistries::global();
        let block = |name: &str| regs.block_state_id(name).unwrap_or(1);
        let terracotta = block("minecraft:terracotta");
        let orange = block("minecraft:orange_terracotta");
        let yellow = block("minecraft:yellow_terracotta");
        let brown = block("minecraft:brown_terracotta");
        let red = block("minecraft:red_terracotta");
        let white = block("minecraft:white_terracotta");
        let light_gray = block("minecraft:light_gray_terracotta");
        let mut bands = [terracotta; 64];
        for (i, slot) in bands.iter_mut().enumerate() {
            let h = coord_hash(seed ^ 0xBAD1_A1D5, i as i32, 0, 0) % 16;
            *slot = match h {
                0..=2 => orange,
                3..=4 => yellow,
                5..=6 => brown,
                7 => red,
                8 => white,
                9 => light_gray,
                _ => terracotta,
            };
        }

        Ok(Self {
            root,
            noises,
            terracotta_bands: bands,
        })
    }

    /// Returns `true` when the root rule unconditionally returns `default_block`
    /// (e.g. `minecraft:end` -> `MaterialRule::Block(end_stone)`), making `buildSurface` a no-op.
    #[inline]
    pub fn is_noop_for_default_block(&self, default_block: u32) -> bool {
        matches!(self.root, MaterialRule::Block(st) if st == default_block)
    }

    /// Evaluates the root rule for a solid voxel; returns `Some(block_state_id)` or `None`.
    pub fn evaluate(
        &self,
        ctx: &SurfaceContext,
        df_ctx: &mut ChunkDensityContext<'_>,
    ) -> Option<u32> {
        let mut biome = Some(ctx.biome_id);
        let mut get_biome = |_: &mut ChunkDensityContext<'_>| ctx.biome_id;
        self.eval_rule(&self.root, ctx, df_ctx, None, &mut biome, &mut get_biome)
    }

    /// Evaluates the root rule while computing `biome_id` lazily via `get_biome` only when a
    /// `MaterialCondition::Biome` is reached AND intersects `possible_biomes` (if provided).
    pub fn evaluate_lazy_biome(
        &self,
        ctx: &SurfaceContext,
        df_ctx: &mut ChunkDensityContext<'_>,
        possible_biomes: Option<&BiomeMask>,
        get_biome: &mut impl FnMut(&mut ChunkDensityContext<'_>) -> u32,
    ) -> Option<u32> {
        let mut cached_biome: Option<u32> = None;
        self.eval_rule(
            &self.root,
            ctx,
            df_ctx,
            possible_biomes,
            &mut cached_biome,
            get_biome,
        )
    }

    fn eval_rule(
        &self,
        rule: &MaterialRule,
        ctx: &SurfaceContext,
        df_ctx: &mut ChunkDensityContext<'_>,
        possible_biomes: Option<&BiomeMask>,
        cached_biome: &mut Option<u32>,
        get_biome: &mut impl FnMut(&mut ChunkDensityContext<'_>) -> u32,
    ) -> Option<u32> {
        match rule {
            MaterialRule::Sequence(rules) => {
                for r in rules {
                    if let Some(state) =
                        self.eval_rule(r, ctx, df_ctx, possible_biomes, cached_biome, get_biome)
                    {
                        return Some(state);
                    }
                }
                None
            }
            MaterialRule::Condition { cond, then_run } => {
                if self.eval_cond(cond, ctx, df_ctx, possible_biomes, cached_biome, get_biome) {
                    self.eval_rule(
                        then_run,
                        ctx,
                        df_ctx,
                        possible_biomes,
                        cached_biome,
                        get_biome,
                    )
                } else {
                    None
                }
            }
            MaterialRule::Block(state) => Some(*state),
            MaterialRule::Bandlands => {
                let idx = ctx.y.rem_euclid(64) as usize;
                Some(self.terracotta_bands[idx])
            }
            MaterialRule::OreVein {
                density,
                y_range,
                toggle_bounds_skip,
                richness,
                filler_gap,
                ore_block,
                raw_ore_block,
                filler_block,
                raw_ore_chance,
                random_factory,
            } => {
                if let Some((min_y, max_y)) = *y_range
                    && (ctx.y < min_y || ctx.y >= max_y)
                {
                    return None;
                }
                if let Some((slot, input, min_inc, max_exc)) = *toggle_bounds_skip
                    && let Some((lo, hi)) =
                        df_ctx.interp_y_band_bounds_4x8x4(slot, input, ctx.x, ctx.y, ctx.z)
                    && lo > min_inc + 1e-4
                    && hi < max_exc - 1e-4
                {
                    return None;
                }
                let d = df_ctx.eval(*density, ctx.x, ctx.y, ctx.z) as f32;
                if d <= 0.0 {
                    return None;
                }
                let mut rng = random_factory.at(ctx.x, ctx.y, ctx.z);
                if rng.next_f32() > d {
                    return None;
                }
                let rich = df_ctx.eval(*richness, ctx.x, ctx.y, ctx.z) as f32;
                if rng.next_f32() < rich
                    && (df_ctx.eval(*filler_gap, ctx.x, ctx.y, ctx.z) as f32) < 0.0
                {
                    if rng.next_f32() < *raw_ore_chance {
                        Some(*raw_ore_block)
                    } else {
                        Some(*ore_block)
                    }
                } else {
                    Some(*filler_block)
                }
            }
        }
    }

    fn eval_cond(
        &self,
        cond: &MaterialCondition,
        ctx: &SurfaceContext,
        df_ctx: &mut ChunkDensityContext<'_>,
        possible_biomes: Option<&BiomeMask>,
        cached_biome: &mut Option<u32>,
        get_biome: &mut impl FnMut(&mut ChunkDensityContext<'_>) -> u32,
    ) -> bool {
        match cond {
            MaterialCondition::AbovePreliminarySurface => {
                ctx.y >= ctx.preliminary_surface + ctx.surface_depth - 8
            }
            MaterialCondition::StoneDepth {
                offset,
                add_surface_depth,
                secondary_depth_range,
                ceiling,
            } => {
                let depth = if *ceiling {
                    ctx.stone_depth_below
                } else {
                    ctx.stone_depth_above
                };
                let mut threshold = 1 + *offset;
                if *add_surface_depth {
                    threshold += ctx.surface_depth;
                }
                if *secondary_depth_range > 0 {
                    let extra = ((ctx.surface_secondary * 0.5 + 0.5).clamp(0.0, 1.0)
                        * f64::from(*secondary_depth_range))
                    .round() as i32;
                    threshold += extra;
                }
                depth <= threshold
            }
            MaterialCondition::Water {
                offset,
                surface_depth_multiplier,
                add_stone_depth,
            } => {
                if ctx.water_height == i32::MIN {
                    return true;
                }
                let stone_term = if *add_stone_depth {
                    ctx.stone_depth_above
                } else {
                    0
                };
                ctx.y + stone_term
                    >= ctx.water_height + *offset + ctx.surface_depth * *surface_depth_multiplier
            }
            MaterialCondition::YAbove {
                anchor_y,
                surface_depth_multiplier,
                add_stone_depth,
            } => {
                let stone_term = if *add_stone_depth {
                    ctx.stone_depth_above
                } else {
                    0
                };
                ctx.y + stone_term >= *anchor_y + ctx.surface_depth * *surface_depth_multiplier
            }
            MaterialCondition::VerticalGradient {
                true_at_and_below,
                false_at_and_above,
                random_factory,
            } => {
                if ctx.y <= *true_at_and_below {
                    return true;
                }
                if ctx.y >= *false_at_and_above {
                    return false;
                }
                let span = (*false_at_and_above - *true_at_and_below) as f64;
                let prob = f64::from(*false_at_and_above - ctx.y) / span;
                let roll = f64::from(random_factory.at(ctx.x, ctx.y, ctx.z).next_f32());
                roll < prob
            }
            MaterialCondition::Biome(mask) => {
                if let Some(possible) = possible_biomes
                    && !mask.intersects(possible)
                {
                    return false;
                }
                let b = *cached_biome.get_or_insert_with(|| get_biome(df_ctx));
                mask.contains(b)
            }
            MaterialCondition::NoiseThreshold {
                noise_idx,
                min_threshold,
                max_threshold,
                is_3d,
            } => {
                let y = if *is_3d { f64::from(ctx.y) } else { 0.0 };
                let val =
                    self.noises[*noise_idx as usize].sample(f64::from(ctx.x), y, f64::from(ctx.z));
                val >= *min_threshold && val <= *max_threshold
            }
            MaterialCondition::Steep => ctx.steep,
            MaterialCondition::Hole => ctx.surface_depth <= 0,
            MaterialCondition::Not(inner) => {
                !self.eval_cond(inner, ctx, df_ctx, possible_biomes, cached_biome, get_biome)
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_rule(
    seed: i64,
    min_y: i32,
    max_y: i32,
    val: &Value,
    mat_pack: &MaterialRuleDataPack,
    df_pack: &DensityDataPack,
    arena: &mut DensityArena,
    noises: &mut Vec<NormalNoise>,
    noise_map: &mut HashMap<String, u16>,
) -> Result<MaterialRule, String> {
    if let Some(id) = val.as_str() {
        let key = normalize_id(id);
        let target = mat_pack
            .rules
            .get(&key)
            .ok_or_else(|| format!("unknown material_rule ref: {key}"))?;
        return compile_rule(
            seed, min_y, max_y, target, mat_pack, df_pack, arena, noises, noise_map,
        );
    }
    let obj = val
        .as_object()
        .ok_or_else(|| format!("invalid material_rule JSON: {val}"))?;
    let ty = normalize_id(
        obj.get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing type in material_rule".to_owned())?,
    );
    match ty.as_str() {
        "minecraft:sequence" => {
            let mut list = Vec::new();
            if let Some(arr) = obj.get("sequence").and_then(Value::as_array) {
                for item in arr {
                    list.push(compile_rule(
                        seed, min_y, max_y, item, mat_pack, df_pack, arena, noises, noise_map,
                    )?);
                }
            }
            Ok(MaterialRule::Sequence(list))
        }
        "minecraft:condition" => {
            let if_true = obj
                .get("if_true")
                .ok_or_else(|| "missing if_true in material_rule".to_owned())?;
            let then_run = obj
                .get("then_run")
                .ok_or_else(|| "missing then_run in material_rule".to_owned())?;
            let cond = compile_cond(
                seed,
                min_y,
                max_y,
                if_true,
                mat_pack,
                df_pack,
                arena.use_legacy_random,
                noises,
                noise_map,
            )?;
            let run = compile_rule(
                seed, min_y, max_y, then_run, mat_pack, df_pack, arena, noises, noise_map,
            )?;
            Ok(MaterialRule::Condition {
                cond,
                then_run: Box::new(run),
            })
        }
        "minecraft:block" => {
            let state = parse_block_state_value(
                obj.get("result_state")
                    .ok_or_else(|| "missing result_state in block rule".to_owned())?,
            );
            Ok(MaterialRule::Block(state))
        }
        "minecraft:bandlands" => Ok(MaterialRule::Bandlands),
        "minecraft:ore_vein" => {
            let density = arena.compile_inline(
                seed,
                df_pack,
                obj.get("density")
                    .ok_or_else(|| "missing density in ore_vein".to_owned())?,
            )?;
            let richness = arena.compile_inline(
                seed,
                df_pack,
                obj.get("richness")
                    .ok_or_else(|| "missing richness in ore_vein".to_owned())?,
            )?;
            let filler_gap = arena.compile_inline(
                seed,
                df_pack,
                obj.get("filler_gap")
                    .ok_or_else(|| "missing filler_gap in ore_vein".to_owned())?,
            )?;
            let ore_block = obj
                .get("ore_block")
                .map(parse_block_state_value)
                .unwrap_or(1);
            let raw_ore_block = obj
                .get("raw_ore_block")
                .map(parse_block_state_value)
                .unwrap_or(ore_block);
            let filler_block = obj
                .get("filler_block")
                .map(parse_block_state_value)
                .unwrap_or(1);
            let raw_ore_chance = obj
                .get("raw_ore_chance")
                .and_then(Value::as_f64)
                .unwrap_or(0.02) as f32;
            let random_factory =
                VanillaPositionalRandom::from_world_seed(seed, arena.use_legacy_random)
                    .from_hash_of("minecraft:ore")
                    .fork_positional();
            let y_range = arena.extract_y_positive_range(density);
            let toggle_bounds_skip = arena.extract_ore_vein_toggle_interp(density);
            Ok(MaterialRule::OreVein {
                density,
                y_range,
                toggle_bounds_skip,
                richness,
                filler_gap,
                ore_block,
                raw_ore_block,
                filler_block,
                raw_ore_chance,
                random_factory,
            })
        }
        other => Err(format!("unsupported material_rule type: {other}")),
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_cond(
    seed: i64,
    min_y: i32,
    max_y: i32,
    val: &Value,
    mat_pack: &MaterialRuleDataPack,
    df_pack: &DensityDataPack,
    use_legacy_random: bool,
    noises: &mut Vec<NormalNoise>,
    noise_map: &mut HashMap<String, u16>,
) -> Result<MaterialCondition, String> {
    if let Some(id) = val.as_str() {
        let key = normalize_id(id);
        let target = mat_pack
            .conditions
            .get(&key)
            .ok_or_else(|| format!("unknown material_condition ref: {key}"))?;
        return compile_cond(
            seed,
            min_y,
            max_y,
            target,
            mat_pack,
            df_pack,
            use_legacy_random,
            noises,
            noise_map,
        );
    }
    let obj = val
        .as_object()
        .ok_or_else(|| format!("invalid material_condition JSON: {val}"))?;
    let ty = normalize_id(
        obj.get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing type in material_condition".to_owned())?,
    );
    match ty.as_str() {
        "minecraft:above_preliminary_surface" => Ok(MaterialCondition::AbovePreliminarySurface),
        "minecraft:stone_depth" => Ok(MaterialCondition::StoneDepth {
            offset: obj.get("offset").and_then(Value::as_i64).unwrap_or(0) as i32,
            add_surface_depth: obj
                .get("add_surface_depth")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            secondary_depth_range: obj
                .get("secondary_depth_range")
                .and_then(Value::as_i64)
                .unwrap_or(0) as i32,
            ceiling: obj
                .get("surface_type")
                .and_then(Value::as_str)
                .is_some_and(|s| s == "ceiling"),
        }),
        "minecraft:water" => Ok(MaterialCondition::Water {
            offset: obj.get("offset").and_then(Value::as_i64).unwrap_or(0) as i32,
            surface_depth_multiplier: obj
                .get("surface_depth_multiplier")
                .and_then(Value::as_i64)
                .unwrap_or(0) as i32,
            add_stone_depth: obj
                .get("add_stone_depth")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }),
        "minecraft:y_above" => Ok(MaterialCondition::YAbove {
            anchor_y: obj
                .get("anchor")
                .map(|a| resolve_anchor(a, min_y, max_y))
                .unwrap_or(0),
            surface_depth_multiplier: obj
                .get("surface_depth_multiplier")
                .and_then(Value::as_i64)
                .unwrap_or(0) as i32,
            add_stone_depth: obj
                .get("add_stone_depth")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }),
        "minecraft:vertical_gradient" => {
            let true_at_and_below = obj
                .get("true_at_and_below")
                .map(|a| resolve_anchor(a, min_y, max_y))
                .unwrap_or(min_y);
            let false_at_and_above = obj
                .get("false_at_and_above")
                .map(|a| resolve_anchor(a, min_y, max_y))
                .unwrap_or(min_y + 5);
            let name = normalize_id(
                obj.get("random_name")
                    .and_then(Value::as_str)
                    .unwrap_or("gradient"),
            );
            let root_rng = VanillaPositionalRandom::from_world_seed(seed, use_legacy_random);
            let random_factory = root_rng.from_hash_of(&name).fork_positional();
            Ok(MaterialCondition::VerticalGradient {
                true_at_and_below,
                false_at_and_above,
                random_factory,
            })
        }
        "minecraft:biome" => {
            let regs = GameRegistries::global();
            let mut mask = BiomeMask::default();
            match obj.get("biome_is") {
                Some(Value::Array(arr)) => {
                    for id in arr
                        .iter()
                        .filter_map(Value::as_str)
                        .filter_map(|s| regs.biome_id(&normalize_id(s)))
                    {
                        mask.insert(id);
                    }
                }
                Some(Value::String(s)) => {
                    if let Some(id) = regs.biome_id(&normalize_id(s)) {
                        mask.insert(id);
                    }
                }
                _ => {}
            }
            Ok(MaterialCondition::Biome(mask))
        }
        "minecraft:noise_threshold" => {
            let noise_name = normalize_id(
                obj.get("noise")
                    .and_then(Value::as_str)
                    .unwrap_or("minecraft:surface"),
            );
            let noise_idx = if let Some(&idx) = noise_map.get(&noise_name) {
                idx
            } else {
                let def = df_pack.noises.get(&noise_name);
                let root_rng = VanillaPositionalRandom::from_world_seed(seed, use_legacy_random);
                let n = NormalNoise::from_vanilla_random(
                    root_rng.from_hash_of(&noise_name),
                    def.map_or(-6, |d| d.base_octave),
                    def.map_or(1.0, |d| d.base_amplitude),
                    def.map_or(1, |d| d.octave_count),
                    def.map_or(&[], |d| d.amplitude_modifiers.as_slice()),
                );
                let idx = noises.len() as u16;
                noises.push(n);
                noise_map.insert(noise_name, idx);
                idx
            };
            Ok(MaterialCondition::NoiseThreshold {
                noise_idx,
                min_threshold: obj
                    .get("min_threshold")
                    .and_then(Value::as_f64)
                    .unwrap_or(-1.0),
                max_threshold: obj
                    .get("max_threshold")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0),
                is_3d: obj.get("is_3d").and_then(Value::as_bool).unwrap_or(false),
            })
        }
        "minecraft:steep" => Ok(MaterialCondition::Steep),
        "minecraft:hole" => Ok(MaterialCondition::Hole),
        "minecraft:not" => {
            let inner = compile_cond(
                seed,
                min_y,
                max_y,
                obj.get("invert")
                    .ok_or_else(|| "missing invert in not condition".to_owned())?,
                mat_pack,
                df_pack,
                use_legacy_random,
                noises,
                noise_map,
            )?;
            Ok(MaterialCondition::Not(Box::new(inner)))
        }
        other => Err(format!("unsupported material_condition type: {other}")),
    }
}

fn resolve_anchor(val: &Value, min_y: i32, max_y: i32) -> i32 {
    if let Some(n) = val.as_i64() {
        return n as i32;
    }
    if let Some(obj) = val.as_object() {
        if let Some(a) = obj.get("absolute").and_then(Value::as_i64) {
            return a as i32;
        }
        if let Some(a) = obj.get("above_bottom").and_then(Value::as_i64) {
            return min_y + a as i32;
        }
        if let Some(a) = obj.get("below_top").and_then(Value::as_i64) {
            return max_y - 1 - a as i32;
        }
    }
    min_y
}

fn parse_block_state_value(val: &Value) -> u32 {
    let regs = GameRegistries::global();
    if let Some(name) = val.as_str() {
        return regs.block_state_id(&normalize_id(name)).unwrap_or(1);
    }
    if let Some(obj) = val.as_object()
        && let Some(name) = obj
            .get("Name")
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
    {
        return regs.block_state_id(&normalize_id(name)).unwrap_or(1);
    }
    1
}

fn normalize_id(s: &str) -> String {
    if s.contains(':') {
        s.to_owned()
    } else {
        format!("minecraft:{s}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_vanilla_26_3_overworld_material_rules() {
        let data_dir = Path::new("assets/vanilla/26.3/data");
        if !data_dir.exists() {
            return;
        }
        let df_pack = DensityDataPack::load_from_datapack(data_dir);
        let mut arena = DensityArena::compile(42, &df_pack).unwrap();
        let mat_pack = MaterialRuleDataPack::load_from_datapack(data_dir);
        let compiled = CompiledMaterialRules::compile(
            42,
            -64,
            320,
            "minecraft:overworld",
            &mat_pack,
            &df_pack,
            &mut arena,
        )
        .expect("compile overworld material_rule");

        let regs = GameRegistries::global();
        let plains = regs.biome_id("minecraft:plains").unwrap();
        let mut df_ctx = ChunkDensityContext::new(&arena, 0, -64, 384, 0);

        // Bedrock at y = -64
        let bedrock_ctx = SurfaceContext {
            x: 8,
            y: -64,
            z: 8,
            stone_depth_above: 100,
            stone_depth_below: 1,
            water_height: i32::MIN,
            surface_depth: 3,
            surface_secondary: 0.0,
            preliminary_surface: 64,
            steep: false,
            biome_id: plains,
        };
        assert_eq!(
            compiled.evaluate(&bedrock_ctx, &mut df_ctx),
            regs.block_state_id("minecraft:bedrock")
        );

        // Grass block at surface in plains above sea level
        let surface_ctx = SurfaceContext {
            x: 8,
            y: 70,
            z: 8,
            stone_depth_above: 1,
            stone_depth_below: 50,
            water_height: i32::MIN,
            surface_depth: 3,
            surface_secondary: 0.0,
            preliminary_surface: 64,
            steep: false,
            biome_id: plains,
        };
        assert_eq!(
            compiled.evaluate(&surface_ctx, &mut df_ctx),
            regs.block_state_id("minecraft:grass_block")
        );

        // Single-string `"biome_is": "minecraft:desert"` must resolve to sand (not grass)
        let desert = regs.biome_id("minecraft:desert").unwrap();
        let desert_ctx = SurfaceContext {
            biome_id: desert,
            ..surface_ctx
        };
        assert_eq!(
            compiled.evaluate(&desert_ctx, &mut df_ctx),
            regs.block_state_id("minecraft:sand")
        );

        // Underwater seabed (water at y = 56 => water_height = 57) must NOT place grass_block
        let seabed_ctx = SurfaceContext {
            x: 8,
            y: 55,
            z: 8,
            stone_depth_above: 1,
            stone_depth_below: 40,
            water_height: 57,
            surface_depth: 3,
            surface_secondary: 0.0,
            preliminary_surface: 50,
            steep: false,
            biome_id: plains,
        };
        assert_ne!(
            compiled.evaluate(&seabed_ctx, &mut df_ctx),
            regs.block_state_id("minecraft:grass_block")
        );
    }
}
