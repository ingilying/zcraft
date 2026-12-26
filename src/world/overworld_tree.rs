#![allow(
    clippy::too_many_arguments,
    clippy::needless_range_loop,
    clippy::type_complexity
)]
//! Data-driven Paper 26.3 tree features (`net.minecraft.world.level.levelgen.feature.TreeFeature`,
//! `FallenTreeFeature`, `AbstractHugeMushroomFeature` with their trunk/foliage placers, tree
//! decorators and the mangrove root placer), evaluated over a `DecoGrid`.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::OnceLock;

use serde_json::Value;

use super::light::BlockLightTable;
use super::noise::WorldgenRandom;
use super::overworld_decor::{
    BPred, DecoGrid, HmKind, IntProv, StateProvider, is_air, is_water, mth_cos, mth_sin,
    normalize_id, parse_bpred, parse_state_provider, parse_tag_or_blocks, random_between_inclusive,
    st,
};
use super::overworld_features::JavaBlockPosSet;
use crate::core::{BlockStateTable, GameRegistries};

pub(super) type Pos = (i32, i32, i32);

const DOWN: Pos = (0, -1, 0);
const UP: Pos = (0, 1, 0);
const NORTH: Pos = (0, 0, -1);
const SOUTH: Pos = (0, 0, 1);
const WEST: Pos = (-1, 0, 0);
const EAST: Pos = (1, 0, 0);
/// `Direction.Plane.HORIZONTAL` iteration order (`NORTH, EAST, SOUTH, WEST`).
const HORIZONTAL: [Pos; 4] = [NORTH, EAST, SOUTH, WEST];
/// `Direction.values()` order.
const DIRECTIONS: [Pos; 6] = [DOWN, UP, NORTH, SOUTH, WEST, EAST];

#[inline]
fn add(a: Pos, b: Pos) -> Pos {
    (a.0 + b.0, a.1 + b.1, a.2 + b.2)
}

#[inline]
fn rel(p: Pos, d: Pos, n: i32) -> Pos {
    (p.0 + d.0 * n, p.1 + d.1 * n, p.2 + d.2 * n)
}

#[inline]
fn manhattan(a: Pos, b: Pos) -> i32 {
    (a.0 - b.0).abs() + (a.1 - b.1).abs() + (a.2 - b.2).abs()
}

/// `Direction.Plane.HORIZONTAL.getRandomDirection(random)`.
#[inline]
fn random_horizontal(rng: &mut WorldgenRandom) -> Pos {
    HORIZONTAL[rng.next_u32_bounded(4) as usize]
}

#[inline]
fn clockwise(d: Pos) -> Pos {
    match d {
        NORTH => EAST,
        EAST => SOUTH,
        SOUTH => WEST,
        _ => NORTH,
    }
}

#[inline]
fn opposite(d: Pos) -> Pos {
    (-d.0, -d.1, -d.2)
}

/// `Util.shuffle(list, random)`.
fn java_shuffle<T>(list: &mut [T], rng: &mut WorldgenRandom) {
    let mut i = list.len();
    while i > 1 {
        let swap_to = rng.next_u32_bounded(i as u32) as usize;
        list.swap(i - 1, swap_to);
        i -= 1;
    }
}

#[inline]
fn next_int(rng: &mut WorldgenRandom, bound: i32) -> i32 {
    rng.next_u32_bounded(bound.max(1) as u32) as i32
}

fn build_tag_flags(tag: &str) -> Vec<bool> {
    let total = GameRegistries::global().total_block_states() as usize;
    let mut v = vec![false; total];
    for id in super::overworld_decor::tag_states(tag) {
        if let Some(slot) = v.get_mut(id as usize) {
            *slot = true;
        }
    }
    v
}

#[inline]
fn is_tag(state: u32, tag: &'static str) -> bool {
    let table: &'static [bool] = match tag {
        "minecraft:replaceable_by_trees" => {
            static T: OnceLock<Vec<bool>> = OnceLock::new();
            T.get_or_init(|| build_tag_flags("minecraft:replaceable_by_trees"))
        }
        "minecraft:logs" => {
            static T: OnceLock<Vec<bool>> = OnceLock::new();
            T.get_or_init(|| build_tag_flags("minecraft:logs"))
        }
        "minecraft:cannot_replace_below_tree_trunk" => {
            static T: OnceLock<Vec<bool>> = OnceLock::new();
            T.get_or_init(|| build_tag_flags("minecraft:cannot_replace_below_tree_trunk"))
        }
        "minecraft:leaves" => {
            static T: OnceLock<Vec<bool>> = OnceLock::new();
            T.get_or_init(|| build_tag_flags("minecraft:leaves"))
        }
        "minecraft:replaceable_by_mushrooms" => {
            static T: OnceLock<Vec<bool>> = OnceLock::new();
            T.get_or_init(|| build_tag_flags("minecraft:replaceable_by_mushrooms"))
        }
        _ => return super::overworld_decor::state_tag_contains(tag, state),
    };
    table.get(state as usize).copied().unwrap_or(false)
}

#[inline]
fn tree_trace_enabled() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("ZCRAFT_TREE_TRACE").is_some())
}

#[inline]
fn state_in_range(s: u32, range: (u32, u32)) -> bool {
    s >= range.0 && s < range.1
}

fn block_range(name: &str) -> (u32, u32) {
    GameRegistries::global()
        .block_state_range(name)
        .map(|(first, count, _)| (first, first + count))
        .unwrap_or((u32::MAX, u32::MAX))
}

const TP_PERSISTENT_TRUE: u8 = 1;
const TP_HAS_WATERLOGGED: u8 = 2;
const TP_WATERLOGGED_TRUE: u8 = 4;

struct TreePropTables {
    opt_distance: Vec<i8>,
    flags: Vec<u8>,
    distance_slot: Vec<u16>,
    distance_states: Vec<[u32; 7]>,
}

impl TreePropTables {
    #[inline]
    fn global() -> &'static Self {
        static INSTANCE: OnceLock<TreePropTables> = OnceLock::new();
        INSTANCE.get_or_init(Self::build)
    }

    fn build() -> Self {
        let regs = GameRegistries::global();
        let table = BlockStateTable::global();
        let total = regs.total_block_states() as usize;
        let mut opt_distance = vec![-1i8; total];
        let mut flags = vec![0u8; total];
        let mut distance_slot = vec![u16::MAX; total];
        let mut distance_states: Vec<[u32; 7]> = Vec::new();

        for id in 0..total as u32 {
            let idx = id as usize;
            if is_tag(id, "minecraft:logs") {
                opt_distance[idx] = 0;
            } else if let Some(d_str) = table.get_property(id, "distance")
                && let Ok(d) = d_str.parse::<i8>()
            {
                opt_distance[idx] = d;
                let row = [
                    table.with_property(id, "distance", "1"),
                    table.with_property(id, "distance", "2"),
                    table.with_property(id, "distance", "3"),
                    table.with_property(id, "distance", "4"),
                    table.with_property(id, "distance", "5"),
                    table.with_property(id, "distance", "6"),
                    table.with_property(id, "distance", "7"),
                ];
                let slot = distance_states
                    .iter()
                    .position(|r| *r == row)
                    .unwrap_or_else(|| {
                        let s = distance_states.len();
                        distance_states.push(row);
                        s
                    });
                distance_slot[idx] = slot as u16;
            }

            let mut f = 0u8;
            if table.has_property(id, "persistent", "true") {
                f |= TP_PERSISTENT_TRUE;
            }
            if let Some(wl) = table.get_property(id, "waterlogged") {
                f |= TP_HAS_WATERLOGGED;
                if wl == "true" {
                    f |= TP_WATERLOGGED_TRUE;
                }
            }
            flags[idx] = f;
        }

        Self {
            opt_distance,
            flags,
            distance_slot,
            distance_states,
        }
    }

    #[inline]
    fn optional_distance(&self, state: u32) -> Option<i32> {
        let v = *self.opt_distance.get(state as usize)?;
        (v >= 0).then_some(i32::from(v))
    }

    #[inline]
    fn set_distance(&self, state: u32, dist: usize) -> u32 {
        if (1..=7).contains(&dist)
            && let Some(&slot) = self.distance_slot.get(state as usize)
            && slot != u16::MAX
        {
            return self.distance_states[slot as usize][dist - 1];
        }
        state
    }

    #[inline]
    fn flags_of(&self, state: u32) -> u8 {
        self.flags.get(state as usize).copied().unwrap_or(0)
    }
}

#[inline]
fn has_prop(state: u32, key: &str) -> bool {
    BlockStateTable::global().has_property_key(state, key)
}

/// `state.setValue(property, value)`; returns the input unchanged when the property is absent.
#[inline]
fn set_prop(state: u32, key: &str, value: &str) -> u32 {
    BlockStateTable::global().with_property(state, key, value)
}

#[inline]
fn is_air_state(s: u32) -> bool {
    is_air(s)
}

#[inline]
fn is_vine_block(s: u32) -> bool {
    static RANGE: OnceLock<(u32, u32)> = OnceLock::new();
    state_in_range(s, *RANGE.get_or_init(|| block_range("minecraft:vine")))
}

fn parse_dir(s: &str) -> Pos {
    match s {
        "up" => UP,
        "north" => NORTH,
        "south" => SOUTH,
        "west" => WEST,
        "east" => EAST,
        _ => DOWN,
    }
}

/// IntProviders that may omit `"type"` (uniform by default).
fn int_prov(v: &Value) -> IntProv {
    if v.is_object() && v.get("type").is_none() {
        return IntProv::Uniform {
            min: v.get("min_inclusive").and_then(Value::as_i64).unwrap_or(0) as i32,
            max: v.get("max_inclusive").and_then(Value::as_i64).unwrap_or(0) as i32,
        };
    }
    IntProv::parse(v).unwrap_or(IntProv::Const(0))
}

fn int_bounds(p: &IntProv) -> (i32, i32) {
    match p {
        IntProv::Const(v) => (*v, *v),
        IntProv::Uniform { min, max } => (*min, *max),
        IntProv::Trapezoid { min, max, .. } => (*min, *max),
        IntProv::Clamped { source, min, max } => {
            let (a, b) = int_bounds(source);
            (a.max(*min), b.min(*max))
        }
        IntProv::ClampedNormal { min, max, .. } => (*min, *max),
        IntProv::VeryBiasedToBottom { min, max } | IntProv::BiasedToBottom { min, max } => {
            (*min, *max)
        }
        IntProv::WeightedList(dist) => {
            let mut lo = i32::MAX;
            let mut hi = i32::MIN;
            for (p, _) in dist {
                let (a, b) = int_bounds(p);
                lo = lo.min(a);
                hi = hi.max(b);
            }
            (lo, hi)
        }
    }
}

fn f32_key(v: &Value, key: &str) -> f32 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0) as f32
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum TrunkKind {
    Straight,
    DarkOak,
    Fancy,
    Bending {
        min_height_for_leaves: i32,
        bend_length: IntProv,
    },
    Forking,
    Giant,
    MegaJungle,
    Cherry {
        branch_count: IntProv,
        branch_horizontal_length: IntProv,
        branch_start: IntProv,
        branch_start_second: IntProv,
        branch_end: IntProv,
    },
    Poplar {
        trunk_height_above_branches: IntProv,
        branch_amount: IntProv,
    },
    UpwardsBranching {
        extra_branch_steps: IntProv,
        place_branch_per_log_probability: f32,
        extra_branch_length: IntProv,
        can_grow_through: Vec<u32>,
    },
}

#[derive(Clone, Debug)]
struct TrunkPlacer {
    base: i32,
    rand_a: i32,
    rand_b: i32,
    kind: TrunkKind,
}

