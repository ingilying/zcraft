#![allow(clippy::too_many_arguments, clippy::needless_range_loop)]
//! Data-driven Paper 26.3 Overworld decoration features for steps 1, 2, 3, 4, 7, 8, 10
//! (`net.minecraft.world.level.levelgen.feature.*`), evaluated over a 3x3 chunk region inside
//! the 5x5 terrain grid after terrain generation.

mod extra;
mod portal;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use serde_json::Value;

use crate::core::{BlockStateTable, ChunkPos, GameRegistries, Identifier, TagRegistry};

use super::chunk::Chunk;
use super::noise::{WorldgenRandom, biome_manager_quart, obfuscate_seed_sha256};
use super::overworld_tree::{parse_fallen_tree, parse_huge_mushroom, parse_tree};

// ---------------------------------------------------------------------------
// Block state helpers
// ---------------------------------------------------------------------------

pub(super) fn st(name: &str) -> u32 {
    GameRegistries::global().block_state_id(name).unwrap_or(0)
}

/// Compact biome membership set covering vanilla biome IDs (`0..128`) inline with zero heap
/// allocation, falling back to a small overflow list for custom IDs `>= 128`.
#[derive(Clone, Debug, Default)]
pub struct BiomeMask {
    bits: [u64; 2],
    overflow: Vec<u32>,
}

impl BiomeMask {
    pub fn empty_ref() -> &'static Self {
        static EMPTY: OnceLock<BiomeMask> = OnceLock::new();
        EMPTY.get_or_init(BiomeMask::default)
    }

    #[inline]
    pub fn insert(&mut self, biome_id: u32) {
        if biome_id < 64 {
            self.bits[0] |= 1u64 << biome_id;
        } else if biome_id < 128 {
            self.bits[1] |= 1u64 << (biome_id - 64);
        } else if !self.overflow.contains(&biome_id) {
            self.overflow.push(biome_id);
        }
    }

    #[inline]
    pub fn contains(&self, biome_id: u32) -> bool {
        if biome_id < 64 {
            (self.bits[0] & (1u64 << biome_id)) != 0
        } else if biome_id < 128 {
            (self.bits[1] & (1u64 << (biome_id - 64))) != 0
        } else {
            self.overflow.contains(&biome_id)
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bits[0] == 0 && self.bits[1] == 0 && self.overflow.is_empty()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.bits[0].count_ones() as usize
            + self.bits[1].count_ones() as usize
            + self.overflow.len()
    }

    #[inline]
    pub fn intersects(&self, other: &Self) -> bool {
        ((self.bits[0] & other.bits[0]) | (self.bits[1] & other.bits[1])) != 0
            || (!self.overflow.is_empty()
                && !other.overflow.is_empty()
                && self.overflow.iter().any(|b| other.overflow.contains(b)))
    }

    #[inline]
    pub fn union_with(&mut self, other: &Self) {
        self.bits[0] |= other.bits[0];
        self.bits[1] |= other.bits[1];
        for &b in &other.overflow {
            if !self.overflow.contains(&b) {
                self.overflow.push(b);
            }
        }
    }

    pub fn from_set(set: &HashSet<u32>) -> Self {
        let mut mask = Self::default();
        for &b in set {
            mask.insert(b);
        }
        mask
    }

    pub fn from_grid(grid: &[Chunk]) -> Self {
        let mut mask = Self::default();
        for c in grid {
            for sec in c.sections() {
                let biomes = sec.biomes();
                if let Some(single) = biomes.single_value() {
                    mask.insert(single);
                } else {
                    for i in 0..64 {
                        mask.insert(biomes.get(i));
                    }
                }
            }
        }
        mask
    }
}

#[inline]
fn tree_trace_state() -> (bool, i32) {
    static TRACE: OnceLock<(bool, i32)> = OnceLock::new();
    *TRACE.get_or_init(|| match std::env::var("ZCRAFT_TREE_TRACE") {
        Ok(v) => (true, v.parse::<i32>().unwrap_or(-1)),
        Err(_) => (false, -1),
    })
}

#[inline]
fn drip_trace_enabled() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("ZCRAFT_DRIP_TRACE").is_some())
}

#[inline]
fn air_state_ids() -> [u32; 3] {
    static IDS: OnceLock<[u32; 3]> = OnceLock::new();
    *IDS.get_or_init(|| {
        let regs = GameRegistries::global();
        [
            regs.block_state_id("minecraft:air").unwrap_or(0),
            regs.block_state_id("minecraft:cave_air").unwrap_or(0),
            regs.block_state_id("minecraft:void_air").unwrap_or(0),
        ]
    })
}

#[inline]
fn water_state_range() -> (u32, u32) {
    static RANGE: OnceLock<(u32, u32)> = OnceLock::new();
    *RANGE.get_or_init(|| {
        GameRegistries::global()
            .block_state_range("minecraft:water")
            .map(|(first, count, _)| (first, first + count))
            .unwrap_or((u32::MAX, u32::MAX))
    })
}

#[inline]
fn lava_state_range() -> (u32, u32) {
    static RANGE: OnceLock<(u32, u32)> = OnceLock::new();
    *RANGE.get_or_init(|| {
        GameRegistries::global()
            .block_state_range("minecraft:lava")
            .map(|(first, count, _)| (first, first + count))
            .unwrap_or((u32::MAX, u32::MAX))
    })
}

fn st_props(name: &str, props: &[(&str, &str)]) -> u32 {
    let owned: Vec<(String, String)> = props
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    BlockStateTable::global()
        .state_id(name, &owned)
        .unwrap_or_else(|| st(name))
}

pub(super) fn biome_id(name: &str) -> u32 {
    let regs = GameRegistries::global();
    Identifier::parse(name)
        .ok()
        .and_then(|id| regs.biomes.id_of(&id))
        .unwrap_or(0)
}

pub(super) fn normalize_id(s: &str) -> String {
    if s.contains(':') {
        s.to_owned()
    } else {
        format!("minecraft:{s}")
    }
}

/// All block-state ids whose block belongs to `tag` (recursively resolved via `TagRegistry`).
pub(super) fn tag_states(tag: &str) -> Vec<u32> {
    let regs = GameRegistries::global();
    let tags = TagRegistry::global();
    let Some(members) = tags.block_tags_map().get(tag) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for name in members {
        if let Some((first, count, _)) = regs.block_state_range(name) {
            for id in first..first + count {
                out.push(id);
            }
        }
    }
    out
}

pub(super) fn parse_state_list(val: &Value) -> Vec<u32> {
    let regs = GameRegistries::global();
    match val {
        Value::String(s) => {
            let s = normalize_id(s);
            if let Some((first, count, _)) = regs.block_state_range(&s) {
                (first..first + count).collect()
            } else if let Some(id) = regs.block_state_id(&s) {
                vec![id]
            } else {
                Vec::new()
            }
        }
        Value::Array(arr) => {
            let mut out = Vec::new();
            for item in arr {
                out.extend(parse_state_list(item));
            }
            out
        }
        _ => Vec::new(),
    }
}

pub(super) fn parse_tag_or_blocks(val: &Value) -> Vec<u32> {
    if let Some(s) = val.as_str() {
        if let Some(tag) = s.strip_prefix('#') {
            return tag_states(&normalize_id(tag));
        }
        return parse_state_list(val);
    }
    parse_state_list(val)
}

// ---------------------------------------------------------------------------
// Mth helpers
// ---------------------------------------------------------------------------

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
pub(super) fn mth_sin(v: f32) -> f32 {
    sin_table()[((v * 10430.378_f32) as i32 as usize) & 65535]
}

#[inline]
pub(super) fn mth_cos(v: f32) -> f32 {
    sin_table()[((v * 10430.378_f32 + 16384.0_f32) as i32 as usize) & 65535]
}

#[inline]
fn java_pow(base: f64, exp: f64) -> f64 {
    base.powf(exp)
}

#[inline]
pub(super) fn random_between_inclusive(rng: &mut WorldgenRandom, min: i32, max: i32) -> i32 {
    if max < min {
        return min;
    }
    min + rng.next_u32_bounded((max - min + 1).max(1) as u32) as i32
}

#[inline]
fn mth_clamped_map_f64(value: f64, from_min: f64, from_max: f64, to_min: f64, to_max: f64) -> f64 {
    let t = ((value - from_min) / (from_max - from_min)).clamp(0.0, 1.0);
    if t < 0.0 {
        to_min
    } else if t > 1.0 {
        to_max
    } else {
        to_min + t * (to_max - to_min)
    }
}