impl TrunkPlacer {
    /// `TrunkPlacer.getTreeHeight`.
    fn height(&self, rng: &mut WorldgenRandom) -> i32 {
        self.base + next_int(rng, self.rand_a + 1) + next_int(rng, self.rand_b + 1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlobVariant {
    Blob,
    Bush,
}

#[derive(Clone, Debug)]
enum FoliageKind {
    Blob {
        radius: IntProv,
        offset: IntProv,
        height: i32,
        variant: BlobVariant,
    },
    DarkOak {
        radius: IntProv,
        offset: IntProv,
    },
    Fancy {
        radius: IntProv,
        offset: IntProv,
        height: i32,
    },
    Acacia {
        radius: IntProv,
        offset: IntProv,
    },
    Pine {
        radius: IntProv,
        offset: IntProv,
        height: IntProv,
    },
    Spruce {
        radius: IntProv,
        offset: IntProv,
        trunk_height: IntProv,
    },
    MegaPine {
        radius: IntProv,
        offset: IntProv,
        crown_height: IntProv,
    },
    Jungle {
        radius: IntProv,
        offset: IntProv,
        height: i32,
    },
    RandomSpread {
        radius: IntProv,
        offset: IntProv,
        foliage_height: IntProv,
        attempts: i32,
    },
    Cherry {
        radius: IntProv,
        offset: IntProv,
        height: IntProv,
        wide_bottom_layer_hole_chance: f32,
        corner_hole_chance: f32,
        hanging_leaves_chance: f32,
        hanging_leaves_extension_chance: f32,
    },
    Poplar {
        radius: IntProv,
        offset: IntProv,
        height: IntProv,
        side_hole_chance: f32,
    },
}

impl FoliageKind {
    fn radius(&self) -> &IntProv {
        match self {
            FoliageKind::Blob { radius, .. }
            | FoliageKind::DarkOak { radius, .. }
            | FoliageKind::Fancy { radius, .. }
            | FoliageKind::Acacia { radius, .. }
            | FoliageKind::Pine { radius, .. }
            | FoliageKind::Spruce { radius, .. }
            | FoliageKind::MegaPine { radius, .. }
            | FoliageKind::Jungle { radius, .. }
            | FoliageKind::RandomSpread { radius, .. }
            | FoliageKind::Cherry { radius, .. }
            | FoliageKind::Poplar { radius, .. } => radius,
        }
    }
    fn offset(&self) -> &IntProv {
        match self {
            FoliageKind::Blob { offset, .. }
            | FoliageKind::DarkOak { offset, .. }
            | FoliageKind::Fancy { offset, .. }
            | FoliageKind::Acacia { offset, .. }
            | FoliageKind::Pine { offset, .. }
            | FoliageKind::Spruce { offset, .. }
            | FoliageKind::MegaPine { offset, .. }
            | FoliageKind::Jungle { offset, .. }
            | FoliageKind::RandomSpread { offset, .. }
            | FoliageKind::Cherry { offset, .. }
            | FoliageKind::Poplar { offset, .. } => offset,
        }
    }

    /// `FoliagePlacer.foliageHeight(random, treeHeight, tree)`.
    fn foliage_height(&self, rng: &mut WorldgenRandom, tree_height: i32) -> i32 {
        match self {
            FoliageKind::Blob { height, .. }
            | FoliageKind::Fancy { height, .. }
            | FoliageKind::Jungle { height, .. } => *height,
            FoliageKind::DarkOak { .. } => 4,
            FoliageKind::Acacia { .. } => 0,
            FoliageKind::Pine { height, .. }
            | FoliageKind::MegaPine {
                crown_height: height,
                ..
            }
            | FoliageKind::RandomSpread {
                foliage_height: height,
                ..
            }
            | FoliageKind::Cherry { height, .. }
            | FoliageKind::Poplar { height, .. } => height.sample(rng),
            FoliageKind::Spruce { trunk_height, .. } => {
                4.max(tree_height - trunk_height.sample(rng))
            }
        }
    }

    /// `FoliagePlacer.foliageRadius(random, trunkHeight)`.
    fn foliage_radius(&self, rng: &mut WorldgenRandom, trunk_height: i32) -> i32 {
        match self {
            FoliageKind::Pine { .. } => {
                self.radius().sample(rng) + next_int(rng, (trunk_height + 1).max(1))
            }
            _ => self.radius().sample(rng),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum FeatureSize {
    TwoLayers {
        limit: i32,
        lower: i32,
        upper: i32,
    },
    ThreeLayers {
        limit: i32,
        upper_limit: i32,
        lower: i32,
        middle: i32,
        upper: i32,
    },
}

impl FeatureSize {
    fn size_at_height(&self, tree_height: i32, y: i32) -> i32 {
        match *self {
            FeatureSize::TwoLayers {
                limit,
                lower,
                upper,
            } => {
                if y < limit {
                    lower
                } else {
                    upper
                }
            }
            FeatureSize::ThreeLayers {
                limit,
                upper_limit,
                lower,
                middle,
                upper,
            } => {
                if y < limit {
                    lower
                } else if y >= tree_height - upper_limit {
                    upper
                } else {
                    middle
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
enum TreeDecorator {
    Beehive(f32),
    PlaceOnGround {
        tries: i32,
        radius: i32,
        height: i32,
        provider: StateProvider,
    },
    AlterGround(StateProvider),
    AttachedToLeaves {
        probability: f32,
        exclusion_radius_xz: i32,
        exclusion_radius_y: i32,
        provider: StateProvider,
        required_empty_blocks: i32,
        directions: Vec<Pos>,
    },
    AttachedToLogs {
        probability: f32,
        provider: StateProvider,
        directions: Vec<Pos>,
    },
    TrunkVine,
    LeaveVine(f32),
    Cocoa(f32),
    ShelfMushroom(f32),
    PaleMoss {
        leaves_probability: f32,
        trunk_probability: f32,
        ground_probability: f32,
    },
    CreakingHeart(f32),
}

#[derive(Clone, Debug)]
struct MangroveRoots {
    trunk_offset_y: IntProv,
    root_provider: StateProvider,
    above_root: Option<(f32, StateProvider)>,
    max_root_length: i32,
    max_root_width: i32,
    random_skew_chance: f32,
    can_grow_through: Vec<u32>,
    muddy_roots_in: Vec<u32>,
    muddy_roots_provider: StateProvider,
}

#[derive(Clone, Copy, Debug)]
enum BelowTrunk {
    None,
    Fixed(u32),
    /// `minecraft:soil_beneath_tree`: dirt unless the block is `#cannot_replace_below_tree_trunk`.
    SoilRule,
}

#[derive(Clone, Debug)]
pub(super) struct TreeCfg {
    trunk: StateProvider,
    trunk_placer: TrunkPlacer,
    foliage_provider: StateProvider,
    foliage: FoliageKind,
    root_placer: Option<MangroveRoots>,
    min_size: FeatureSize,
    min_clipped_height: Option<i32>,
    decorators: Vec<TreeDecorator>,
    ignore_vines: bool,
    below_trunk: BelowTrunk,
    /// Resolved `minecraft:pale_moss_patch` feature for `pale_moss` decorators (filled by the loader).
    pub(super) pale_moss_patch: Option<Box<PaleMossPatch>>,
}

#[derive(Clone, Debug)]
pub(super) struct FallenTreeCfg {
    trunk: StateProvider,
    log_length: IntProv,
    stump_decorators: Vec<TreeDecorator>,
    log_decorators: Vec<TreeDecorator>,
}

#[derive(Clone, Debug)]
pub(super) struct HugeMushroomCfg {
    brown: bool,
    cap: StateProvider,
    stem: StateProvider,
    foliage_radius: i32,
    can_place_on: BPred,
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

type Loader<'a> = &'a dyn Fn(&str) -> Option<Value>;

/// Resolves a block state provider that may be a registry id (`minecraft:soil_beneath_tree`).
fn provider(ldr: Loader<'_>, v: &Value) -> StateProvider {
    if let Value::String(s) = v {
        let id = normalize_id(s);
        let name = id.strip_prefix("minecraft:").unwrap_or(&id).to_owned();
        if let Some(json) = ldr(&format!("worldgen/block_state_provider/{name}.json")) {
            return parse_state_provider(&json);
        }
    }
    parse_state_provider(v)
}

fn parse_trunk(v: &Value, ldr: Loader<'_>) -> TrunkPlacer {
    let base = v.get("base_height").and_then(Value::as_i64).unwrap_or(0) as i32;
    let rand_a = v.get("height_rand_a").and_then(Value::as_i64).unwrap_or(0) as i32;
    let rand_b = v.get("height_rand_b").and_then(Value::as_i64).unwrap_or(0) as i32;
    let ty = v
        .get("type")
        .and_then(Value::as_str)
        .map(normalize_id)
        .unwrap_or_default();
    let kind = match ty.as_str() {
        "minecraft:dark_oak_trunk_placer" => TrunkKind::DarkOak,
        "minecraft:fancy_trunk_placer" => TrunkKind::Fancy,
        "minecraft:bending_trunk_placer" => TrunkKind::Bending {
            min_height_for_leaves: v
                .get("min_height_for_leaves")
                .and_then(Value::as_i64)
                .unwrap_or(1) as i32,
            bend_length: int_prov(v.get("bend_length").unwrap_or(&Value::Null)),
        },
        "minecraft:forking_trunk_placer" => TrunkKind::Forking,
        "minecraft:giant_trunk_placer" => TrunkKind::Giant,
        "minecraft:mega_jungle_trunk_placer" => TrunkKind::MegaJungle,
        "minecraft:cherry_trunk_placer" => {
            let start = int_prov(
                v.get("branch_start_offset_from_top")
                    .unwrap_or(&Value::Null),
            );
            let (smin, smax) = int_bounds(&start);
            TrunkKind::Cherry {
                branch_count: int_prov(v.get("branch_count").unwrap_or(&Value::Null)),
                branch_horizontal_length: int_prov(
                    v.get("branch_horizontal_length").unwrap_or(&Value::Null),
                ),
                branch_start: start,
                branch_start_second: IntProv::Uniform {
                    min: smin,
                    max: smax - 1,
                },
                branch_end: int_prov(v.get("branch_end_offset_from_top").unwrap_or(&Value::Null)),
            }
        }
        "minecraft:poplar_trunk_placer" => TrunkKind::Poplar {
            trunk_height_above_branches: int_prov(
                v.get("trunk_height_above_branches").unwrap_or(&Value::Null),
            ),
            branch_amount: int_prov(v.get("branch_amount").unwrap_or(&Value::Null)),
        },
        "minecraft:upwards_branching_trunk_placer" => TrunkKind::UpwardsBranching {
            extra_branch_steps: int_prov(v.get("extra_branch_steps").unwrap_or(&Value::Null)),
            place_branch_per_log_probability: f32_key(v, "place_branch_per_log_probability"),
            extra_branch_length: int_prov(v.get("extra_branch_length").unwrap_or(&Value::Null)),
            can_grow_through: match v.get("can_grow_through") {
                Some(Value::String(s)) if s.starts_with('#') => {
                    super::overworld_decor::tag_states(&normalize_id(&s[1..]))
                }
                Some(other) => parse_tag_or_blocks(other),
                None => Vec::new(),
            },
        },
        _ => TrunkKind::Straight,
    };
    let _ = ldr;
    TrunkPlacer {
        base,
        rand_a,
        rand_b,
        kind,
    }
}

fn parse_foliage(v: &Value) -> FoliageKind {
    let radius = || int_prov(v.get("radius").unwrap_or(&Value::Null));
    let offset = || int_prov(v.get("offset").unwrap_or(&Value::Null));
    let height = || v.get("height").and_then(Value::as_i64).unwrap_or(0) as i32;
    let hprov = |key: &str| int_prov(v.get(key).unwrap_or(&Value::Null));
    match normalize_id(v.get("type").and_then(Value::as_str).unwrap_or("")).as_str() {
        "minecraft:dark_oak_foliage_placer" => FoliageKind::DarkOak {
            radius: radius(),
            offset: offset(),
        },
        "minecraft:fancy_foliage_placer" => FoliageKind::Fancy {
            radius: radius(),
            offset: offset(),
            height: height(),
        },
        "minecraft:acacia_foliage_placer" => FoliageKind::Acacia {
            radius: radius(),
            offset: offset(),
        },
        "minecraft:pine_foliage_placer" => FoliageKind::Pine {
            radius: radius(),
            offset: offset(),
            height: hprov("height"),
        },
        "minecraft:spruce_foliage_placer" => FoliageKind::Spruce {
            radius: radius(),
            offset: offset(),
            trunk_height: hprov("trunk_height"),
        },
        "minecraft:mega_pine_foliage_placer" => FoliageKind::MegaPine {
            radius: radius(),
            offset: offset(),
            crown_height: hprov("crown_height"),
        },
        "minecraft:jungle_foliage_placer" => FoliageKind::Jungle {
            radius: radius(),
            offset: offset(),
            height: height(),
        },
        "minecraft:random_spread_foliage_placer" => FoliageKind::RandomSpread {
            radius: radius(),
            offset: offset(),
            foliage_height: hprov("foliage_height"),
            attempts: v
                .get("leaf_placement_attempts")
                .and_then(Value::as_i64)
                .unwrap_or(0) as i32,
        },
        "minecraft:cherry_foliage_placer" => FoliageKind::Cherry {
            radius: radius(),
            offset: offset(),
            height: hprov("height"),
            wide_bottom_layer_hole_chance: f32_key(v, "wide_bottom_layer_hole_chance"),
            corner_hole_chance: f32_key(v, "corner_hole_chance"),
            hanging_leaves_chance: f32_key(v, "hanging_leaves_chance"),
            hanging_leaves_extension_chance: f32_key(v, "hanging_leaves_extension_chance"),
        },
        "minecraft:poplar_foliage_placer" => FoliageKind::Poplar {
            radius: radius(),
            offset: offset(),
            height: hprov("height"),
            side_hole_chance: f32_key(v, "side_hole_chance"),
        },
        "minecraft:bush_foliage_placer" => FoliageKind::Blob {
            radius: radius(),
            offset: offset(),
            height: height(),
            variant: BlobVariant::Bush,
        },
        _ => FoliageKind::Blob {
            radius: radius(),
            offset: offset(),
            height: height(),
            variant: BlobVariant::Blob,
        },
    }
}

fn parse_decorators(v: Option<&Value>, ldr: Loader<'_>) -> Vec<TreeDecorator> {
    let mut out = Vec::new();
    let Some(arr) = v.and_then(Value::as_array) else {
        return out;
    };
    for d in arr {
        let Some(ty) = d.get("type").and_then(Value::as_str) else {
            continue;
        };
        let dirs = || {
            d.get("directions")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|s| s.as_str().map(parse_dir)).collect())
                .unwrap_or_default()
        };
        match normalize_id(ty).as_str() {
            "minecraft:beehive" => out.push(TreeDecorator::Beehive(f32_key(d, "probability"))),
            "minecraft:place_on_ground" => out.push(TreeDecorator::PlaceOnGround {
                tries: d.get("tries").and_then(Value::as_i64).unwrap_or(128) as i32,
                radius: d.get("radius").and_then(Value::as_i64).unwrap_or(2) as i32,
                height: d.get("height").and_then(Value::as_i64).unwrap_or(1) as i32,
                provider: provider(ldr, d.get("block_state_provider").unwrap_or(&Value::Null)),
            }),
            "minecraft:alter_ground" => out.push(TreeDecorator::AlterGround(provider(
                ldr,
                d.get("provider").unwrap_or(&Value::Null),
            ))),
            "minecraft:attached_to_leaves" => out.push(TreeDecorator::AttachedToLeaves {
                probability: f32_key(d, "probability"),
                exclusion_radius_xz: d
                    .get("exclusion_radius_xz")
                    .and_then(Value::as_i64)
                    .unwrap_or(0) as i32,
                exclusion_radius_y: d
                    .get("exclusion_radius_y")
                    .and_then(Value::as_i64)
                    .unwrap_or(0) as i32,
                provider: provider(ldr, d.get("block_provider").unwrap_or(&Value::Null)),
                required_empty_blocks: d
                    .get("required_empty_blocks")
                    .and_then(Value::as_i64)
                    .unwrap_or(1) as i32,
                directions: dirs(),
            }),
            "minecraft:attached_to_logs" => out.push(TreeDecorator::AttachedToLogs {
                probability: f32_key(d, "probability"),
                provider: provider(ldr, d.get("block_provider").unwrap_or(&Value::Null)),
                directions: dirs(),
            }),
            "minecraft:trunk_vine" => out.push(TreeDecorator::TrunkVine),
            "minecraft:leave_vine" => out.push(TreeDecorator::LeaveVine(f32_key(d, "probability"))),
            "minecraft:cocoa" => out.push(TreeDecorator::Cocoa(f32_key(d, "probability"))),
            "minecraft:shelf_mushroom" => {
                out.push(TreeDecorator::ShelfMushroom(f32_key(d, "probability")))
            }
            "minecraft:pale_moss" => out.push(TreeDecorator::PaleMoss {
                leaves_probability: f32_key(d, "leaves_probability"),
                trunk_probability: f32_key(d, "trunk_probability"),
                ground_probability: f32_key(d, "ground_probability"),
            }),
            "minecraft:creaking_heart" => {
                out.push(TreeDecorator::CreakingHeart(f32_key(d, "probability")))
            }
            _ => {}
        }
    }
    out
}

pub(super) fn parse_tree(v: &Value, ldr: Loader<'_>) -> TreeCfg {
    let size_v = v.get("minimum_size").cloned().unwrap_or(Value::Null);
    let is_three = size_v
        .get("type")
        .and_then(Value::as_str)
        .map(|s| s.contains("three_layers"))
        .unwrap_or(false);
    let i =
        |key: &str, default: i64| size_v.get(key).and_then(Value::as_i64).unwrap_or(default) as i32;
    let min_size = if is_three {
        FeatureSize::ThreeLayers {
            limit: i("limit", 1),
            upper_limit: i("upper_limit", 1),
            lower: i("lower_size", 0),
            middle: i("middle_size", 1),
            upper: i("upper_size", 1),
        }
    } else {
        FeatureSize::TwoLayers {
            limit: i("limit", 1),
            lower: i("lower_size", 0),
            upper: i("upper_size", 1),
        }
    };
    let root_placer = v.get("root_placer").map(|r| {
        let m = r
            .get("mangrove_root_placement")
            .cloned()
            .unwrap_or(Value::Null);
        MangroveRoots {
            trunk_offset_y: int_prov(r.get("trunk_offset_y").unwrap_or(&Value::Null)),
            root_provider: parse_state_provider(r.get("root_provider").unwrap_or(&Value::Null)),
            above_root: r.get("above_root_placement").map(|a| {
                (
                    f32_key(a, "above_root_placement_chance"),
                    parse_state_provider(a.get("above_root_provider").unwrap_or(&Value::Null)),
                )
            }),
            max_root_length: m
                .get("max_root_length")
                .and_then(Value::as_i64)
                .unwrap_or(15) as i32,
            max_root_width: m.get("max_root_width").and_then(Value::as_i64).unwrap_or(8) as i32,
            random_skew_chance: f32_key(&m, "random_skew_chance"),
            can_grow_through: m
                .get("can_grow_through")
                .map(parse_tag_or_blocks)
                .unwrap_or_default(),
            muddy_roots_in: m
                .get("muddy_roots_in")
                .map(super::overworld_decor::parse_state_list)
                .unwrap_or_default(),
            muddy_roots_provider: parse_state_provider(
                m.get("muddy_roots_provider").unwrap_or(&Value::Null),
            ),
        }
    });
    let below_trunk = match v.get("below_trunk_provider") {
        None => BelowTrunk::None,
        Some(bv @ Value::String(_)) => {
            let p = provider(ldr, bv);
            match p {
                StateProvider::RuleBased { .. } if matches!(bv, Value::String(s) if normalize_id(s).ends_with("soil_beneath_tree")) => {
                    BelowTrunk::SoilRule
                }
                StateProvider::Simple(s) => BelowTrunk::Fixed(s),
                _ => BelowTrunk::None,
            }
        }
        Some(other) => BelowTrunk::Fixed(super::overworld_decor::parse_simple_state_val(other)),
    };
    TreeCfg {
        trunk: parse_state_provider(v.get("trunk_provider").unwrap_or(&Value::Null)),
        trunk_placer: parse_trunk(v.get("trunk_placer").unwrap_or(&Value::Null), ldr),
        foliage_provider: parse_state_provider(v.get("foliage_provider").unwrap_or(&Value::Null)),
        foliage: parse_foliage(v.get("foliage_placer").unwrap_or(&Value::Null)),
        root_placer,
        min_size,
        min_clipped_height: size_v
            .get("min_clipped_height")
            .and_then(Value::as_i64)
            .map(|n| n as i32),
        decorators: parse_decorators(v.get("decorators"), ldr),
        ignore_vines: v
            .get("ignore_vines")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        below_trunk,
        pale_moss_patch: None,
    }
}

pub(super) fn parse_fallen_tree(v: &Value, ldr: Loader<'_>) -> FallenTreeCfg {
    FallenTreeCfg {
        trunk: parse_state_provider(v.get("trunk_provider").unwrap_or(&Value::Null)),
        log_length: int_prov(v.get("log_length").unwrap_or(&Value::Null)),
        stump_decorators: parse_decorators(v.get("stump_decorators"), ldr),
        log_decorators: parse_decorators(v.get("log_decorators"), ldr),
    }
}

pub(super) fn parse_huge_mushroom(v: &Value) -> HugeMushroomCfg {
    let brown = v
        .get("type")
        .and_then(Value::as_str)
        .map(|s| s.contains("brown"))
        .unwrap_or(true);
    HugeMushroomCfg {
        brown,
        cap: parse_state_provider(v.get("cap_provider").unwrap_or(&Value::Null)),
        stem: parse_state_provider(v.get("stem_provider").unwrap_or(&Value::Null)),
        foliage_radius: v
            .get("foliage_radius")
            .and_then(Value::as_i64)
            .unwrap_or(if brown { 3 } else { 2 }) as i32,
        can_place_on: v
            .get("can_place_on")
            .map(parse_bpred)
            .unwrap_or(BPred::AlwaysTrue),
    }
}

// ---------------------------------------------------------------------------
// Placement
// ---------------------------------------------------------------------------

/// A tree's block sets, replicating Java `HashSet<BlockPos>` iteration order where it feeds RNG.
#[derive(Default)]
struct TreeSets {
    roots: JavaBlockPosSet,
    trunks: JavaBlockPosSet,
    foliage: JavaBlockPosSet,
    decorations: Vec<Pos>,
}

impl Default for JavaBlockPosSet {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug)]
struct Attachment {
    pos: Pos,
    radius_offset_xz: i32,
    foliage_height_offset: i32,
    size_x: i32,
    size_z: i32,
}

impl Attachment {
    fn new(pos: Pos, radius_offset_xz: i32, double_trunk: bool) -> Self {
        let size = if double_trunk { 2 } else { 1 };
        Self {
            pos,
            radius_offset_xz,
            foliage_height_offset: 0,
            size_x: size,
            size_z: size,
        }
    }
    #[inline]
    fn double_trunk(&self) -> bool {
        self.size_x == 2 && self.size_z == 2
    }
}

struct TreeCtx<'a, 'w> {
    world: &'a mut DecoGrid<'w>,
    rng: &'a mut WorldgenRandom,
    cfg: &'a TreeCfg,
    sets: TreeSets,
}

/// `TreeFeature.validTreePos`.
#[inline]
fn valid_tree_pos(world: &DecoGrid<'_>, p: Pos) -> bool {
    let s = world.get(p.0, p.1, p.2);
    is_air_state(s) || is_tag(s, "minecraft:replaceable_by_trees")
}

/// `TrunkPlacer.isFree` (with `UpwardsBranchingTrunkPlacer.validTreePos` override).
#[inline]
fn is_free(world: &DecoGrid<'_>, p: Pos, extra_valid: &[u32]) -> bool {
    let s = world.get(p.0, p.1, p.2);
    is_air_state(s)
        || is_tag(s, "minecraft:replaceable_by_trees")
        || is_tag(s, "minecraft:logs")
        || extra_valid.contains(&s)
}

fn trunk_valid_extra(cfg: &TreeCfg) -> &[u32] {
    match &cfg.trunk_placer.kind {
        TrunkKind::UpwardsBranching {
            can_grow_through, ..
        } => can_grow_through as &[u32],
        _ => &[],
    }
}

/// Wrapper keeping the referenced feature kind private to the decor engine.
#[derive(Clone, Debug)]
pub(super) struct PaleMossPatch {
    kind: super::overworld_decor::FeatureKind,
}

impl PaleMossPatch {
    pub(super) fn new(kind: super::overworld_decor::FeatureKind) -> Self {
        Self { kind }
    }
}

impl TreeCfg {
    pub(super) fn uses_pale_moss(&self) -> bool {
        self.decorators
            .iter()
            .any(|d| matches!(d, TreeDecorator::PaleMoss { .. }))
    }
}

/// `TrunkPlacer.placeLog(pos, stateModifier)`.
fn place_log(ctx: &mut TreeCtx<'_, '_>, p: Pos, axis: Option<&'static str>) -> bool {
    let extra = trunk_valid_extra(ctx.cfg);
    if !is_free_tree_pos_only(ctx.world, p, extra) {
        return false;
    }
    let mut state = ctx.cfg.trunk.sample(ctx.rng);
    if let Some(axis) = axis {
        state = set_prop(state, "axis", axis);
    }
    ctx.sets.trunks.insert(p);
    ctx.world.set(p.0, p.1, p.2, state);
    true
}

/// `validTreePos` with the `UpwardsBranchingTrunkPlacer` extension (no `#logs` fallback).
#[inline]
fn is_free_tree_pos_only(world: &DecoGrid<'_>, p: Pos, extra: &[u32]) -> bool {
    let s = world.get(p.0, p.1, p.2);
    is_air_state(s) || is_tag(s, "minecraft:replaceable_by_trees") || extra.contains(&s)
}

/// `TrunkPlacer.placeBelowTrunkBlock`.
fn place_below_trunk(ctx: &mut TreeCtx<'_, '_>, p: Pos) {
    let state: Option<u32> = match &ctx.cfg.below_trunk {
        BelowTrunk::None => None,
        BelowTrunk::Fixed(s) => Some(*s),
        BelowTrunk::SoilRule => {
            let cur = ctx.world.get(p.0, p.1, p.2);
            if is_tag(cur, "minecraft:cannot_replace_below_tree_trunk") {
                None
            } else {
                Some(st("minecraft:dirt"))
            }
        }
    };
    if let Some(s) = state {
        ctx.sets.trunks.insert(p);
        ctx.world.set(p.0, p.1, p.2, s);
    }
}

/// `FoliagePlacer.tryPlaceLeaf`.
fn try_place_leaf(ctx: &mut TreeCtx<'_, '_>, p: Pos) -> bool {
    let tables = TreePropTables::global();
    let cur = ctx.world.get(p.0, p.1, p.2);
    if (tables.flags_of(cur) & TP_PERSISTENT_TRUE) != 0 || !valid_tree_pos(ctx.world, p) {
        return false;
    }
    let mut state = ctx.cfg.foliage_provider.sample(ctx.rng);
    if (tables.flags_of(state) & TP_HAS_WATERLOGGED) != 0 {
        let wl = is_water(cur);
        state = set_prop(state, "waterlogged", if wl { "true" } else { "false" });
    }
    ctx.sets.foliage.insert(p);
    ctx.world.set(p.0, p.1, p.2, state);
    true
}

/// `FoliagePlacer.shouldSkipLocationSigned` dispatch, including its RNG use.
fn should_skip_location_signed(
    rng: &mut WorldgenRandom,
    kind: &FoliageKind,
    dx: i32,
    y: i32,
    dz: i32,
    radius: i32,
    double_trunk: bool,
) -> bool {
    let (min_dx, min_dz) = if double_trunk {
        (dx.abs().min((dx - 1).abs()), dz.abs().min((dz - 1).abs()))
    } else {
        (dx.abs(), dz.abs())
    };
    match kind {
        FoliageKind::DarkOak { .. } => {
            if y == 0
                && double_trunk
                && (dx == -radius || dx >= radius)
                && (dz == -radius || dz >= radius)
            {
                return true;
            }
            if y == -1 && !double_trunk {
                min_dx == radius && min_dz == radius
            } else {
                y == 1 && min_dx + min_dz > radius * 2 - 2
            }
        }
        FoliageKind::Blob { variant, .. } => match variant {
            BlobVariant::Bush => min_dx == radius && min_dz == radius && next_int(rng, 2) == 0,
            BlobVariant::Blob => {
                min_dx == radius && min_dz == radius && (next_int(rng, 2) == 0 || y == 0)
            }
        },
        FoliageKind::Fancy { .. } => {
            let fx = min_dx as f32 + 0.5;
            let fz = min_dz as f32 + 0.5;
            fx * fx + fz * fz > (radius * radius) as f32
        }
        FoliageKind::Acacia { .. } => {
            if y == 0 {
                (min_dx > 1 || min_dz > 1) && min_dx != 0 && min_dz != 0
            } else {
                min_dx == radius && min_dz == radius && radius > 0
            }
        }
        FoliageKind::Pine { .. } | FoliageKind::Spruce { .. } => {
            min_dx == radius && min_dz == radius && radius > 0
        }
        FoliageKind::MegaPine { .. } | FoliageKind::Jungle { .. } => {
            min_dx + min_dz >= 7 || min_dx * min_dx + min_dz * min_dz > radius * radius
        }
        FoliageKind::Cherry {
            wide_bottom_layer_hole_chance,
            corner_hole_chance,
            ..
        } => {
            if y == -1
                && (min_dx == radius || min_dz == radius)
                && rng.next_f32() < *wide_bottom_layer_hole_chance
            {
                return true;
            }
            let corner = min_dx == radius && min_dz == radius;
            if radius > 2 {
                corner || (min_dx + min_dz > radius * 2 - 2 && rng.next_f32() < *corner_hole_chance)
            } else {
                corner && rng.next_f32() < *corner_hole_chance
            }
        }
        FoliageKind::RandomSpread { .. } | FoliageKind::Poplar { .. } => false,
    }
}

/// `FoliagePlacer.placeLeavesRow`.
#[allow(clippy::only_used_in_recursion)]
fn place_leaves_row(
    ctx: &mut TreeCtx<'_, '_>,
    kind: &FoliageKind,
    origin: Pos,
    radius: i32,
    y: i32,
    double_trunk: bool,
) {
    let offset = i32::from(double_trunk);
    for dx in -radius..=radius + offset {
        for dz in -radius..=radius + offset {
            if !should_skip_location_signed(ctx.rng, kind, dx, y, dz, radius, double_trunk) {
                try_place_leaf(ctx, (origin.0 + dx, origin.1 + y, origin.2 + dz));
            }
        }
    }
}

/// `FoliagePlacer.tryPlaceExtension` (cherry hanging leaves).
fn try_place_extension(ctx: &mut TreeCtx<'_, '_>, chance: f32, log_pos: Pos, pos: Pos) -> bool {
    manhattan(pos, log_pos) < 7
        && ctx
            .rng
            .next_f32()
            .partial_cmp(&chance)
            .is_none_or(|o| o != Ordering::Greater)
        && try_place_leaf(ctx, pos)
}

/// `FoliagePlacer.placeLeavesRowWithHangingLeavesBelow`.
fn place_leaves_row_with_hanging(
    ctx: &mut TreeCtx<'_, '_>,
    kind: &FoliageKind,
    origin: Pos,
    radius: i32,
    y: i32,
    double_trunk: bool,
    hanging: f32,
    hanging_ext: f32,
) {
    place_leaves_row(ctx, kind, origin, radius, y, double_trunk);
    let offset = i32::from(double_trunk);
    let log_pos = (origin.0, origin.1 - 1, origin.2);
    let (cherry_hanging, cherry_hanging_ext) = match kind {
        FoliageKind::Cherry {
            hanging_leaves_chance,
            hanging_leaves_extension_chance,
            ..
        } => (*hanging_leaves_chance, *hanging_leaves_extension_chance),
        _ => (hanging, hanging_ext),
    };
    for along_edge in HORIZONTAL {
        let to_edge = clockwise(along_edge);
        let positive = matches!(to_edge, SOUTH | EAST);
        let offset_to_edge = if positive { radius + offset } else { radius };
        let mut pos = (
            origin.0 + to_edge.0 * offset_to_edge,
            origin.1 + y - 1,
            origin.2 + to_edge.2 * offset_to_edge,
        );
        pos = rel(pos, along_edge, -radius);
        let mut offset_along = -radius;
        while offset_along < radius + offset {
            let above = (pos.0, pos.1 + 1, pos.2);
            let leaves_above = ctx.sets.foliage_contains(above);
            if leaves_above && try_place_extension(ctx, cherry_hanging, log_pos, pos) {
                let below = (pos.0, pos.1 - 1, pos.2);
                try_place_extension(ctx, cherry_hanging_ext, log_pos, below);
            }
            offset_along += 1;
            pos = rel(pos, along_edge, 1);
        }
    }
}

impl TreeSets {
    /// `FoliageSetter.isSet`.
    #[inline]
    fn foliage_contains(&self, p: Pos) -> bool {
        self.foliage.contains(p)
    }
}

/// `FoliagePlacer.createFoliage` dispatch; `offset` is sampled per attachment by the caller.
fn create_foliage(
    ctx: &mut TreeCtx<'_, '_>,
    kind: &FoliageKind,
    a: &Attachment,
    foliage_height: i32,
    leaf_radius: i32,
    offset: i32,
) {
    let pos = a.pos;
    let dt = a.double_trunk();
    let fho = foliage_height + a.foliage_height_offset;
    let r_off = leaf_radius + a.radius_offset_xz;
    match kind {
        FoliageKind::Blob {
            height, variant, ..
        } => {
            let h = height + a.foliage_height_offset;
            for yo in (offset - h..=offset).rev() {
                let r = match variant {
                    BlobVariant::Blob => (leaf_radius + a.radius_offset_xz - 1 - yo / 2).max(0),
                    BlobVariant::Bush => leaf_radius + a.radius_offset_xz - 1 - yo,
                };
                place_leaves_row(ctx, kind, pos, r, yo, dt);
            }
        }
        FoliageKind::DarkOak { .. } => {
            let p = rel(pos, UP, offset);
            if dt {
                place_leaves_row(ctx, kind, p, leaf_radius + 2, -1, dt);
                place_leaves_row(ctx, kind, p, leaf_radius + 3, 0, dt);
                place_leaves_row(ctx, kind, p, leaf_radius + 2, 1, dt);
                if next_int(ctx.rng, 2) == 0 {
                    place_leaves_row(ctx, kind, p, leaf_radius, 2, dt);
                }
            } else {
                place_leaves_row(ctx, kind, p, leaf_radius + 2, -1, dt);
                place_leaves_row(ctx, kind, p, leaf_radius + 1, 0, dt);
            }
        }
        FoliageKind::Fancy { .. } => {
            for yo in (offset - fho..=offset).rev() {
                let r = leaf_radius + i32::from(yo != offset && yo != offset - fho);
                place_leaves_row(ctx, kind, pos, r, yo, dt);
            }
        }
        FoliageKind::Acacia { .. } => {
            let p = rel(pos, UP, offset);
            place_leaves_row(ctx, kind, p, leaf_radius + a.radius_offset_xz, -1 - fho, dt);
            place_leaves_row(ctx, kind, p, leaf_radius - 1, -fho, dt);
            place_leaves_row(ctx, kind, p, r_off - 1, 0, dt);
        }
        FoliageKind::Pine { .. } => {
            let mut r = 0;
            for yo in (offset - fho..=offset).rev() {
                place_leaves_row(ctx, kind, pos, r, yo, dt);
                if r >= 1 && yo == offset - fho + 1 {
                    r -= 1;
                } else if r < r_off {
                    r += 1;
                }
            }
        }
        FoliageKind::Spruce { .. } => {
            let mut r = next_int(ctx.rng, 2);
            let mut max_r = 1;
            let mut min_r = 0;
            for yo in (-fho..=offset).rev() {
                place_leaves_row(ctx, kind, pos, r, yo, dt);
                if r >= max_r {
                    r = min_r;
                    min_r = 1;
                    max_r = (max_r + 1).min(r_off);
                } else {
                    r += 1;
                }
            }
        }
        FoliageKind::MegaPine { .. } => {
            let mut prev_r = 0;
            for yy in (pos.1 - fho + offset)..=(pos.1 + offset) {
                let yo = pos.1 - yy;
                let smooth = r_off + ((yo as f32 / fho as f32) * 3.5_f32).floor() as i32;
                let jagged = if yo > 0 && smooth == prev_r && (yy & 1) == 0 {
                    smooth + 1
                } else {
                    smooth
                };
                place_leaves_row(ctx, kind, (pos.0, yy, pos.2), jagged, 0, dt);
                prev_r = smooth;
            }
        }
        FoliageKind::Jungle { .. } => {
            let h = if dt { fho } else { 1 + next_int(ctx.rng, 2) };
            for yo in (offset - h..=offset).rev() {
                let r = r_off + 1 - yo;
                place_leaves_row(ctx, kind, pos, r, yo, dt);
            }
        }
        FoliageKind::RandomSpread { attempts, .. } => {
            for _ in 0..*attempts {
                let x = next_int(ctx.rng, leaf_radius) - next_int(ctx.rng, leaf_radius);
                let y = next_int(ctx.rng, foliage_height) - next_int(ctx.rng, foliage_height);
                let z = next_int(ctx.rng, leaf_radius) - next_int(ctx.rng, leaf_radius);
                try_place_leaf(ctx, (pos.0 + x, pos.1 + y, pos.2 + z));
            }
        }
        FoliageKind::Cherry {
            hanging_leaves_chance,
            hanging_leaves_extension_chance,
            ..
        } => {
            let p = rel(pos, UP, offset);
            let r = r_off - 1;
            place_leaves_row(ctx, kind, p, r - 2, fho - 3, dt);
            place_leaves_row(ctx, kind, p, r - 1, fho - 4, dt);
            for y in (0..=fho - 5).rev() {
                place_leaves_row(ctx, kind, p, r, y, dt);
            }
            place_leaves_row_with_hanging(
                ctx,
                kind,
                p,
                r,
                -1,
                dt,
                *hanging_leaves_chance,
                *hanging_leaves_extension_chance,
            );
            place_leaves_row_with_hanging(
                ctx,
                kind,
                p,
                r - 1,
                -2,
                dt,
                *hanging_leaves_chance,
                *hanging_leaves_extension_chance,
            );
        }
        FoliageKind::Poplar {
            side_hole_chance, ..
        } => {
            let p = rel(pos, UP, offset);
            let r = r_off - 1;
            let flip = next_int(ctx.rng, 2) == 0;
            place_leaves_row_poplar(ctx, *side_hole_chance, p, r - 2, fho - 1, dt, fho, flip);
            place_leaves_row_poplar(ctx, *side_hole_chance, p, r - 1, fho - 2, dt, fho, flip);
            place_leaves_row_poplar(ctx, *side_hole_chance, p, r - 1, fho - 3, dt, fho, flip);
            for y in (1..=fho - 4).rev() {
                place_leaves_row_poplar(ctx, *side_hole_chance, p, r, y, dt, fho, flip);
            }
            replace_leaves_with_log(ctx, p, r, fho - 4, dt, fho, flip);
            place_leaves_row_poplar(ctx, *side_hole_chance, p, r - 1, 0, dt, fho, flip);
            place_leaves_row_poplar(
                ctx,
                *side_hole_chance,
                p,
                (r - 2).clamp(1, 2),
                -1,
                dt,
                fho,
                flip,
            );
        }
    }
}

#[inline]
fn poplar_partial(foliage_height: i32, y: i32) -> bool {
    foliage_height - 1 == y || foliage_height - 2 == y
}

#[inline]
fn poplar_corner_cut(dx: i32, dz: i32, r: i32, partial: bool, flip: bool) -> i32 {
    let small = if flip {
        (dx > 0 && dz > 0) || (dz < 0 && dx < 0)
    } else {
        (dx > 0 && dz < 0) || (dz > 0 && dx < 0)
    };
    if small {
        r - 1
    } else if partial {
        r + 1
    } else {
        r
    }
}

#[inline]
fn within_rhombus(r: i32, abs_dx: i32, abs_dz: i32, cut: i32, extra: i32) -> bool {
    abs_dx + abs_dz <= r * 2 - (cut + extra)
}

fn place_leaves_row_poplar(
    ctx: &mut TreeCtx<'_, '_>,
    hole: f32,
    origin: Pos,
    r: i32,
    y: i32,
    dt: bool,
    fh: i32,
    flip: bool,
) {
    let off = i32::from(dt);
    for dx in -r..=r + off {
        for dz in -r..=r + off {
            let partial = poplar_partial(fh, y);
            let cut = poplar_corner_cut(dx, dz, r, partial, flip);
            let (adx, adz) = (dx.abs(), dz.abs());
            let edge = adx == r || adz == r;
            if partial && edge {
                continue;
            }
            let extra = i32::from(ctx.rng.next_f32() <= hole);
            if within_rhombus(r, adx, adz, cut, extra) {
                try_place_leaf(ctx, (origin.0 + dx, origin.1 + y, origin.2 + dz));
            }
        }
    }
}

/// `PoplarFoliagePlacer.replaceLeavesWithLog`.
fn replace_leaves_with_log(
    ctx: &mut TreeCtx<'_, '_>,
    origin: Pos,
    r: i32,
    y: i32,
    dt: bool,
    fh: i32,
    flip: bool,
) {
    let off = i32::from(dt);
    for dx in -r..=r + off {
        for dz in -r..=r + off {
            let (adx, adz) = (dx.abs(), dz.abs());
            let ok = within_rhombus(
                r,
                adx,
                adz,
                poplar_corner_cut(dx, dz, r, poplar_partial(fh, y), flip),
                2,
            ) && (adz == 0 && r - adx >= 4 || adx == 0 && r - adz >= 4);
            if !ok {
                continue;
            }
            let p = (origin.0 + dx, origin.1 + y, origin.2 + dz);
            let cur = ctx.world.get(p.0, p.1, p.2);
            let leaf = ctx.cfg.foliage_provider.sample(ctx.rng);
            if cur == leaf {
                let axis = if adz == 0 { "x" } else { "z" };
                let log = set_prop(ctx.cfg.trunk.sample(ctx.rng), "axis", axis);
                ctx.sets.foliage.insert(p);
                ctx.world.set(p.0, p.1, p.2, log);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Trunk placers
// ---------------------------------------------------------------------------

#[inline]
fn jfloor(v: f64) -> i32 {
    v.floor() as i32
}

#[inline]
fn is_air_or_leaves(world: &DecoGrid<'_>, p: Pos) -> bool {
    let s = world.get(p.0, p.1, p.2);
    is_air_state(s) || is_tag(s, "minecraft:leaves")
}

#[inline]
fn is_vine(world: &DecoGrid<'_>, p: Pos) -> bool {
    is_vine_block(world.get(p.0, p.1, p.2))
}

/// `TrunkPlacer.placeLogIfFree`.
fn place_log_if_free(ctx: &mut TreeCtx<'_, '_>, p: Pos) {
    if is_free(ctx.world, p, trunk_valid_extra(ctx.cfg)) {
        place_log(ctx, p, None);
    }
}

/// `TrunkPlacer.placeTrunk` dispatch. `origin` is the (possibly root-offset) trunk origin.
fn place_trunk(ctx: &mut TreeCtx<'_, '_>, tree_height: i32, origin: Pos) -> Vec<Attachment> {
    match &ctx.cfg.trunk_placer.kind.clone() {
        TrunkKind::Straight => {
            place_below_trunk(ctx, add(origin, DOWN));
            for y in 0..tree_height {
                let p = rel(origin, UP, y);
                if is_free(ctx.world, p, &[]) {
                    place_log(ctx, p, None);
                }
            }
            vec![Attachment::new(rel(origin, UP, tree_height), 0, false)]
        }
        TrunkKind::DarkOak => place_trunk_dark_oak(ctx, tree_height, origin),
        TrunkKind::Fancy => place_trunk_fancy(ctx, tree_height, origin),
        TrunkKind::Bending {
            min_height_for_leaves,
            bend_length,
        } => {
            let direction = random_horizontal(ctx.rng);
            let log_height = tree_height - 1;
            let mut pos = origin;
            place_below_trunk(ctx, add(pos, DOWN));
            let mut points = Vec::new();
            for i in 0..=log_height {
                if i + 1 >= log_height + next_int(ctx.rng, 2) {
                    pos = add(pos, direction);
                }
                if valid_tree_pos(ctx.world, pos) {
                    place_log(ctx, pos, None);
                }
                if i >= *min_height_for_leaves {
                    points.push(Attachment::new(pos, 0, false));
                }
                pos = add(pos, UP);
            }
            let dir_length = bend_length.sample(ctx.rng);
            for _ in 0..=dir_length {
                if valid_tree_pos(ctx.world, pos) {
                    place_log(ctx, pos, None);
                }
                points.push(Attachment::new(pos, 0, false));
                pos = add(pos, direction);
            }
            points
        }
        TrunkKind::Forking => place_trunk_forking(ctx, tree_height, origin),
        TrunkKind::Giant => place_trunk_giant(ctx, tree_height, origin),
        TrunkKind::MegaJungle => place_trunk_mega_jungle(ctx, tree_height, origin),
        TrunkKind::Cherry {
            branch_count,
            branch_horizontal_length,
            branch_start,
            branch_start_second,
            branch_end,
        } => place_trunk_cherry(
            ctx,
            tree_height,
            origin,
            branch_count,
            branch_horizontal_length,
            branch_start,
            branch_start_second,
            branch_end,
        ),
        TrunkKind::Poplar {
            trunk_height_above_branches,
            branch_amount,
        } => place_trunk_poplar(
            ctx,
            tree_height,
            origin,
            trunk_height_above_branches,
            branch_amount,
        ),
        TrunkKind::UpwardsBranching {
            extra_branch_steps,
            place_branch_per_log_probability,
            extra_branch_length,
            ..
        } => place_trunk_upwards_branching(
            ctx,
            tree_height,
            origin,
            extra_branch_steps,
            *place_branch_per_log_probability,
            extra_branch_length,
        ),
    }
}

fn place_trunk_dark_oak(
    ctx: &mut TreeCtx<'_, '_>,
    tree_height: i32,
    origin: Pos,
) -> Vec<Attachment> {
    let mut attachments = Vec::new();
    let below = add(origin, DOWN);
    place_below_trunk(ctx, below);
    place_below_trunk(ctx, add(below, EAST));
    place_below_trunk(ctx, add(below, SOUTH));
    place_below_trunk(ctx, add(add(below, EAST), SOUTH));
    let lean = random_horizontal(ctx.rng);
    let lean_height = tree_height - next_int(ctx.rng, 4);
    let mut lean_steps = 2 - next_int(ctx.rng, 3);
    let (x, y, z) = origin;
    let (mut tx, mut tz) = (x, z);
    let ey = y + tree_height - 1;
    for dy in 0..tree_height {
        if dy >= lean_height && lean_steps > 0 {
            tx += lean.0;
            tz += lean.2;
            lean_steps -= 1;
        }
        let p = (tx, y + dy, tz);
        if is_air_or_leaves(ctx.world, p) {
            place_log(ctx, p, None);
            place_log(ctx, add(p, EAST), None);
            place_log(ctx, add(p, SOUTH), None);
            place_log(ctx, add(add(p, EAST), SOUTH), None);
        }
    }
    attachments.push(Attachment::new((tx, ey, tz), 0, true));
    for ox in -1..=2 {
        for oz in -1..=2 {
            if (!(0..=1).contains(&ox) || !(0..=1).contains(&oz)) && next_int(ctx.rng, 3) <= 0 {
                let length = next_int(ctx.rng, 3) + 2;
                for by in 0..length {
                    place_log(ctx, (x + ox, ey - by - 1, z + oz), None);
                }
                attachments.push(Attachment::new((x + ox, ey, z + oz), 0, false));
            }
        }
    }
    attachments
}

fn place_trunk_forking(
    ctx: &mut TreeCtx<'_, '_>,
    tree_height: i32,
    origin: Pos,
) -> Vec<Attachment> {
    place_below_trunk(ctx, add(origin, DOWN));
    let mut attachments = Vec::new();
    let lean = random_horizontal(ctx.rng);
    let lean_height = tree_height - next_int(ctx.rng, 4) - 1;
    let mut lean_steps = 3 - next_int(ctx.rng, 3);
    let (mut tx, mut tz) = (origin.0, origin.2);
    let mut ey: Option<i32> = None;
    for yo in 0..tree_height {
        let yy = origin.1 + yo;
        if yo >= lean_height && lean_steps > 0 {
            tx += lean.0;
            tz += lean.2;
            lean_steps -= 1;
        }
        if place_log(ctx, (tx, yy, tz), None) {
            ey = Some(yy + 1);
        }
    }
    if let Some(e) = ey {
        attachments.push(Attachment::new((tx, e, tz), 1, false));
    }
    tx = origin.0;
    tz = origin.2;
    let branch_dir = random_horizontal(ctx.rng);
    if branch_dir != lean {
        let branch_pos = lean_height - next_int(ctx.rng, 2) - 1;
        let mut branch_steps = 1 + next_int(ctx.rng, 3);
        ey = None;
        let mut yo = branch_pos;
        while yo < tree_height && branch_steps > 0 {
            if yo >= 1 {
                let yy = origin.1 + yo;
                tx += branch_dir.0;
                tz += branch_dir.2;
                if place_log(ctx, (tx, yy, tz), None) {
                    ey = Some(yy + 1);
                }
            }
            branch_steps -= 1;
            yo += 1;
        }
        if let Some(e) = ey {
            attachments.push(Attachment::new((tx, e, tz), 0, false));
        }
    }
    attachments
}

fn place_trunk_giant(ctx: &mut TreeCtx<'_, '_>, tree_height: i32, origin: Pos) -> Vec<Attachment> {
    let below = add(origin, DOWN);
    place_below_trunk(ctx, below);
    place_below_trunk(ctx, add(below, EAST));
    place_below_trunk(ctx, add(below, SOUTH));
    place_below_trunk(ctx, add(add(below, EAST), SOUTH));
    for hh in 0..tree_height {
        place_log_if_free(ctx, add(origin, (0, hh, 0)));
        if hh < tree_height - 1 {
            place_log_if_free(ctx, add(origin, (1, hh, 0)));
            place_log_if_free(ctx, add(origin, (1, hh, 1)));
            place_log_if_free(ctx, add(origin, (0, hh, 1)));
        }
    }
    vec![Attachment::new(rel(origin, UP, tree_height), 0, true)]
}

fn place_trunk_mega_jungle(
    ctx: &mut TreeCtx<'_, '_>,
    tree_height: i32,
    origin: Pos,
) -> Vec<Attachment> {
    let mut attachments = place_trunk_giant(ctx, tree_height, origin);
    let mut branch_height = tree_height - 2 - next_int(ctx.rng, 4);
    while branch_height > tree_height / 2 {
        let angle = ctx.rng.next_f32() * (std::f64::consts::PI * 2.0) as f32;
        let (mut bx, mut bz) = (0, 0);
        for b in 0..5 {
            bx = (1.5_f32 + mth_cos(angle) * b as f32) as i32;
            bz = (1.5_f32 + mth_sin(angle) * b as f32) as i32;
            place_log(
                ctx,
                (
                    origin.0 + bx,
                    origin.1 + branch_height - 3 + b / 2,
                    origin.2 + bz,
                ),
                None,
            );
        }
        attachments.push(Attachment::new(
            (origin.0 + bx, origin.1 + branch_height, origin.2 + bz),
            -2,
            false,
        ));
        branch_height -= 2 + next_int(ctx.rng, 4);
    }
    attachments
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn place_trunk_cherry(
    ctx: &mut TreeCtx<'_, '_>,
    tree_height: i32,
    origin: Pos,
    branch_count: &IntProv,
    branch_horizontal_length: &IntProv,
    branch_start: &IntProv,
    branch_start_second: &IntProv,
    branch_end: &IntProv,
) -> Vec<Attachment> {
    place_below_trunk(ctx, add(origin, DOWN));
    let first = (tree_height - 1 + branch_start.sample(ctx.rng)).max(0);
    let mut second = (tree_height - 1 + branch_start_second.sample(ctx.rng)).max(0);
    if second >= first {
        second += 1;
    }
    let count = branch_count.sample(ctx.rng);
    let has_middle = count == 3;
    let has_both = count >= 2;
    let trunk_height = if has_middle {
        tree_height
    } else if has_both {
        first.max(second) + 1
    } else {
        first + 1
    };
    for y in 0..trunk_height {
        place_log(ctx, rel(origin, UP, y), None);
    }
    let mut attachments = Vec::new();
    if has_middle {
        attachments.push(Attachment::new(rel(origin, UP, trunk_height), 0, false));
    }
    let tree_dir = random_horizontal(ctx.rng);
    // Both branches use the axis of the first branch direction (`sidewaysStateModifier` is shared).
    let axis = if tree_dir.0 != 0 { "x" } else { "z" };
    attachments.push(generate_branch(
        ctx,
        tree_height,
        origin,
        axis,
        tree_dir,
        first,
        first < trunk_height - 1,
        branch_horizontal_length,
        branch_end,
    ));
    if has_both {
        attachments.push(generate_branch(
            ctx,
            tree_height,
            origin,
            axis,
            opposite(tree_dir),
            second,
            second < trunk_height - 1,
            branch_horizontal_length,
            branch_end,
        ));
    }
    attachments
}

#[allow(clippy::too_many_arguments)]
fn generate_branch(
    ctx: &mut TreeCtx<'_, '_>,
    tree_height: i32,
    origin: Pos,
    axis: &'static str,
    dir: Pos,
    offset_from_origin: i32,
    middle_continues: bool,
    horizontal_length: &IntProv,
    branch_end: &IntProv,
) -> Attachment {
    let mut log_pos = rel(origin, UP, offset_from_origin);
    let end_offset = tree_height - 1 + branch_end.sample(ctx.rng);
    let extend = middle_continues || end_offset < offset_from_origin;
    let dist = horizontal_length.sample(ctx.rng) + i32::from(extend);
    let branch_end_pos = rel(rel(origin, dir, dist), UP, end_offset);
    let steps = if extend { 2 } else { 1 };
    for _ in 0..steps {
        log_pos = add(log_pos, dir);
        place_log(ctx, log_pos, Some(axis));
    }
    let vertical = if branch_end_pos.1 > log_pos.1 {
        UP
    } else {
        DOWN
    };
    loop {
        let dist = manhattan(log_pos, branch_end_pos);
        if dist == 0 {
            return Attachment::new(add(branch_end_pos, UP), 0, false);
        }
        let chance = (branch_end_pos.1 - log_pos.1).abs() as f32 / dist as f32;
        let grow_vertical = ctx.rng.next_f32() < chance;
        log_pos = if grow_vertical {
            add(log_pos, vertical)
        } else {
            add(log_pos, dir)
        };
        place_log(ctx, log_pos, if grow_vertical { None } else { Some(axis) });
    }
}

fn place_trunk_poplar(
    ctx: &mut TreeCtx<'_, '_>,
    tree_height: i32,
    origin: Pos,
    above: &IntProv,
    amount: &IntProv,
) -> Vec<Attachment> {
    place_below_trunk(ctx, add(origin, DOWN));
    let up_to = tree_height - above.sample(ctx.rng);
    for y in 0..tree_height {
        place_log(ctx, rel(origin, UP, y), None);
        // `Direction.allShuffled` consumes RNG on every trunk block.
        let mut dirs: Vec<Pos> = DIRECTIONS.to_vec();
        java_shuffle(&mut dirs, ctx.rng);
        let dirs: Vec<Pos> = dirs.into_iter().filter(|d| d.1 == 0).collect();
        if up_to - 1 == y {
            let branches = amount.sample(ctx.rng);
            for x in 0..branches.max(0) as usize {
                if let Some(d) = dirs.get(x) {
                    let axis = if d.0 != 0 { "x" } else { "z" };
                    place_log(ctx, add(rel(origin, UP, y), *d), Some(axis));
                }
            }
        }
    }
    vec![Attachment::new(rel(origin, UP, up_to), 0, false)]
}

fn place_trunk_upwards_branching(
    ctx: &mut TreeCtx<'_, '_>,
    tree_height: i32,
    origin: Pos,
    steps_prov: &IntProv,
    prob: f32,
    len_prov: &IntProv,
) -> Vec<Attachment> {
    let mut attachments = Vec::new();
    for hp in 0..tree_height {
        let cur = origin.1 + hp;
        let mut log_pos = (origin.0, cur, origin.2);
        if place_log(ctx, log_pos, None) && hp < tree_height - 1 && ctx.rng.next_f32() < prob {
            let dir = random_horizontal(ctx.rng);
            let blen = len_prov.sample(ctx.rng);
            let bpos = (blen - len_prov.sample(ctx.rng) - 1).max(0);
            let mut bsteps = steps_prov.sample(ctx.rng);
            let mut height_along = cur + bpos;
            let (mut lx, mut lz) = (origin.0, origin.2);
            let mut idx = bpos;
            while idx < tree_height && bsteps > 0 {
                if idx >= 1 {
                    let ph = cur + idx;
                    lx += dir.0;
                    lz += dir.2;
                    height_along = ph;
                    log_pos = (lx, ph, lz);
                    if place_log(ctx, log_pos, None) {
                        height_along += 1;
                    }
                    attachments.push(Attachment::new(log_pos, 0, false));
                }
                idx += 1;
                bsteps -= 1;
            }
            if height_along - cur > 1 {
                let fp = (lx, height_along, lz);
                attachments.push(Attachment::new(fp, 0, false));
                attachments.push(Attachment::new((fp.0, fp.1 - 2, fp.2), 0, false));
            }
        }
        if hp == tree_height - 1 {
            attachments.push(Attachment::new((origin.0, cur + 1, origin.2), 0, false));
        }
    }
    attachments
}

// --- Fancy (oak) trunk placer ---

fn fancy_tree_shape(height: i32, y: i32) -> f32 {
    if (y as f32) < height as f32 * 0.3_f32 {
        return -1.0;
    }
    let radius = height as f32 / 2.0_f32;
    let adjacent = radius - y as f32;
    let mut distance = (radius * radius - adjacent * adjacent).sqrt();
    if adjacent == 0.0 {
        distance = radius;
    } else if adjacent.abs() >= radius {
        return 0.0;
    }
    distance * 0.5_f32
}

fn log_axis(start: Pos, p: Pos) -> &'static str {
    let xdiff = (p.0 - start.0).abs();
    let zdiff = (p.2 - start.2).abs();
    let maxdiff = xdiff.max(zdiff);
    if maxdiff > 0 {
        if xdiff == maxdiff { "x" } else { "z" }
    } else {
        "y"
    }
}

fn make_limb(ctx: &mut TreeCtx<'_, '_>, start: Pos, end: Pos, do_place: bool) -> bool {
    if !do_place && start == end {
        return true;
    }
    let delta = (end.0 - start.0, end.1 - start.1, end.2 - start.2);
    let steps = delta.0.abs().max(delta.1.abs()).max(delta.2.abs());
    let dx = delta.0 as f32 / steps as f32;
    let dy = delta.1 as f32 / steps as f32;
    let dz = delta.2 as f32 / steps as f32;
    for i in 0..=steps {
        let p = (
            start.0 + (0.5_f32 + i as f32 * dx).floor() as i32,
            start.1 + (0.5_f32 + i as f32 * dy).floor() as i32,
            start.2 + (0.5_f32 + i as f32 * dz).floor() as i32,
        );
        if do_place {
            place_log(ctx, p, Some(log_axis(start, p)));
        } else if !is_free(ctx.world, p, trunk_valid_extra(ctx.cfg)) {
            return false;
        }
    }
    true
}

fn fancy_trim(height: i32, local_y: i32) -> bool {
    local_y as f64 >= height as f64 * 0.2
}

fn place_trunk_fancy(ctx: &mut TreeCtx<'_, '_>, tree_height: i32, origin: Pos) -> Vec<Attachment> {
    let height = tree_height + 2;
    let trunk_height = jfloor(height as f64 * 0.618);
    place_below_trunk(ctx, add(origin, DOWN));
    let clusters = 1.min(jfloor(1.382 + (height as f64 / 13.0).powi(2)));
    let trunk_top = origin.1 + trunk_height;
    let mut relative_y = height - 5;
    let mut coords: Vec<(Pos, i32)> = vec![(rel(origin, UP, relative_y), trunk_top)];
    while relative_y >= 0 {
        let shape = fancy_tree_shape(height, relative_y);
        if shape >= 0.0 {
            for _ in 0..clusters {
                let radius = shape as f64 * (ctx.rng.next_f32() as f64 + 0.328);
                let angle = ctx.rng.next_f32() as f64 * 2.0 * std::f64::consts::PI;
                let x = radius * angle.sin() + 0.5;
                let z = radius * angle.cos() + 0.5;
                let check_start = (
                    origin.0 + jfloor(x),
                    origin.1 + relative_y - 1,
                    origin.2 + jfloor(z),
                );
                let check_end = (check_start.0, check_start.1 + 5, check_start.2);
                if make_limb(ctx, check_start, check_end, false) {
                    let dx = (origin.0 - check_start.0) as f64;
                    let dz = (origin.2 - check_start.2) as f64;
                    let branch_height = check_start.1 as f64 - (dx * dx + dz * dz).sqrt() * 0.381;
                    let branch_top = if branch_height > trunk_top as f64 {
                        trunk_top
                    } else {
                        branch_height as i32
                    };
                    let base = (origin.0, branch_top, origin.2);
                    if make_limb(ctx, base, check_start, false) {
                        coords.push((check_start, base.1));
                    }
                }
            }
        }
        relative_y -= 1;
    }
    make_limb(ctx, origin, rel(origin, UP, trunk_height), true);
    for &(pos, base) in &coords {
        let base_pos = (origin.0, base, origin.2);
        if base_pos != pos && fancy_trim(height, base - origin.1) {
            make_limb(ctx, base_pos, pos, true);
        }
    }
    coords
        .into_iter()
        .filter(|&(_, base)| fancy_trim(height, base - origin.1))
        .map(|(pos, _)| Attachment::new(pos, 0, false))
        .collect()
}

// ---------------------------------------------------------------------------
// Roots, clipping and the main `TreeFeature.place` flow
// ---------------------------------------------------------------------------

/// `TreeFeature.getMaxFreeTreeHeight`.
fn max_free_tree_height(ctx: &mut TreeCtx<'_, '_>, max_tree_height: i32, tree_pos: Pos) -> i32 {
    let extra = trunk_valid_extra(ctx.cfg).to_vec();
    for y in 0..=max_tree_height + 1 {
        let r = ctx.cfg.min_size.size_at_height(max_tree_height, y);
        for x in -r..=r {
            for z in -r..=r {
                let p = (tree_pos.0 + x, tree_pos.1 + y, tree_pos.2 + z);
                if !is_free(ctx.world, p, &extra)
                    || (!ctx.cfg.ignore_vines && is_vine(ctx.world, p))
                {
                    return y - 2;
                }
            }
        }
    }
    max_tree_height
}

fn is_water_fluid(world: &DecoGrid<'_>, p: Pos) -> bool {
    static BUBBLE: OnceLock<(u32, u32)> = OnceLock::new();
    let s = world.get(p.0, p.1, p.2);
    is_water(s)
        || state_in_range(
            s,
            *BUBBLE.get_or_init(|| block_range("minecraft:bubble_column")),
        )
        || (TreePropTables::global().flags_of(s) & TP_WATERLOGGED_TRUE) != 0
}

fn potentially_waterlogged(world: &DecoGrid<'_>, p: Pos, state: u32) -> u32 {
    if (TreePropTables::global().flags_of(state) & TP_HAS_WATERLOGGED) != 0 {
        set_prop(
            state,
            "waterlogged",
            if is_water_fluid(world, p) {
                "true"
            } else {
                "false"
            },
        )
    } else {
        state
    }
}

fn roots_can_place(ctx: &TreeCtx<'_, '_>, p: Pos) -> bool {
    match &ctx.cfg.root_placer {
        Some(r) => {
            valid_tree_pos(ctx.world, p)
                || r.can_grow_through.contains(&ctx.world.get(p.0, p.1, p.2))
        }
        None => valid_tree_pos(ctx.world, p),
    }
}

/// `RootPlacer.placeRoot` with the `MangroveRootPlacer` override.
fn place_root(ctx: &mut TreeCtx<'_, '_>, p: Pos) {
    let roots = ctx.cfg.root_placer.as_ref().expect("root placer");
    if roots.muddy_roots_in.contains(&ctx.world.get(p.0, p.1, p.2)) {
        let muddy = roots.muddy_roots_provider.sample(ctx.rng);
        let muddy = potentially_waterlogged(ctx.world, p, muddy);
        ctx.sets.roots.insert(p);
        ctx.world.set(p.0, p.1, p.2, muddy);
        return;
    }
    if !roots_can_place(ctx, p) {
        return;
    }
    let state = potentially_waterlogged(ctx.world, p, roots.root_provider.sample(ctx.rng));
    ctx.sets.roots.insert(p);
    ctx.world.set(p.0, p.1, p.2, state);
    if let Some((chance, above_provider)) = &roots.above_root {
        let above = add(p, UP);
        if ctx.rng.next_f32() < *chance && is_air_state(ctx.world.get(above.0, above.1, above.2)) {
            let s = potentially_waterlogged(ctx.world, above, above_provider.sample(ctx.rng));
            ctx.sets.roots.insert(above);
            ctx.world.set(above.0, above.1, above.2, s);
        }
    }
}

/// `MangroveRootPlacer.potentialRootPositions`.
fn potential_root_positions(
    ctx: &mut TreeCtx<'_, '_>,
    pos: Pos,
    prev_dir: Pos,
    root_origin: Pos,
) -> Vec<Pos> {
    let r = ctx.cfg.root_placer.as_ref().expect("root placer");
    let below = add(pos, DOWN);
    let next_to = add(pos, prev_dir);
    let width = manhattan(pos, root_origin);
    let max_w = r.max_root_width;
    if width > max_w - 3 && width <= max_w {
        if ctx.rng.next_f32() < r.random_skew_chance {
            vec![below, add(next_to, DOWN)]
        } else {
            vec![below]
        }
    } else if width > max_w || ctx.rng.next_f32() < r.random_skew_chance {
        vec![below]
    } else if next_int(ctx.rng, 2) == 0 {
        vec![next_to]
    } else {
        vec![below]
    }
}

/// `MangroveRootPlacer.simulateRoots`.
fn simulate_roots(
    ctx: &mut TreeCtx<'_, '_>,
    root_pos: Pos,
    dir: Pos,
    root_origin: Pos,
    positions: &mut Vec<Pos>,
    layer: i32,
) -> bool {
    let max_len = ctx
        .cfg
        .root_placer
        .as_ref()
        .map_or(15, |r| r.max_root_length);
    if layer != max_len && positions.len() as i32 <= max_len {
        for pos in potential_root_positions(ctx, root_pos, dir, root_origin) {
            if roots_can_place(ctx, pos) {
                positions.push(pos);
                if !simulate_roots(ctx, pos, dir, root_origin, positions, layer + 1) {
                    return false;
                }
            }
        }
        true
    } else {
        false
    }
}

/// `RootPlacer.placeRoots`.
fn place_roots(ctx: &mut TreeCtx<'_, '_>, origin: Pos, trunk_origin: Pos) -> bool {
    let mut root_positions = Vec::new();
    let mut column = origin;
    while column.1 < trunk_origin.1 {
        if !roots_can_place(ctx, column) {
            return false;
        }
        column = add(column, UP);
    }
    root_positions.push(add(trunk_origin, DOWN));
    for dir in HORIZONTAL {
        let pos = add(trunk_origin, dir);
        let mut in_dir = Vec::new();
        if !simulate_roots(ctx, pos, dir, trunk_origin, &mut in_dir, 0) {
            return false;
        }
        root_positions.extend(in_dir);
        root_positions.push(add(trunk_origin, dir));
    }
    for p in root_positions {
        place_root(ctx, p);
    }
    true
}

// ---------------------------------------------------------------------------
// Decorators
// ---------------------------------------------------------------------------

fn sorted_by_y(set: &JavaBlockPosSet) -> Vec<Pos> {
    let mut v: Vec<Pos> = set.iter().collect();
    v.sort_by_key(|p| p.1);
    v
}

struct DecoCtx<'a, 'w> {
    world: &'a mut DecoGrid<'w>,
    rng: &'a mut WorldgenRandom,
    logs: Vec<Pos>,
    leaves: Vec<Pos>,
    roots: Vec<Pos>,
}

impl DecoCtx<'_, '_> {
    #[inline]
    fn is_air(&self, p: Pos) -> bool {
        is_air_state(self.world.get(p.0, p.1, p.2))
    }
    #[inline]
    fn set(&mut self, p: Pos, state: u32) {
        self.world.set(p.0, p.1, p.2, state);
    }
    fn place_vine(&mut self, p: Pos, dir: &str) {
        self.set(p, set_prop(st("minecraft:vine"), dir, "true"));
    }
}

fn lowest_trunk_or_root(ctx: &DecoCtx<'_, '_>) -> Vec<Pos> {
    if ctx.roots.is_empty() {
        ctx.logs.clone()
    } else if !ctx.logs.is_empty() && ctx.roots[0].1 == ctx.logs[0].1 {
        let mut v = ctx.logs.clone();
        v.extend_from_slice(&ctx.roots);
        v
    } else {
        ctx.roots.clone()
    }
}

fn add_hanging_vine(ctx: &mut DecoCtx<'_, '_>, pos: Pos, dir: &'static str) {
    ctx.place_vine(pos, dir);
    let mut max = 4;
    let mut p = add(pos, DOWN);
    while ctx.is_air(p) && max > 0 {
        ctx.place_vine(p, dir);
        max -= 1;
        p = add(p, DOWN);
    }
}

fn shelf_mushroom_replaceable(ctx: &DecoCtx<'_, '_>, p: Pos) -> bool {
    let tl = BlockLightTable::global();
    let wat = |q: Pos| is_water(ctx.world.get(q.0, q.1, q.2));
    tl.is_replaceable(ctx.world.get(p.0, p.1, p.2))
        && !(wat(p)
            || wat(add(p, EAST))
            || wat(add(p, WEST))
            || wat(add(p, NORTH))
            || wat(add(p, SOUTH)))
}

fn has_shelf_mushroom(ctx: &DecoCtx<'_, '_>, p: Pos) -> bool {
    static RANGE: OnceLock<(u32, u32)> = OnceLock::new();
    state_in_range(
        ctx.world.get(p.0, p.1, p.2),
        *RANGE.get_or_init(|| block_range("minecraft:shelf_mushroom")),
    )
}

#[allow(clippy::only_used_in_recursion)]
fn place_decorators(
    ctx: &mut DecoCtx<'_, '_>,
    decorators: &[TreeDecorator],
    moss_patch: Option<&PaleMossPatch>,
    min_y: i32,
    height: i32,
) {
    for d in decorators {
        match d {
            TreeDecorator::TrunkVine => {
                let logs = ctx.logs.clone();
                for pos in logs {
                    if next_int(ctx.rng, 3) > 0 && ctx.is_air(add(pos, WEST)) {
                        ctx.place_vine(add(pos, WEST), "east");
                    }
                    if next_int(ctx.rng, 3) > 0 && ctx.is_air(add(pos, EAST)) {
                        ctx.place_vine(add(pos, EAST), "west");
                    }
                    if next_int(ctx.rng, 3) > 0 && ctx.is_air(add(pos, NORTH)) {
                        ctx.place_vine(add(pos, NORTH), "south");
                    }
                    if next_int(ctx.rng, 3) > 0 && ctx.is_air(add(pos, SOUTH)) {
                        ctx.place_vine(add(pos, SOUTH), "north");
                    }
                }
            }
            TreeDecorator::AttachedToLogs {
                probability,
                provider,
                directions,
            } => {
                let mut logs = ctx.logs.clone();
                java_shuffle(&mut logs, ctx.rng);
                for pos in logs {
                    let dir = directions[next_int(ctx.rng, directions.len() as i32) as usize
                        % directions.len().max(1)];
                    let placement = add(pos, dir);
                    if ctx.rng.next_f32() <= *probability && ctx.is_air(placement) {
                        let s = provider.sample(ctx.rng);
                        ctx.set(placement, s);
                    }
                }
            }
            TreeDecorator::AttachedToLeaves {
                probability,
                exclusion_radius_xz,
                exclusion_radius_y,
                provider,
                required_empty_blocks,
                directions,
            } => {
                let mut blacklist: HashSet<Pos> = HashSet::new();
                let mut leaves = ctx.leaves.clone();
                java_shuffle(&mut leaves, ctx.rng);
                for leaf in leaves {
                    let dir = directions[next_int(ctx.rng, directions.len() as i32) as usize
                        % directions.len().max(1)];
                    let placement = add(leaf, dir);
                    let ok_empty =
                        (1..=*required_empty_blocks).all(|i| ctx.is_air(rel(leaf, dir, i)));
                    if !blacklist.contains(&placement)
                        && ctx.rng.next_f32() < *probability
                        && ok_empty
                    {
                        let c1 = (
                            placement.0 - exclusion_radius_xz,
                            placement.1 - exclusion_radius_y,
                            placement.2 - exclusion_radius_xz,
                        );
                        let c2 = (
                            placement.0 + exclusion_radius_xz,
                            placement.1 + exclusion_radius_y,
                            placement.2 + exclusion_radius_xz,
                        );
                        for x in c1.0..=c2.0 {
                            for y in c1.1..=c2.1 {
                                for z in c1.2..=c2.2 {
                                    blacklist.insert((x, y, z));
                                }
                            }
                        }
                        let s = provider.sample(ctx.rng);
                        ctx.set(placement, s);
                    }
                }
            }
            TreeDecorator::Cocoa(probability) => {
                if ctx
                    .rng
                    .next_f32()
                    .partial_cmp(probability)
                    .is_none_or(|o| o == Ordering::Less)
                    && !ctx.logs.is_empty()
                {
                    let tree_y = ctx.logs[0].1;
                    let logs: Vec<Pos> = ctx
                        .logs
                        .iter()
                        .copied()
                        .filter(|p| p.1 - tree_y <= 2)
                        .collect();
                    for pos in logs {
                        for dir in HORIZONTAL {
                            if ctx.rng.next_f32() <= 0.25 {
                                let opp = opposite(dir);
                                let cp = (pos.0 + opp.0, pos.1, pos.2 + opp.2);
                                if ctx.is_air(cp) {
                                    let facing = match dir {
                                        NORTH => "north",
                                        EAST => "east",
                                        SOUTH => "south",
                                        _ => "west",
                                    };
                                    let s = set_prop(
                                        set_prop(
                                            st("minecraft:cocoa"),
                                            "age",
                                            &next_int(ctx.rng, 3).to_string(),
                                        ),
                                        "facing",
                                        facing,
                                    );
                                    ctx.set(cp, s);
                                }
                            }
                        }
                    }
                }
            }
            TreeDecorator::LeaveVine(probability) => {
                let leaves = ctx.leaves.clone();
                for pos in leaves {
                    if ctx.rng.next_f32() < *probability && ctx.is_air(add(pos, WEST)) {
                        add_hanging_vine(ctx, add(pos, WEST), "east");
                    }
                    if ctx.rng.next_f32() < *probability && ctx.is_air(add(pos, EAST)) {
                        add_hanging_vine(ctx, add(pos, EAST), "west");
                    }
                    if ctx.rng.next_f32() < *probability && ctx.is_air(add(pos, NORTH)) {
                        add_hanging_vine(ctx, add(pos, NORTH), "south");
                    }
                    if ctx.rng.next_f32() < *probability && ctx.is_air(add(pos, SOUTH)) {
                        add_hanging_vine(ctx, add(pos, SOUTH), "north");
                    }
                }
            }
            TreeDecorator::Beehive(probability) => {
                let (logs, leaves) = (ctx.logs.clone(), ctx.leaves.clone());
                if !logs.is_empty()
                    && ctx
                        .rng
                        .next_f32()
                        .partial_cmp(probability)
                        .is_none_or(|o| o == Ordering::Less)
                {
                    let hive_y = if !leaves.is_empty() {
                        (leaves[0].1 - 1).max(logs[0].1 + 1)
                    } else {
                        (logs[0].1 + 1 + next_int(ctx.rng, 3)).min(logs[logs.len() - 1].1)
                    };
                    // `Direction.Plane.HORIZONTAL` minus north, mapped around each log.
                    let mut placements: Vec<Pos> = Vec::new();
                    for pos in &logs {
                        if pos.1 == hive_y {
                            for dir in [EAST, SOUTH, WEST] {
                                placements.push(add(*pos, dir));
                            }
                        }
                    }
                    if !placements.is_empty() {
                        java_shuffle(&mut placements, ctx.rng);
                        if let Some(hp) = placements
                            .into_iter()
                            .find(|p| ctx.is_air(*p) && ctx.is_air(add(*p, SOUTH)))
                        {
                            ctx.set(hp, set_prop(st("minecraft:bee_nest"), "facing", "south"));
                            let bees = 2 + next_int(ctx.rng, 2);
                            for _ in 0..bees {
                                next_int(ctx.rng, 599);
                            }
                        }
                    }
                }
            }
            TreeDecorator::ShelfMushroom(probability) => {
                let logs = ctx.logs.clone();
                if ctx
                    .rng
                    .next_f32()
                    .partial_cmp(probability)
                    .is_none_or(|o| o == Ordering::Less)
                    && !logs.is_empty()
                {
                    let is_fallen = logs[0].1 == logs[logs.len() - 1].1;
                    let (first, last) = (logs[0], logs[logs.len() - 1]);
                    let dirs: Vec<Pos> = if is_fallen {
                        if first.0 != last.0 {
                            vec![NORTH, SOUTH]
                        } else {
                            vec![EAST, WEST]
                        }
                    } else {
                        let f = random_horizontal(ctx.rng);
                        vec![f, clockwise(f)]
                    };
                    for pos in &logs {
                        let in_range = is_fallen || (pos.1 - first.1 >= 1 && pos.1 - first.1 <= 4);
                        if !in_range {
                            continue;
                        }
                        for facing in &dirs {
                            if ctx
                                .rng
                                .next_f32()
                                .partial_cmp(&0.25)
                                .is_none_or(|o| o != Ordering::Greater)
                            {
                                let mp = (pos.0 + facing.0, pos.1, pos.2 + facing.2);
                                if is_fallen {
                                    let horiz_adj = |q: Pos| {
                                        HORIZONTAL
                                            .iter()
                                            .any(|d| has_shelf_mushroom(ctx, add(q, *d)))
                                    };
                                    if shelf_mushroom_replaceable(ctx, mp)
                                        && !horiz_adj(mp)
                                        && !horiz_adj(*pos)
                                    {
                                        let s = set_prop(
                                            set_prop(
                                                st("minecraft:shelf_mushroom"),
                                                "age",
                                                &next_int(ctx.rng, 2).to_string(),
                                            ),
                                            "facing",
                                            dir_name(*facing),
                                        );
                                        ctx.set(mp, s);
                                    }
                                } else {
                                    if !shelf_mushroom_replaceable(ctx, mp)
                                        || has_shelf_mushroom(ctx, add(mp, DOWN))
                                    {
                                        continue;
                                    }
                                    let s = set_prop(
                                        set_prop(
                                            st("minecraft:shelf_mushroom"),
                                            "age",
                                            &next_int(ctx.rng, 2).to_string(),
                                        ),
                                        "facing",
                                        dir_name(*facing),
                                    );
                                    ctx.set(mp, s);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            TreeDecorator::PaleMoss {
                leaves_probability,
                trunk_probability,
                ground_probability,
            } => {
                let mut logs = ctx.logs.clone();
                java_shuffle(&mut logs, ctx.rng);
                if !logs.is_empty() {
                    let mut origin = logs[0];
                    for p in &logs {
                        if p.1 < origin.1 {
                            origin = *p;
                        }
                    }
                    if ctx.rng.next_f32() < *ground_probability
                        && let Some(patch) = moss_patch
                    {
                        let above = add(origin, UP);
                        super::overworld_decor::place_kind(
                            ctx.world,
                            ctx.rng,
                            &patch.kind,
                            above,
                            min_y,
                            height,
                        );
                    }
                    for pos in logs {
                        if ctx.rng.next_f32() < *trunk_probability {
                            let down = add(pos, DOWN);
                            if ctx.is_air(down) {
                                add_moss_hanger(ctx, down);
                            }
                        }
                    }
                    let leaves = ctx.leaves.clone();
                    for pos in leaves {
                        if ctx.rng.next_f32() < *leaves_probability {
                            let down = add(pos, DOWN);
                            if ctx.is_air(down) {
                                add_moss_hanger(ctx, down);
                            }
                        }
                    }
                }
            }
            TreeDecorator::CreakingHeart(probability) => {
                let logs = ctx.logs.clone();
                if !logs.is_empty()
                    && ctx
                        .rng
                        .next_f32()
                        .partial_cmp(probability)
                        .is_none_or(|o| o == Ordering::Less)
                {
                    let mut hearts = logs.clone();
                    java_shuffle(&mut hearts, ctx.rng);
                    let target = hearts.into_iter().find(|pos| {
                        DIRECTIONS.iter().all(|d| {
                            is_tag(
                                ctx.world.get(pos.0 + d.0, pos.1 + d.1, pos.2 + d.2),
                                "minecraft:logs",
                            )
                        })
                    });
                    if let Some(p) = target {
                        let s = set_prop(
                            set_prop(st("minecraft:creaking_heart"), "state", "dormant"),
                            "natural",
                            "true",
                        );
                        ctx.set(p, s);
                    }
                }
            }
            TreeDecorator::AlterGround(provider) => {
                let positions = lowest_trunk_or_root(ctx);
                if let Some(min_y_pos) = positions.first().copied() {
                    let min_yy = min_y_pos.1;
                    for pos in positions.iter().filter(|p| p.1 == min_yy) {
                        for off in [(-1, 0, -1), (2, 0, -1), (-1, 0, 2), (2, 0, 2)] {
                            alter_ground_circle(
                                ctx,
                                provider,
                                (pos.0 + off.0, pos.1, pos.2 + off.2),
                            );
                        }
                        for _ in 0..5 {
                            let placement = next_int(ctx.rng, 64);
                            let xx = placement % 8;
                            let zz = placement / 8;
                            if xx == 0 || xx == 7 || zz == 0 || zz == 7 {
                                alter_ground_circle(
                                    ctx,
                                    provider,
                                    (pos.0 - 3 + xx, pos.1, pos.2 - 3 + zz),
                                );
                            }
                        }
                    }
                }
            }
            TreeDecorator::PlaceOnGround {
                tries,
                radius,
                height: h,
                provider,
            } => {
                let positions = lowest_trunk_or_root(ctx);
                if let Some(origin) = positions.first().copied() {
                    let (mut min_x, mut max_x, mut min_z, mut max_z) =
                        (origin.0, origin.0, origin.2, origin.2);
                    for p in positions.iter().filter(|p| p.1 == origin.1) {
                        min_x = min_x.min(p.0);
                        max_x = max_x.max(p.0);
                        min_z = min_z.min(p.2);
                        max_z = max_z.max(p.2);
                    }
                    for _ in 0..*tries {
                        let x = random_between_inclusive(ctx.rng, min_x - radius, max_x + radius);
                        let y = random_between_inclusive(ctx.rng, origin.1 - h, origin.1 + h);
                        let z = random_between_inclusive(ctx.rng, min_z - radius, max_z + radius);
                        let pos = (x, y, z);
                        let above = add(pos, UP);
                        let s_above = ctx.world.get(above.0, above.1, above.2);
                        let tl = BlockLightTable::global();
                        if (is_air_state(s_above) || is_vine_block(s_above))
                            && tl.is_solid_render(ctx.world.get(x, y, z))
                            && ctx.world.heightmap(HmKind::MotionBlockingNoLeaves, x, z) <= above.1
                        {
                            let s = provider.sample(ctx.rng);
                            ctx.set(above, s);
                        }
                    }
                }
            }
        }
    }
}

fn dir_name(d: Pos) -> &'static str {
    match d {
        NORTH => "north",
        SOUTH => "south",
        WEST => "west",
        EAST => "east",
        _ => "up",
    }
}

fn add_moss_hanger(ctx: &mut DecoCtx<'_, '_>, pos: Pos) {
    let mut pos = pos;
    let body = set_prop(st("minecraft:pale_hanging_moss"), "tip", "false");
    while ctx.is_air(add(pos, DOWN))
        && ctx
            .rng
            .next_f32()
            .partial_cmp(&0.5)
            .is_none_or(|o| o != Ordering::Less)
    {
        ctx.set(pos, body);
        pos = add(pos, DOWN);
    }
    ctx.set(
        pos,
        set_prop(st("minecraft:pale_hanging_moss"), "tip", "true"),
    );
}

fn alter_ground_circle(ctx: &mut DecoCtx<'_, '_>, provider: &StateProvider, pos: Pos) {
    for xx in -2i32..=2 {
        for zz in -2i32..=2 {
            if xx.abs() != 2 || zz.abs() != 2 {
                alter_ground_at(ctx, provider, (pos.0 + xx, pos.1, pos.2 + zz));
            }
        }
    }
}

fn alter_ground_at(ctx: &mut DecoCtx<'_, '_>, provider: &StateProvider, pos: Pos) {
    for dy in (-3..=2).rev() {
        let cursor = (pos.0, pos.1 + dy, pos.2);
        if let Some(replace) = provider.get_optional(ctx.world, ctx.rng, cursor) {
            ctx.set(cursor, replace);
            break;
        }
        if !ctx.is_air(cursor) && dy < 0 {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// Leaf distance update
// ---------------------------------------------------------------------------

struct Shape {
    min: Pos,
    dims: (usize, usize, usize),
    bits: Vec<bool>,
}

impl Shape {
    fn idx(&self, p: Pos) -> Option<usize> {
        let x = p.0 - self.min.0;
        let y = p.1 - self.min.1;
        let z = p.2 - self.min.2;
        if x < 0
            || y < 0
            || z < 0
            || x as usize >= self.dims.0
            || y as usize >= self.dims.1
            || z as usize >= self.dims.2
        {
            return None;
        }
        Some((y as usize * self.dims.0 + x as usize) * self.dims.2 + z as usize)
    }
    #[inline]
    fn fill(&mut self, p: Pos) {
        if let Some(i) = self.idx(p) {
            self.bits[i] = true;
        }
    }
    #[inline]
    fn is_full(&self, p: Pos) -> bool {
        self.idx(p).is_some_and(|i| self.bits[i])
    }
}

/// `LeavesBlock.getOptionalDistanceAt`.
/// `TreeFeature.updateLeaves`: bucket BFS from the logs, assigning `distance`.
fn update_leaves(
    world: &mut DecoGrid<'_>,
    logs: &JavaBlockPosSet,
    foliage: &JavaBlockPosSet,
    decorations: &[Pos],
    roots: &JavaBlockPosSet,
) {
    let tables = TreePropTables::global();
    let mut all: Vec<Pos> = logs.iter().collect();
    all.extend(foliage.iter());
    all.extend(decorations.iter().copied());
    all.extend(roots.iter());
    let Some(&first) = all.first() else {
        return;
    };
    let (mut lo, mut hi) = (first, first);
    for p in &all {
        lo = (lo.0.min(p.0), lo.1.min(p.1), lo.2.min(p.2));
        hi = (hi.0.max(p.0), hi.1.max(p.1), hi.2.max(p.2));
    }
    let mut shape = Shape {
        min: lo,
        dims: (
            (hi.0 - lo.0 + 1) as usize,
            (hi.1 - lo.1 + 1) as usize,
            (hi.2 - lo.2 + 1) as usize,
        ),
        bits: vec![false; ((hi.0 - lo.0 + 1) * (hi.1 - lo.1 + 1) * (hi.2 - lo.2 + 1)) as usize],
    };
    let mut to_check: Vec<JavaBlockPosSet> = (0..7).map(|_| JavaBlockPosSet::new()).collect();
    for p in decorations.iter().copied().chain(roots.iter()) {
        shape.fill(p);
    }
    for p in logs.iter() {
        to_check[0].insert(p);
    }
    let mut sd = 0usize;
    loop {
        while sd >= 7 || !to_check[sd].is_empty() {
            if sd >= 7 {
                return;
            }
            let pos = to_check[sd].pop_first().expect("non-empty bucket");
            if shape.idx(pos).is_some() {
                if sd != 0 {
                    let cur = world.get(pos.0, pos.1, pos.2);
                    world.set(pos.0, pos.1, pos.2, tables.set_distance(cur, sd));
                }
                shape.fill(pos);
                for d in DIRECTIONS {
                    let n = add(pos, d);
                    if shape.idx(n).is_some()
                        && !shape.is_full(n)
                        && let Some(dist) = tables.optional_distance(world.get(n.0, n.1, n.2))
                    {
                        let nd = dist.min(sd as i32 + 1);
                        if nd < 7 {
                            to_check[nd as usize].insert(n);
                            sd = sd.min(nd as usize);
                        }
                    }
                }
            }
        }
        sd += 1;
    }
}

// ---------------------------------------------------------------------------
// Feature entry points
// ---------------------------------------------------------------------------

/// `TreeFeature.place`.
pub(super) fn place_tree(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &TreeCfg,
    origin: Pos,
    min_y: i32,
    max_y: i32,
) -> bool {
    let mut sets = TreeSets::default();
    let trace = tree_trace_enabled();
    let calls0 = if trace {
        super::noise::WorldgenRandom::RNG_TRACE_CALLS.with(|c| c.get())
    } else {
        0
    };
    let tree_height = cfg.trunk_placer.height(rng);
    let foliage_height = cfg.foliage.foliage_height(rng, tree_height);
    let trunk_height = tree_height - foliage_height;
    let leaf_radius = cfg.foliage.foliage_radius(rng, trunk_height);
    if trace {
        let trunk = match &cfg.trunk_placer.kind {
            TrunkKind::Straight => "Straight",
            TrunkKind::DarkOak => "DarkOak",
            TrunkKind::Fancy => "Fancy",
            TrunkKind::Bending { .. } => "Bending",
            TrunkKind::Forking => "Forking",
            TrunkKind::Giant => "Giant",
            TrunkKind::MegaJungle => "MegaJungle",
            TrunkKind::Cherry { .. } => "Cherry",
            TrunkKind::Poplar { .. } => "Poplar",
            TrunkKind::UpwardsBranching { .. } => "UpwardsBranching",
        };
        let fol = match &cfg.foliage {
            FoliageKind::Blob {
                variant: BlobVariant::Bush,
                ..
            } => "Bush",
            FoliageKind::Blob { .. } => "Blob",
            FoliageKind::DarkOak { .. } => "DarkOak",
            FoliageKind::Fancy { .. } => "Fancy",
            FoliageKind::Acacia { .. } => "Acacia",
            FoliageKind::Pine { .. } => "Pine",
            FoliageKind::Spruce { .. } => "Spruce",
            FoliageKind::MegaPine { .. } => "MegaPine",
            FoliageKind::Jungle { .. } => "MegaJungle",
            FoliageKind::RandomSpread { .. } => "RandomSpread",
            FoliageKind::Cherry { .. } => "Cherry",
            FoliageKind::Poplar { .. } => "Poplar",
        };
        eprintln!(
            "J doPlace origin={origin:?} h={tree_height} fh={foliage_height} r={leaf_radius} trunk={trunk} fol={fol}"
        );
    }
    let trunk_origin = match &cfg.root_placer {
        Some(r) => rel(origin, UP, r.trunk_offset_y.sample(rng)),
        None => origin,
    };
    let min_yv = origin.1.min(trunk_origin.1);
    let max_yv = origin.1.max(trunk_origin.1) + tree_height + 1;
    let mut result = false;
    let height = max_y - min_y + 1;
    if min_yv > min_y && max_yv <= max_y + 1 {
        let clipped = {
            let mut ctx = TreeCtx {
                world,
                rng,
                cfg,
                sets: TreeSets::default(),
            };
            max_free_tree_height(&mut ctx, tree_height, trunk_origin)
        };
        let min_clipped_ok = cfg.min_clipped_height.is_some_and(|m| clipped >= m);
        if trace {
            eprintln!("J   clipped={clipped} trunk_origin={trunk_origin:?}");
        }
        if clipped >= tree_height || min_clipped_ok {
            let mut ctx = TreeCtx {
                world,
                rng,
                cfg,
                sets,
            };
            if cfg.root_placer.is_some() && !place_roots(&mut ctx, origin, trunk_origin) {
                return false;
            }
            let attachments = place_trunk(&mut ctx, clipped, trunk_origin);
            if trace {
                eprintln!(
                    "J   attachments={:?} clipped={clipped}",
                    attachments
                        .iter()
                        .map(|a| (a.pos, a.radius_offset_xz, a.double_trunk()))
                        .collect::<Vec<_>>()
                );
            }
            for a in &attachments {
                let offset = cfg.foliage.offset().sample(ctx.rng);
                create_foliage(
                    &mut ctx,
                    &cfg.foliage,
                    a,
                    foliage_height,
                    leaf_radius,
                    offset,
                );
            }
            sets = ctx.sets;
            result = true;
        }
    }
    if trace {
        let c = super::noise::WorldgenRandom::RNG_TRACE_CALLS.with(|c| c.get());
        eprintln!("J   doPlace result={result} calls={}", c - calls0);
        super::noise::WorldgenRandom::RNG_TRACE_CALLS.with(|c| c.set(0));
    }
    if result && (!sets.trunks.is_empty() || !sets.foliage.is_empty()) {
        let (logs, leaves, roots) = (
            sorted_by_y(&sets.trunks),
            sorted_by_y(&sets.foliage),
            sorted_by_y(&sets.roots),
        );
        if !cfg.decorators.is_empty() {
            let mut dctx = DecoCtx {
                world,
                rng,
                logs,
                leaves,
                roots,
            };
            place_decorators(
                &mut dctx,
                &cfg.decorators,
                cfg.pale_moss_patch.as_deref(),
                min_y,
                height,
            );
        }
        if trace {
            eprintln!(
                "J   decorators={} total calls={}",
                cfg.decorators.len(),
                super::noise::WorldgenRandom::RNG_TRACE_CALLS.with(|c| c.get())
            );
        }
        update_leaves(
            world,
            &sets.trunks,
            &sets.foliage,
            &sets.decorations,
            &sets.roots,
        );
        return true;
    }
    false
}

/// `FallenTreeFeature.place`.
pub(super) fn place_fallen_tree(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &FallenTreeCfg,
    origin: Pos,
) -> bool {
    let min_y = world.min_y;
    let height = world.max_y - min_y + 1;
    // Stump (`placeLogBlock` sets unconditionally).
    world.set(origin.0, origin.1, origin.2, cfg.trunk.sample(rng));
    if !cfg.stump_decorators.is_empty() {
        let mut dctx = DecoCtx {
            world,
            rng,
            logs: vec![origin],
            leaves: Vec::new(),
            roots: Vec::new(),
        };
        place_decorators(&mut dctx, &cfg.stump_decorators, None, min_y, height);
    }
    let direction = random_horizontal(rng);
    let log_length = cfg.log_length.sample(rng) - 2;
    let mut pos = rel(origin, direction, 2 + next_int(rng, 2));
    // setGroundHeightForFallenLogStartPos
    pos = add(pos, UP);
    for _ in 0..6 {
        if valid_tree_pos(world, pos) && is_over_solid_ground(world, pos) {
            break;
        }
        pos = add(pos, DOWN);
    }
    // canPlaceEntireFallenLog
    let mut gap = 0;
    let mut cursor = pos;
    let mut ok = true;
    for _ in 0..log_length.max(0) {
        if !valid_tree_pos(world, cursor) {
            ok = false;
            break;
        }
        if !is_over_solid_ground(world, cursor) {
            gap += 1;
            if gap > 2 {
                ok = false;
                break;
            }
        } else {
            gap = 0;
        }
        cursor = add(cursor, direction);
    }
    if !ok {
        return true;
    }
    let mut fallen = JavaBlockPosSet::new();
    let axis = if direction.0 != 0 { "x" } else { "z" };
    let mut p = pos;
    for _ in 0..log_length.max(0) {
        if valid_tree_pos(world, p) {
            let s = set_prop(cfg.trunk.sample(rng), "axis", axis);
            fallen.insert(p);
            world.set(p.0, p.1, p.2, s);
        }
        p = add(p, direction);
    }
    if !cfg.log_decorators.is_empty() {
        let mut dctx = DecoCtx {
            world,
            rng,
            logs: sorted_by_y(&fallen),
            leaves: Vec::new(),
            roots: Vec::new(),
        };
        place_decorators(&mut dctx, &cfg.log_decorators, None, min_y, height);
    }
    true
}

fn is_over_solid_ground(world: &DecoGrid<'_>, p: Pos) -> bool {
    let below = (p.0, p.1 - 1, p.2);
    BlockLightTable::global().is_face_sturdy_up(world.get(below.0, below.1, below.2))
}

/// `AbstractHugeMushroomFeature.place`.
pub(super) fn place_huge_mushroom(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &HugeMushroomCfg,
    origin: Pos,
    min_y: i32,
    max_y: i32,
) -> bool {
    let mut tree_height = next_int(rng, 3) + 4;
    if next_int(rng, 12) == 0 {
        tree_height *= 2;
    }
    if !(origin.1 > min_y && origin.1 + tree_height < max_y) {
        return false;
    }
    let below = add(origin, DOWN);
    if !world.test_bpred(&cfg.can_place_on, below.0, below.1, below.2) {
        return false;
    }
    for dy in 0..=tree_height {
        let r = mushroom_radius(cfg, -1, tree_height, dy);
        for dx in -r..=r {
            for dz in -r..=r {
                let s = world.get(origin.0 + dx, origin.1 + dy, origin.2 + dz);
                if !is_air_state(s) && !is_tag(s, "minecraft:leaves") {
                    return false;
                }
            }
        }
    }
    if cfg.brown {
        make_cap_brown(world, rng, cfg, origin, tree_height);
    } else {
        make_cap_red(world, rng, cfg, origin, tree_height);
    }
    // Trunk.
    for dy in 0..tree_height {
        let p = rel(origin, UP, dy);
        place_mushroom_block(world, p, cfg.stem.sample(rng));
    }
    true
}

fn place_mushroom_block(world: &mut DecoGrid<'_>, p: Pos, new_state: u32) {
    let cur = world.get(p.0, p.1, p.2);
    if is_air_state(cur) || is_tag(cur, "minecraft:replaceable_by_mushrooms") {
        world.set(p.0, p.1, p.2, new_state);
    }
}

fn mushroom_radius(cfg: &HugeMushroomCfg, _trunk_height: i32, tree_height: i32, yo: i32) -> i32 {
    if cfg.brown {
        if yo <= 3 { 0 } else { cfg.foliage_radius }
    } else if (yo < tree_height && yo >= tree_height - 3) || yo == tree_height {
        cfg.foliage_radius
    } else {
        0
    }
}

fn mushroom_props4(state: u32, west: bool, east: bool, north: bool, south: bool) -> u32 {
    let s = set_prop(state, "west", if west { "true" } else { "false" });
    let s = set_prop(s, "east", if east { "true" } else { "false" });
    let s = set_prop(s, "north", if north { "true" } else { "false" });
    set_prop(s, "south", if south { "true" } else { "false" })
}

fn mushroom_props(state: u32, west: bool, east: bool, north: bool, south: bool, up: bool) -> u32 {
    let s = set_prop(state, "west", if west { "true" } else { "false" });
    let s = set_prop(s, "east", if east { "true" } else { "false" });
    let s = set_prop(s, "north", if north { "true" } else { "false" });
    let s = set_prop(s, "south", if south { "true" } else { "false" });
    set_prop(s, "up", if up { "true" } else { "false" })
}

fn make_cap_brown(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &HugeMushroomCfg,
    origin: Pos,
    tree_height: i32,
) {
    let r = cfg.foliage_radius;
    for dx in -r..=r {
        for dz in -r..=r {
            let min_x = dx == -r;
            let max_x = dx == r;
            let min_z = dz == -r;
            let max_z = dz == r;
            let x_edge = min_x || max_x;
            let z_edge = min_z || max_z;
            if x_edge && z_edge {
                continue;
            }
            let west = min_x || (z_edge && dx == 1 - r);
            let east = max_x || (z_edge && dx == r - 1);
            let north = min_z || (x_edge && dz == 1 - r);
            let south = max_z || (x_edge && dz == r - 1);
            let state = cfg.cap.sample(rng);
            let state = if has_prop(state, "west")
                && has_prop(state, "east")
                && has_prop(state, "north")
                && has_prop(state, "south")
            {
                mushroom_props4(state, west, east, north, south)
            } else {
                state
            };
            place_mushroom_block(
                world,
                (origin.0 + dx, origin.1 + tree_height, origin.2 + dz),
                state,
            );
        }
    }
}

fn make_cap_red(
    world: &mut DecoGrid<'_>,
    rng: &mut WorldgenRandom,
    cfg: &HugeMushroomCfg,
    origin: Pos,
    tree_height: i32,
) {
    let fr = cfg.foliage_radius;
    for dy in (tree_height - 3)..=tree_height {
        let radius = if dy < tree_height { fr } else { fr - 1 };
        let center = fr - 2;
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                let x_edge = dx == -radius || dx == radius;
                let z_edge = dz == -radius || dz == radius;
                if dy >= tree_height || x_edge != z_edge {
                    let state = cfg.cap.sample(rng);
                    let state = if has_prop(state, "west")
                        && has_prop(state, "east")
                        && has_prop(state, "north")
                        && has_prop(state, "south")
                        && has_prop(state, "up")
                    {
                        mushroom_props(
                            state,
                            dx < -center,
                            dx > center,
                            dz < -center,
                            dz > center,
                            dy >= tree_height - 1,
                        )
                    } else {
                        state
                    };
                    place_mushroom_block(
                        world,
                        (origin.0 + dx, origin.1 + dy, origin.2 + dz),
                        state,
                    );
                }
            }
        }
    }
}