#[inline]
fn mth_clamped_map_f32(value: f32, from_min: f32, from_max: f32, to_min: f32, to_max: f32) -> f32 {
    let t = ((value - from_min) / (from_max - from_min)).clamp(0.0, 1.0);
    if t < 0.0 {
        to_min
    } else if t > 1.0 {
        to_max
    } else {
        to_min + t * (to_max - to_min)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum FloatProv {
    Const(f32),
    Uniform {
        min: f32,
        max_exclusive: f32,
    },
    ClampedNormal {
        mean: f32,
        deviation: f32,
        min: f32,
        max: f32,
    },
}

impl FloatProv {
    fn parse(v: &Value) -> Option<Self> {
        if let Some(f) = v.as_f64() {
            return Some(FloatProv::Const(f as f32));
        }
        let ty = v.get("type")?.as_str()?;
        match normalize_id(ty).as_str() {
            "minecraft:constant" => Some(FloatProv::Const(
                v.get("value").and_then(Value::as_f64).unwrap_or(0.0) as f32,
            )),
            "minecraft:uniform" => Some(FloatProv::Uniform {
                min: v
                    .get("min_inclusive")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as f32,
                max_exclusive: v
                    .get("max_exclusive")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0) as f32,
            }),
            "minecraft:clamped_normal" => Some(FloatProv::ClampedNormal {
                mean: v.get("mean").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                deviation: v.get("deviation").and_then(Value::as_f64).unwrap_or(1.0) as f32,
                min: v
                    .get("min")
                    .or_else(|| v.get("min_inclusive"))
                    .and_then(Value::as_f64)
                    .unwrap_or(f32::MIN as f64) as f32,
                max: v
                    .get("max")
                    .or_else(|| v.get("max_inclusive"))
                    .and_then(Value::as_f64)
                    .unwrap_or(f32::MAX as f64) as f32,
            }),
            _ => None,
        }
    }

    pub(super) fn sample(&self, rng: &mut WorldgenRandom) -> f32 {
        match *self {
            FloatProv::Const(v) => v,
            FloatProv::Uniform { min, max_exclusive } => {
                rng.next_f32() * (max_exclusive - min) + min
            }
            FloatProv::ClampedNormal {
                mean,
                deviation,
                min,
                max,
            } => {
                let n = mean + (rng.next_gaussian() as f32) * deviation;
                n.clamp(min, max)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum IntProv {
    Const(i32),
    Uniform {
        min: i32,
        max: i32,
    },
    Trapezoid {
        min: i32,
        max: i32,
        plateau: i32,
    },
    Clamped {
        source: Box<IntProv>,
        min: i32,
        max: i32,
    },
    ClampedNormal {
        mean: f32,
        deviation: f32,
        min: i32,
        max: i32,
    },
    VeryBiasedToBottom {
        min: i32,
        max: i32,
    },
    BiasedToBottom {
        min: i32,
        max: i32,
    },
    WeightedList(Vec<(IntProv, i32)>),
}

impl IntProv {
    pub(super) fn parse(v: &Value) -> Option<Self> {
        if let Some(n) = v.as_i64() {
            return Some(IntProv::Const(n as i32));
        }
        if let Some(f) = v.as_f64() {
            return Some(IntProv::Const(f as i32));
        }
        let ty = normalize_id(v.get("type")?.as_str()?);
        match ty.as_str() {
            "minecraft:constant" => Some(IntProv::Const(
                v.get("value").and_then(Value::as_i64).unwrap_or(0) as i32,
            )),
            "minecraft:uniform" => Some(IntProv::Uniform {
                min: v.get("min_inclusive").and_then(Value::as_i64).unwrap_or(0) as i32,
                max: v.get("max_inclusive").and_then(Value::as_i64).unwrap_or(0) as i32,
            }),
            "minecraft:trapezoid" => Some(IntProv::Trapezoid {
                min: v.get("min").and_then(Value::as_i64).unwrap_or(0) as i32,
                max: v.get("max").and_then(Value::as_i64).unwrap_or(0) as i32,
                plateau: v.get("plateau").and_then(Value::as_i64).unwrap_or(0) as i32,
            }),
            "minecraft:clamped" => Some(IntProv::Clamped {
                source: Box::new(Self::parse(v.get("source")?)?),
                min: v
                    .get("min_inclusive")
                    .and_then(Value::as_i64)
                    .unwrap_or(i32::MIN as i64) as i32,
                max: v
                    .get("max_inclusive")
                    .and_then(Value::as_i64)
                    .unwrap_or(i32::MAX as i64) as i32,
            }),
            "minecraft:clamped_normal" => Some(IntProv::ClampedNormal {
                mean: v.get("mean").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                deviation: v.get("deviation").and_then(Value::as_f64).unwrap_or(1.0) as f32,
                min: v
                    .get("min_inclusive")
                    .and_then(Value::as_i64)
                    .unwrap_or(i32::MIN as i64) as i32,
                max: v
                    .get("max_inclusive")
                    .and_then(Value::as_i64)
                    .unwrap_or(i32::MAX as i64) as i32,
            }),
            "minecraft:very_biased_to_bottom" => Some(IntProv::VeryBiasedToBottom {
                min: v.get("min_inclusive").and_then(Value::as_i64).unwrap_or(0) as i32,
                max: v.get("max_inclusive").and_then(Value::as_i64).unwrap_or(0) as i32,
            }),
            "minecraft:biased_to_bottom" => Some(IntProv::BiasedToBottom {
                min: v.get("min_inclusive").and_then(Value::as_i64).unwrap_or(0) as i32,
                max: v.get("max_inclusive").and_then(Value::as_i64).unwrap_or(0) as i32,
            }),
            "minecraft:weighted_list" => {
                let dist = v
                    .get("distribution")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|e| {
                                let w = e.get("weight").and_then(Value::as_i64).unwrap_or(1) as i32;
                                let data = e.get("data")?;
                                Some((IntProv::parse(data)?, w))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Some(IntProv::WeightedList(dist))
            }
            _ => None,
        }
    }

    pub(super) fn sample(&self, rng: &mut WorldgenRandom) -> i32 {
        match self {
            IntProv::Const(v) => *v,
            IntProv::Uniform { min, max } => random_between_inclusive(rng, *min, *max),
            IntProv::Trapezoid { min, max, plateau } => {
                if *plateau == 0 && *max == -*min {
                    return rng.next_u32_bounded((*max + 1) as u32) as i32
                        - rng.next_u32_bounded((*max + 1) as u32) as i32;
                }
                let range = max - min;
                if *plateau == range {
                    return random_between_inclusive(rng, *min, *max);
                }
                let plateau_start = (range - plateau) / 2;
                let plateau_end = range - plateau_start;
                min + random_between_inclusive(rng, 0, plateau_end)
                    + random_between_inclusive(rng, 0, plateau_start)
            }
            IntProv::Clamped { source, min, max } => source.sample(rng).clamp(*min, *max),
            IntProv::ClampedNormal {
                mean,
                deviation,
                min,
                max,
            } => {
                let n = *mean + (rng.next_gaussian() as f32) * *deviation;
                (n as i32).clamp(*min, *max)
            }
            IntProv::VeryBiasedToBottom { min, max } => {
                let n = rng.next_u32_bounded((max - min + 1).max(1) as u32) as i32;
                let n = rng.next_u32_bounded((n + 1) as u32) as i32;
                let n = rng.next_u32_bounded((n + 1) as u32) as i32;
                min + n
            }
            IntProv::BiasedToBottom { min, max } => {
                let n = rng.next_u32_bounded((max - min + 1).max(1) as u32) as i32;
                min + rng.next_u32_bounded((n + 1) as u32) as i32
            }
            IntProv::WeightedList(dist) => {
                let total: i32 = dist.iter().map(|(_, w)| *w).sum();
                if total <= 0 {
                    return 0;
                }
                let mut sel = rng.next_u32_bounded(total as u32) as i32;
                for (p, w) in dist {
                    sel -= *w;
                    if sel < 0 {
                        return p.sample(rng);
                    }
                }
                0
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum HeightAnchor {
    Absolute(i32),
    AboveBottom(i32),
    BelowTop(i32),
}

impl HeightAnchor {
    fn parse(v: &Value) -> Self {
        if let Some(y) = v.get("absolute").and_then(Value::as_i64) {
            Self::Absolute(y as i32)
        } else if let Some(y) = v.get("above_bottom").and_then(Value::as_i64) {
            Self::AboveBottom(y as i32)
        } else if let Some(y) = v.get("below_top").and_then(Value::as_i64) {
            Self::BelowTop(y as i32)
        } else {
            Self::Absolute(0)
        }
    }
    fn resolve(self, min_y: i32, height: i32) -> i32 {
        match self {
            Self::Absolute(y) => y,
            Self::AboveBottom(o) => min_y + o,
            Self::BelowTop(o) => min_y + height - 1 - o,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum HeightProv {
    Const(HeightAnchor),
    Uniform(HeightAnchor, HeightAnchor),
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

impl HeightProv {
    fn parse(v: &Value) -> Self {
        if let Some(n) = v.as_i64() {
            return Self::Const(HeightAnchor::Absolute(n as i32));
        }
        if let Some(f) = v.as_f64() {
            return Self::Const(HeightAnchor::Absolute(f as i32));
        }
        let ty = v
            .get("type")
            .and_then(Value::as_str)
            .map(normalize_id)
            .unwrap_or_else(|| "minecraft:uniform".to_owned());
        let min = v
            .get("min_inclusive")
            .map(HeightAnchor::parse)
            .unwrap_or(HeightAnchor::Absolute(0));
        let max = v
            .get("max_inclusive")
            .map(HeightAnchor::parse)
            .unwrap_or(HeightAnchor::Absolute(0));
        match ty.as_str() {
            "minecraft:uniform" => Self::Uniform(min, max),
            "minecraft:trapezoid" => Self::Trapezoid {
                min,
                max,
                plateau: v.get("plateau").and_then(Value::as_i64).unwrap_or(0) as i32,
            },
            "minecraft:very_biased_to_bottom" => Self::VeryBiasedToBottom {
                min,
                max,
                inner: v.get("inner").and_then(Value::as_i64).unwrap_or(1) as i32,
            },
            _ => Self::Uniform(min, max),
        }
    }

    fn sample(&self, rng: &mut WorldgenRandom, min_y: i32, height: i32) -> i32 {
        match *self {
            Self::Const(a) => a.resolve(min_y, height),
            Self::Uniform(a, b) => {
                let lo = a.resolve(min_y, height);
                let hi = b.resolve(min_y, height);
                random_between_inclusive(rng, lo, hi)
            }
            Self::Trapezoid { min, max, plateau } => {
                let lo = min.resolve(min_y, height);
                let hi = max.resolve(min_y, height);
                if lo > hi {
                    return lo;
                }
                let range = hi - lo;
                if plateau == 0 && hi == -lo {
                    return rng.next_u32_bounded((hi + 1).max(1) as u32) as i32
                        - rng.next_u32_bounded((hi + 1).max(1) as u32) as i32;
                }
                if plateau >= range {
                    return random_between_inclusive(rng, lo, hi);
                }
                let plateau_start = (range - plateau) / 2;
                let plateau_end = range - plateau_start;
                lo + random_between_inclusive(rng, 0, plateau_end)
                    + random_between_inclusive(rng, 0, plateau_start)
            }
            Self::VeryBiasedToBottom { min, max, inner } => {
                let lo = min.resolve(min_y, height);
                let hi = max.resolve(min_y, height);
                if hi - lo - inner < 0 {
                    return lo;
                }
                let upper = random_between_inclusive(rng, lo + inner, hi);
                let biased = random_between_inclusive(rng, lo, upper - 1);
                random_between_inclusive(rng, lo, biased - 1 + inner)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Block predicates
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(super) enum BPred {
    AlwaysTrue,
    MatchingBlocks {
        blocks: Vec<u32>,
        offset: (i32, i32, i32),
    },
    MatchingBlockTag {
        blocks: Vec<u32>,
        offset: (i32, i32, i32),
    },
    MatchingFluids {
        kinds: u8,
        offset: (i32, i32, i32),
    },
    Solid {
        offset: (i32, i32, i32),
    },
    Replaceable {
        offset: (i32, i32, i32),
    },
    WouldSurvive {
        state: u32,
        offset: (i32, i32, i32),
    },
    Not(Box<BPred>),
    AnyOf(Vec<BPred>),
    AllOf(Vec<BPred>),
    InsideWorldBounds {
        offset: (i32, i32, i32),
    },
    HasSturdyFace {
        offset: (i32, i32, i32),
    },
    VolumeMatch {
        predicate: Box<BPred>,
        min: (i32, i32, i32),
        max: (i32, i32, i32),
    },
}

fn parse_offset3(v: &Value) -> (i32, i32, i32) {
    if let Some(arr) = v.get("offset").and_then(Value::as_array)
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

fn parse_direction_name(s: &str) -> [i32; 3] {
    match s {
        "down" => [0, -1, 0],
        "up" => [0, 1, 0],
        "north" => [0, 0, -1],
        "south" => [0, 0, 1],
        "west" => [-1, 0, 0],
        "east" => [1, 0, 0],
        _ => [0, 0, 0],
    }
}

pub(super) fn parse_bpred(v: &Value) -> BPred {
    let Some(ty) = v.get("type").and_then(Value::as_str) else {
        return BPred::AlwaysTrue;
    };
    let offset = parse_offset3(v);
    match normalize_id(ty).as_str() {
        "minecraft:true" | "minecraft:always_true" => BPred::AlwaysTrue,
        "minecraft:matching_blocks" => BPred::MatchingBlocks {
            blocks: v.get("blocks").map(parse_state_list).unwrap_or_default(),
            offset,
        },
        "minecraft:matching_block_tag" => BPred::MatchingBlockTag {
            blocks: v
                .get("tag")
                .and_then(Value::as_str)
                .map(|t| tag_states(&normalize_id(t)))
                .unwrap_or_default(),
            offset,
        },
        "minecraft:matching_fluids" => {
            let mut kinds = 0u8;
            let add_name = |s: &str, kinds: &mut u8| {
                let n = normalize_id(s);
                let n = n.strip_prefix("minecraft:").unwrap_or(&n);
                match n {
                    "water" | "flowing_water" => *kinds |= 1,
                    "lava" | "flowing_lava" => *kinds |= 2,
                    "empty" => *kinds |= 4,
                    _ => {}
                }
            };
            match v.get("fluids") {
                Some(Value::String(s)) => add_name(s, &mut kinds),
                Some(Value::Array(a)) => {
                    for item in a {
                        if let Some(s) = item.as_str() {
                            add_name(s, &mut kinds);
                        }
                    }
                }
                _ => {}
            }
            BPred::MatchingFluids { kinds, offset }
        }
        "minecraft:replaceable" => BPred::Replaceable { offset },
        "minecraft:would_survive" => BPred::WouldSurvive {
            state: v.get("state").map(parse_simple_state_val).unwrap_or(0),
            offset,
        },
        "minecraft:solid" => BPred::Solid { offset },
        "minecraft:not" => BPred::Not(Box::new(
            v.get("predicate")
                .map(parse_bpred)
                .unwrap_or(BPred::AlwaysTrue),
        )),
        "minecraft:any_of" => BPred::AnyOf(
            v.get("predicates")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(parse_bpred).collect())
                .unwrap_or_default(),
        ),
        "minecraft:all_of" => BPred::AllOf(
            v.get("predicates")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(parse_bpred).collect())
                .unwrap_or_default(),
        ),
        "minecraft:inside_world_bounds" => BPred::InsideWorldBounds { offset },
        "minecraft:has_sturdy_face" => BPred::HasSturdyFace { offset },
        "minecraft:volume_match" => {
            let min = v
                .get("min")
                .and_then(Value::as_array)
                .map(|a| {
                    (
                        a.first().and_then(Value::as_i64).unwrap_or(0) as i32,
                        a.get(1).and_then(Value::as_i64).unwrap_or(0) as i32,
                        a.get(2).and_then(Value::as_i64).unwrap_or(0) as i32,
                    )
                })
                .unwrap_or((0, 0, 0));
            let max = v
                .get("max")
                .and_then(Value::as_array)
                .map(|a| {
                    (
                        a.first().and_then(Value::as_i64).unwrap_or(0) as i32,
                        a.get(1).and_then(Value::as_i64).unwrap_or(0) as i32,
                        a.get(2).and_then(Value::as_i64).unwrap_or(0) as i32,
                    )
                })
                .unwrap_or((0, 0, 0));
            BPred::VolumeMatch {
                predicate: Box::new(v.get("match").map(parse_bpred).unwrap_or(BPred::AlwaysTrue)),
                min,
                max,
            }
        }
        _ => BPred::AlwaysTrue,
    }
}

// ---------------------------------------------------------------------------
// Placement modifiers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Pm {
    RandomOffset(Vec<[IntProv; 3]>),
    Count(IntProv),
    RarityFilter(u32),
    InSquare,
    HeightRange(HeightProv),
    Heightmap(HmKind),
    Biome,
    BlockPredicateFilter(BPred),
    EnvironmentScan {
        dir: [i32; 3],
        max_steps: i32,
        target: BPred,
        allowed: BPred,
    },
    SurfaceRelativeThreshold {
        heightmap: HmKind,
        min_inclusive: i32,
        max_inclusive: i32,
    },
    Offset {
        x: IntProv,
        y: IntProv,
        z: IntProv,
    },
    RandomChance(f32),
    NoiseThresholdCount {
        noise_level: f64,
        below: i32,
        above: i32,
    },
    NoiseBasedCount {
        ratio: i32,
        factor: f64,
        offset: f64,
    },
    SurfaceWaterDepthFilter(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HmKind {
    WorldSurfaceWg,
    WorldSurface,
    OceanFloorWg,
    OceanFloor,
    MotionBlocking,
    MotionBlockingNoLeaves,
}

impl HmKind {
    fn parse(s: &str) -> Self {
        match s {
            "WORLD_SURFACE_WG" => Self::WorldSurfaceWg,
            "WORLD_SURFACE" => Self::WorldSurface,
            "OCEAN_FLOOR_WG" => Self::OceanFloorWg,
            "OCEAN_FLOOR" => Self::OceanFloor,
            "MOTION_BLOCKING" => Self::MotionBlocking,
            "MOTION_BLOCKING_NO_LEAVES" => Self::MotionBlockingNoLeaves,
            _ => Self::MotionBlocking,
        }
    }
}

fn parse_pm(v: &Value) -> Option<Pm> {
    let ty = normalize_id(v.get("type")?.as_str()?);
    match ty.as_str() {
        "minecraft:count" => Some(Pm::Count(
            IntProv::parse(v.get("count")?).unwrap_or(IntProv::Const(0)),
        )),
        "minecraft:rarity_filter" => Some(Pm::RarityFilter(
            v.get("chance").and_then(Value::as_i64).unwrap_or(1).max(1) as u32,
        )),
        "minecraft:in_square" => Some(Pm::InSquare),
        "minecraft:height_range" => Some(Pm::HeightRange(HeightProv::parse(v.get("height")?))),
        "minecraft:heightmap" => Some(Pm::Heightmap(HmKind::parse(
            v.get("heightmap")
                .and_then(Value::as_str)
                .unwrap_or("MOTION_BLOCKING"),
        ))),
        "minecraft:biome" => Some(Pm::Biome),
        "minecraft:block_predicate_filter" => {
            Some(Pm::BlockPredicateFilter(parse_bpred(v.get("predicate")?)))
        }
        "minecraft:environment_scan" => Some(Pm::EnvironmentScan {
            dir: parse_direction_name(
                v.get("direction_of_search")
                    .and_then(Value::as_str)
                    .unwrap_or("down"),
            ),
            max_steps: v.get("max_steps").and_then(Value::as_i64).unwrap_or(1) as i32,
            target: parse_bpred(v.get("target_condition")?),
            allowed: v
                .get("allowed_search_condition")
                .map(parse_bpred)
                .unwrap_or(BPred::AlwaysTrue),
        }),
        "minecraft:surface_relative_threshold_filter" => Some(Pm::SurfaceRelativeThreshold {
            heightmap: HmKind::parse(
                v.get("heightmap")
                    .and_then(Value::as_str)
                    .unwrap_or("OCEAN_FLOOR_WG"),
            ),
            min_inclusive: v
                .get("min_inclusive")
                .and_then(Value::as_i64)
                .unwrap_or(i32::MIN as i64) as i32,
            max_inclusive: v
                .get("max_inclusive")
                .and_then(Value::as_i64)
                .unwrap_or(i32::MAX as i64) as i32,
        }),
        "minecraft:randomly_selected" => {
            let offsets = v["placements"]
                .as_array()?
                .iter()
                .map(|p| match parse_pm(p)? {
                    Pm::Offset { x, y, z } => Some([x, y, z]),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            (!offsets.is_empty()).then_some(Pm::RandomOffset(offsets))
        }
        "minecraft:offset" => Some(Pm::Offset {
            x: IntProv::parse(v.get("x")?).unwrap_or(IntProv::Const(0)),
            y: IntProv::parse(v.get("y")?).unwrap_or(IntProv::Const(0)),
            z: IntProv::parse(v.get("z")?).unwrap_or(IntProv::Const(0)),
        }),
        "minecraft:random_chance" => Some(Pm::RandomChance(
            v.get("chance").and_then(Value::as_f64).unwrap_or(1.0) as f32,
        )),
        "minecraft:noise_threshold_count" => Some(Pm::NoiseThresholdCount {
            noise_level: v.get("noise_level").and_then(Value::as_f64).unwrap_or(0.0),
            below: v.get("below_noise").and_then(Value::as_i64).unwrap_or(0) as i32,
            above: v.get("above_noise").and_then(Value::as_i64).unwrap_or(0) as i32,
        }),
        "minecraft:noise_based_count" => Some(Pm::NoiseBasedCount {
            ratio: v
                .get("noise_to_count_ratio")
                .and_then(Value::as_i64)
                .unwrap_or(10) as i32,
            factor: v.get("noise_factor").and_then(Value::as_f64).unwrap_or(1.0),
            offset: v.get("noise_offset").and_then(Value::as_f64).unwrap_or(0.0),
        }),
        "minecraft:surface_water_depth_filter" => Some(Pm::SurfaceWaterDepthFilter(
            v.get("max_water_depth")
                .and_then(Value::as_i64)
                .unwrap_or(0) as i32,
        )),
        _ => None,
    }
}

fn parse_placements(v: Option<&Value>) -> Vec<Pm> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(parse_pm).collect())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Grid
// ---------------------------------------------------------------------------

pub struct DecoGrid<'a> {
    pub dim: i32,
    pub min_cx: i32,
    pub min_cz: i32,
    pub min_y: i32,
    pub max_y: i32,
    pub zoom_seed: i64,
    pub grid: &'a mut [Chunk],
    pub(super) wg_heights: Option<(&'a [i32], &'a [i32])>,
}

impl<'a> DecoGrid<'a> {
    pub fn new(
        seed: i64,
        center: ChunkPos,
        min_y: i32,
        height: i32,
        grid: &'a mut [Chunk],
    ) -> Self {
        let dim = (grid.len() as f64).sqrt().round() as i32;
        let half = dim / 2;
        Self {
            dim,
            min_cx: center.x - half,
            min_cz: center.z - half,
            min_y,
            max_y: min_y + height - 1,
            zoom_seed: obfuscate_seed_sha256(seed),
            wg_heights: None,
            grid,
        }
    }

    #[inline]
    pub fn in_bounds(&self, wx: i32, wy: i32, wz: i32) -> bool {
        if wy < self.min_y || wy > self.max_y {
            return false;
        }
        let cx = wx.div_euclid(16) - self.min_cx;
        let cz = wz.div_euclid(16) - self.min_cz;
        (0..self.dim).contains(&cx) && (0..self.dim).contains(&cz)
    }

    #[inline]
    pub fn get(&self, wx: i32, wy: i32, wz: i32) -> u32 {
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
    pub fn set(&mut self, wx: i32, wy: i32, wz: i32, state: u32) {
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
                state,
            );
        }
    }

    #[inline]
    pub fn get_biome(&self, wx: i32, wy: i32, wz: i32) -> u32 {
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

    pub fn heightmap(&self, kind: HmKind, wx: i32, wz: i32) -> i32 {
        if !self.in_bounds(wx, self.min_y, wz) {
            return self.min_y;
        }
        if let Some((surface, floor)) = self.wg_heights
            && matches!(kind, HmKind::WorldSurfaceWg | HmKind::OceanFloorWg)
        {
            let map = if kind == HmKind::WorldSurfaceWg {
                surface
            } else {
                floor
            };
            let i = (wz - self.min_cz * 16) * self.dim * 16 + wx - self.min_cx * 16;
            if let Some(&y) = map.get(i as usize) {
                return y;
            }
        }
        let cx = wx.div_euclid(16) - self.min_cx;
        let cz = wz.div_euclid(16) - self.min_cz;
        let lx = wx.rem_euclid(16) as usize;
        let lz = wz.rem_euclid(16) as usize;
        let sections = self.grid[(cz * self.dim + cx) as usize].sections();
        let motion_in = match kind {
            HmKind::OceanFloor | HmKind::OceanFloorWg | HmKind::MotionBlocking => {
                Some(heightmap_motion_in())
            }
            HmKind::MotionBlockingNoLeaves => Some(heightmap_motion_no_leaves()),
            HmKind::WorldSurface | HmKind::WorldSurfaceWg => None,
        };
        let include_fluid = matches!(
            kind,
            HmKind::MotionBlocking | HmKind::MotionBlockingNoLeaves
        );
        let [air, cave_air, void_air] = air_state_ids();
        let regs = GameRegistries::global();
        for (sec_idx, sec) in sections.iter().enumerate().rev() {
            if sec.is_empty() {
                continue;
            }
            let sec_base_y = self.min_y + (sec_idx as i32) * 16;
            let top_ly = (self.max_y - sec_base_y).min(15);
            if top_ly < 0 {
                continue;
            }
            for ly in (0..=(top_ly as usize)).rev() {
                let s = sec.get_block(lx, ly, lz);
                if s == 0 {
                    continue;
                }
                let counts = match motion_in {
                    None => s != air && s != cave_air && s != void_air,
                    Some(table) => {
                        table.get(s as usize).copied().unwrap_or(false)
                            || (include_fluid && regs.is_fluid_state(s))
                    }
                };
                if counts {
                    return sec_base_y + ly as i32 + 1;
                }
            }
        }
        self.min_y
    }

    #[inline]
    pub fn solid(&self, wx: i32, wy: i32, wz: i32) -> bool {
        let s = self.get(wx, wy, wz);
        s != 0 && !GameRegistries::global().is_fluid_state(s)
    }

    #[inline]
    pub fn is_air_state(s: u32) -> bool {
        let [air, cave_air, void_air] = air_state_ids();
        s == air || s == cave_air || s == void_air
    }

    pub(super) fn test_bpred(&self, pred: &BPred, x: i32, y: i32, z: i32) -> bool {
        match pred {
            BPred::AlwaysTrue => true,
            BPred::MatchingBlocks { blocks, offset }
            | BPred::MatchingBlockTag { blocks, offset } => {
                blocks.contains(&self.get(x + offset.0, y + offset.1, z + offset.2))
            }
            BPred::MatchingFluids { kinds, offset } => {
                let s = self.get(x + offset.0, y + offset.1, z + offset.2);
                let kind = if is_water(s) {
                    1u8
                } else if is_lava(s) {
                    2u8
                } else if is_fluid(s) {
                    0
                } else {
                    4u8
                };
                (kinds & kind) != 0
            }
            BPred::Replaceable { offset } => {
                let s = self.get(x + offset.0, y + offset.1, z + offset.2);
                is_air(s)
                    || is_water(s)
                    || is_lava(s)
                    || state_tag_contains("minecraft:replaceable_by_trees", s)
            }
            BPred::WouldSurvive { state, offset } => {
                state_is_would_survive(self, *state, (x + offset.0, y + offset.1, z + offset.2))
            }
            BPred::Solid { offset } => self.solid(x + offset.0, y + offset.1, z + offset.2),
            BPred::Not(inner) => !self.test_bpred(inner, x, y, z),
            BPred::AnyOf(list) => list.iter().any(|p| self.test_bpred(p, x, y, z)),
            BPred::AllOf(list) => list.iter().all(|p| self.test_bpred(p, x, y, z)),
            BPred::InsideWorldBounds { offset } => {
                let yy = y + offset.1;
                yy >= self.min_y && yy <= self.max_y
            }
            BPred::HasSturdyFace { offset } => {
                mf_full_face(self, (x + offset.0, y + offset.1, z + offset.2))
            }
            BPred::VolumeMatch {
                predicate,
                min,
                max,
            } => {
                for dy in min.1..=max.1 {
                    for dz in min.2..=max.2 {
                        for dx in min.0..=max.0 {
                            if !self.test_bpred(predicate, x + dx, y + dy, z + dz) {
                                return false;
                            }
                        }
                    }
                }
                true
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Feature definitions
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(in crate::world) struct PlacedCfg {
    feature: Box<FeatureKind>,
    placements: Vec<Pm>,
}

#[derive(Clone, Debug)]
pub(in crate::world) struct SpeleothemCfg {
    base_block: u32,
    pointed_block: u32,
    replaceable: Vec<u32>,
    chance_taller: f32,
    chance_directional_spread: f32,
    chance_spread_radius2: f32,
    chance_spread_radius3: f32,
}

#[derive(Clone, Debug)]
pub(in crate::world) struct SpeleothemClusterCfg {
    base_block: u32,
    pointed_block: u32,
    replaceable: Vec<u32>,
    floor_to_ceiling_search_range: i32,
    height: IntProv,
    radius: IntProv,
    max_stalagmite_stalactite_height_diff: i32,
    height_deviation: i32,
    layer_thickness: IntProv,
    density: FloatProv,
    wetness: FloatProv,
    chance_at_max_distance: f32,
    max_distance_from_edge: i32,
    max_distance_from_center_bias: i32,
}

#[derive(Clone, Debug)]
pub(in crate::world) struct LargeDripstoneCfg {
    replaceable: Vec<u32>,
    floor_to_ceiling_search_range: i32,
    column_radius: IntProv,
    height_scale: FloatProv,
    max_column_radius_to_cave_height_ratio: f32,
    stalactite_bluntness: FloatProv,
    stalagmite_bluntness: FloatProv,
    wind_speed: FloatProv,
    min_radius_for_wind: i32,
    min_bluntness_for_wind: f32,
}

#[derive(Clone, Debug)]
pub(in crate::world) struct GeodeCfg {
    filling: u32,
    inner: u32,
    alternate_inner: u32,
    middle: u32,
    outer: u32,
    inner_placements: Vec<u32>,
    cannot_replace: Vec<u32>,
    invalid_blocks: Vec<u32>,
    layer_filling: f64,
    layer_inner: f64,
    layer_middle: f64,
    layer_outer: f64,
    crack_chance: f32,
    base_crack_size: f64,
    crack_point_offset: i32,
    use_potential_placements_chance: f64,
    use_alternate_layer0_chance: f64,
    placements_require_layer0_alternate: bool,
    outer_wall_distance: IntProv,
    distribution_points: IntProv,
    point_offset: IntProv,
    min_gen_offset: i32,
    max_gen_offset: i32,
    noise_multiplier: f64,
    invalid_blocks_threshold: i32,
}

#[derive(Clone, Debug)]
pub(in crate::world) struct LakeCfg {
    fluid: u32,
    barrier: u32,
    can_place_feature: BPred,
    can_replace_with_air_or_fluid: BPred,
    can_replace_with_barrier: BPred,
}

#[derive(Clone, Debug)]
pub(in crate::world) struct RootSystemCfg {
    tree_feature: Box<PlacedCfg>,
    required_vertical_space_for_tree: i32,
    level_test_distance: i32,
    max_level_deviation: i32,
    root_radius: i32,
    root_replaceable: Vec<u32>,
    root_state: u32,
    root_placement_attempts: i32,
    root_column_max_height: i32,
    hanging_root_radius: i32,
    hanging_roots_vertical_span: i32,
    hanging_root_state: u32,
    hanging_root_placement_attempts: i32,
    allowed_vertical_water_for_tree: i32,
    allowed_tree_position: BPred,
}

#[derive(Clone, Debug)]
pub(in crate::world) struct MultifaceCfg {
    block_kind: MultifaceKind,
    search_range: i32,
    can_place_on_floor: bool,
    can_place_on_ceiling: bool,
    can_place_on_wall: bool,
    chance_of_spreading: f32,
    can_be_placed_on: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MultifaceKind {
    GlowLichen,
    SculkVein,
}

#[derive(Clone, Debug)]
pub(in crate::world) struct SculkPatchCfg {
    charge_count: i32,
    amount_per_charge: i32,
    spread_attempts: i32,
    growth_rounds: i32,
    spread_rounds: i32,
}

// Several feature configs are large inline structs; boxing would ripple through parser/feature code.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub(super) enum FeatureKind {
    Noop,
    SculkPatch(SculkPatchCfg),
    Geode(GeodeCfg),
    Speleothem(SpeleothemCfg),
    SpeleothemCluster(SpeleothemClusterCfg),
    LargeDripstone(LargeDripstoneCfg),
    Tree(super::overworld_tree::TreeCfg),
    FallenTree(super::overworld_tree::FallenTreeCfg),
    HugeMushroom(super::overworld_tree::HugeMushroomCfg),
    BlockBlob {
        state: u32,
        can_place_on: BPred,
    },
    BlueIce,
    Spike {
        state: u32,
        can_place_on: BPred,
        can_replace: BPred,
    },
    Iceberg {
        state: u32,
    },
    Lake(LakeCfg),
    RootSystem(RootSystemCfg),
    SimpleBlock {
        provider: StateProvider,
    },
    BlockColumn(BlockColumnCfg),
    Vines,
    Multiface(MultifaceCfg),
    Sequence(Vec<PlacedCfg>),
    SimpleRandomSelector(Vec<PlacedCfg>),
    RandomBooleanSelector {
        t: Box<PlacedCfg>,
        f: Box<PlacedCfg>,
    },
    WeightedRandomSelector(Vec<(PlacedCfg, i32)>),
    RandomSelector {
        features: Vec<(PlacedCfg, f32)>,
        default: Box<PlacedCfg>,
    },
    Extra(Box<extra::Extra>),
    Overlay(Vec<PlacedCfg>),
}

pub(super) fn parse_simple_state_val(v: &Value) -> u32 {
    if let Some(s) = v.as_str() {
        return st(&normalize_id(s));
    }
    let Some(name) = v
        .get("id")
        .or_else(|| v.get("Name"))
        .and_then(Value::as_str)
        .map(normalize_id)
    else {
        return 0;
    };
    if let Some(props) = v.get("properties").and_then(Value::as_object) {
        let owned: Vec<(String, String)> = props
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned()))
            .collect();
        BlockStateTable::global()
            .state_id(&name, &owned)
            .unwrap_or_else(|| st(&name))
    } else {
        st(&name)
    }
}

fn parse_placed_cfg(ldr: &mut Loader, v: &Value) -> PlacedCfg {
    ldr.placed(v)
}

fn parse_feature(ldr: &mut Loader, v: &Value) -> FeatureKind {
    let Some(ty) = v.get("type").and_then(Value::as_str) else {
        return FeatureKind::Noop;
    };
    match normalize_id(ty).as_str() {
        "minecraft:tree" => {
            let mut cfg = parse_tree(v, &|rel: &str| ldr.json(rel));
            if cfg.uses_pale_moss() {
                let id = Value::String("minecraft:pale_moss_patch".to_owned());
                cfg.pale_moss_patch = Some(Box::new(super::overworld_tree::PaleMossPatch::new(
                    ldr.feature(&id),
                )));
            }
            FeatureKind::Tree(cfg)
        }
        "minecraft:fallen_tree" => {
            FeatureKind::FallenTree(parse_fallen_tree(v, &|rel: &str| ldr.json(rel)))
        }
        "minecraft:huge_brown_mushroom" | "minecraft:huge_red_mushroom" => {
            FeatureKind::HugeMushroom(parse_huge_mushroom(v))
        }
        "minecraft:sculk_patch" => FeatureKind::SculkPatch(SculkPatchCfg {
            charge_count: parse_int(v, "charge_count", 10),
            amount_per_charge: parse_int(v, "amount_per_charge", 32),
            spread_attempts: parse_int(v, "spread_attempts", 64),
            growth_rounds: parse_int(v, "growth_rounds", 0),
            spread_rounds: parse_int(v, "spread_rounds", 1),
        }),
        "minecraft:geode" => parse_geode(v),
        "minecraft:large_dripstone" => parse_large_dripstone(v),
        "minecraft:block_blob" => FeatureKind::BlockBlob {
            state: v.get("state").map(parse_simple_state_val).unwrap_or(0),
            can_place_on: v
                .get("can_place_on")
                .map(parse_bpred)
                .unwrap_or(BPred::AlwaysTrue),
        },
        "minecraft:blue_ice" => FeatureKind::BlueIce,
        "minecraft:spike" => FeatureKind::Spike {
            state: v.get("state").map(parse_simple_state_val).unwrap_or(0),
            can_place_on: v
                .get("can_place_on")
                .map(parse_bpred)
                .unwrap_or(BPred::AlwaysTrue),
            can_replace: v
                .get("can_replace")
                .map(parse_bpred)
                .unwrap_or(BPred::AlwaysTrue),
        },
        "minecraft:iceberg" => FeatureKind::Iceberg {
            state: v.get("state").map(parse_simple_state_val).unwrap_or(0),
        },
        "minecraft:lake" => FeatureKind::Lake(LakeCfg {
            fluid: v.get("fluid").map(parse_simple_state_val).unwrap_or(0),
            barrier: v.get("barrier").map(parse_simple_state_val).unwrap_or(0),
            can_place_feature: v
                .get("can_place_feature")
                .map(parse_bpred)
                .unwrap_or(BPred::AlwaysTrue),
            can_replace_with_air_or_fluid: v
                .get("can_replace_with_air_or_fluid")
                .map(parse_bpred)
                .unwrap_or(BPred::AlwaysTrue),
            can_replace_with_barrier: v
                .get("can_replace_with_barrier")
                .map(parse_bpred)
                .unwrap_or(BPred::AlwaysTrue),
        }),
        "minecraft:root_system" => parse_root_system(ldr, v),
        "minecraft:simple_block" => FeatureKind::SimpleBlock {
            provider: v
                .get("to_place")
                .map(|value| ldr.provider(value))
                .unwrap_or(StateProvider::Simple(0)),
        },
        "minecraft:block_column" => parse_block_column(ldr, v),
        "minecraft:vines" => FeatureKind::Vines,
        "minecraft:speleothem" => parse_speleothem(v),
        "minecraft:speleothem_cluster" => parse_speleothem_cluster(v),
        "minecraft:multiface_growth" => parse_multiface(v),
        "minecraft:sequence" => {
            let items = v
                .get("features")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|x| parse_placed_cfg(ldr, x)).collect())
                .unwrap_or_default();
            FeatureKind::Sequence(items)
        }
        "minecraft:simple_random_selector" => {
            let items = v
                .get("features")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|x| parse_placed_cfg(ldr, x)).collect())
                .unwrap_or_default();
            FeatureKind::SimpleRandomSelector(items)
        }
        "minecraft:random_boolean_selector" => FeatureKind::RandomBooleanSelector {
            t: Box::new(parse_placed_cfg(ldr, v.get("feature_true").unwrap_or(v))),
            f: Box::new(parse_placed_cfg(ldr, v.get("feature_false").unwrap_or(v))),
        },
        "minecraft:weighted_random_selector" => {
            let items = v
                .get("features")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|item| {
                            let weight =
                                item.get("weight").and_then(Value::as_i64).unwrap_or(1) as i32;
                            let data = item.get("data").unwrap_or(item);
                            (parse_placed_cfg(ldr, data), weight)
                        })
                        .collect()
                })
                .unwrap_or_default();
            FeatureKind::WeightedRandomSelector(items)
        }
        "minecraft:random_selector" => {
            let features = v
                .get("features")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|item| {
                            let chance =
                                item.get("chance").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                            let pf = item.get("feature").map(|f| parse_placed_cfg(ldr, f))?;
                            Some((pf, chance))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let default = v
                .get("default")
                .map(|d| parse_placed_cfg(ldr, d))
                .unwrap_or(PlacedCfg {
                    feature: Box::new(FeatureKind::Noop),
                    placements: Vec::new(),
                });
            FeatureKind::RandomSelector {
                features,
                default: Box::new(default),
            }
        }
        "minecraft:overlay" => FeatureKind::Overlay(
            v["features"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|x| ldr.placed(x))
                .collect(),
        ),
        "minecraft:template"
        | "minecraft:fossil"
        | "minecraft:disk"
        | "minecraft:bamboo"
        | "minecraft:block_pile"
        | "minecraft:vegetation_patch" => extra::parse(ldr, v)
            .map(|e| FeatureKind::Extra(Box::new(e)))
            .unwrap_or(FeatureKind::Noop),
        _ => FeatureKind::Noop,
    }
}

fn parse_int(v: &Value, key: &str, default: i32) -> i32 {
    v.get(key).and_then(Value::as_i64).unwrap_or(default as i64) as i32
}

fn parse_f32(v: &Value, key: &str, default: f32) -> f32 {
    v.get(key).and_then(Value::as_f64).unwrap_or(default as f64) as f32
}

fn parse_f64(v: &Value, key: &str, default: f64) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(default)
}

fn parse_geode(v: &Value) -> FeatureKind {
    let blocks = &v["blocks"];
    let inner_placements = blocks
        .get("inner_placements")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(parse_simple_state_val).collect())
        .unwrap_or_default();
    let layers = v.get("layers").cloned().unwrap_or(Value::Null);
    let crack = v.get("crack").cloned().unwrap_or(Value::Null);
    FeatureKind::Geode(GeodeCfg {
        filling: blocks
            .get("filling_provider")
            .map(parse_simple_state_val)
            .unwrap_or(0),
        inner: blocks
            .get("inner_layer_provider")
            .map(parse_simple_state_val)
            .unwrap_or(0),
        alternate_inner: blocks
            .get("alternate_inner_layer_provider")
            .map(parse_simple_state_val)
            .unwrap_or(0),
        middle: blocks
            .get("middle_layer_provider")
            .map(parse_simple_state_val)
            .unwrap_or(0),
        outer: blocks
            .get("outer_layer_provider")
            .map(parse_simple_state_val)
            .unwrap_or(0),
        inner_placements,
        cannot_replace: blocks
            .get("cannot_replace")
            .map(parse_tag_or_blocks)
            .unwrap_or_default(),
        invalid_blocks: blocks
            .get("invalid_blocks")
            .map(parse_tag_or_blocks)
            .unwrap_or_default(),
        layer_filling: parse_f64(&layers, "filling", 1.7),
        layer_inner: parse_f64(&layers, "inner_layer", 2.2),
        layer_middle: parse_f64(&layers, "middle_layer", 3.2),
        layer_outer: parse_f64(&layers, "outer_layer", 4.2),
        crack_chance: parse_f32(&crack, "generate_crack_chance", 1.0),
        base_crack_size: parse_f64(&crack, "base_crack_size", 2.0),
        crack_point_offset: parse_int(&crack, "crack_point_offset", 2),
        use_potential_placements_chance: parse_f64(v, "use_potential_placements_chance", 0.35),
        use_alternate_layer0_chance: parse_f64(v, "use_alternate_layer0_chance", 0.0),
        placements_require_layer0_alternate: v
            .get("placements_require_layer0_alternate")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        outer_wall_distance: v
            .get("outer_wall_distance")
            .and_then(IntProv::parse)
            .unwrap_or(IntProv::Uniform { min: 4, max: 5 }),
        distribution_points: v
            .get("distribution_points")
            .and_then(IntProv::parse)
            .unwrap_or(IntProv::Uniform { min: 3, max: 4 }),
        point_offset: v
            .get("point_offset")
            .and_then(IntProv::parse)
            .unwrap_or(IntProv::Uniform { min: 1, max: 2 }),
        min_gen_offset: parse_int(v, "min_gen_offset", -16),
        max_gen_offset: parse_int(v, "max_gen_offset", 16),
        noise_multiplier: parse_f64(v, "noise_multiplier", 0.05),
        invalid_blocks_threshold: parse_int(v, "invalid_blocks_threshold", 1),
    })
}

fn parse_large_dripstone(v: &Value) -> FeatureKind {
    FeatureKind::LargeDripstone(LargeDripstoneCfg {
        replaceable: v
            .get("replaceable_blocks")
            .map(parse_tag_or_blocks)
            .unwrap_or_default(),
        floor_to_ceiling_search_range: parse_int(v, "floor_to_ceiling_search_range", 30),
        column_radius: v
            .get("column_radius")
            .and_then(IntProv::parse)
            .unwrap_or(IntProv::Const(3)),
        height_scale: v
            .get("height_scale")
            .and_then(FloatProv::parse)
            .unwrap_or(FloatProv::Const(1.0)),
        max_column_radius_to_cave_height_ratio: parse_f32(
            v,
            "max_column_radius_to_cave_height_ratio",
            0.33,
        ),
        stalactite_bluntness: v
            .get("stalactite_bluntness")
            .and_then(FloatProv::parse)
            .unwrap_or(FloatProv::Const(0.5)),
        stalagmite_bluntness: v
            .get("stalagmite_bluntness")
            .and_then(FloatProv::parse)
            .unwrap_or(FloatProv::Const(0.5)),
        wind_speed: v
            .get("wind_speed")
            .and_then(FloatProv::parse)
            .unwrap_or(FloatProv::Const(0.0)),
        min_radius_for_wind: parse_int(v, "min_radius_for_wind", 4),
        min_bluntness_for_wind: parse_f32(v, "min_bluntness_for_wind", 0.6),
    })
}

fn parse_speleothem(v: &Value) -> FeatureKind {
    FeatureKind::Speleothem(SpeleothemCfg {
        base_block: v.get("base_block").map(parse_simple_state_val).unwrap_or(0),
        pointed_block: v
            .get("pointed_block")
            .map(parse_simple_state_val)
            .unwrap_or(0),
        replaceable: v
            .get("replaceable_blocks")
            .map(parse_tag_or_blocks)
            .unwrap_or_default(),
        chance_taller: parse_f32(v, "chance_of_taller_generation", 0.2),
        chance_directional_spread: parse_f32(v, "chance_of_directional_spread", 0.7),
        chance_spread_radius2: parse_f32(v, "chance_of_spread_radius2", 0.5),
        chance_spread_radius3: parse_f32(v, "chance_of_spread_radius3", 0.5),
    })
}

fn parse_speleothem_cluster(v: &Value) -> FeatureKind {
    FeatureKind::SpeleothemCluster(SpeleothemClusterCfg {
        base_block: v.get("base_block").map(parse_simple_state_val).unwrap_or(0),
        pointed_block: v
            .get("pointed_block")
            .map(parse_simple_state_val)
            .unwrap_or(0),
        replaceable: v
            .get("replaceable_blocks")
            .map(parse_tag_or_blocks)
            .unwrap_or_default(),
        floor_to_ceiling_search_range: parse_int(v, "floor_to_ceiling_search_range", 12),
        height: v
            .get("height")
            .and_then(IntProv::parse)
            .unwrap_or(IntProv::Const(3)),
        radius: v
            .get("radius")
            .and_then(IntProv::parse)
            .unwrap_or(IntProv::Const(4)),
        max_stalagmite_stalactite_height_diff: parse_int(
            v,
            "max_stalagmite_stalactite_height_diff",
            1,
        ),
        height_deviation: parse_int(v, "height_deviation", 3),
        layer_thickness: v
            .get("speleothem_block_layer_thickness")
            .and_then(IntProv::parse)
            .unwrap_or(IntProv::Uniform { min: 1, max: 3 }),
        density: v
            .get("density")
            .and_then(FloatProv::parse)
            .unwrap_or(FloatProv::Const(0.5)),
        wetness: v
            .get("wetness")
            .and_then(FloatProv::parse)
            .unwrap_or(FloatProv::Const(0.0)),
        chance_at_max_distance: parse_f32(
            v,
            "chance_of_speleothem_at_max_distance_from_center",
            0.1,
        ),
        max_distance_from_edge: parse_int(
            v,
            "max_distance_from_edge_affecting_chance_of_speleothem",
            3,
        ),
        max_distance_from_center_bias: parse_int(
            v,
            "max_distance_from_center_affecting_height_bias",
            8,
        ),
    })
}

fn parse_multiface(v: &Value) -> FeatureKind {
    let block = v
        .get("block")
        .and_then(Value::as_str)
        .map(normalize_id)
        .unwrap_or_default();
    let block_kind = if block == "minecraft:sculk_vein" {
        MultifaceKind::SculkVein
    } else {
        MultifaceKind::GlowLichen
    };
    FeatureKind::Multiface(MultifaceCfg {
        block_kind,
        search_range: parse_int(v, "search_range", 10),
        can_place_on_floor: v
            .get("can_place_on_floor")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        can_place_on_ceiling: v
            .get("can_place_on_ceiling")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        can_place_on_wall: v
            .get("can_place_on_wall")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        chance_of_spreading: parse_f32(v, "chance_of_spreading", 0.5),
        can_be_placed_on: v
            .get("can_be_placed_on")
            .map(parse_tag_or_blocks)
            .unwrap_or_default(),
    })
}

fn parse_root_system(ldr: &mut Loader, v: &Value) -> FeatureKind {
    FeatureKind::RootSystem(RootSystemCfg {
        tree_feature: Box::new(parse_placed_cfg(ldr, v.get("feature").unwrap_or(v))),
        required_vertical_space_for_tree: parse_int(v, "required_vertical_space_for_tree", 1),
        level_test_distance: parse_int(v, "level_test_distance", 0),
        max_level_deviation: parse_int(v, "max_level_deviation", 0),
        root_radius: parse_int(v, "root_radius", 1),
        root_replaceable: v
            .get("root_replaceable")
            .map(parse_tag_or_blocks)
            .unwrap_or_default(),
        root_state: v
            .get("root_state_provider")
            .map(parse_simple_state_val)
            .unwrap_or(0),
        root_placement_attempts: parse_int(v, "root_placement_attempts", 1),
        root_column_max_height: parse_int(v, "root_column_max_height", 1),
        hanging_root_radius: parse_int(v, "hanging_root_radius", 1),
        hanging_roots_vertical_span: parse_int(v, "hanging_roots_vertical_span", 1),
        hanging_root_state: v
            .get("hanging_root_state_provider")
            .map(parse_simple_state_val)
            .unwrap_or(0),
        hanging_root_placement_attempts: parse_int(v, "hanging_root_placement_attempts", 1),
        allowed_vertical_water_for_tree: parse_int(v, "allowed_vertical_water_for_tree", 1),
        allowed_tree_position: v
            .get("allowed_tree_position")
            .map(parse_bpred)
            .unwrap_or(BPred::AlwaysTrue),
    })
}

// ---------------------------------------------------------------------------
// Compiled pack
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct CompiledPlaced {
    step: i32,
    index: i32,
    cfg: PlacedCfg,
    biomes: BiomeMask,
}

/// Datapack loader with caching, resolving inline/`"minecraft:id"` feature and
/// placed-feature references exactly like the registry does.
pub(super) struct Loader {
    dir: std::path::PathBuf,
    json: std::cell::RefCell<HashMap<String, Value>>,
    features: HashMap<String, FeatureKind>,
    loading: HashSet<String>,
}

impl Loader {
    pub(super) fn new(dir: std::path::PathBuf) -> Self {
        Self {
            dir,
            json: std::cell::RefCell::new(HashMap::new()),
            features: HashMap::new(),
            loading: HashSet::new(),
        }
    }

    /// Reads `data/minecraft/<rel>` (cached); missing files yield `None`.
    pub(super) fn json(&self, rel: &str) -> Option<Value> {
        if let Some(v) = self.json.borrow().get(rel) {
            return Some(v.clone());
        }
        let text = std::fs::read_to_string(self.dir.join(rel)).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        self.json.borrow_mut().insert(rel.to_owned(), value.clone());
        Some(value)
    }

    fn provider(&self, value: &Value) -> StateProvider {
        let data = value.as_str().and_then(|id| {
            self.json(&format!(
                "worldgen/block_state_provider/{}.json",
                id.trim_start_matches("minecraft:")
            ))
        });
        let source = data.as_ref().unwrap_or(value);
        extra::FlowerNoise::parse(source)
            .map(|noise| StateProvider::FlowerNoise(Box::new(noise)))
            .unwrap_or_else(|| parse_state_provider(source))
    }

    /// Parses a placed feature (inline object or `"minecraft:id"` reference).
    pub(super) fn placed(&mut self, v: &Value) -> PlacedCfg {
        if let Value::String(s) = v {
            let id = normalize_id(s);
            let name = id.strip_prefix("minecraft:").unwrap_or(&id);
            if let Some(j) = self.json(&format!("worldgen/placed_feature/{name}.json")) {
                return self.placed(&j);
            }
        }
        PlacedCfg {
            feature: Box::new(self.feature(v.get("feature").unwrap_or(v))),
            placements: parse_placements(v.get("placement")),
        }
    }

    fn feature(&mut self, v: &Value) -> FeatureKind {
        if let Value::String(s) = v {
            let id = normalize_id(s);
            if let Some(f) = self.features.get(&id) {
                return f.clone();
            }
            if self.loading.contains(&id) {
                return FeatureKind::Noop;
            }
            let name = id.strip_prefix("minecraft:").unwrap_or(&id);
            self.loading.insert(id.clone());
            let kind = match self.json(&format!("worldgen/feature/{name}.json")) {
                Some(j) => parse_feature(self, &j),
                None => FeatureKind::Noop,
            };
            self.loading.remove(&id);
            self.features.insert(id, kind.clone());
            return kind;
        }
        parse_feature(self, v)
    }
}

#[derive(Debug, Clone, Default)]
pub struct OverworldDecorPack {
    village_features: HashMap<String, PlacedCfg>,
    portals: Option<portal::Portals>,
    features: Vec<CompiledPlaced>,
    by_step: [Vec<usize>; 11],
    step9_indices: Vec<usize>,
}

/// Exact Paper 26.3 Overworld step 9 FeatureSorter indices.
const STEP9_FEATURES: &[(i32, &str)] = &[
    (0, "minecraft:glow_lichen"),
    (1, "minecraft:trees_windswept_savanna"),
    (2, "minecraft:bamboo"),
    (3, "minecraft:bamboo_vegetation"),
    (4, "minecraft:trees_sparse_jungle"),
    (5, "minecraft:trees_dappled_forest"),
    (6, "minecraft:brown_mushroom_dappled_forest"),
    (7, "minecraft:patch_red_shrub"),
    (8, "minecraft:trees_badlands"),
    (9, "minecraft:bamboo_light"),
    (10, "minecraft:trees_jungle"),
    (11, "minecraft:patch_tall_grass"),
    (12, "minecraft:trees_savanna"),
    (13, "minecraft:flower_warm"),
    (14, "minecraft:patch_grass_jungle"),
    (15, "minecraft:patch_grass_savanna"),
    (16, "minecraft:pale_garden_vegetation"),
    (17, "minecraft:pale_moss_patch"),
    (18, "minecraft:pale_garden_flowers"),
    (19, "minecraft:flower_pale_garden"),
    (20, "minecraft:dark_forest_vegetation"),
    (21, "minecraft:flower_forest_flowers"),
    (22, "minecraft:trees_flower_forest"),
    (23, "minecraft:flower_flower_forest"),
    (24, "minecraft:forest_flowers"),
    (25, "minecraft:wildflowers_birch_forest"),
    (26, "minecraft:birch_tall"),
    (27, "minecraft:trees_birch"),
    (28, "minecraft:trees_birch_and_oak_leaf_litter"),
    (29, "minecraft:patch_tall_grass_2"),
    (30, "minecraft:lush_caves_ceiling_vegetation"),
    (31, "minecraft:cave_vines"),
    (32, "minecraft:lush_caves_clay"),
    (33, "minecraft:lush_caves_vegetation"),
    (34, "minecraft:rooted_azalea_tree"),
    (35, "minecraft:spore_blossom"),
    (36, "minecraft:classic_vines_cave_feature"),
    (37, "minecraft:patch_sunflower"),
    (38, "minecraft:patch_grass_meadow"),
    (39, "minecraft:flower_meadow"),
    (40, "minecraft:trees_meadow"),
    (41, "minecraft:wildflowers_meadow"),
    (42, "minecraft:trees_windswept_forest"),
    (43, "minecraft:patch_large_fern"),
    (44, "minecraft:trees_old_growth_pine_taiga"),
    (45, "minecraft:trees_old_growth_spruce_taiga"),
    (46, "minecraft:trees_taiga"),
    (47, "minecraft:trees_grove"),
    (48, "minecraft:trees_windswept_hills"),
    (49, "minecraft:trees_snowy"),
    (50, "minecraft:trees_mangrove"),
    (51, "minecraft:trees_swamp"),
    (52, "minecraft:flower_swamp"),
    (53, "minecraft:trees_water"),
    (54, "minecraft:patch_bush"),
    (55, "minecraft:trees_plains"),
    (56, "minecraft:flower_plains"),
    (57, "minecraft:patch_grass_plain"),
    (58, "minecraft:flower_cherry"),
    (59, "minecraft:trees_cherry"),
    (60, "minecraft:flower_default"),
    (61, "minecraft:patch_grass_taiga"),
    (62, "minecraft:patch_grass_forest"),
    (63, "minecraft:patch_grass_taiga_2"),
    (64, "minecraft:patch_grass_normal"),
    (65, "minecraft:patch_dead_bush"),
    (66, "minecraft:brown_mushroom_old_growth"),
    (67, "minecraft:red_mushroom_old_growth"),
    (68, "minecraft:patch_waterlily"),
    (69, "minecraft:brown_mushroom_swamp"),
    (70, "minecraft:red_mushroom_swamp"),
    (71, "minecraft:patch_grass_badlands"),
    (72, "minecraft:patch_dry_grass_desert"),
    (73, "minecraft:patch_dead_bush_2"),
    (74, "minecraft:patch_dry_grass_badlands"),
    (75, "minecraft:patch_dead_bush_badlands"),
    (76, "minecraft:brown_mushroom_normal"),
    (77, "minecraft:red_mushroom_normal"),
    (78, "minecraft:patch_sugar_cane_desert"),
    (79, "minecraft:patch_sugar_cane_badlands"),
    (80, "minecraft:patch_leaf_litter"),
    (81, "minecraft:patch_sugar_cane_swamp"),
    (82, "minecraft:mushroom_island_vegetation"),
    (83, "minecraft:brown_mushroom_taiga"),
    (84, "minecraft:red_mushroom_taiga"),
    (85, "minecraft:patch_pumpkin"),
    (86, "minecraft:patch_cactus_desert"),
    (87, "minecraft:patch_cactus_decorated"),
    (88, "minecraft:patch_firefly_bush_swamp"),
    (89, "minecraft:patch_firefly_bush_near_water_swamp"),
    (90, "minecraft:seagrass_swamp"),
    (91, "minecraft:patch_sugar_cane"),
    (92, "minecraft:patch_firefly_bush_near_water"),
    (93, "minecraft:seagrass_river"),
    (94, "minecraft:vines"),
    (95, "minecraft:patch_melon_sparse"),
    (96, "minecraft:patch_melon"),
    (97, "minecraft:patch_berry_common"),
    (98, "minecraft:patch_berry_rare"),
    (99, "minecraft:warm_ocean_vegetation"),
    (100, "minecraft:seagrass_warm"),
    (101, "minecraft:sea_pickle"),
    (102, "minecraft:seagrass_deep_warm"),
    (103, "minecraft:kelp_warm"),
    (104, "minecraft:seagrass_normal"),
    (105, "minecraft:seagrass_deep"),
    (106, "minecraft:seagrass_cold"),
    (107, "minecraft:seagrass_deep_cold"),
    (108, "minecraft:kelp_cold"),
];

const STEP_LISTS: &[(i32, &[(i32, &str)])] = &[
    (
        1,
        &[
            (0, "minecraft:lake_lava_underground"),
            (1, "minecraft:lake_lava_surface"),
            (2, "minecraft:rooted_sulfur_spring"),
            (3, "minecraft:sulfur_pool"),
        ],
    ),
    (
        2,
        &[
            (0, "minecraft:iceberg_packed"),
            (1, "minecraft:iceberg_blue"),
            (2, "minecraft:amethyst_geode"),
            (3, "minecraft:large_dripstone"),
            (4, "minecraft:forest_rock"),
        ],
    ),
    (
        3,
        &[(0, "minecraft:fossil_upper"), (1, "minecraft:fossil_lower")],
    ),
    (
        4,
        &[
            (0, "minecraft:ice_spike"),
            (1, "minecraft:ice_patch"),
            (2, "minecraft:desert_well"),
            (3, "minecraft:blue_ice"),
        ],
    ),
    (
        7,
        &[
            (0, "minecraft:sculk_vein"),
            (1, "minecraft:sculk_patch_deep_dark"),
            (2, "minecraft:sulfur_spike_cluster"),
            (3, "minecraft:sulfur_spike"),
            (4, "minecraft:dripstone_cluster"),
            (5, "minecraft:pointed_dripstone"),
        ],
    ),
    (
        8,
        &[
            (0, "minecraft:spring_water"),
            (1, "minecraft:spring_lava"),
            (2, "minecraft:spring_lava_frozen"),
        ],
    ),
];

type BiomeFeatureMap = HashMap<(i32, String), HashSet<u32>>;

fn load_biome_feature_info(biome_dir: &Path) -> (BiomeFeatureMap, Vec<u32>) {
    use rayon::prelude::*;
    let regs = GameRegistries::global();
    let Ok(entries) = std::fs::read_dir(biome_dir) else {
        return (HashMap::new(), Vec::new());
    };
    let paths: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    let parsed: Vec<(u32, Vec<(i32, String)>)> = paths
        .into_par_iter()
        .filter_map(|path| {
            let stem = path.file_stem()?.to_str()?;
            let bid = regs.biome_id(&format!("minecraft:{stem}"))?;
            let mut feats = Vec::new();
            if let Ok(text) = std::fs::read_to_string(&path)
                && let Ok(val) = serde_json::from_str::<Value>(&text)
                && let Some(steps) = val.get("features").and_then(Value::as_array)
            {
                for (step_idx, step_val) in steps.iter().enumerate() {
                    if let Some(arr) = step_val.as_array() {
                        for feat in arr {
                            if let Some(fid) = feat.as_str() {
                                feats.push((step_idx as i32, normalize_id(fid)));
                            }
                        }
                    }
                }
            }
            Some((bid, feats))
        })
        .collect();
    let mut map: BiomeFeatureMap = HashMap::new();
    let mut all_biomes = Vec::with_capacity(parsed.len());
    for (bid, feats) in parsed {
        all_biomes.push(bid);
        for key in feats {
            map.entry(key).or_default().insert(bid);
        }
    }
    (map, all_biomes)
}

impl OverworldDecorPack {
    pub(super) fn place_portals(
        &self,
        world: &mut DecoGrid<'_>,
        seed: i64,
        chunk: ChunkPos,
        column: impl Fn(i32, i32) -> Vec<u32>,
    ) {
        if let Some(portals) = &self.portals {
            portals.place(world, seed, chunk.x, chunk.z, column);
        }
    }

    pub fn load_from_datapack(data_dir: &Path) -> Self {
        let mc = data_dir.join("minecraft");
        let biome_dir = mc.join("worldgen/biome");
        let mc_portals = mc.clone();
        let ((biome_map, _), portals) = rayon::join(
            || load_biome_feature_info(&biome_dir),
            || {
                let pldr = Loader::new(mc_portals);
                portal::Portals::load(&pldr)
            },
        );
        let mut features = Vec::new();
        let mut ldr = Loader::new(mc.clone());
        for &(step, list) in STEP_LISTS {
            for &(index, pf_id) in list {
                let pf_name = pf_id.strip_prefix("minecraft:").unwrap_or(pf_id);
                let pf_path = mc.join(format!("worldgen/placed_feature/{pf_name}.json"));
                let Ok(pf_text) = std::fs::read_to_string(&pf_path) else {
                    continue;
                };
                let Ok(pf_json) = serde_json::from_str::<Value>(&pf_text) else {
                    continue;
                };
                let cfg = ldr.placed(&pf_json);
                let biomes = biome_map
                    .get(&(step, normalize_id(pf_id)))
                    .cloned()
                    .unwrap_or_default();
                features.push(CompiledPlaced {
                    step,
                    index,
                    cfg,
                    biomes: BiomeMask::from_set(&biomes),
                });
            }
        }
        for &(index, pf_id) in STEP9_FEATURES {
            let pf_name = pf_id.strip_prefix("minecraft:").unwrap_or(pf_id);
            let pf_path = mc.join(format!("worldgen/placed_feature/{pf_name}.json"));
            let Ok(pf_text) = std::fs::read_to_string(&pf_path) else {
                continue;
            };
            let Ok(pf_json) = serde_json::from_str::<Value>(&pf_text) else {
                continue;
            };
            let cfg = ldr.placed(&pf_json);
            let biomes = biome_map
                .get(&(9, normalize_id(pf_id)))
                .cloned()
                .unwrap_or_default();
            features.push(CompiledPlaced {
                step: 9,
                index,
                cfg,
                biomes: BiomeMask::from_set(&biomes),
            });
        }
        let mut by_step: [Vec<usize>; 11] = std::array::from_fn(|_| Vec::new());
        let mut step9_indices = Vec::new();
        for (i, feat) in features.iter().enumerate() {
            if let Ok(s) = usize::try_from(feat.step)
                && s < by_step.len()
            {
                by_step[s].push(i);
            }
            if feat.step == 9 && !step9_handled_existing(feat.index) {
                step9_indices.push(i);
            }
        }
        let village_features = [
            "acacia",
            "flower_plain",
            "oak",
            "patch_berry_bush",
            "patch_cactus",
            "patch_taiga_grass",
            "pile_hay",
            "pile_ice",
            "pile_melon",
            "pile_pumpkin",
            "pile_snow",
            "pine",
            "spruce",
        ]
        .into_iter()
        .map(|name| {
            let id = normalize_id(name);
            let cfg = ldr.placed(&Value::String(id.clone()));
            (id, cfg)
        })
        .collect();
        Self {
            features,
            by_step,
            step9_indices,
            village_features,
            portals,
        }
    }

    /// Runs generic (data-driven) step 9 features with global index in `[lo, hi)` for chunk `(cx, cz)`.
    pub fn apply_step9_range(
        &self,
        world: &mut DecoGrid<'_>,
        seed: i64,
        min_y: i32,
        height: i32,
        cx: i32,
        cz: i32,
        lo: i32,
        hi: i32,
    ) {
        let present = BiomeMask::from_grid(world.grid);
        self.apply_step9_range_with_biomes(world, seed, min_y, height, cx, cz, lo, hi, &present);
    }

    pub(super) fn apply_step9_range_with_biomes(
        &self,
        world: &mut DecoGrid<'_>,
        seed: i64,
        min_y: i32,
        height: i32,
        cx: i32,
        cz: i32,
        lo: i32,
        hi: i32,
        present: &BiomeMask,
    ) {
        let (trace_on, trace_idx) = tree_trace_state();
        let mut any = false;
        for &fi in &self.step9_indices {
            let idx = self.features[fi].index;
            if idx >= lo && idx < hi {
                any = true;
                break;
            }
        }
        if trace_on {
            let count = self
                .step9_indices
                .iter()
                .filter(|&&fi| {
                    let idx = self.features[fi].index;
                    idx >= lo && idx < hi
                })
                .count();
            eprintln!(
                "s9 range {lo}..{hi}: {} of {} feats",
                count,
                self.by_step[9].len()
            );
        }
        if !any {
            return;
        }
        let origin_x = cx * 16;
        let origin_z = cz * 16;
        let mut rng = WorldgenRandom::new_xoroshiro(0);
        let dec_seed = rng.set_decoration_seed(seed, origin_x, origin_z);
        for &fi in &self.step9_indices {
            let feat = &self.features[fi];
            if feat.index < lo || feat.index >= hi {
                continue;
            }
            if feat.biomes.is_empty() || !feat.biomes.intersects(present) {
                continue;
            }
            rng.set_feature_seed(dec_seed, feat.index, 9);
            if trace_on {
                TRACE_IDX.with(|t| t.set(i32::from(trace_idx == feat.index)));
            }
            eval_placed(
                world,
                &mut rng,
                &feat.cfg,
                0,
                (origin_x, min_y, origin_z),
                min_y,
                height,
                &feat.biomes,
                true,
            );
        }
    }

    pub fn apply_step_chunk(
        &self,
        step: i32,
        seed: i64,
        center_pos: ChunkPos,
        min_y: i32,
        height: i32,
        grid: &mut [Chunk],
        cx: i32,
        cz: i32,
    ) {
        let present = BiomeMask::from_grid(grid);
        let zoom_seed = obfuscate_seed_sha256(seed);
        self.apply_step_chunk_with_biomes(
            step, seed, zoom_seed, center_pos, min_y, height, grid, cx, cz, &present,
        );
    }

    pub(super) fn apply_step_chunk_with_biomes(
        &self,
        step: i32,
        seed: i64,
        zoom_seed: i64,
        center_pos: ChunkPos,
        min_y: i32,
        height: i32,
        grid: &mut [Chunk],
        cx: i32,
        cz: i32,
        present: &BiomeMask,
    ) {
        self.apply_step_chunk_with_biomes_and_heights(
            step, seed, zoom_seed, center_pos, min_y, height, grid, cx, cz, present, None,
        );
    }

    pub(super) fn apply_step_chunk_with_biomes_and_heights(
        &self,
        step: i32,
        seed: i64,
        zoom_seed: i64,
        center_pos: ChunkPos,
        min_y: i32,
        height: i32,
        grid: &mut [Chunk],
        cx: i32,
        cz: i32,
        present: &BiomeMask,
        wg_heights: Option<(&[i32], &[i32])>,
    ) {
        let Ok(step_idx) = usize::try_from(step) else {
            return;
        };
        let Some(indices) = self.by_step.get(step_idx) else {
            return;
        };
        if indices.is_empty() {
            return;
        }
        CURRENT_SEED.with(|s| s.set(seed));
        let dim = (grid.len() as f64).sqrt().round() as i32;
        let half = dim / 2;
        let mut world = DecoGrid {
            dim,
            min_cx: center_pos.x - half,
            min_cz: center_pos.z - half,
            min_y,
            max_y: min_y + height - 1,
            zoom_seed,
            wg_heights,
            grid,
        };
        let origin_x = cx * 16;
        let origin_z = cz * 16;
        let mut rng = WorldgenRandom::new_xoroshiro(0);
        let dec_seed = rng.set_decoration_seed(seed, origin_x, origin_z);
        for &fi in indices {
            let feat = &self.features[fi];
            if !feat.biomes.intersects(present) {
                continue;
            }
            rng.set_feature_seed(dec_seed, feat.index, step);
            eval_placed(
                &mut world,
                &mut rng,
                &feat.cfg,
                0,
                (origin_x, min_y, origin_z),
                min_y,
                height,
                &feat.biomes,
                true,
            );
        }
    }
}

// Debug override: `ZCRAFT_GENERIC_IDX=20,27` forces the generic engine for those step 9 indices.
thread_local! {
    static TRACE_IDX: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
}

pub(crate) fn generic_idx_override(index: i32) -> bool {
    static CACHE: OnceLock<HashSet<i32>> = OnceLock::new();
    let set = CACHE.get_or_init(|| {
        std::env::var("ZCRAFT_GENERIC_IDX")
            .map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect())
            .unwrap_or_default()
    });
    set.contains(&index)
}

fn step9_handled_existing(index: i32) -> bool {
    if generic_idx_override(index) {
        return false;
    }
    matches!(
        index,
        0 | 20 | 25 | 27 | 28 | 30 | 31 | 32 | 33 | 35 | 36 | 54 | 80
    )
}

pub(super) fn eval_placed(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &PlacedCfg,
    pm_idx: usize,
    pos: (i32, i32, i32),
    min_y: i32,
    height: i32,
    biomes: &BiomeMask,
    top_level: bool,
) -> bool {
    if pm_idx >= cfg.placements.len() {
        return place_kind(world, rng, &cfg.feature, pos, min_y, height);
    }
    match &cfg.placements[pm_idx] {
        Pm::Count(prov) => {
            let n = prov.sample(rng).max(0);
            let mut any = false;
            for _ in 0..n {
                any |= eval_placed(
                    world,
                    rng,
                    cfg,
                    pm_idx + 1,
                    pos,
                    min_y,
                    height,
                    biomes,
                    top_level,
                );
            }
            any
        }
        Pm::RarityFilter(chance) => {
            if rng.next_f32() < 1.0_f32 / (*chance as f32) {
                eval_placed(
                    world,
                    rng,
                    cfg,
                    pm_idx + 1,
                    pos,
                    min_y,
                    height,
                    biomes,
                    top_level,
                )
            } else {
                false
            }
        }
        Pm::InSquare => {
            let nx = pos.0 + rng.next_u32_bounded(16) as i32;
            let nz = pos.2 + rng.next_u32_bounded(16) as i32;
            eval_placed(
                world,
                rng,
                cfg,
                pm_idx + 1,
                (nx, pos.1, nz),
                min_y,
                height,
                biomes,
                top_level,
            )
        }
        Pm::HeightRange(hp) => {
            let ny = hp.sample(rng, min_y, height);
            eval_placed(
                world,
                rng,
                cfg,
                pm_idx + 1,
                (pos.0, ny, pos.2),
                min_y,
                height,
                biomes,
                top_level,
            )
        }
        Pm::Heightmap(kind) => {
            let h = world.heightmap(*kind, pos.0, pos.2);
            if TRACE_IDX.with(|t| t.get() != 0) {
                let b = world.get(pos.0, h - 1, pos.2);
                eprintln!(
                    "  hm {pos:?} -> y={h} below={} biome_ok={}",
                    block_name(b),
                    biomes.contains(world.get_biome(pos.0, h, pos.2))
                );
            }
            if h > min_y {
                eval_placed(
                    world,
                    rng,
                    cfg,
                    pm_idx + 1,
                    (pos.0, h, pos.2),
                    min_y,
                    height,
                    biomes,
                    top_level,
                )
            } else {
                false
            }
        }
        Pm::Biome => {
            if !top_level || biomes.contains(world.get_biome(pos.0, pos.1, pos.2)) {
                eval_placed(
                    world,
                    rng,
                    cfg,
                    pm_idx + 1,
                    pos,
                    min_y,
                    height,
                    biomes,
                    top_level,
                )
            } else {
                false
            }
        }
        Pm::BlockPredicateFilter(pred) => {
            let ok = world.test_bpred(pred, pos.0, pos.1, pos.2);
            if TRACE_IDX.with(|t| t.get() != 0) {
                eprintln!("  bpred at {pos:?} -> {ok}");
            }
            if ok {
                eval_placed(
                    world,
                    rng,
                    cfg,
                    pm_idx + 1,
                    pos,
                    min_y,
                    height,
                    biomes,
                    top_level,
                )
            } else {
                false
            }
        }
        Pm::EnvironmentScan {
            dir,
            max_steps,
            target,
            allowed,
        } => {
            let mut p = pos;
            let mut found: Option<(i32, i32, i32)> = None;
            if world.test_bpred(allowed, p.0, p.1, p.2) {
                for _ in 0..*max_steps {
                    if world.test_bpred(target, p.0, p.1, p.2) {
                        found = Some(p);
                        break;
                    }
                    p = (p.0 + dir[0], p.1 + dir[1], p.2 + dir[2]);
                    if p.1 < min_y || p.1 > world.max_y {
                        break;
                    }
                    if !world.test_bpred(allowed, p.0, p.1, p.2) {
                        break;
                    }
                }
                if found.is_none() && world.test_bpred(target, p.0, p.1, p.2) {
                    found = Some(p);
                }
            }
            if drip_trace_enabled()
                && p.0 >= -97
                && p.0 <= -92
                && p.2 >= 93
                && p.2 <= 96
                && matches!(
                    cfg.feature.as_ref(),
                    FeatureKind::Sequence(_)
                        | FeatureKind::Speleothem(_)
                        | FeatureKind::SimpleBlock { .. }
                )
            {
                eprintln!(
                    "env_scan dtrace start {:?} dir {:?} -> found {:?}",
                    pos, dir, found
                );
            }
            if let Some(q) = found {
                eval_placed(
                    world,
                    rng,
                    cfg,
                    pm_idx + 1,
                    q,
                    min_y,
                    height,
                    biomes,
                    top_level,
                )
            } else {
                false
            }
        }
        Pm::SurfaceRelativeThreshold {
            heightmap,
            min_inclusive,
            max_inclusive,
        } => {
            let surface = world.heightmap(*heightmap, pos.0, pos.2);
            let min_yv = surface as i64 + *min_inclusive as i64;
            let max_yv = surface as i64 + *max_inclusive as i64;
            if min_yv <= pos.1 as i64 && (pos.1 as i64) <= max_yv {
                eval_placed(
                    world,
                    rng,
                    cfg,
                    pm_idx + 1,
                    pos,
                    min_y,
                    height,
                    biomes,
                    top_level,
                )
            } else {
                false
            }
        }
        Pm::RandomOffset(offsets) => {
            let [x, y, z] = &offsets[rng.next_u32_bounded(offsets.len() as u32) as usize];
            let p = (
                pos.0 + x.sample(rng),
                pos.1 + y.sample(rng),
                pos.2 + z.sample(rng),
            );
            eval_placed(
                world,
                rng,
                cfg,
                pm_idx + 1,
                p,
                min_y,
                height,
                biomes,
                top_level,
            )
        }
        Pm::Offset { x, y, z } => {
            let nx = pos.0 + x.sample(rng);
            let ny = pos.1 + y.sample(rng);
            let nz = pos.2 + z.sample(rng);
            eval_placed(
                world,
                rng,
                cfg,
                pm_idx + 1,
                (nx, ny, nz),
                min_y,
                height,
                biomes,
                top_level,
            )
        }
        Pm::RandomChance(chance) => {
            if rng.next_f32() < *chance {
                eval_placed(
                    world,
                    rng,
                    cfg,
                    pm_idx + 1,
                    pos,
                    min_y,
                    height,
                    biomes,
                    top_level,
                )
            } else {
                false
            }
        }
        Pm::NoiseThresholdCount {
            noise_level,
            below,
            above,
        } => {
            let noise =
                biome_info_noise().sample(pos.0 as f64 / 200.0, pos.2 as f64 / 200.0) as f64;
            let count = if noise < *noise_level { *below } else { *above };
            let mut any = false;
            for _ in 0..count.max(0) {
                any |= eval_placed(
                    world,
                    rng,
                    cfg,
                    pm_idx + 1,
                    pos,
                    min_y,
                    height,
                    biomes,
                    top_level,
                );
            }
            any
        }
        Pm::NoiseBasedCount {
            ratio,
            factor,
            offset,
        } => {
            let noise =
                biome_info_noise().sample(pos.0 as f64 / *factor, pos.2 as f64 / *factor) as f64;
            let count = ((noise + *offset) * *ratio as f64).ceil() as i32;
            let mut any = false;
            for _ in 0..count.max(0) {
                any |= eval_placed(
                    world,
                    rng,
                    cfg,
                    pm_idx + 1,
                    pos,
                    min_y,
                    height,
                    biomes,
                    top_level,
                );
            }
            any
        }
        Pm::SurfaceWaterDepthFilter(max_depth) => {
            let ocean = world.heightmap(HmKind::OceanFloor, pos.0, pos.2);
            let surface = world.heightmap(HmKind::WorldSurface, pos.0, pos.2);
            if surface - ocean <= *max_depth {
                eval_placed(
                    world,
                    rng,
                    cfg,
                    pm_idx + 1,
                    pos,
                    min_y,
                    height,
                    biomes,
                    top_level,
                )
            } else {
                false
            }
        }
    }
}

pub(super) fn place_kind(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    kind: &FeatureKind,
    pos: (i32, i32, i32),
    min_y: i32,
    height: i32,
) -> bool {
    match kind {
        FeatureKind::Noop => true,
        FeatureKind::Tree(cfg) => {
            super::overworld_tree::place_tree(world, rng, cfg, pos, min_y, min_y + height - 1)
        }
        FeatureKind::FallenTree(cfg) => {
            super::overworld_tree::place_fallen_tree(world, rng, cfg, pos)
        }
        FeatureKind::HugeMushroom(cfg) => super::overworld_tree::place_huge_mushroom(
            world,
            rng,
            cfg,
            pos,
            min_y,
            min_y + height - 1,
        ),
        FeatureKind::SculkPatch(cfg) => place_sculk_patch(world, rng, cfg, pos),
        FeatureKind::Geode(cfg) => place_geode(world, rng, cfg, pos),
        FeatureKind::Speleothem(cfg) => place_speleothem(world, rng, cfg, pos),
        FeatureKind::SpeleothemCluster(cfg) => place_speleothem_cluster(world, rng, cfg, pos),
        FeatureKind::LargeDripstone(cfg) => place_large_dripstone(world, rng, cfg, pos),
        FeatureKind::BlockBlob {
            state,
            can_place_on,
        } => place_block_blob(world, rng, *state, can_place_on, pos, min_y),
        FeatureKind::BlueIce => place_blue_ice(world, rng, pos),
        FeatureKind::Spike {
            state,
            can_place_on,
            can_replace,
        } => place_spike(world, rng, *state, can_place_on, can_replace, pos, min_y),
        FeatureKind::Iceberg { state } => place_iceberg(world, rng, *state, pos, 63),
        FeatureKind::Lake(cfg) => place_lake(world, rng, cfg, pos, min_y),
        FeatureKind::RootSystem(cfg) => place_root_system(world, rng, cfg, pos, min_y, height),
        FeatureKind::SimpleBlock { provider } => place_simple_block(world, rng, provider, pos),
        FeatureKind::BlockColumn(cfg) => place_block_column(world, rng, cfg, pos),
        FeatureKind::Vines => place_vines(world, pos),
        FeatureKind::Multiface(cfg) => place_multiface(world, rng, cfg, pos),
        FeatureKind::Sequence(items) => {
            for item in items {
                if !eval_placed(
                    world,
                    rng,
                    item,
                    0,
                    pos,
                    min_y,
                    height,
                    BiomeMask::empty_ref(),
                    false,
                ) {
                    return false;
                }
            }
            true
        }
        FeatureKind::SimpleRandomSelector(items) => {
            if items.is_empty() {
                return false;
            }
            let idx = rng.next_u32_bounded(items.len() as u32) as usize;
            eval_placed(
                world,
                rng,
                &items[idx],
                0,
                pos,
                min_y,
                height,
                BiomeMask::empty_ref(),
                false,
            )
        }
        FeatureKind::RandomBooleanSelector { t, f } => {
            let pick = rng.next_bool();
            eval_placed(
                world,
                rng,
                if pick { t } else { f },
                0,
                pos,
                min_y,
                height,
                BiomeMask::empty_ref(),
                false,
            )
        }
        FeatureKind::WeightedRandomSelector(items) => {
            let total: i32 = items.iter().map(|(_, w)| *w).sum();
            if total <= 0 {
                return false;
            }
            let mut sel = rng.next_u32_bounded(total as u32) as i32;
            for (pf, w) in items {
                sel -= *w;
                if sel < 0 {
                    return eval_placed(
                        world,
                        rng,
                        pf,
                        0,
                        pos,
                        min_y,
                        height,
                        BiomeMask::empty_ref(),
                        false,
                    );
                }
            }
            false
        }
        FeatureKind::RandomSelector { features, default } => {
            for (pf, chance) in features {
                if rng.next_f32() < *chance {
                    return eval_placed(
                        world,
                        rng,
                        pf,
                        0,
                        pos,
                        min_y,
                        height,
                        BiomeMask::empty_ref(),
                        false,
                    );
                }
            }
            eval_placed(
                world,
                rng,
                default,
                0,
                pos,
                min_y,
                height,
                BiomeMask::empty_ref(),
                false,
            )
        }
        FeatureKind::Extra(extra) => extra.place(world, rng, pos),
        FeatureKind::Overlay(items) => {
            let mut any = false;
            for item in items {
                any |= eval_placed(
                    world,
                    rng,
                    item,
                    0,
                    pos,
                    min_y,
                    height,
                    BiomeMask::empty_ref(),
                    false,
                );
            }
            any
        }
    }
}

// ---------------------------------------------------------------------------
// Individual feature implementations
// ---------------------------------------------------------------------------

#[inline]
pub(super) fn is_air(id: u32) -> bool {
    DecoGrid::is_air_state(id)
}

#[inline]
pub(super) fn is_water(id: u32) -> bool {
    let (start, end) = water_state_range();
    id >= start && id < end
}

#[inline]
fn is_lava(id: u32) -> bool {
    let (start, end) = lava_state_range();
    id >= start && id < end
}

fn is_fluid(id: u32) -> bool {
    GameRegistries::global().is_fluid_state(id)
}

fn solid_block(id: u32) -> bool {
    !is_air(id) && !GameRegistries::global().is_fluid_state(id)
}

// ----- Geode ---------------------------------------------------------------

fn geode_noise(seed: i64) -> super::noise::NormalNoise {
    // NormalNoise.createParity(-4, [1.0]) with `new WorldgenRandom(new LegacyRandomSource(seed))`.
    let layer_dev = 0.2702247831245211_f64;
    let target = 1.0_f64 / 3.0;
    let new_norm = target / (layer_dev * std::f64::consts::SQRT_2);
    let old_norm = 0.5 * (1.0 / 3.0) / 0.2;
    let base_amplitude = old_norm / new_norm;
    let rng = super::noise::VanillaRandom::Legacy(super::noise::LegacyRandomSource::new(seed));
    super::noise::NormalNoise::from_vanilla_random(rng, -4, base_amplitude, 1, &[1.0])
}

fn place_geode(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &GeodeCfg,
    origin: (i32, i32, i32),
) -> bool {
    let seed = world_seed_of(world);
    let noise = geode_noise(seed);
    let num_points = cfg.distribution_points.sample(rng);
    let mut points: Vec<((i32, i32, i32), i32)> = Vec::new();
    let mut crack_points: Vec<(i32, i32, i32)> = Vec::new();
    let outer_max = match &cfg.outer_wall_distance {
        IntProv::Uniform { max, .. } => *max,
        IntProv::Const(v) => *v,
        _ => 6,
    };
    let crack_size_adjustment = num_points as f64 / outer_max as f64;
    let inner_air = 1.0 / cfg.layer_filling.sqrt();
    let innermost_block_layer = 1.0 / (cfg.layer_inner + crack_size_adjustment).sqrt();
    let inner_crust = 1.0 / (cfg.layer_middle + crack_size_adjustment).sqrt();
    let outer_crust = 1.0 / (cfg.layer_outer + crack_size_adjustment).sqrt();
    let crack_size = 1.0
        / (cfg.base_crack_size
            + rng.next_f64() / 2.0
            + if num_points > 3 {
                crack_size_adjustment
            } else {
                0.0
            })
        .sqrt();
    let should_generate_crack = rng.next_f32() < cfg.crack_chance;
    let mut num_invalid = 0;

    for _ in 0..num_points {
        let x = cfg.outer_wall_distance.sample(rng);
        let y = cfg.outer_wall_distance.sample(rng);
        let z = cfg.outer_wall_distance.sample(rng);
        let p = (origin.0 + x, origin.1 + y, origin.2 + z);
        let state = world.get(p.0, p.1, p.2);
        if is_air(state) || cfg.invalid_blocks.contains(&state) {
            num_invalid += 1;
            if num_invalid > cfg.invalid_blocks_threshold {
                return false;
            }
        }
        let off = cfg.point_offset.sample(rng);
        points.push((p, off));
    }

    if should_generate_crack {
        let offset_index = rng.next_u32_bounded(4) as i32;
        let crack_offset = num_points * 2 + 1;
        let (dx, dz) = match offset_index {
            0 => (crack_offset, 0),
            1 => (0, crack_offset),
            2 => (crack_offset, crack_offset),
            _ => (0, 0),
        };
        crack_points.push((origin.0 + dx, origin.1 + 7, origin.2 + dz));
        crack_points.push((origin.0 + dx, origin.1 + 5, origin.2 + dz));
        crack_points.push((origin.0 + dx, origin.1 + 1, origin.2 + dz));
    }

    let mut potential: Vec<(i32, i32, i32)> = Vec::new();
    let can_replace = |s: u32| !cfg.cannot_replace.contains(&s);
    let min_x = origin.0 + cfg.min_gen_offset;
    let max_x = origin.0 + cfg.max_gen_offset;
    let min_y = origin.1 + cfg.min_gen_offset;
    let max_y = origin.1 + cfg.max_gen_offset;
    let min_z = origin.2 + cfg.min_gen_offset;
    let max_z = origin.2 + cfg.max_gen_offset;

    for z in min_z..=max_z {
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let noise_offset =
                    noise.sample(x as f64, y as f64, z as f64) * cfg.noise_multiplier;
                let mut dist_sum_shell = 0.0;
                for &(p, off) in &points {
                    let d = ((x - p.0) as f64).powi(2)
                        + ((y - p.1) as f64).powi(2)
                        + ((z - p.2) as f64).powi(2);
                    dist_sum_shell += 1.0 / (d + off as f64).sqrt() + noise_offset;
                }
                if dist_sum_shell
                    .partial_cmp(&outer_crust)
                    .is_none_or(|o| o != std::cmp::Ordering::Less)
                {
                    if dist_sum_shell >= inner_air {
                        let s = world.get(x, y, z);
                        if can_replace(s) {
                            world.set(x, y, z, cfg.filling);
                        }
                    } else {
                        let mut dist_sum_crack = 0.0;
                        for &cp in &crack_points {
                            let d = ((x - cp.0) as f64).powi(2)
                                + ((y - cp.1) as f64).powi(2)
                                + ((z - cp.2) as f64).powi(2);
                            dist_sum_crack +=
                                1.0 / (d + cfg.crack_point_offset as f64).sqrt() + noise_offset;
                        }
                        if should_generate_crack && dist_sum_crack >= crack_size {
                            let s = world.get(x, y, z);
                            if can_replace(s) {
                                world.set(x, y, z, 0);
                            }
                        } else if dist_sum_shell >= innermost_block_layer {
                            let use_alt = rng.next_f32() < cfg.use_alternate_layer0_chance as f32;
                            let st = if use_alt {
                                cfg.alternate_inner
                            } else {
                                cfg.inner
                            };
                            let s = world.get(x, y, z);
                            if can_replace(s) {
                                world.set(x, y, z, st);
                            }
                            if (!cfg.placements_require_layer0_alternate || use_alt)
                                && rng.next_f32() < cfg.use_potential_placements_chance as f32
                            {
                                potential.push((x, y, z));
                            }
                        } else if dist_sum_shell >= inner_crust {
                            let s = world.get(x, y, z);
                            if can_replace(s) {
                                world.set(x, y, z, cfg.middle);
                            }
                        } else if dist_sum_shell >= outer_crust {
                            let s = world.get(x, y, z);
                            if can_replace(s) {
                                world.set(x, y, z, cfg.outer);
                            }
                        }
                    }
                }
            }
        }
    }

    let directions: [(i32, i32, i32); 6] = [
        (0, -1, 0),
        (0, 1, 0),
        (0, 0, -1),
        (0, 0, 1),
        (-1, 0, 0),
        (1, 0, 0),
    ];
    if cfg.inner_placements.is_empty() {
        return true;
    }
    let water_source = st_props("minecraft:water", &[("level", "0")]);
    for &crystal_pos in &potential {
        let base_state = cfg.inner_placements
            [rng.next_u32_bounded(cfg.inner_placements.len().max(1) as u32) as usize];
        let name = GameRegistries::global()
            .block_name_from_state(base_state)
            .unwrap_or_default();
        let facing_dir = |dir: u8| -> &'static str {
            match dir {
                0 => "down",
                1 => "up",
                2 => "north",
                3 => "south",
                4 => "west",
                _ => "east",
            }
        };
        for (di, d) in directions.iter().enumerate() {
            let place_pos = (
                crystal_pos.0 + d.0,
                crystal_pos.1 + d.1,
                crystal_pos.2 + d.2,
            );
            let place_state = world.get(place_pos.0, place_pos.1, place_pos.2);
            let state = st_props(
                &name,
                &[
                    ("facing", facing_dir(di as u8)),
                    (
                        "waterlogged",
                        if place_state == water_source {
                            "true"
                        } else {
                            "false"
                        },
                    ),
                ],
            );
            if (place_state == 0 || place_state == water_source) && can_replace(place_state) {
                world.set(place_pos.0, place_pos.1, place_pos.2, state);
                break;
            }
        }
    }
    true
}

/// Retrieves the seed used for the current decoration grid via a thread-local set by
/// `apply_step_chunk` (fallback 0 for direct unit calls).
fn world_seed_of(world: &DecoGrid<'_>) -> i64 {
    let _ = world;
    CURRENT_SEED.with(|s| s.get())
}

thread_local! {
    static CURRENT_SEED: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

// ----- Speleothem ----------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum SpeleoDir {
    Up,
    Down,
}

impl SpeleoDir {
    fn delta(self) -> (i32, i32, i32) {
        match self {
            SpeleoDir::Up => (0, 1, 0),
            SpeleoDir::Down => (0, -1, 0),
        }
    }
    fn opposite(self) -> Self {
        match self {
            SpeleoDir::Up => SpeleoDir::Down,
            SpeleoDir::Down => SpeleoDir::Up,
        }
    }
    fn name(self) -> &'static str {
        match self {
            SpeleoDir::Up => "up",
            SpeleoDir::Down => "down",
        }
    }
}

fn speleo_is_base(state: u32, base_block: u32, replaceable: &[u32]) -> bool {
    state == base_block || replaceable.contains(&state)
}

fn speleo_place_base_if_possible(
    world: &mut DecoGrid<'_>,
    pos: (i32, i32, i32),
    base_block: u32,
    replaceable: &[u32],
) -> bool {
    let state = world.get(pos.0, pos.1, pos.2);
    if replaceable.contains(&state) {
        world.set(pos.0, pos.1, pos.2, base_block);
        true
    } else {
        false
    }
}

fn grow_speleothem(
    world: &mut DecoGrid<'_>,
    start: (i32, i32, i32),
    dir: SpeleoDir,
    height: i32,
    merged_tip: bool,
    base_block: u32,
    pointed_block: u32,
    replaceable: &[u32],
) {
    let od = dir.opposite().delta();
    let support = world.get(start.0 + od.0, start.1 + od.1, start.2 + od.2);
    if !speleo_is_base(support, base_block, replaceable) {
        return;
    }
    let pointed_name = GameRegistries::global()
        .block_name_from_state(pointed_block)
        .unwrap_or_else(|| "minecraft:pointed_dripstone".to_owned());
    let mut pos = start;
    for i in 0..height {
        let thickness = if i == height - 1 {
            if merged_tip { "tip_merge" } else { "tip" }
        } else if i == height - 2 {
            "frustum"
        } else if i == 0 {
            "base"
        } else {
            "middle"
        };
        let waterlogged = is_water(world.get(pos.0, pos.1, pos.2));
        let state = st_props(
            &pointed_name,
            &[
                ("thickness", thickness),
                ("vertical_direction", dir.name()),
                ("waterlogged", if waterlogged { "true" } else { "false" }),
            ],
        );
        world.set(pos.0, pos.1, pos.2, state);
        let d = dir.delta();
        pos = (pos.0 + d.0, pos.1 + d.1, pos.2 + d.2);
    }
}

fn place_speleothem(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &SpeleothemCfg,
    origin: (i32, i32, i32),
) -> bool {
    let can_place_above = speleo_is_base(
        world.get(origin.0, origin.1 + 1, origin.2),
        cfg.base_block,
        &cfg.replaceable,
    );
    let can_place_below = speleo_is_base(
        world.get(origin.0, origin.1 - 1, origin.2),
        cfg.base_block,
        &cfg.replaceable,
    );
    if drip_trace_enabled()
        && origin.0 >= -100
        && origin.0 <= -64
        && origin.2 >= 76
        && origin.2 <= 118
    {
        eprintln!(
            "speleothem origin {:?} above {:?} below {:?}",
            origin,
            world.get(origin.0, origin.1 + 1, origin.2),
            world.get(origin.0, origin.1 - 1, origin.2)
        );
    }
    let dir = if can_place_above && can_place_below {
        if rng.next_bool() {
            SpeleoDir::Down
        } else {
            SpeleoDir::Up
        }
    } else if can_place_above {
        SpeleoDir::Down
    } else if can_place_below {
        SpeleoDir::Up
    } else {
        return false;
    };
    let od = dir.opposite().delta();
    let root = (origin.0 + od.0, origin.1 + od.1, origin.2 + od.2);
    create_patch_of_base_blocks(world, rng, cfg, root);
    let d = dir.delta();
    let beyond = (origin.0 + d.0, origin.1 + d.1, origin.2 + d.2);
    let beyond_state = world.get(beyond.0, beyond.1, beyond.2);
    let height =
        if rng.next_f32() < cfg.chance_taller && (is_air(beyond_state) || is_water(beyond_state)) {
            2
        } else {
            1
        };
    grow_speleothem(
        world,
        origin,
        dir,
        height,
        false,
        cfg.base_block,
        cfg.pointed_block,
        &cfg.replaceable,
    );
    true
}

fn create_patch_of_base_blocks(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &SpeleothemCfg,
    pos: (i32, i32, i32),
) {
    speleo_place_base_if_possible(world, pos, cfg.base_block, &cfg.replaceable);
    let directions: [(i32, i32, i32); 4] = [(0, 0, -1), (1, 0, 0), (0, 0, 1), (-1, 0, 0)];
    for d in directions {
        if rng
            .next_f32()
            .partial_cmp(&cfg.chance_directional_spread)
            .is_none_or(|o| o != std::cmp::Ordering::Greater)
        {
            let p1 = (pos.0 + d.0, pos.1, pos.2 + d.2);
            speleo_place_base_if_possible(world, p1, cfg.base_block, &cfg.replaceable);
            if rng
                .next_f32()
                .partial_cmp(&cfg.chance_spread_radius2)
                .is_none_or(|o| o != std::cmp::Ordering::Greater)
            {
                let rd = random_direction(rng);
                let p2 = (p1.0 + rd.0, p1.1 + rd.1, p1.2 + rd.2);
                speleo_place_base_if_possible(world, p2, cfg.base_block, &cfg.replaceable);
                if rng
                    .next_f32()
                    .partial_cmp(&cfg.chance_spread_radius3)
                    .is_none_or(|o| o != std::cmp::Ordering::Greater)
                {
                    let rd2 = random_direction(rng);
                    let p3 = (p2.0 + rd2.0, p2.1 + rd2.1, p2.2 + rd2.2);
                    speleo_place_base_if_possible(world, p3, cfg.base_block, &cfg.replaceable);
                }
            }
        }
    }
}

fn random_direction(rng: &mut WorldgenRandom) -> (i32, i32, i32) {
    const DIRS: [(i32, i32, i32); 6] = [
        (0, -1, 0),
        (0, 1, 0),
        (0, 0, -1),
        (0, 0, 1),
        (-1, 0, 0),
        (1, 0, 0),
    ];
    DIRS[rng.next_u32_bounded(6) as usize]
}

fn speleo_height(xz_dist: f64, radius: f64, scale: f64, bluntness: f64) -> f64 {
    let mut d = xz_dist;
    if d < bluntness {
        d = bluntness;
    }
    let r = d / radius * 0.384;
    let part1 = 0.75 * java_pow(r, 1.3333333333333333);
    let part2 = java_pow(r, 0.6666666666666666);
    let part3 = 0.3333333333333333 * r.ln();
    let h = scale * (part1 - part2 - part3);
    let h = h.max(0.0);
    h / 0.384 * radius
}

fn speleo_is_circle_mostly_embedded(
    world: &DecoGrid<'_>,
    center: (i32, i32, i32),
    radius: i32,
) -> bool {
    let c = world.get(center.0, center.1, center.2);
    if is_air(c) || is_water(c) || is_lava(c) {
        return false;
    }
    let angle_increment = 6.0_f32 / radius as f32;
    let mut angle = 0.0_f32;
    while angle < std::f32::consts::PI * 2.0 {
        let dx = (mth_cos(angle) * radius as f32) as i32;
        let dz = (mth_sin(angle) * radius as f32) as i32;
        let s = world.get(center.0 + dx, center.1, center.2 + dz);
        if is_air(s) || is_water(s) || is_lava(s) {
            return false;
        }
        angle += angle_increment;
    }
    true
}

struct ColumnData {
    floor: Option<i32>,
    ceiling: Option<i32>,
    /// Present only when both floor and ceiling are present.
    height: Option<i32>,
}

fn column_create(floor: Option<i32>, ceiling: Option<i32>) -> ColumnData {
    let height = match (floor, ceiling) {
        (Some(f), Some(c)) => Some(c - f - 1),
        _ => None,
    };
    ColumnData {
        floor,
        ceiling,
        height,
    }
}

fn column_scan(
    world: &DecoGrid<'_>,
    pos: (i32, i32, i32),
    search_range: i32,
    inside: &dyn Fn(u32) -> bool,
    valid_edge: &dyn Fn(u32) -> bool,
) -> Option<ColumnData> {
    let start = world.get(pos.0, pos.1, pos.2);
    if !inside(start) {
        return None;
    }
    let scan_dir = |dy: i32| -> Option<i32> {
        let mut y = pos.1;
        let mut i = 1;
        while i < search_range && inside(world.get(pos.0, y, pos.2)) {
            y += dy;
            i += 1;
        }
        let s = world.get(pos.0, y, pos.2);
        if valid_edge(s) { Some(y) } else { None }
    };
    let ceiling = scan_dir(1);
    let floor = scan_dir(-1);
    Some(column_create(floor, ceiling))
}

fn place_speleothem_cluster(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &SpeleothemClusterCfg,
    origin: (i32, i32, i32),
) -> bool {
    if drip_trace_enabled()
        && origin.0 >= -100
        && origin.0 <= -64
        && origin.2 >= 76
        && origin.2 <= 118
    {
        eprintln!(
            "cluster origin {:?} state {:?}",
            origin,
            world.get(origin.0, origin.1, origin.2)
        );
    }
    let os = world.get(origin.0, origin.1, origin.2);
    if !(is_air(os) || is_water(os)) {
        return false;
    }
    let height = cfg.height.sample(rng);
    let wetness = cfg.wetness.sample(rng);
    let density = cfg.density.sample(rng);
    let x_radius = cfg.radius.sample(rng);
    let z_radius = cfg.radius.sample(rng);
    for dx in -x_radius..=x_radius {
        for dz in -z_radius..=z_radius {
            let chance = speleo_chance_stalagmite_stalactite(cfg, x_radius, z_radius, dx, dz);
            let pos = (origin.0 + dx, origin.1, origin.2 + dz);
            speleo_place_column(
                world, rng, cfg, pos, dx, dz, wetness, chance, height, density,
            );
        }
    }
    true
}

fn speleo_chance_stalagmite_stalactite(
    cfg: &SpeleothemClusterCfg,
    x_radius: i32,
    z_radius: i32,
    dx: i32,
    dz: i32,
) -> f64 {
    let x_edge = x_radius - dx.abs();
    let z_edge = z_radius - dz.abs();
    let dist_edge = x_edge.min(z_edge);
    mth_clamped_map_f64(
        dist_edge as f64,
        0.0,
        cfg.max_distance_from_edge as f64,
        cfg.chance_at_max_distance as f64,
        1.0,
    )
}

fn speleo_get_height(
    rng: &mut WorldgenRandom,
    cfg: &SpeleothemClusterCfg,
    dx: i32,
    dz: i32,
    density: f32,
    max_height: i32,
) -> i32 {
    if rng.next_f32() > density {
        return 0;
    }
    let dist = dx.abs() + dz.abs();
    let mean = mth_clamped_map_f32(
        dist as f32,
        0.0,
        cfg.max_distance_from_center_bias as f32,
        max_height as f32 / 2.0,
        0.0,
    );
    let val = mean + (rng.next_gaussian() as f32) * cfg.height_deviation as f32;
    let clamped = val.clamp(0.0, max_height as f32);
    clamped as i32
}

fn speleo_place_column(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &SpeleothemClusterCfg,
    pos: (i32, i32, i32),
    dx: i32,
    dz: i32,
    chance_water: f32,
    chance_stal: f64,
    cluster_height: i32,
    density: f32,
) {
    let inside = |s: u32| is_air(s) || is_water(s);
    let edge = |s: u32| !is_air(s) && !is_water(s);
    let Some(mut column) = column_scan(
        world,
        pos,
        cfg.floor_to_ceiling_search_range,
        &inside,
        &edge,
    ) else {
        return;
    };
    if column.ceiling.is_none() && column.floor.is_none() {
        return;
    }
    let ceiling = column.ceiling;
    let base_floor = column.floor;
    let want_pool = rng.next_f32() < chance_water;
    if want_pool
        && let Some(fy) = base_floor
        && speleo_can_place_pool(world, cfg, (pos.0, fy, pos.2))
    {
        column = column_create(Some(fy - 1), ceiling);
        let water = st_props("minecraft:water", &[("level", "0")]);
        world.set(pos.0, fy, pos.2, water);
    }
    let floor = column.floor;
    let want_stalactite = rng.next_f64() < chance_stal;
    let mut stalactite_height = 0;
    if let Some(cy) = ceiling
        && want_stalactite
        && !is_lava(world.get(pos.0, cy, pos.2))
    {
        let thickness = cfg.layer_thickness.sample(rng);
        replace_blocks_with_base_blocks(world, cfg, (pos.0, cy, pos.2), thickness, (0, 1, 0));
        let max_height = if let Some(fy) = floor {
            cluster_height.min(cy - fy)
        } else {
            cluster_height
        };
        stalactite_height = speleo_get_height(rng, cfg, dx, dz, density, max_height);
    }
    let want_stalagmite = rng.next_f64() < chance_stal;
    let mut stalagmite_height = 0;
    if let Some(fy) = floor
        && want_stalagmite
        && !is_lava(world.get(pos.0, fy, pos.2))
    {
        let thickness = cfg.layer_thickness.sample(rng);
        replace_blocks_with_base_blocks(world, cfg, (pos.0, fy, pos.2), thickness, (0, -1, 0));
        if ceiling.is_some() {
            let diff = random_between_inclusive(
                rng,
                -cfg.max_stalagmite_stalactite_height_diff,
                cfg.max_stalagmite_stalactite_height_diff,
            );
            stalagmite_height = (stalactite_height + diff).max(0);
        } else {
            stalagmite_height = speleo_get_height(rng, cfg, dx, dz, density, cluster_height);
        }
    }
    let (actual_stalactite, actual_stalagmite) = if let (Some(cy), Some(fy)) = (ceiling, floor)
        && cy - stalactite_height <= fy + stalagmite_height
    {
        let lowest = (cy - stalactite_height).max(fy + 1);
        let highest = (fy + stalagmite_height).min(cy - 1);
        let actual_bottom = random_between_inclusive(rng, lowest, highest + 1);
        let actual_top = actual_bottom - 1;
        (cy - actual_bottom, actual_top - fy)
    } else {
        (stalactite_height, stalagmite_height)
    };
    let merge_tips = rng.next_bool()
        && actual_stalactite > 0
        && actual_stalagmite > 0
        && column.height.is_some()
        && actual_stalactite + actual_stalagmite == column.height.unwrap();
    if let Some(cy) = ceiling {
        grow_speleothem(
            world,
            (pos.0, cy - 1, pos.2),
            SpeleoDir::Down,
            actual_stalactite,
            merge_tips,
            cfg.base_block,
            cfg.pointed_block,
            &cfg.replaceable,
        );
    }
    if let Some(fy) = floor {
        grow_speleothem(
            world,
            (pos.0, fy + 1, pos.2),
            SpeleoDir::Up,
            actual_stalagmite,
            merge_tips,
            cfg.base_block,
            cfg.pointed_block,
            &cfg.replaceable,
        );
    }
}

fn speleo_can_be_adjacent_to_water(world: &DecoGrid<'_>, pos: (i32, i32, i32)) -> bool {
    let s = world.get(pos.0, pos.1, pos.2);
    if is_water(s) {
        return true;
    }
    let name = GameRegistries::global().block_name_from_state(s);
    matches!(
        name.as_deref(),
        Some("minecraft:stone")
            | Some("minecraft:granite")
            | Some("minecraft:diorite")
            | Some("minecraft:andesite")
            | Some("minecraft:tuff")
            | Some("minecraft:deepslate")
    )
}

fn speleo_can_place_pool(
    world: &DecoGrid<'_>,
    cfg: &SpeleothemClusterCfg,
    pos: (i32, i32, i32),
) -> bool {
    let state = world.get(pos.0, pos.1, pos.2);
    if is_water(state) || state == cfg.base_block || state == cfg.pointed_block {
        return false;
    }
    if is_water(world.get(pos.0, pos.1 + 1, pos.2)) {
        return false;
    }
    for d in [(0, 0, -1), (1, 0, 0), (0, 0, 1), (-1, 0, 0)] {
        if !speleo_can_be_adjacent_to_water(world, (pos.0 + d.0, pos.1, pos.2 + d.2)) {
            return false;
        }
    }
    speleo_can_be_adjacent_to_water(world, (pos.0, pos.1 - 1, pos.2))
}

fn replace_blocks_with_base_blocks(
    world: &mut DecoGrid<'_>,
    cfg: &SpeleothemClusterCfg,
    first: (i32, i32, i32),
    max_count: i32,
    dir: (i32, i32, i32),
) {
    let mut p = first;
    for _ in 0..max_count {
        if !speleo_place_base_if_possible(world, p, cfg.base_block, &cfg.replaceable) {
            return;
        }
        p = (p.0 + dir.0, p.1 + dir.1, p.2 + dir.2);
    }
}

// ----- Large dripstone -----------------------------------------------------

struct LargeDripstone {
    root: (i32, i32, i32),
    pointing_up: bool,
    radius: i32,
    bluntness: f64,
    scale: f64,
}

#[derive(Clone, Copy)]
struct WindOffsetter {
    origin_y: i32,
    wind_x: f64,
    wind_z: f64,
    max_offset: i32,
    active: bool,
}

impl WindOffsetter {
    fn none() -> Self {
        Self {
            origin_y: 0,
            wind_x: 0.0,
            wind_z: 0.0,
            max_offset: 0,
            active: false,
        }
    }
    fn new(
        origin_y: i32,
        rng: &mut WorldgenRandom,
        wind_speed: &FloatProv,
        max_offset: i32,
    ) -> Self {
        let speed = wind_speed.sample(rng);
        let direction = rng.next_f32() * std::f32::consts::PI;
        Self {
            origin_y,
            wind_x: (mth_cos(direction) * speed) as f64,
            wind_z: (mth_sin(direction) * speed) as f64,
            max_offset,
            active: true,
        }
    }
    fn offset(&self, pos: (i32, i32, i32)) -> (i32, i32, i32) {
        if !self.active {
            return pos;
        }
        let dy = (self.origin_y - pos.1) as f64;
        let tx = self.wind_x * dy;
        let tz = self.wind_z * dy;
        let dx = (tx.floor() as i32).clamp(-self.max_offset, self.max_offset);
        let dz = (tz.floor() as i32).clamp(-self.max_offset, self.max_offset);
        (pos.0 + dx, pos.1, pos.2 + dz)
    }
}

impl LargeDripstone {
    fn height_at_radius(&self, r: f32) -> i32 {
        speleo_height(r as f64, self.radius as f64, self.scale, self.bluntness) as i32
    }
    fn height(&self) -> i32 {
        self.height_at_radius(0.0)
    }
    fn suitable_for_wind(&self, min_radius: i32, min_bluntness: f32) -> bool {
        self.radius >= min_radius && self.bluntness >= min_bluntness as f64
    }
    fn move_back_until_base_inside(&mut self, world: &DecoGrid<'_>, wind: &WindOffsetter) -> bool {
        while self.radius > 1 {
            let mut new_root = self.root;
            let max_tries = 10.min(self.height());
            for _ in 0..max_tries {
                if is_lava(world.get(new_root.0, new_root.1, new_root.2)) {
                    return false;
                }
                if speleo_is_circle_mostly_embedded(world, wind.offset(new_root), self.radius) {
                    self.root = new_root;
                    return true;
                }
                new_root.1 += if self.pointing_up { -1 } else { 1 };
            }
            self.radius /= 2;
        }
        false
    }
    fn place_blocks(
        &self,
        world: &mut DecoGrid<'_>,
        rng: &mut WorldgenRandom,
        wind: &WindOffsetter,
    ) {
        let dripstone = st("minecraft:dripstone_block");
        let base_stone = tag_states("minecraft:base_stone_overworld");
        for dx in -self.radius..=self.radius {
            for dz in -self.radius..=self.radius {
                let cur_r = ((dx * dx + dz * dz) as f32).sqrt();
                if cur_r > self.radius as f32 {
                    continue;
                }
                let mut height = self.height_at_radius(cur_r);
                if height > 0 {
                    if rng.next_f32() < 0.2 {
                        height = (height as f32 * (0.8_f32 + rng.next_f32() * 0.2_f32)) as i32;
                    }
                    let mut pos = (self.root.0 + dx, self.root.1, self.root.2 + dz);
                    let mut has_been_out = false;
                    let max_y = if self.pointing_up {
                        world.heightmap(HmKind::WorldSurfaceWg, pos.0, pos.2)
                    } else {
                        i32::MAX
                    };
                    for _ in 0..height {
                        if pos.1 >= max_y {
                            break;
                        }
                        let wp = wind.offset(pos);
                        let s = world.get(wp.0, wp.1, wp.2);
                        if is_air(s) || is_water(s) || is_lava(s) {
                            has_been_out = true;
                            world.set(wp.0, wp.1, wp.2, dripstone);
                        } else if has_been_out && base_stone.contains(&s) {
                            break;
                        }
                        pos.1 += if self.pointing_up { 1 } else { -1 };
                    }
                }
            }
        }
    }
}

fn place_large_dripstone(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &LargeDripstoneCfg,
    origin: (i32, i32, i32),
) -> bool {
    if drip_trace_enabled()
        && origin.0 >= -125
        && origin.0 <= -64
        && origin.2 >= 76
        && origin.2 <= 130
    {
        eprintln!(
            "large_dripstone origin {:?} state {:?}",
            origin,
            world.get(origin.0, origin.1, origin.2)
        );
    }
    let os = world.get(origin.0, origin.1, origin.2);
    if !(is_air(os) || is_water(os)) {
        return false;
    }
    let inside = |s: u32| is_air(s) || is_water(s);
    let dripstone_block = st("minecraft:dripstone_block");
    let edge = |s: u32| speleo_is_base(s, dripstone_block, &cfg.replaceable) || is_lava(s);
    let Some(column) = column_scan(
        world,
        origin,
        cfg.floor_to_ceiling_search_range,
        &inside,
        &edge,
    ) else {
        return false;
    };
    if drip_trace_enabled()
        && origin.0 >= -125
        && origin.0 <= -64
        && origin.2 >= 76
        && origin.2 <= 130
    {
        eprintln!(
            "large_dripstone column at {:?}: floor {:?} ceiling {:?}",
            origin, column.floor, column.ceiling
        );
    }
    let (Some(floor), Some(ceiling)) = (column.floor, column.ceiling) else {
        return false;
    };
    let col_height = ceiling - floor - 1;
    if drip_trace_enabled()
        && origin.0 >= -125
        && origin.0 <= -64
        && origin.2 >= 76
        && origin.2 <= 130
    {
        eprintln!("  col_height {col_height}");
    }
    if col_height < 4 {
        return false;
    }
    let max_radius_based = (col_height as f32 * cfg.max_column_radius_to_cave_height_ratio) as i32;
    let (min_radius, max_radius_inc) = int_prov_bounds(&cfg.column_radius);
    let max_radius = max_radius_based.clamp(min_radius, max_radius_inc);
    let radius = random_between_inclusive(rng, min_radius, max_radius);
    let stalactite_bluntness = cfg.stalactite_bluntness.sample(rng) as f64;
    let stalactite_scale = cfg.height_scale.sample(rng) as f64;
    let stalagmite_bluntness = cfg.stalagmite_bluntness.sample(rng) as f64;
    let stalagmite_scale = cfg.height_scale.sample(rng) as f64;
    let mut stalactite = LargeDripstone {
        root: (origin.0, ceiling - 1, origin.2),
        pointing_up: false,
        radius,
        bluntness: stalactite_bluntness,
        scale: stalactite_scale,
    };
    let mut stalagmite = LargeDripstone {
        root: (origin.0, floor + 1, origin.2),
        pointing_up: true,
        radius,
        bluntness: stalagmite_bluntness,
        scale: stalagmite_scale,
    };
    let wind = if stalactite.suitable_for_wind(cfg.min_radius_for_wind, cfg.min_bluntness_for_wind)
        && stalagmite.suitable_for_wind(cfg.min_radius_for_wind, cfg.min_bluntness_for_wind)
    {
        WindOffsetter::new(origin.1, rng, &cfg.wind_speed, 16 - radius)
    } else {
        WindOffsetter::none()
    };
    let st_base = stalactite.move_back_until_base_inside(world, &wind);
    let sg_base = stalagmite.move_back_until_base_inside(world, &wind);
    if drip_trace_enabled()
        && origin.0 >= -125
        && origin.0 <= -64
        && origin.2 >= 76
        && origin.2 <= 130
    {
        eprintln!(
            "  radius {radius} st_base {st_base} root {:?} sg_base {sg_base} root {:?}",
            stalactite.root, stalagmite.root
        );
    }
    if st_base {
        stalactite.place_blocks(world, rng, &wind);
    }
    if sg_base {
        stalagmite.place_blocks(world, rng, &wind);
    }
    true
}

fn int_prov_bounds(prov: &IntProv) -> (i32, i32) {
    match prov {
        IntProv::Const(v) => (*v, *v),
        IntProv::Uniform { min, max } => (*min, *max),
        IntProv::Trapezoid { min, max, .. } => (*min, *max),
        IntProv::Clamped { source, min, max } => {
            let (a, b) = int_prov_bounds(source);
            (a.max(*min), b.min(*max))
        }
        IntProv::ClampedNormal { min, max, .. } => (*min, *max),
        IntProv::VeryBiasedToBottom { min, max } => (*min, *max),
        IntProv::BiasedToBottom { min, max } => (*min, *max),
        IntProv::WeightedList(dist) => {
            let mut lo = i32::MAX;
            let mut hi = i32::MIN;
            for (p, _) in dist {
                let (a, b) = int_prov_bounds(p);
                lo = lo.min(a);
                hi = hi.max(b);
            }
            if lo > hi { (0, 0) } else { (lo, hi) }
        }
    }
}

// ----- Block blob (forest_rock) -------------------------------------------

fn place_block_blob(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    state: u32,
    can_place_on: &BPred,
    mut origin: (i32, i32, i32),
    min_y: i32,
) -> bool {
    while origin.1 > min_y + 3 && !world.test_bpred(can_place_on, origin.0, origin.1 - 1, origin.2)
    {
        origin.1 -= 1;
    }
    if origin.1 <= min_y + 3 {
        return false;
    }
    for _ in 0..3 {
        let xr = rng.next_u32_bounded(2) as i32;
        let yr = rng.next_u32_bounded(2) as i32;
        let zr = rng.next_u32_bounded(2) as i32;
        let tr = (xr + yr + zr) as f32 * 0.333_f32 + 0.5_f32;
        for y in (origin.1 - yr)..=(origin.1 + yr) {
            for z in (origin.2 - zr)..=(origin.2 + zr) {
                for x in (origin.0 - xr)..=(origin.0 + xr) {
                    let dist_sq = ((x - origin.0) * (x - origin.0)
                        + (y - origin.1) * (y - origin.1)
                        + (z - origin.2) * (z - origin.2)) as f32;
                    if dist_sq <= tr * tr {
                        world.set(x, y, z, state);
                    }
                }
            }
        }
        origin = (
            origin.0 - 1 + rng.next_u32_bounded(2) as i32,
            origin.1 - rng.next_u32_bounded(2) as i32,
            origin.2 - 1 + rng.next_u32_bounded(2) as i32,
        );
    }
    true
}

// ----- Blue ice ------------------------------------------------------------

fn place_blue_ice(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    origin: (i32, i32, i32),
) -> bool {
    if origin.1 > 62 {
        return false;
    }
    let oz = world.get(origin.0, origin.1, origin.2);
    let below = world.get(origin.0, origin.1 - 1, origin.2);
    if !is_water(oz) && !is_water(below) {
        return false;
    }
    let packed_ice = st("minecraft:packed_ice");
    let blue_ice = st("minecraft:blue_ice");
    let ice = st("minecraft:ice");
    let water = st("minecraft:water");
    let mut found = false;
    for d in [(0, 1, 0), (0, 0, -1), (0, 0, 1), (-1, 0, 0), (1, 0, 0)] {
        if world.get(origin.0 + d.0, origin.1 + d.1, origin.2 + d.2) == packed_ice {
            found = true;
            break;
        }
    }
    if !found {
        return false;
    }
    world.set(origin.0, origin.1, origin.2, blue_ice);
    for _ in 0..200 {
        let y_off = rng.next_u32_bounded(5) as i32 - rng.next_u32_bounded(6) as i32;
        let mut xz = 3;
        if y_off < 2 {
            xz += y_off / 2;
        }
        if xz >= 1 {
            let px = origin.0 + rng.next_u32_bounded(xz as u32) as i32
                - rng.next_u32_bounded(xz as u32) as i32;
            let pz = origin.2 + rng.next_u32_bounded(xz as u32) as i32
                - rng.next_u32_bounded(xz as u32) as i32;
            let py = origin.1 + y_off;
            let ps = world.get(px, py, pz);
            if is_air(ps) || ps == water || ps == packed_ice || ps == ice {
                for d in [
                    (0, -1, 0),
                    (0, 1, 0),
                    (0, 0, -1),
                    (0, 0, 1),
                    (-1, 0, 0),
                    (1, 0, 0),
                ] {
                    if world.get(px + d.0, py + d.1, pz + d.2) == blue_ice {
                        world.set(px, py, pz, blue_ice);
                        break;
                    }
                }
            }
        }
    }
    true
}

// ----- Spike (ice_spike) ---------------------------------------------------

fn place_spike(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    state: u32,
    can_place_on: &BPred,
    can_replace: &BPred,
    mut origin: (i32, i32, i32),
    min_y: i32,
) -> bool {
    while is_air(world.get(origin.0, origin.1, origin.2)) && origin.1 > min_y + 2 {
        origin.1 -= 1;
    }
    if !world.test_bpred(can_place_on, origin.0, origin.1, origin.2) {
        return false;
    }
    origin.1 += rng.next_u32_bounded(4) as i32;
    let height = rng.next_u32_bounded(4) as i32 + 7;
    let mut width = height / 4 + rng.next_u32_bounded(2) as i32;
    if width > 1 && rng.next_u32_bounded(60) == 0 {
        origin.1 += 10 + rng.next_u32_bounded(30) as i32;
    }
    let _ = &mut width;
    for y_off in 0..height {
        let scale = (1.0_f32 - (y_off as f32) / (height as f32)) * width as f32;
        let new_width = scale.ceil() as i32;
        for xo in -new_width..=new_width {
            let dx = (xo.abs() as f32) - 0.25_f32;
            for zo in -new_width..=new_width {
                let dz = (zo.abs() as f32) - 0.25_f32;
                if (xo == 0 && zo == 0
                    || (dx * dx + dz * dz)
                        .partial_cmp(&(scale * scale))
                        .is_none_or(|o| o != std::cmp::Ordering::Greater))
                    && (xo != -new_width && xo != new_width && zo != -new_width && zo != new_width
                        || rng
                            .next_f32()
                            .partial_cmp(&0.75_f32)
                            .is_none_or(|o| o != std::cmp::Ordering::Greater))
                {
                    let p = (origin.0 + xo, origin.1 + y_off, origin.2 + zo);
                    let cur = world.get(p.0, p.1, p.2);
                    if is_air(cur) || world.test_bpred(can_replace, p.0, p.1, p.2) {
                        world.set(p.0, p.1, p.2, state);
                    }
                    if y_off != 0 && new_width > 1 {
                        let np = (origin.0 + xo, origin.1 - y_off, origin.2 + zo);
                        let cur2 = world.get(np.0, np.1, np.2);
                        if is_air(cur2) || world.test_bpred(can_replace, np.0, np.1, np.2) {
                            world.set(np.0, np.1, np.2, state);
                        }
                    }
                }
            }
        }
    }
    let pillar_width = (width - 1).clamp(0, 1);
    for xo in -pillar_width..=pillar_width {
        for zo in -pillar_width..=pillar_width {
            let mut cursor = (origin.0 + xo, origin.1 - 1, origin.2 + zo);
            let mut run_length = 50;
            if xo.abs() == 1 && zo.abs() == 1 {
                run_length = rng.next_u32_bounded(5) as i32;
            }
            while cursor.1 > 50 {
                let cur = world.get(cursor.0, cursor.1, cursor.2);
                if !is_air(cur)
                    && !world.test_bpred(can_replace, cursor.0, cursor.1, cursor.2)
                    && cur != state
                {
                    break;
                }
                world.set(cursor.0, cursor.1, cursor.2, state);
                cursor.1 -= 1;
                run_length -= 1;
                if run_length <= 0 {
                    cursor.1 -= rng.next_u32_bounded(5) as i32 + 1;
                    run_length = rng.next_u32_bounded(5) as i32;
                }
            }
        }
    }
    true
}

// ----- Iceberg -------------------------------------------------------------

fn ic_signed_distance_circle(xo: i32, zo: i32, radius: i32, rng: &mut WorldgenRandom) -> f64 {
    let off = 10.0_f32 * rng.next_f32().clamp(0.2_f32, 0.8_f32) / radius as f32;
    off as f64 + (xo as f64).powi(2) + (zo as f64).powi(2) - (radius as f64).powi(2)
}

fn ic_signed_distance_ellipse(
    xo: f64,
    zo: f64,
    ox: f64,
    oz: f64,
    a: f64,
    c: f64,
    angle: f64,
) -> f64 {
    let dx = xo - ox;
    let dz = zo - oz;
    let x1 = (dx * angle.cos() - dz * angle.sin()) / a;
    let z1 = (dx * angle.sin() + dz * angle.cos()) / c;
    x1 * x1 + z1 * z1 - 1.0
}

fn ic_height_dependent_radius_round(
    rng: &mut WorldgenRandom,
    y_off: i32,
    height: i32,
    width: i32,
) -> i32 {
    let k = 3.5_f32 - rng.next_f32();
    let mut scale = (1.0_f32 - (y_off as f64).powi(2) as f32 / (height as f32 * k)) * width as f32;
    if height > 15 + rng.next_u32_bounded(5) as i32 {
        let temp_y = if y_off < 3 + rng.next_u32_bounded(6) as i32 {
            y_off / 2
        } else {
            y_off
        };
        scale = (1.0_f32 - temp_y as f32 / (height as f32 * k * 0.4_f32)) * width as f32;
    }
    (scale / 2.0_f32).ceil() as i32
}

fn ic_height_dependent_radius_ellipse(y_off: i32, height: i32, width: i32) -> i32 {
    let scale = (1.0_f32 - (y_off as f64).powi(2) as f32 / height as f32) * width as f32;
    (scale / 2.0_f32).ceil() as i32
}

fn ic_height_dependent_radius_steep(
    rng: &mut WorldgenRandom,
    y_off: i32,
    height: i32,
    width: i32,
) -> i32 {
    let k = 1.0_f32 + rng.next_f32() / 2.0_f32;
    let scale = (1.0_f32 - y_off as f32 / (height as f32 * k)) * width as f32;
    (scale / 2.0_f32).ceil() as i32
}

fn ic_get_ellipse_c(y_off: i32, height: i32, shape_c: i32) -> i32 {
    let mut c = shape_c;
    if y_off > 0 && height - y_off <= 3 {
        c -= 4 - (height - y_off);
    }
    c
}

fn ic_is_iceberg_state(s: u32) -> bool {
    let name = GameRegistries::global()
        .block_name_from_state(s)
        .unwrap_or_default();
    matches!(
        name.as_str(),
        "minecraft:packed_ice" | "minecraft:snow_block" | "minecraft:blue_ice"
    )
}

struct IcebergCtx {
    state: u32,
    snow_block: u32,
    ice: u32,
}

fn ic_set_iceberg_block(
    world: &mut DecoGrid<'_>,
    ctx: &IcebergCtx,
    rng: &mut WorldgenRandom,
    pos: (i32, i32, i32),
    h_diff: i32,
    height: i32,
    is_ellipse: bool,
    snow_on_top: bool,
) {
    let state = world.get(pos.0, pos.1, pos.2);
    let air = is_air(state);
    if air || state == ctx.snow_block || state == ctx.ice || is_water(state) {
        let randomness = !is_ellipse || rng.next_f64() > 0.05;
        let divisor = if is_ellipse { 3 } else { 2 };
        let threshold = (height / divisor).max(1);
        if snow_on_top
            && !is_water(state)
            && h_diff
                <= rng.next_u32_bounded(threshold as u32) as i32 + (height as f64 * 0.6) as i32
            && randomness
        {
            world.set(pos.0, pos.1, pos.2, ctx.snow_block);
        } else {
            world.set(pos.0, pos.1, pos.2, ctx.state);
        }
    }
}

fn ic_generate_block(
    world: &mut DecoGrid<'_>,
    ctx: &IcebergCtx,
    rng: &mut WorldgenRandom,
    origin: (i32, i32, i32),
    height: i32,
    xo: i32,
    y_off: i32,
    zo: i32,
    radius: i32,
    a: i32,
    is_ellipse: bool,
    shape_c: i32,
    shape_angle: f64,
    snow_on_top: bool,
) {
    let signed_dist = if is_ellipse {
        let c = ic_get_ellipse_c(y_off, height, shape_c);
        ic_signed_distance_ellipse(
            xo as f64,
            zo as f64,
            0.0,
            0.0,
            a as f64,
            c as f64,
            shape_angle,
        )
    } else {
        ic_signed_distance_circle(xo, zo, radius, rng)
    };
    if signed_dist < 0.0 {
        let pos = (origin.0 + xo, origin.1 + y_off, origin.2 + zo);
        let compare_val = if is_ellipse {
            -0.5
        } else {
            -6.0 - rng.next_u32_bounded(3) as f64
        };
        if signed_dist > compare_val && rng.next_f64() > 0.9 {
            return;
        }
        ic_set_iceberg_block(
            world,
            ctx,
            rng,
            pos,
            height - y_off,
            height,
            is_ellipse,
            snow_on_top,
        );
    }
}

fn ic_carve(
    world: &mut DecoGrid<'_>,
    _rng: &mut WorldgenRandom,
    radius: i32,
    y_off: i32,
    global_origin: (i32, i32, i32),
    under_water: bool,
    angle: f64,
    local_origin: (i32, i32, i32),
    shape_a: i32,
    shape_c: i32,
) {
    let a = radius + 1 + shape_a / 3;
    let c = (radius - 3).min(3) + shape_c / 2 - 1;
    let air = 0u32;
    let water = st("minecraft:water");
    for xo in -a..a {
        for zo in -a..a {
            let sd = ic_signed_distance_ellipse(
                xo as f64,
                zo as f64,
                local_origin.0 as f64,
                local_origin.2 as f64,
                a as f64,
                c as f64,
                angle,
            );
            if sd < 0.0 {
                let pos = (
                    global_origin.0 + xo,
                    global_origin.1 + y_off,
                    global_origin.2 + zo,
                );
                let s = world.get(pos.0, pos.1, pos.2);
                if ic_is_iceberg_state(s) || s == st("minecraft:snow_block") {
                    if under_water {
                        world.set(pos.0, pos.1, pos.2, water);
                    } else {
                        world.set(pos.0, pos.1, pos.2, air);
                        if world.get(pos.0, pos.1 + 1, pos.2) == st("minecraft:snow") {
                            world.set(pos.0, pos.1 + 1, pos.2, air);
                        }
                    }
                }
            }
        }
    }
}

fn ic_generate_cut_out(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    width: i32,
    height: i32,
    origin: (i32, i32, i32),
    is_ellipse: bool,
    shape_a: i32,
    shape_angle: f64,
    shape_c: i32,
) {
    let sign_x = if rng.next_bool() { -1 } else { 1 };
    let sign_z = if rng.next_bool() { -1 } else { 1 };
    let mut x_off = rng.next_u32_bounded((width / 2 - 2).max(1) as u32) as i32;
    if rng.next_bool() {
        x_off = width / 2 + 1 - rng.next_u32_bounded((width - width / 2 - 1).max(1) as u32) as i32;
    }
    let mut z_off = rng.next_u32_bounded((width / 2 - 2).max(1) as u32) as i32;
    if rng.next_bool() {
        z_off = width / 2 + 1 - rng.next_u32_bounded((width - width / 2 - 1).max(1) as u32) as i32;
    }
    if is_ellipse {
        let v = rng.next_u32_bounded((shape_a - 5).max(1) as u32) as i32;
        x_off = v;
        z_off = v;
    }
    let local_origin = (sign_x * x_off, 0, sign_z * z_off);
    let angle = if is_ellipse {
        shape_angle + std::f64::consts::FRAC_PI_2
    } else {
        rng.next_f64() * 2.0 * std::f64::consts::PI
    };
    for y_off in 0..(height - 3) {
        let radius = ic_height_dependent_radius_round(rng, y_off, height, width);
        ic_carve(
            world,
            rng,
            radius,
            y_off,
            origin,
            false,
            angle,
            local_origin,
            shape_a,
            shape_c,
        );
    }
    let limit = height - rng.next_u32_bounded(5) as i32;
    let mut y_off = -1;
    while y_off > -limit && y_off > -height {
        let radius = ic_height_dependent_radius_steep(rng, -y_off, height, width);
        ic_carve(
            world,
            rng,
            radius,
            y_off,
            origin,
            true,
            angle,
            local_origin,
            shape_a,
            shape_c,
        );
        y_off -= 1;
    }
}

fn place_iceberg(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    state: u32,
    origin: (i32, i32, i32),
    sea_level: i32,
) -> bool {
    let origin = (origin.0, sea_level, origin.2);
    let snow_on_top = rng.next_f64() > 0.7;
    let shape_angle = rng.next_f64() * 2.0 * std::f64::consts::PI;
    let shape_ellipse_a = 11 - rng.next_u32_bounded(5) as i32;
    let shape_ellipse_c = 3 + rng.next_u32_bounded(3) as i32;
    let is_ellipse = rng.next_f64() > 0.7;
    let mut over_water_height = if is_ellipse {
        rng.next_u32_bounded(6) as i32 + 6
    } else {
        rng.next_u32_bounded(15) as i32 + 3
    };
    if !is_ellipse && rng.next_f64() > 0.9 {
        over_water_height += rng.next_u32_bounded(19) as i32 + 7;
    }
    let under_water_height = (over_water_height + rng.next_u32_bounded(11) as i32).min(18);
    let width = (over_water_height + rng.next_u32_bounded(7) as i32
        - rng.next_u32_bounded(5) as i32)
        .min(11);
    let a = if is_ellipse { shape_ellipse_a } else { 11 };
    let ctx = IcebergCtx {
        state,
        snow_block: st("minecraft:snow_block"),
        ice: st("minecraft:ice"),
    };
    for xo in -a..a {
        for zo in -a..a {
            for y_off in 0..over_water_height {
                let radius = if is_ellipse {
                    ic_height_dependent_radius_ellipse(y_off, over_water_height, width)
                } else {
                    ic_height_dependent_radius_round(rng, y_off, over_water_height, width)
                };
                if is_ellipse || xo < radius {
                    ic_generate_block(
                        world,
                        &ctx,
                        rng,
                        origin,
                        over_water_height,
                        xo,
                        y_off,
                        zo,
                        radius,
                        a,
                        is_ellipse,
                        shape_ellipse_c,
                        shape_angle,
                        snow_on_top,
                    );
                }
            }
        }
    }
    // smooth
    let smooth_a = if is_ellipse {
        shape_ellipse_a
    } else {
        width / 2
    };
    let air = 0u32;
    for x in -smooth_a..=smooth_a {
        for z in -smooth_a..=smooth_a {
            for y_off in 0..=over_water_height {
                let pos = (origin.0 + x, origin.1 + y_off, origin.2 + z);
                let s = world.get(pos.0, pos.1, pos.2);
                if ic_is_iceberg_state(s) || s == st("minecraft:snow") {
                    if is_air(world.get(pos.0, pos.1 - 1, pos.2)) {
                        world.set(pos.0, pos.1, pos.2, air);
                        world.set(pos.0, pos.1 + 1, pos.2, air);
                    } else if ic_is_iceberg_state(s) {
                        let sides = [
                            world.get(pos.0 - 1, pos.1, pos.2),
                            world.get(pos.0 + 1, pos.1, pos.2),
                            world.get(pos.0, pos.1, pos.2 - 1),
                            world.get(pos.0, pos.1, pos.2 + 1),
                        ];
                        let counter = sides
                            .iter()
                            .filter(|&&side| !ic_is_iceberg_state(side))
                            .count();
                        if counter >= 3 {
                            world.set(pos.0, pos.1, pos.2, air);
                        }
                    }
                }
            }
        }
    }
    for xo in -a..a {
        for zo in -a..a {
            for y_off in (1..under_water_height).map(|v| -v) {
                let new_a = if is_ellipse {
                    let yy = y_off as f32;
                    let frac = (yy * yy) / (under_water_height as f32 * 8.0_f32);
                    (a as f32 * (1.0_f32 - frac)).ceil() as i32
                } else {
                    a
                };
                let radius =
                    ic_height_dependent_radius_steep(rng, -y_off, under_water_height, width);
                if xo < radius {
                    ic_generate_block(
                        world,
                        &ctx,
                        rng,
                        origin,
                        under_water_height,
                        xo,
                        y_off,
                        zo,
                        radius,
                        new_a,
                        is_ellipse,
                        shape_ellipse_c,
                        shape_angle,
                        snow_on_top,
                    );
                }
            }
        }
    }
    let do_cut = if is_ellipse {
        rng.next_f64() > 0.1
    } else {
        rng.next_f64() > 0.7
    };
    if do_cut {
        ic_generate_cut_out(
            world,
            rng,
            width,
            over_water_height,
            origin,
            is_ellipse,
            shape_ellipse_a,
            shape_angle,
            shape_ellipse_c,
        );
    }
    true
}

// ----- Lake (lava_lava & sulfur_pool) --------------------------------------

fn place_lake(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &LakeCfg,
    origin: (i32, i32, i32),
    min_y: i32,
) -> bool {
    if origin.1 <= min_y + 4 {
        return false;
    }
    let origin = (origin.0 - 8, origin.1 - 4, origin.2 - 8);
    let mut grid = [false; 2048];
    let spots = rng.next_u32_bounded(4) as i32 + 4;
    for _ in 0..spots {
        let xr = rng.next_f64() * 6.0 + 3.0;
        let yr = rng.next_f64() * 4.0 + 2.0;
        let zr = rng.next_f64() * 6.0 + 3.0;
        let xp = rng.next_f64() * (16.0 - xr - 2.0) + 1.0 + xr / 2.0;
        let yp = rng.next_f64() * (8.0 - yr - 4.0) + 2.0 + yr / 2.0;
        let zp = rng.next_f64() * (16.0 - zr - 2.0) + 1.0 + zr / 2.0;
        for xx in 1..15 {
            for zz in 1..15 {
                for yy in 1..7 {
                    let xd = (xx as f64 - xp) / (xr / 2.0);
                    let yd = (yy as f64 - yp) / (yr / 2.0);
                    let zd = (zz as f64 - zp) / (zr / 2.0);
                    if xd * xd + yd * yd + zd * zd < 1.0 {
                        grid[((xx * 16 + zz) * 8 + yy) as usize] = true;
                    }
                }
            }
        }
    }
    let fluid = cfg.fluid;
    for xx in 0..16 {
        for zz in 0..16 {
            for yy in 0..8 {
                let idx = |x: i32, y: i32, z: i32| ((x * 16 + z) * 8 + y) as usize;
                let check = !grid[idx(xx, yy, zz)]
                    && ((xx < 15 && grid[idx(xx + 1, yy, zz)])
                        || (xx > 0 && grid[idx(xx - 1, yy, zz)])
                        || (zz < 15 && grid[idx(xx, yy, zz + 1)])
                        || (zz > 0 && grid[idx(xx, yy, zz - 1)])
                        || (yy < 7 && grid[idx(xx, yy + 1, zz)])
                        || (yy > 0 && grid[idx(xx, yy - 1, zz)]));
                if check {
                    let p = (origin.0 + xx, origin.1 + yy, origin.2 + zz);
                    let s = world.get(p.0, p.1, p.2);
                    if yy >= 4 && is_fluid(s) {
                        return false;
                    }
                    if yy < 4 && !solid_block(s) && s != fluid {
                        return false;
                    }
                    if !world.test_bpred(&cfg.can_place_feature, p.0, p.1, p.2) {
                        return false;
                    }
                }
            }
        }
    }
    for xx in 0..16 {
        for zz in 0..16 {
            for yy in 0..8 {
                let idx = ((xx * 16 + zz) * 8 + yy) as usize;
                if grid[idx] {
                    let p = (origin.0 + xx, origin.1 + yy, origin.2 + zz);
                    if world.test_bpred(&cfg.can_replace_with_air_or_fluid, p.0, p.1, p.2) {
                        let place_air = yy >= 4;
                        world.set(
                            p.0,
                            p.1,
                            p.2,
                            if place_air {
                                st("minecraft:cave_air")
                            } else {
                                fluid
                            },
                        );
                    }
                }
            }
        }
    }
    if cfg.barrier != 0 {
        for xx in 0..16 {
            for zz in 0..16 {
                for yy in 0..8 {
                    let idx = |x: i32, y: i32, z: i32| ((x * 16 + z) * 8 + y) as usize;
                    let check = !grid[idx(xx, yy, zz)]
                        && ((xx < 15 && grid[idx(xx + 1, yy, zz)])
                            || (xx > 0 && grid[idx(xx - 1, yy, zz)])
                            || (zz < 15 && grid[idx(xx, yy, zz + 1)])
                            || (zz > 0 && grid[idx(xx, yy, zz - 1)])
                            || (yy < 7 && grid[idx(xx, yy + 1, zz)])
                            || (yy > 0 && grid[idx(xx, yy - 1, zz)]));
                    if check && (yy < 4 || rng.next_u32_bounded(2) != 0) {
                        let p = (origin.0 + xx, origin.1 + yy, origin.2 + zz);
                        let s = world.get(p.0, p.1, p.2);
                        if solid_block(s)
                            && world.test_bpred(&cfg.can_replace_with_barrier, p.0, p.1, p.2)
                        {
                            world.set(p.0, p.1, p.2, cfg.barrier);
                        }
                    }
                }
            }
        }
    }
    if is_water(fluid) {
        let ice = st("minecraft:ice");
        for xx in 0..16 {
            for zz in 0..16 {
                let p = (origin.0 + xx, origin.1 + 4, origin.2 + zz);
                let s = world.get(p.0, p.1, p.2);
                if s == st("minecraft:water")
                    && world.test_bpred(&cfg.can_replace_with_air_or_fluid, p.0, p.1, p.2)
                    && biome_should_freeze(world, p.0, p.1, p.2)
                {
                    world.set(p.0, p.1, p.2, ice);
                }
            }
        }
    }
    true
}

fn biome_should_freeze(world: &DecoGrid<'_>, x: i32, y: i32, z: i32) -> bool {
    // Only cold biomes freeze; approximate via biome id names containing cold/snowy/frozen/ice/taiga.
    let bid = world.get_biome(x, y, z);
    let regs = GameRegistries::global();
    if let Some(id) = regs.biomes.get_key_by_id(bid) {
        let n = id.to_string();
        return n.contains("frozen")
            || n.contains("snowy")
            || n.contains("ice")
            || n.contains("cold")
            || n.contains("taiga")
            || n.contains("grove")
            || n.contains("peaks");
    }
    false
}

// ----- Root system ---------------------------------------------------------

fn place_root_system(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &RootSystemCfg,
    origin: (i32, i32, i32),
    min_y: i32,
    height: i32,
) -> bool {
    if !is_air(world.get(origin.0, origin.1, origin.2)) {
        return false;
    }
    let mut working = origin;
    if root_place_dirt_and_tree(world, rng, cfg, &mut working, origin, min_y, height) {
        // placeRoots
        for _ in 0..cfg.hanging_root_placement_attempts {
            let dx = rng.next_u32_bounded(cfg.hanging_root_radius as u32) as i32
                - rng.next_u32_bounded(cfg.hanging_root_radius as u32) as i32;
            let dy = rng.next_u32_bounded(cfg.hanging_roots_vertical_span as u32) as i32
                - rng.next_u32_bounded(cfg.hanging_roots_vertical_span as u32) as i32;
            let dz = rng.next_u32_bounded(cfg.hanging_root_radius as u32) as i32
                - rng.next_u32_bounded(cfg.hanging_root_radius as u32) as i32;
            let p = (origin.0 + dx, origin.1 + dy, origin.2 + dz);
            if is_air(world.get(p.0, p.1, p.2)) && mf_full_face(world, (p.0, p.1 + 1, p.2)) {
                world.set(p.0, p.1, p.2, cfg.hanging_root_state);
            }
        }
    }
    true
}

fn is_allowed_tree_space(state: u32, blocks_above_origin: i32, allowed_water: i32) -> bool {
    if is_air(state) {
        return true;
    }
    let blocks_above_ground = blocks_above_origin + 1;
    blocks_above_ground <= allowed_water && is_water(state)
}

fn root_space_for_tree(world: &DecoGrid<'_>, cfg: &RootSystemCfg, pos: (i32, i32, i32)) -> bool {
    for i in 1..=cfg.required_vertical_space_for_tree {
        let s = world.get(pos.0, pos.1 + i, pos.2);
        if !is_allowed_tree_space(s, i, cfg.allowed_vertical_water_for_tree) {
            return false;
        }
    }
    if cfg.level_test_distance > 0 {
        let dirs = [(0, 0, -1), (1, 0, 0), (0, 0, 1), (-1, 0, 0)];
        for d in dirs {
            let cx = pos.0 + d.0 * cfg.level_test_distance;
            let cz = pos.2 + d.2 * cfg.level_test_distance;
            let below = world.get(cx, pos.1 - cfg.max_level_deviation, cz);
            let above = world.get(cx, pos.1 + cfg.max_level_deviation, cz);
            if is_air(below) || !is_air(above) {
                return false;
            }
        }
    }
    true
}

fn root_place_dirt_and_tree(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &RootSystemCfg,
    working: &mut (i32, i32, i32),
    origin: (i32, i32, i32),
    min_y: i32,
    height: i32,
) -> bool {
    let hs = world.heightmap(HmKind::WorldSurface, working.0, working.2);
    for y in 0..cfg.root_column_max_height {
        working.1 += 1;
        if hs < working.1 {
            return false;
        }
        if world.test_bpred(&cfg.allowed_tree_position, working.0, working.1, working.2)
            && root_space_for_tree(world, cfg, *working)
        {
            let below = world.get(working.0, working.1 - 1, working.2);
            if is_lava(below) || !solid_block(below) {
                return false;
            }
            if eval_placed(
                world,
                rng,
                &cfg.tree_feature,
                0,
                *working,
                min_y,
                height,
                BiomeMask::empty_ref(),
                false,
            ) {
                // placeDirt
                for yy in origin.1..(origin.1 + y) {
                    root_place_rooted_dirt(
                        world,
                        rng,
                        cfg,
                        origin.0,
                        origin.2,
                        (origin.0, yy, origin.2),
                    );
                }
                return true;
            }
        }
    }
    false
}

fn root_place_rooted_dirt(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &RootSystemCfg,
    origin_x: i32,
    origin_z: i32,
    mut working: (i32, i32, i32),
) {
    for _ in 0..cfg.root_placement_attempts {
        let dx = rng.next_u32_bounded(cfg.root_radius as u32) as i32
            - rng.next_u32_bounded(cfg.root_radius as u32) as i32;
        let dz = rng.next_u32_bounded(cfg.root_radius as u32) as i32
            - rng.next_u32_bounded(cfg.root_radius as u32) as i32;
        working.0 += dx;
        working.2 += dz;
        let s = world.get(working.0, working.1, working.2);
        if cfg.root_replaceable.contains(&s) {
            world.set(working.0, working.1, working.2, cfg.root_state);
        }
        working.0 = origin_x;
        working.2 = origin_z;
    }
}

// ----- Multiface growth (glow lichen / sculk vein) -------------------------

const MF_DIRS: [(i32, i32, i32); 6] = [
    (0, -1, 0),
    (0, 1, 0),
    (0, 0, -1),
    (0, 0, 1),
    (-1, 0, 0),
    (1, 0, 0),
];
const MF_OPP: [u8; 6] = [1, 0, 3, 2, 5, 4];

struct MultifaceStates {
    states: [u32; 128],
}

impl MultifaceStates {
    fn load(kind: MultifaceKind) -> Self {
        let name = match kind {
            MultifaceKind::GlowLichen => "minecraft:glow_lichen",
            MultifaceKind::SculkVein => "minecraft:sculk_vein",
        };
        let bools = ["false", "true"];
        let mut states = [0u32; 128];
        for mask in 0..128usize {
            states[mask] = st_props(
                name,
                &[
                    ("down", bools[mask & 1]),
                    ("up", bools[(mask >> 1) & 1]),
                    ("north", bools[(mask >> 2) & 1]),
                    ("south", bools[(mask >> 3) & 1]),
                    ("west", bools[(mask >> 4) & 1]),
                    ("east", bools[(mask >> 5) & 1]),
                    ("waterlogged", bools[(mask >> 6) & 1]),
                ],
            );
        }
        Self { states }
    }
    fn mask_of(&self, state: u32) -> Option<u8> {
        self.states
            .iter()
            .position(|&s| s == state)
            .map(|i| i as u8)
    }
}

fn mf_shuffle(list: &mut [u8], rng: &mut WorldgenRandom) {
    let mut i = list.len();
    while i > 1 {
        let j = rng.next_u32_bounded(i as u32) as usize;
        list.swap(i - 1, j);
        i -= 1;
    }
}

fn mf_valid_dirs(cfg: &MultifaceCfg) -> Vec<u8> {
    let mut dirs = Vec::with_capacity(6);
    if cfg.can_place_on_ceiling {
        dirs.push(1);
    }
    if cfg.can_place_on_floor {
        dirs.push(0);
    }
    if cfg.can_place_on_wall {
        dirs.extend_from_slice(&[2, 5, 3, 4]);
    }
    dirs
}

fn mf_is_replaceable_any(state: u32) -> bool {
    // `BlockState.canBeReplaced()` approximation for worldgen terrain blocks.
    if is_air(state) || is_water(state) || is_lava(state) {
        return true;
    }
    let name = GameRegistries::global()
        .block_name_from_state(state)
        .unwrap_or_default();
    tag_states("minecraft:replaceable").contains(&state)
        || TagRegistry::global().has_block_tag("minecraft:replaceable_by_trees", &name)
}

pub(super) fn mf_full_face(world: &DecoGrid<'_>, pos: (i32, i32, i32)) -> bool {
    let s = world.get(pos.0, pos.1, pos.2);
    if s == 0 || is_fluid(s) || is_air(s) {
        return false;
    }
    let name = GameRegistries::global()
        .block_name_from_state(s)
        .unwrap_or_default();
    !matches!(
        name.as_str(),
        "minecraft:sculk_vein"
            | "minecraft:glow_lichen"
            | "minecraft:vine"
            | "minecraft:short_grass"
            | "minecraft:tall_grass"
            | "minecraft:fern"
            | "minecraft:large_fern"
            | "minecraft:dead_bush"
            | "minecraft:torch"
            | "minecraft:wall_torch"
            | "minecraft:poppy"
            | "minecraft:dandelion"
    )
}

fn mf_state_for_placement(
    world: &DecoGrid<'_>,
    ms: &MultifaceStates,
    _cfg: &MultifaceCfg,
    old_state: u32,
    pos: (i32, i32, i32),
    face: u8,
) -> Option<u32> {
    let d = MF_DIRS[face as usize];
    let neighbour = (pos.0 + d.0, pos.1 + d.1, pos.2 + d.2);
    if !mf_full_face(world, neighbour) {
        return None;
    }
    let base_mask = if let Some(m) = ms.mask_of(old_state) {
        if (m & (1 << face)) != 0 {
            return None;
        }
        m
    } else if is_water(old_state) {
        // source-of-water check: any water state in worldgen terrain is a source
        1 << 6
    } else if is_air(old_state) {
        0
    } else {
        return None;
    };
    Some(ms.states[(base_mask | (1 << face)) as usize])
}

fn mf_state_can_be_replaced(
    world: &DecoGrid<'_>,
    cfg: &MultifaceCfg,
    ms: &MultifaceStates,
    source_pos: (i32, i32, i32),
    placement_pos: (i32, i32, i32),
    placement_dir: u8,
    existing: u32,
) -> bool {
    if cfg.block_kind == MultifaceKind::SculkVein {
        let d = MF_DIRS[placement_dir as usize];
        let against = world.get(
            placement_pos.0 + d.0,
            placement_pos.1 + d.1,
            placement_pos.2 + d.2,
        );
        let aname = GameRegistries::global()
            .block_name_from_state(against)
            .unwrap_or_default();
        if !matches!(
            aname.as_str(),
            "minecraft:sculk" | "minecraft:sculk_catalyst" | "minecraft:moving_piston"
        ) {
            let manhattan = (source_pos.0 - placement_pos.0).abs()
                + (source_pos.1 - placement_pos.1).abs()
                + (source_pos.2 - placement_pos.2).abs();
            if manhattan == 2 {
                let opp = MF_OPP[placement_dir as usize];
                let od = MF_DIRS[opp as usize];
                let neigh = (
                    source_pos.0 + od.0,
                    source_pos.1 + od.1,
                    source_pos.2 + od.2,
                );
                if mf_full_face(world, neigh) {
                    return false;
                }
            }
            if !is_fluid(existing) || is_water(existing) {
                let fire = st("minecraft:fire");
                if existing != fire
                    && existing != st("minecraft:soul_fire")
                    && (mf_is_replaceable_any(existing)
                        || is_air(existing)
                        || ms.mask_of(existing).is_some()
                        || is_water(existing))
                {
                    return true;
                }
            }
        }
        return false;
    }
    is_air(existing) || ms.mask_of(existing).is_some() || is_water(existing)
}

fn mf_can_spread_into(
    world: &DecoGrid<'_>,
    cfg: &MultifaceCfg,
    ms: &MultifaceStates,
    source_pos: (i32, i32, i32),
    spread_pos: (i32, i32, i32),
    spread_face: u8,
) -> bool {
    let existing = world.get(spread_pos.0, spread_pos.1, spread_pos.2);
    if !mf_state_can_be_replaced(
        world,
        cfg,
        ms,
        source_pos,
        spread_pos,
        spread_face,
        existing,
    ) {
        return false;
    }
    let d = MF_DIRS[spread_face as usize];
    let neighbour = (spread_pos.0 + d.0, spread_pos.1 + d.1, spread_pos.2 + d.2);
    if world.get(neighbour.0, neighbour.1, neighbour.2) != 0 && !mf_full_face(world, neighbour) {
        return false;
    }
    if ms.mask_of(existing).is_some() && (ms.mask_of(existing).unwrap() & (1 << spread_face)) != 0 {
        return false;
    }
    mf_full_face(world, neighbour)
}

fn mf_spread_from_face_toward_direction(
    world: &mut DecoGrid<'_>,
    cfg: &MultifaceCfg,
    ms: &MultifaceStates,
    state: u32,
    pos: (i32, i32, i32),
    from_face: u8,
    spread_dir: u8,
) -> bool {
    if (spread_dir / 2) == (from_face / 2) {
        return false;
    }
    let is_other_source = cfg.block_kind == MultifaceKind::SculkVein
        && state != ms.states[0]
        && ms.mask_of(state).is_none();
    let state_mask = ms.mask_of(state).unwrap_or(0);
    let has_from = (state_mask & (1 << from_face)) != 0;
    let has_spread = (state_mask & (1 << spread_dir)) != 0;
    if !(is_other_source || (has_from && !has_spread)) {
        return false;
    }
    let fdx = MF_DIRS[from_face as usize];
    let sdx = MF_DIRS[spread_dir as usize];
    let candidates = [
        (pos, spread_dir),
        ((pos.0 + sdx.0, pos.1 + sdx.1, pos.2 + sdx.2), from_face),
        (
            (
                pos.0 + sdx.0 + fdx.0,
                pos.1 + sdx.1 + fdx.1,
                pos.2 + sdx.2 + fdx.2,
            ),
            MF_OPP[spread_dir as usize],
        ),
    ];
    for &(sp, face) in &candidates {
        if mf_can_spread_into(world, cfg, ms, pos, sp, face) {
            let old = world.get(sp.0, sp.1, sp.2);
            if let Some(new_state) = mf_state_for_placement(world, ms, cfg, old, sp, face) {
                world.set(sp.0, sp.1, sp.2, new_state);
                return true;
            }
        }
    }
    false
}

fn mf_spread_from_face_toward_random_direction(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &MultifaceCfg,
    ms: &MultifaceStates,
    state: u32,
    pos: (i32, i32, i32),
    starting_face: u8,
) {
    let mut dirs = [0u8, 1, 2, 3, 4, 5];
    mf_shuffle(&mut dirs, rng);
    for &sd in &dirs {
        if mf_spread_from_face_toward_direction(world, cfg, ms, state, pos, starting_face, sd) {
            return;
        }
    }
}

fn mf_place_growth_if_possible(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &MultifaceCfg,
    ms: &MultifaceStates,
    pos: (i32, i32, i32),
    old_state: u32,
    placement_dirs: &[u8],
) -> bool {
    for &pdir in placement_dirs {
        let d = MF_DIRS[pdir as usize];
        let nb = world.get(pos.0 + d.0, pos.1 + d.1, pos.2 + d.2);
        if cfg.can_be_placed_on.contains(&nb) {
            let Some(new_state) = mf_state_for_placement(world, ms, cfg, old_state, pos, pdir)
            else {
                return false;
            };
            world.set(pos.0, pos.1, pos.2, new_state);
            if rng.next_f32() < cfg.chance_of_spreading {
                mf_spread_from_face_toward_random_direction(
                    world, rng, cfg, ms, new_state, pos, pdir,
                );
            }
            return true;
        }
    }
    false
}

fn place_multiface(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &MultifaceCfg,
    origin: (i32, i32, i32),
) -> bool {
    let ms = MultifaceStates::load(cfg.block_kind);
    let orig_state = world.get(origin.0, origin.1, origin.2);
    if !(is_air(orig_state) || is_water(orig_state)) {
        return false;
    }
    let valid = mf_valid_dirs(cfg);
    let mut dirs = valid.clone();
    mf_shuffle(&mut dirs, rng);
    if mf_place_growth_if_possible(world, rng, cfg, &ms, origin, orig_state, &dirs) {
        return true;
    }
    for &sdir in &dirs {
        let opp = MF_OPP[sdir as usize];
        let mut pdirs: Vec<u8> = valid.iter().copied().filter(|&d| d != opp).collect();
        mf_shuffle(&mut pdirs, rng);
        let d = MF_DIRS[sdir as usize];
        let p = (origin.0 + d.0, origin.1 + d.1, origin.2 + d.2);
        for _ in 0..cfg.search_range {
            if !world.in_bounds(p.0, p.1, p.2) {
                break;
            }
            let st_cur = world.get(p.0, p.1, p.2);
            if !is_air(st_cur) && !is_water(st_cur) && ms.mask_of(st_cur).is_none() {
                break;
            }
            if mf_place_growth_if_possible(world, rng, cfg, &ms, p, st_cur, &pdirs) {
                return true;
            }
        }
    }
    false
}

// ----- Sculk patch (SculkPatchFeature + SculkSpreader worldgen) ------------

#[derive(Clone, Debug)]
struct SculkCursor {
    pos: (i32, i32, i32),
    charge: i32,
    update_delay: i32,
    decay_delay: i32,
    facings: Option<u8>,
}

fn sculk_is_full_collision(world: &DecoGrid<'_>, pos: (i32, i32, i32)) -> bool {
    mf_full_face(world, pos)
}

fn sculk_vein_state(ms: &MultifaceStates, faces_mask: u8, waterlogged: bool) -> u32 {
    let mut mask = faces_mask & 0x3f;
    if waterlogged {
        mask |= 1 << 6;
    }
    ms.states[mask as usize]
}

fn sculk_can_attach_to(world: &DecoGrid<'_>, pos: (i32, i32, i32), dir: u8) -> bool {
    let d = MF_DIRS[dir as usize];
    sculk_is_full_collision(world, (pos.0 + d.0, pos.1 + d.1, pos.2 + d.2))
}

fn sculk_vein_regrow(
    world: &mut DecoGrid<'_>,
    ms: &MultifaceStates,
    pos: (i32, i32, i32),
    existing: u32,
    faces: &[u8],
) -> bool {
    let mut mask = 0u8;
    let mut any = false;
    for &f in faces {
        if sculk_can_attach_to(world, pos, f) {
            mask |= 1 << f;
            any = true;
        }
    }
    if !any {
        return false;
    }
    let waterlogged = is_water(existing);
    world.set(pos.0, pos.1, pos.2, sculk_vein_state(ms, mask, waterlogged));
    true
}

fn sculk_vein_has_substrate_access(
    world: &DecoGrid<'_>,
    ms: &MultifaceStates,
    state: u32,
    pos: (i32, i32, i32),
    replaceable_tag: &[u32],
) -> bool {
    let Some(mask) = ms.mask_of(state) else {
        return false;
    };
    for dir in 0..6u8 {
        if (mask & (1 << dir)) != 0 {
            let d = MF_DIRS[dir as usize];
            let s = world.get(pos.0 + d.0, pos.1 + d.1, pos.2 + d.2);
            if replaceable_tag.contains(&s) {
                return true;
            }
        }
    }
    false
}

/// Sculk vein spreader config variant: `same_position_only` selects `sameSpaceSpreader`.
fn sculk_spreader_state_can_be_replaced(
    world: &DecoGrid<'_>,
    ms: &MultifaceStates,
    source_pos: (i32, i32, i32),
    placement_pos: (i32, i32, i32),
    placement_dir: u8,
    existing: u32,
) -> bool {
    let d = MF_DIRS[placement_dir as usize];
    let against = world.get(
        placement_pos.0 + d.0,
        placement_pos.1 + d.1,
        placement_pos.2 + d.2,
    );
    let aname = GameRegistries::global()
        .block_name_from_state(against)
        .unwrap_or_default();
    if matches!(
        aname.as_str(),
        "minecraft:sculk" | "minecraft:sculk_catalyst" | "minecraft:moving_piston"
    ) {
        return false;
    }
    let manhattan = (source_pos.0 - placement_pos.0).abs()
        + (source_pos.1 - placement_pos.1).abs()
        + (source_pos.2 - placement_pos.2).abs();
    if manhattan == 2 {
        let opp = MF_OPP[placement_dir as usize];
        let od = MF_DIRS[opp as usize];
        let neigh = (
            source_pos.0 + od.0,
            source_pos.1 + od.1,
            source_pos.2 + od.2,
        );
        if sculk_is_full_collision(world, neigh) {
            return false;
        }
    }
    if is_fluid(existing) && !is_water(existing) {
        return false;
    }
    let fire = st("minecraft:fire");
    let soul_fire = st("minecraft:soul_fire");
    if existing == fire || existing == soul_fire {
        return false;
    }
    mf_is_replaceable_any(existing)
        || is_air(existing)
        || ms.mask_of(existing).is_some()
        || is_water(existing)
}

thread_local! {
    static S_CACHE: std::cell::RefCell<Option<MultifaceStates>> = const { std::cell::RefCell::new(None) };
}

fn sculk_spreader_can_spread_into(
    world: &DecoGrid<'_>,
    ms: &MultifaceStates,
    source_pos: (i32, i32, i32),
    spread_pos: (i32, i32, i32),
    spread_face: u8,
) -> bool {
    let existing = world.get(spread_pos.0, spread_pos.1, spread_pos.2);
    if !sculk_spreader_state_can_be_replaced(
        world,
        ms,
        source_pos,
        spread_pos,
        spread_face,
        existing,
    ) {
        return false;
    }
    // isValidStateForPlacement: face not already present and neighbor attachable
    if let Some(m) = ms.mask_of(existing)
        && (m & (1 << spread_face)) != 0
    {
        return false;
    }
    let d = MF_DIRS[spread_face as usize];
    sculk_is_full_collision(
        world,
        (spread_pos.0 + d.0, spread_pos.1 + d.1, spread_pos.2 + d.2),
    )
}

fn sculk_vein_state_for_placement(
    world: &DecoGrid<'_>,
    ms: &MultifaceStates,
    old_state: u32,
    pos: (i32, i32, i32),
    face: u8,
) -> Option<u32> {
    let d = MF_DIRS[face as usize];
    if !sculk_is_full_collision(world, (pos.0 + d.0, pos.1 + d.1, pos.2 + d.2)) {
        return None;
    }
    let base_mask = if let Some(m) = ms.mask_of(old_state) {
        if (m & (1 << face)) != 0 {
            return None;
        }
        m
    } else if is_water(old_state) {
        1 << 6
    } else if is_air(old_state) {
        0
    } else {
        return None;
    };
    Some(ms.states[(base_mask | (1 << face)) as usize])
}

fn sculk_spread_from_face_toward_direction(
    world: &mut DecoGrid<'_>,
    ms: &MultifaceStates,
    state: u32,
    pos: (i32, i32, i32),
    from_face: u8,
    spread_dir: u8,
    spread_types: &[u8],
) -> bool {
    if (spread_dir / 2) == (from_face / 2) {
        return false;
    }
    // isOtherBlockValidAsSource(state) = !state.is(sculk_vein)
    let is_sculk_vein = ms.mask_of(state).is_some();
    let mask = ms.mask_of(state).unwrap_or(0);
    let ok = !is_sculk_vein || ((mask & (1 << from_face)) != 0 && (mask & (1 << spread_dir)) == 0);
    if !ok {
        return false;
    }
    let fdx = MF_DIRS[from_face as usize];
    let sdx = MF_DIRS[spread_dir as usize];
    for &ty in spread_types {
        // 0 = SAME_POSITION, 1 = SAME_PLANE, 2 = WRAP_AROUND
        let (sp, face) = match ty {
            0 => (pos, spread_dir),
            1 => ((pos.0 + sdx.0, pos.1 + sdx.1, pos.2 + sdx.2), from_face),
            _ => (
                (
                    pos.0 + sdx.0 + fdx.0,
                    pos.1 + sdx.1 + fdx.1,
                    pos.2 + sdx.2 + fdx.2,
                ),
                MF_OPP[spread_dir as usize],
            ),
        };
        if sculk_spreader_can_spread_into(world, ms, pos, sp, face) {
            let old = world.get(sp.0, sp.1, sp.2);
            if let Some(new_state) = sculk_vein_state_for_placement(world, ms, old, sp, face) {
                world.set(sp.0, sp.1, sp.2, new_state);
                return true;
            }
        }
    }
    false
}

fn sculk_spread_from_face_toward_all_directions(
    world: &mut DecoGrid<'_>,
    ms: &MultifaceStates,
    state: u32,
    pos: (i32, i32, i32),
    starting_face: u8,
    spread_types: &[u8],
) -> bool {
    let mut any = false;
    for spread_dir in 0..6u8 {
        if sculk_spread_from_face_toward_direction(
            world,
            ms,
            state,
            pos,
            starting_face,
            spread_dir,
            spread_types,
        ) {
            any = true;
        }
    }
    any
}

/// `SculkVeinBlock.veinSpreader.spreadAll` / `sameSpaceSpreader.spreadAll`.
fn sculk_vein_spread_all(
    world: &mut DecoGrid<'_>,
    ms: &MultifaceStates,
    state: u32,
    pos: (i32, i32, i32),
    spread_types: &[u8],
) -> bool {
    let mask = ms.mask_of(state);
    let is_sculk_vein = mask.is_some();
    let mut any = false;
    for face in 0..6u8 {
        let from_mask = mask.map(|m| (m & (1 << face)) != 0).unwrap_or(false);
        if (!is_sculk_vein || from_mask)
            && sculk_spread_from_face_toward_all_directions(
                world,
                ms,
                state,
                pos,
                face,
                spread_types,
            )
        {
            any = true;
        }
    }
    any
}

fn sculk_vein_on_discharged(
    world: &mut DecoGrid<'_>,
    ms: &MultifaceStates,
    state: u32,
    pos: (i32, i32, i32),
) {
    let Some(mut mask) = ms.mask_of(state) else {
        return;
    };
    let sculk = st("minecraft:sculk");
    for dir in 0..6u8 {
        if (mask & (1 << dir)) != 0 {
            let d = MF_DIRS[dir as usize];
            if world.get(pos.0 + d.0, pos.1 + d.1, pos.2 + d.2) == sculk {
                mask &= !(1 << dir);
            }
        }
    }
    let face_mask = mask & 0x3f;
    if face_mask == 0 {
        let replacement = if is_water(state) {
            st("minecraft:water")
        } else {
            0
        };
        world.set(pos.0, pos.1, pos.2, replacement);
    } else {
        let wl = (mask & (1 << 6)) != 0;
        world.set(pos.0, pos.1, pos.2, sculk_vein_state(ms, face_mask, wl));
    }
}

fn sculk_non_corner_neighbours() -> &'static [(i32, i32, i32); 18] {
    static LIST: OnceLock<[(i32, i32, i32); 18]> = OnceLock::new();
    LIST.get_or_init(|| {
        let mut out = [(0i32, 0i32, 0i32); 18];
        let mut idx = 0usize;
        // BlockPos.betweenClosedStream(-1..1): x fastest, then y, then z
        for z in -1..=1 {
            for y in -1..=1 {
                for x in -1..=1 {
                    if (x == 0 || y == 0 || z == 0) && !(x == 0 && y == 0 && z == 0) {
                        out[idx] = (x, y, z);
                        idx += 1;
                    }
                }
            }
        }
        out
    })
}

fn sculk_is_unobstructed(
    world: &DecoGrid<'_>,
    from: (i32, i32, i32),
    dir: (i32, i32, i32),
) -> bool {
    let test = (from.0 + dir.0, from.1 + dir.1, from.2 + dir.2);
    !sculk_is_full_collision(world, test)
}

fn sculk_is_movement_unobstructed(
    world: &DecoGrid<'_>,
    from: (i32, i32, i32),
    to: (i32, i32, i32),
) -> bool {
    let manhattan = (from.0 - to.0).abs() + (from.1 - to.1).abs() + (from.2 - to.2).abs();
    if manhattan == 1 {
        return true;
    }
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    let dz = to.2 - from.2;
    let dir_x = (dx.signum(), 0, 0);
    let dir_y = (0, dy.signum(), 0);
    let dir_z = (0, 0, dz.signum());
    if dx == 0 {
        sculk_is_unobstructed(world, from, dir_y) || sculk_is_unobstructed(world, from, dir_z)
    } else if dy == 0 {
        sculk_is_unobstructed(world, from, dir_x) || sculk_is_unobstructed(world, from, dir_z)
    } else {
        sculk_is_unobstructed(world, from, dir_x) || sculk_is_unobstructed(world, from, dir_y)
    }
}

fn sculk_is_sculk_behaviour_block(state: u32) -> bool {
    let name = GameRegistries::global()
        .block_name_from_state(state)
        .unwrap_or_default();
    matches!(name.as_str(), "minecraft:sculk" | "minecraft:sculk_vein")
}

fn sculk_get_valid_movement_pos(
    world: &DecoGrid<'_>,
    pos: (i32, i32, i32),
    rng: &mut WorldgenRandom,
    origin: (i32, i32, i32),
) -> Option<(i32, i32, i32)> {
    let mut offsets: Vec<(i32, i32, i32)> = sculk_non_corner_neighbours().to_vec();
    mf_shuffle_tuples(&mut offsets, rng);
    let sculk_replaceable = tag_states("minecraft:sculk_replaceable");
    let mut sculk_position = pos;
    for off in offsets {
        let neighbour = (pos.0 + off.0, pos.1 + off.1, pos.2 + off.2);
        let dist_sq = (origin.0 - neighbour.0).pow(2) + (origin.2 - neighbour.2).pow(2);
        if dist_sq > 144 {
            continue;
        }
        let transferee = world.get(neighbour.0, neighbour.1, neighbour.2);
        if sculk_is_sculk_behaviour_block(transferee)
            && sculk_is_movement_unobstructed(world, pos, neighbour)
        {
            sculk_position = neighbour;
            let name = GameRegistries::global()
                .block_name_from_state(transferee)
                .unwrap_or_default();
            if name == "minecraft:sculk_vein" {
                // SculkVeinBlock.hasSubstrateAccess: any face touching #sculk_replaceable
                let ms_local = MultifaceStates::load(MultifaceKind::SculkVein);
                if sculk_vein_has_substrate_access(
                    world,
                    &ms_local,
                    transferee,
                    neighbour,
                    &sculk_replaceable,
                ) {
                    break;
                }
            }
        }
    }
    if sculk_position == pos {
        None
    } else {
        Some(sculk_position)
    }
}

fn mf_shuffle_tuples<T>(list: &mut [T], rng: &mut WorldgenRandom) {
    let mut i = list.len();
    while i > 1 {
        let j = rng.next_u32_bounded(i as u32) as usize;
        list.swap(i - 1, j);
        i -= 1;
    }
}

fn sculk_can_place_growth(world: &DecoGrid<'_>, pos: (i32, i32, i32), inhibitors: &[u32]) -> bool {
    let above = world.get(pos.0, pos.1 + 1, pos.2);
    if !(is_air(above) || is_water(above)) {
        return false;
    }
    let mut found = 0;
    for dy in 0..=2 {
        for dz in -4..=4 {
            for dx in -4..=4 {
                let s = world.get(pos.0 + dx, pos.1 + dy, pos.2 + dz);
                if inhibitors.contains(&s) {
                    found += 1;
                    if found > 2 {
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn sculk_random_growth_state(
    world: &DecoGrid<'_>,
    pos: (i32, i32, i32),
    rng: &mut WorldgenRandom,
) -> u32 {
    let waterlogged = is_water(world.get(pos.0, pos.1, pos.2));
    if rng.next_u32_bounded(11) == 0 {
        st_props(
            "minecraft:sculk_shrieker",
            &[
                ("can_summon", "true"),
                ("shrieking", "false"),
                ("waterlogged", if waterlogged { "true" } else { "false" }),
            ],
        )
    } else {
        st_props(
            "minecraft:sculk_sensor",
            &[
                ("power", "0"),
                ("sculk_sensor_phase", "inactive"),
                ("waterlogged", if waterlogged { "true" } else { "false" }),
            ],
        )
    }
}

fn sculk_charge_decay_penalty(pos: (i32, i32, i32), origin: (i32, i32, i32), charge: i32) -> i32 {
    let no_growth_radius = 1.0_f32;
    let dist = (((pos.0 - origin.0).pow(2) + (pos.1 - origin.1).pow(2) + (pos.2 - origin.2).pow(2))
        as f32)
        .sqrt();
    let outer_sq = (dist - no_growth_radius).powi(2);
    let max_reach_sq = (24.0_f32 - no_growth_radius).powi(2);
    let factor = (outer_sq / max_reach_sq).min(1.0_f32);
    (charge as f32 * factor * 0.5_f32) as i32
}

fn sculk_cursor_update(
    world: &mut DecoGrid<'_>,
    ms: &MultifaceStates,
    rng: &mut WorldgenRandom,
    cursor: &mut SculkCursor,
    origin: (i32, i32, i32),
    spread_veins: bool,
    replaceable_worldgen: &[u32],
    sculk_growth_inhibitors: &[u32],
) {
    if cursor.charge <= 0 {
        return;
    }
    if cursor.update_delay > 0 {
        cursor.update_delay -= 1;
        return;
    }
    let mut current = world.get(cursor.pos.0, cursor.pos.1, cursor.pos.2);
    let name = GameRegistries::global()
        .block_name_from_state(current)
        .unwrap_or_default();
    let kind = match name.as_str() {
        "minecraft:sculk" => 1,      // SculkBlock
        "minecraft:sculk_vein" => 2, // SculkVeinBlock
        _ => 0,                      // DEFAULT
    };
    let mut kind = kind;
    if spread_veins {
        // attemptSpreadVein
        let spread_result = match kind {
            1 => {
                // SculkBlock inherits default attemptSpreadVein
                sculk_vein_spread_all(world, ms, current, cursor.pos, &[0, 1, 2])
            }
            2 => {
                // SculkVeinBlock does not override attemptSpreadVein; interface default uses getSpreader()
                sculk_vein_spread_all(world, ms, current, cursor.pos, &[0, 1, 2])
            }
            _ => {
                if let Some(facings) = cursor.facings {
                    if !(facings == 0) {
                        if is_air(current) || is_water(current) {
                            let mut faces = Vec::new();
                            for f in 0..6u8 {
                                if (facings & (1 << f)) != 0 {
                                    faces.push(f);
                                }
                            }
                            sculk_vein_regrow(world, ms, cursor.pos, current, &faces)
                        } else {
                            false
                        }
                    } else {
                        // empty facings -> super: getSpreader().spreadAll
                        sculk_vein_spread_all(world, ms, current, cursor.pos, &[0, 1, 2])
                    }
                } else {
                    // sameSpaceSpreader.spreadAll (SAME_POSITION only)
                    sculk_vein_spread_all(world, ms, current, cursor.pos, &[0])
                }
            }
        };
        if spread_result && kind != 1 {
            // canChangeBlockStateOnSpread: SculkBlock returns false, others true
            current = world.get(cursor.pos.0, cursor.pos.1, cursor.pos.2);
            let n2 = GameRegistries::global()
                .block_name_from_state(current)
                .unwrap_or_default();
            kind = match n2.as_str() {
                "minecraft:sculk" => 1,
                "minecraft:sculk_vein" => 2,
                _ => 0,
            };
        }
    }

    // attemptUseCharge
    cursor.charge = match kind {
        1 => {
            // SculkBlock
            let charge = cursor.charge;
            if charge != 0 && rng.next_u32_bounded(5) == 0 {
                let charge_pos = cursor.pos;
                let dist_sq = (charge_pos.0 - origin.0).pow(2)
                    + (charge_pos.1 - origin.1).pow(2)
                    + (charge_pos.2 - origin.2).pow(2);
                let close = (dist_sq as f64) < 1.0;
                if !close && sculk_can_place_growth(world, charge_pos, sculk_growth_inhibitors) {
                    let cost = 50;
                    if (rng.next_u32_bounded(cost as u32) as i32) < charge {
                        let growth_pos = (charge_pos.0, charge_pos.1 + 1, charge_pos.2);
                        let growth = sculk_random_growth_state(world, growth_pos, rng);
                        world.set(growth_pos.0, growth_pos.1, growth_pos.2, growth);
                    }
                    (charge - cost).max(0)
                } else if rng.next_u32_bounded(10) != 0 {
                    charge
                } else {
                    charge
                        - if close {
                            1
                        } else {
                            sculk_charge_decay_penalty(charge_pos, origin, charge)
                        }
                }
            } else {
                charge
            }
        }
        2 => {
            // SculkVeinBlock
            let placed = if spread_veins {
                sculk_attempt_place_sculk(world, ms, rng, cursor.pos, replaceable_worldgen)
            } else {
                false
            };
            if placed {
                cursor.charge - 1
            } else if rng.next_u32_bounded(5) == 0 {
                (cursor.charge as f32 * 0.5) as i32
            } else {
                cursor.charge
            }
        }
        _ => {
            // DEFAULT
            if cursor.decay_delay > 0 {
                cursor.charge
            } else {
                0
            }
        }
    };

    if cursor.charge <= 0 {
        if kind == 2 {
            sculk_vein_on_discharged(world, ms, current, cursor.pos);
        }
        return;
    }
    if let Some(transfer) = sculk_get_valid_movement_pos(world, cursor.pos, rng, origin) {
        if kind == 2 {
            sculk_vein_on_discharged(world, ms, current, cursor.pos);
        }
        cursor.pos = transfer;
        current = world.get(transfer.0, transfer.1, transfer.2);
    } else {
        if kind == 2 {
            sculk_vein_on_discharged(world, ms, current, cursor.pos);
        }
        cursor.charge = 0;
        return;
    }
    if sculk_is_sculk_behaviour_block(current) {
        cursor.facings = Some(ms.mask_of(current).map(|m| m & 0x3f).unwrap_or(0));
    }
    cursor.decay_delay = if kind == 0 {
        (cursor.decay_delay - 1).max(0)
    } else {
        1
    };
    cursor.update_delay = 1;
}

fn sculk_attempt_place_sculk(
    world: &mut DecoGrid<'_>,
    ms: &MultifaceStates,
    rng: &mut WorldgenRandom,
    pos: (i32, i32, i32),
    replaceable_worldgen: &[u32],
) -> bool {
    let state = world.get(pos.0, pos.1, pos.2);
    let Some(mask) = ms.mask_of(state) else {
        return false;
    };
    let mut dirs: Vec<u8> = (0..6u8).collect();
    mf_shuffle(&mut dirs, rng);
    let sculk = st("minecraft:sculk");
    for support in dirs {
        if (mask & (1 << support)) == 0 {
            continue;
        }
        let d = MF_DIRS[support as usize];
        let support_pos = (pos.0 + d.0, pos.1 + d.1, pos.2 + d.2);
        let support_state = world.get(support_pos.0, support_pos.1, support_pos.2);
        if replaceable_worldgen.contains(&support_state) {
            world.set(support_pos.0, support_pos.1, support_pos.2, sculk);
            sculk_vein_spread_all(world, ms, sculk, support_pos, &[0, 1, 2]);
            let skip = MF_OPP[support as usize];
            for vein_dir in 0..6u8 {
                if vein_dir != skip {
                    let vd = MF_DIRS[vein_dir as usize];
                    let vein_pos = (
                        support_pos.0 + vd.0,
                        support_pos.1 + vd.1,
                        support_pos.2 + vd.2,
                    );
                    let possible = world.get(vein_pos.0, vein_pos.1, vein_pos.2);
                    if ms.mask_of(possible).is_some() {
                        sculk_vein_on_discharged(world, ms, possible, vein_pos);
                    }
                }
            }
            return true;
        }
    }
    false
}

fn sculk_can_spread_from(world: &DecoGrid<'_>, origin: (i32, i32, i32)) -> bool {
    let start = world.get(origin.0, origin.1, origin.2);
    if sculk_is_sculk_behaviour_block(start) {
        return true;
    }
    if is_air(start) || is_water(start) {
        for d in MF_DIRS {
            if sculk_is_full_collision(world, (origin.0 + d.0, origin.1 + d.1, origin.2 + d.2)) {
                return true;
            }
        }
    }
    false
}

fn place_sculk_patch(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &SculkPatchCfg,
    origin: (i32, i32, i32),
) -> bool {
    if !sculk_can_spread_from(world, origin) {
        return false;
    }
    let ms = MultifaceStates::load(MultifaceKind::SculkVein);
    S_CACHE.with(|c| *c.borrow_mut() = Some(MultifaceStates::load(MultifaceKind::SculkVein)));
    let replaceable_worldgen = tag_states("minecraft:sculk_replaceable_world_gen");
    let inhibitors = tag_states("minecraft:sculk_growth_inhibitors");
    let mut cursors: Vec<SculkCursor> = Vec::new();
    let total_rounds = cfg.spread_rounds + cfg.growth_rounds;
    for round in 0..total_rounds {
        for _ in 0..cfg.charge_count {
            let mut charge = cfg.amount_per_charge;
            while charge > 0 {
                let current = charge.min(1000);
                if cursors.len() < 32 {
                    cursors.push(SculkCursor {
                        pos: origin,
                        charge: current,
                        update_delay: 0,
                        decay_delay: 1,
                        facings: None,
                    });
                }
                charge -= current;
            }
        }
        let spread_veins = round < cfg.spread_rounds;
        for _ in 0..cfg.spread_attempts {
            let mut processed = Vec::with_capacity(cursors.len());
            for mut cursor in cursors.drain(..) {
                let chessboard = (cursor.pos.0 - origin.0)
                    .abs()
                    .max((cursor.pos.1 - origin.1).abs())
                    .max((cursor.pos.2 - origin.2).abs());
                if chessboard > 1024 {
                    continue;
                }
                sculk_cursor_update(
                    world,
                    &ms,
                    rng,
                    &mut cursor,
                    origin,
                    spread_veins,
                    &replaceable_worldgen,
                    &inhibitors,
                );
                if cursor.charge > 0 {
                    processed.push(cursor);
                }
            }
            cursors = processed;
        }
        cursors.clear();
    }
    true
}

// ----- Biome info noise (SimplexNoise(WorldgenRandom(LegacyRandomSource(2345)), true)) -----

struct BiomeInfoNoise {
    perm: [u8; 256],
}

impl BiomeInfoNoise {
    fn new() -> Self {
        let mut rng = super::noise::LegacyRandomSource::new(2345);
        let _ = rng.next_f64();
        let _ = rng.next_f64();
        let _ = rng.next_f64();
        let mut perm = [0u8; 256];
        for (i, slot) in perm.iter_mut().enumerate() {
            *slot = i as u8;
        }
        for i in 0..256 {
            let j = i + rng.next_u32_bounded((256 - i) as u32) as usize;
            perm.swap(i, j);
        }
        Self { perm }
    }
    #[inline]
    fn permute(&self, idx: i32) -> i32 {
        i32::from(self.perm[(idx & 255) as usize])
    }
    fn sample(&self, xin: f64, yin: f64) -> f32 {
        let sqrt_3 = 3.0_f64.sqrt();
        let f2 = 0.5 * (sqrt_3 - 1.0);
        let g2 = (3.0 - sqrt_3) / 6.0;
        let s = (xin + yin) * f2;
        let i = (xin + s).floor() as i32;
        let j = (yin + s).floor() as i32;
        let t = f64::from(i + j) * g2;
        let x0 = xin - (f64::from(i) - t);
        let y0 = yin - (f64::from(j) - t);
        let (i1, j1) = if x0 > y0 { (1, 0) } else { (0, 1) };
        let x1 = x0 - f64::from(i1) + g2;
        let y1 = y0 - f64::from(j1) + g2;
        let x2 = x0 - 1.0 + 2.0 * g2;
        let y2 = y0 - 1.0 + 2.0 * g2;
        let ii = i & 255;
        let jj = j & 255;
        let gi0 = self.permute(ii + self.permute(jj)) % 12;
        let gi1 = self.permute(ii + i1 + self.permute(jj + j1)) % 12;
        let gi2 = self.permute(ii + 1 + self.permute(jj + 1)) % 12;
        const GRAD: [(i32, i32); 16] = [
            (1, 1),
            (-1, 1),
            (1, -1),
            (-1, -1),
            (1, 0),
            (-1, 0),
            (1, 0),
            (-1, 0),
            (0, 1),
            (0, -1),
            (0, 1),
            (0, -1),
            (1, 1),
            (0, -1),
            (-1, 1),
            (0, -1),
        ];
        let corner = |gi: i32, x: f64, y: f64| -> f64 {
            let mut t0 = 0.5 - x * x - y * y;
            if t0 < 0.0 {
                0.0
            } else {
                t0 *= t0;
                let g = GRAD[(gi & 15) as usize];
                t0 * t0 * (f64::from(g.0) * x + f64::from(g.1) * y)
            }
        };
        (70.0 * (corner(gi0, x0, y0) + corner(gi1, x1, y1) + corner(gi2, x2, y2))) as f32
    }
}

fn build_tag_bitmap(tag: &str) -> Vec<bool> {
    let total = GameRegistries::global().total_block_states() as usize;
    let mut v = vec![false; total];
    for st_id in tag_states(tag) {
        if let Some(slot) = v.get_mut(st_id as usize) {
            *slot = true;
        }
    }
    v
}

#[inline]
fn heightmap_motion_in() -> &'static [bool] {
    static TABLE: OnceLock<Vec<bool>> = OnceLock::new();
    TABLE.get_or_init(|| build_tag_bitmap("minecraft:blocks_motion_in_heightmap"))
}

#[inline]
fn heightmap_motion_no_leaves() -> &'static [bool] {
    static TABLE: OnceLock<Vec<bool>> = OnceLock::new();
    TABLE.get_or_init(|| build_tag_bitmap("minecraft:blocks_motion_in_heightmap_no_leaves"))
}

fn biome_info_noise() -> &'static BiomeInfoNoise {
    static NOISE: OnceLock<BiomeInfoNoise> = OnceLock::new();
    NOISE.get_or_init(BiomeInfoNoise::new)
}

// ----- Block state providers -------------------------------------------------

#[derive(Clone, Debug)]
pub(super) enum StateProvider {
    Rotated([u32; 3]),
    Simple(u32),
    FlowerNoise(Box<extra::FlowerNoise>),
    Weighted(Vec<(StateProvider, i32)>),
    RandomizedInt {
        source: Box<StateProvider>,
        property: String,
        values: IntProv,
    },
    /// `RuleBasedBlockStateProvider`: first rule whose predicate holds provides the state.
    RuleBased {
        rules: Vec<(BPred, StateProvider)>,
        fallback: Option<Box<StateProvider>>,
    },
}

pub(super) fn parse_state_provider(v: &Value) -> StateProvider {
    match v {
        Value::String(s) => StateProvider::Simple(st(&normalize_id(s))),
        Value::Object(_) => {
            let ty = v.get("type").and_then(Value::as_str).map(normalize_id);
            match ty.as_deref() {
                Some("minecraft:rotated") => {
                    let name = block_name(parse_simple_state_val(&v["state"]));
                    StateProvider::Rotated(
                        ["x", "y", "z"].map(|axis| st_props(&name, &[("axis", axis)])),
                    )
                }
                Some("minecraft:weighted") | Some("minecraft:weighted_state_provider") => {
                    let entries = v
                        .get("entries")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .map(|e| {
                                    let weight =
                                        e.get("weight").and_then(Value::as_i64).unwrap_or(1) as i32;
                                    let data = e.get("data").unwrap_or(e);
                                    (parse_state_provider(data), weight)
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    StateProvider::Weighted(entries)
                }
                Some("minecraft:randomized_int")
                | Some("minecraft:randomized_int_state_provider") => StateProvider::RandomizedInt {
                    source: Box::new(parse_state_provider(&v["source"])),
                    property: v
                        .get("property")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    values: v
                        .get("values")
                        .and_then(IntProv::parse)
                        .unwrap_or(IntProv::Const(0)),
                },
                Some("minecraft:rule_based") | Some("minecraft:rule_based_state_provider") => {
                    let rules = v
                        .get("rules")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|r| {
                                    let pred = r.get("if_true").map(parse_bpred)?;
                                    let then = r.get("then").map(parse_state_provider)?;
                                    Some((pred, then))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let fallback = v
                        .get("fallback")
                        .filter(|f| !f.is_null())
                        .map(|f| Box::new(parse_state_provider(f)));
                    StateProvider::RuleBased { rules, fallback }
                }
                _ => StateProvider::Simple(parse_simple_state_val(v)),
            }
        }
        _ => StateProvider::Simple(0),
    }
}

impl StateProvider {
    pub(super) fn sample(&self, rng: &mut WorldgenRandom) -> u32 {
        match self {
            StateProvider::Rotated(states) => states[rng.next_u32_bounded(3) as usize],
            StateProvider::Simple(s) => *s,
            StateProvider::Weighted(entries) => {
                let total: i32 = entries.iter().map(|(_, w)| *w).sum();
                if total <= 0 || entries.is_empty() {
                    return 0;
                }
                let mut sel = rng.next_u32_bounded(total as u32) as i32;
                for (p, w) in entries {
                    sel -= *w;
                    if sel < 0 {
                        return p.sample(rng);
                    }
                }
                0
            }
            StateProvider::RandomizedInt {
                source,
                property,
                values,
            } => {
                let base = source.sample(rng);
                let table = BlockStateTable::global();
                let mut props = table.properties(base);
                let Some((_, value)) = props.iter_mut().find(|(key, _)| key == property) else {
                    return base;
                };
                *value = values.sample(rng).to_string();
                table.state_id(&block_name(base), &props).unwrap_or(base)
            }
            StateProvider::RuleBased { .. } | StateProvider::FlowerNoise(_) => 0,
        }
    }

    /// `BlockStateProvider.getOptionalState(level, random, pos)`.
    pub(super) fn get_optional(
        &self,
        world: &DecoGrid<'_>,
        rng: &mut WorldgenRandom,
        pos: (i32, i32, i32),
    ) -> Option<u32> {
        match self {
            StateProvider::FlowerNoise(noise) => Some(noise.sample(rng, pos)),
            StateProvider::RuleBased { rules, fallback } => {
                for (pred, then) in rules {
                    if world.test_bpred(pred, pos.0, pos.1, pos.2)
                        && let Some(s) = then.get_optional(world, rng, pos)
                    {
                        return Some(s);
                    }
                }
                fallback
                    .as_ref()
                    .and_then(|f| f.get_optional(world, rng, pos))
            }
            _ => Some(self.sample(rng)),
        }
    }
}

// ----- Block survival --------------------------------------------------------

pub(super) fn block_name(state: u32) -> String {
    GameRegistries::global()
        .block_name_from_state(state)
        .unwrap_or_default()
}

#[inline]
pub(super) fn state_tag_contains(tag: &str, state: u32) -> bool {
    let cached: Option<&'static [bool]> =
        match tag {
            "minecraft:supports_vegetation" => {
                static T: OnceLock<Vec<bool>> = OnceLock::new();
                Some(T.get_or_init(|| build_tag_bitmap("minecraft:supports_vegetation")))
            }
            "minecraft:supports_dry_vegetation" => {
                static T: OnceLock<Vec<bool>> = OnceLock::new();
                Some(T.get_or_init(|| build_tag_bitmap("minecraft:supports_dry_vegetation")))
            }
            "minecraft:supports_sugar_cane" => {
                static T: OnceLock<Vec<bool>> = OnceLock::new();
                Some(T.get_or_init(|| build_tag_bitmap("minecraft:supports_sugar_cane")))
            }
            "minecraft:supports_cactus" => {
                static T: OnceLock<Vec<bool>> = OnceLock::new();
                Some(T.get_or_init(|| build_tag_bitmap("minecraft:supports_cactus")))
            }
            "minecraft:overrides_mushroom_light_requirement" => {
                static T: OnceLock<Vec<bool>> = OnceLock::new();
                Some(T.get_or_init(|| {
                    build_tag_bitmap("minecraft:overrides_mushroom_light_requirement")
                }))
            }
            "minecraft:replaceable_by_trees" => {
                static T: OnceLock<Vec<bool>> = OnceLock::new();
                Some(T.get_or_init(|| build_tag_bitmap("minecraft:replaceable_by_trees")))
            }
            _ => None,
        };
    if let Some(table) = cached {
        return table.get(state as usize).copied().unwrap_or(false);
    }
    let name = block_name(state);
    TagRegistry::global().has_block_tag(tag, &name)
}

fn state_is_would_survive(world: &DecoGrid<'_>, state: u32, pos: (i32, i32, i32)) -> bool {
    let name = block_name(state);
    let short = name.strip_prefix("minecraft:").unwrap_or(&name);
    let below = world.get(pos.0, pos.1 - 1, pos.2);
    match short {
        "short_grass" | "fern" | "tall_grass" | "large_fern" | "bush" | "wildflowers"
        | "dandelion" | "poppy" | "blue_orchid" | "allium" | "azure_bluet" | "red_tulip"
        | "orange_tulip" | "white_tulip" | "pink_tulip" | "oxeye_daisy" | "cornflower"
        | "lily_of_the_valley" | "torchflower" | "closed_eyeblossom" | "open_eyeblossom"
        | "sunflower" | "lilac" | "rose_bush" | "peony" | "pitcher_plant" | "sweet_berry_bush"
        | "firefly_bush" | "pink_petals" | "leaf_litter" | "brown_mushroom" | "red_mushroom" => {
            if matches!(short, "brown_mushroom" | "red_mushroom") {
                return solid_block(below)
                    || state_tag_contains("minecraft:overrides_mushroom_light_requirement", below);
            }
            state_tag_contains("minecraft:supports_vegetation", below)
        }
        "flower_plain" => state_tag_contains("minecraft:supports_vegetation", below),
        "dead_bush" | "short_dry_grass" | "tall_dry_grass" | "cactus_flower" => {
            state_tag_contains("minecraft:supports_dry_vegetation", below)
        }
        "seagrass" | "tall_seagrass" | "kelp" | "kelp_plant" => {
            // Seagrass canSurvive: below is solid (not water) and this pos is water
            let here_fluid = is_water(world.get(pos.0, pos.1, pos.2));
            here_fluid && solid_block(below) && below != st("minecraft:magma_block")
        }
        "sugar_cane" => {
            if block_name(below) == "minecraft:sugar_cane" {
                return true;
            }
            if state_tag_contains("minecraft:supports_sugar_cane", below) {
                for d in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                    let nb = world.get(pos.0 + d.0, pos.1 - 1, pos.2 + d.1);
                    if is_water(nb) {
                        return true;
                    }
                }
            }
            false
        }
        "cactus" => {
            block_name(below) == "minecraft:cactus"
                || state_tag_contains("minecraft:supports_cactus", below)
        }
        "lily_pad" => {
            let here = world.get(pos.0, pos.1, pos.2);
            if is_fluid(here) {
                return false;
            }
            is_water(below)
        }
        "sea_pickle" => mf_full_face(world, (pos.0, pos.1 - 1, pos.2)),
        "potent_sulfur" => true,
        // `VegetationBlock.canSurvive` (`#supports_vegetation` below).
        _ if short.ends_with("_sapling") => {
            state_tag_contains("minecraft:supports_vegetation", below)
        }
        _ => {
            // default: allow if replaceable air above solid or explicitly handled by predicate
            true
        }
    }
}

fn place_simple_block(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    provider: &StateProvider,
    pos: (i32, i32, i32),
) -> bool {
    if !world.in_bounds(pos.0, pos.1, pos.2) {
        return false;
    }
    let Some(state) = provider.get_optional(world, rng, pos) else {
        return false;
    };
    let name = block_name(state);
    let short = name.strip_prefix("minecraft:").unwrap_or(&name);
    if !state_is_would_survive(world, state, pos) {
        return false;
    }
    if matches!(
        short,
        "tall_grass"
            | "large_fern"
            | "sunflower"
            | "lilac"
            | "rose_bush"
            | "peony"
            | "pitcher_plant"
            | "tall_seagrass"
    ) {
        // DoublePlantBlock
        let above = world.get(pos.0, pos.1 + 1, pos.2);
        let state_fluid_water = is_water(state) || is_water_suspect_block(&name);
        let above_fluid_water = is_water(above) || is_water_suspect_block(&block_name(above));
        if !is_air(above)
            && ((state_fluid_water != above_fluid_water)
                || !(is_air(above)
                    || is_water(above)
                    || state_tag_contains("minecraft:replaceable_by_trees", above)))
        {
            return false;
        }
        let lower = state;
        let upper = st_props(&name, &[("half", "upper")]);
        world.set(pos.0, pos.1, pos.2, lower);
        world.set(pos.0, pos.1 + 1, pos.2, upper);
        return true;
    }
    world.set(pos.0, pos.1, pos.2, state);
    true
}

fn is_water_suspect_block(name: &str) -> bool {
    matches!(
        name,
        "minecraft:seagrass"
            | "minecraft:tall_seagrass"
            | "minecraft:kelp"
            | "minecraft:kelp_plant"
            | "minecraft:bubble_column"
    )
}

fn state_prop(state: u32, prop: &str) -> Option<String> {
    BlockStateTable::global()
        .properties(state)
        .into_iter()
        .find(|(k, _)| k == prop)
        .map(|(_, v)| v)
}

// ----- Block column ----------------------------------------------------------

#[derive(Clone, Debug)]
pub(in crate::world) struct BlockColumnCfg {
    allowed_placement: BPred,
    up: bool,
    layers: Vec<(IntProv, StateProvider)>,
    prioritize_tip: bool,
}

fn parse_block_column(ldr: &Loader, v: &Value) -> FeatureKind {
    let up = v.get("direction").and_then(Value::as_str).unwrap_or("up") == "up";
    let layers = v
        .get("layers")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|layer| {
                    let height = layer
                        .get("height")
                        .and_then(IntProv::parse)
                        .unwrap_or(IntProv::Const(1));
                    let provider = layer
                        .get("provider")
                        .map(|v| ldr.provider(v))
                        .unwrap_or(StateProvider::Simple(0));
                    (height, provider)
                })
                .collect()
        })
        .unwrap_or_default();
    FeatureKind::BlockColumn(BlockColumnCfg {
        allowed_placement: v
            .get("allowed_placement")
            .map(parse_bpred)
            .unwrap_or(BPred::AlwaysTrue),
        up,
        layers,
        prioritize_tip: v
            .get("prioritize_tip")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn place_block_column(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &BlockColumnCfg,
    origin: (i32, i32, i32),
) -> bool {
    let layer_count = cfg.layers.len();
    let mut layer_heights = vec![0i32; layer_count];
    let mut total_height = 0i32;
    for (i, (height, _)) in cfg.layers.iter().enumerate() {
        layer_heights[i] = height.sample(rng);
        total_height += layer_heights[i];
    }
    if total_height == 0 {
        return false;
    }
    let dir = if cfg.up { 1 } else { -1 };
    let mut next_y = origin.1 + dir;
    for y in 0..total_height {
        let ok = world.test_bpred(&cfg.allowed_placement, origin.0, next_y, origin.2);
        if !ok {
            // truncate
            let mut remove = total_height - y;
            if cfg.prioritize_tip {
                for h in layer_heights.iter_mut() {
                    if remove <= 0 {
                        break;
                    }
                    let take = (*h).min(remove);
                    remove -= take;
                    *h -= take;
                }
            } else {
                for h in layer_heights.iter_mut().rev() {
                    if remove <= 0 {
                        break;
                    }
                    let take = (*h).min(remove);
                    remove -= take;
                    *h -= take;
                }
            }
            break;
        }
        next_y += dir;
    }
    let mut y = origin.1;
    for (i, (_, provider)) in cfg.layers.iter().enumerate() {
        let count = layer_heights[i];
        if count != 0 {
            for _ in 0..count {
                let state = provider.sample(rng);
                world.set(origin.0, y, origin.2, state);
                y += dir;
            }
        }
    }
    true
}

// ----- Vines ----------------------------------------------------------------

fn place_vines(world: &mut DecoGrid<'_>, (x, y, z): (i32, i32, i32)) -> bool {
    if !world.in_bounds(x, y, z) || !is_air(world.get(x, y, z)) {
        return false;
    }
    // Direction.values(), excluding DOWN. Each placement makes at most one vine.
    for (face, neighbor) in [
        ("up", (x, y + 1, z)),
        ("north", (x, y, z - 1)),
        ("south", (x, y, z + 1)),
        ("west", (x - 1, y, z)),
        ("east", (x + 1, y, z)),
    ] {
        if mf_full_face(world, neighbor) {
            world.set(x, y, z, st_props("minecraft:vine", &[(face, "true")]));
            return true;
        }
    }
    false
}
