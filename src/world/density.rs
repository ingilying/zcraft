//! Flat-arena compiler and 4×8×4 trilinear-interpolated evaluator for MC 26.3
//! `DensityFunction` JSON graphs (`assets/vanilla/26.3/data/minecraft/worldgen/density_function/`).
//!
//! Zero `Box<dyn DensityFunction>` pointer chasing on the hot path: every density function
//! node is lowered into a compact `Vec<DensityOp>` addressed by `NodeId(u16)`, with
//! per-chunk `ChunkDensityContext` providing O(1) `Cache2d` column lookup and `Interpolated`
//! trilinear cell interpolation.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde_json::Value;

use super::noise::{
    BlendedNoise, EndIslandNoise, LegacyRandomSource, NormalNoise, VanillaPositionalRandom,
    VanillaRandom,
};

/// Index into `DensityArena::ops`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(pub u16);

/// Coordinate axis for `gradient` and `slice` operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    Z,
}

/// Distance metric for `minecraft:distance_to_point`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DistanceMetric {
    Euclidean,
    SquaredEuclidean,
    Manhattan,
    Chebyshev,
}

/// Optional structure terrain-adaptation box (`minecraft:beardifier`), populated by Jigsaw
/// structures in Step 6.
#[derive(Debug, Clone, Copy)]
pub struct BeardifierBox {
    pub min_x: i32,
    pub min_y: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub max_z: i32,
    pub ground_level_delta: i32,
    pub bury: bool,
    pub beard_box: bool,
    pub junction: bool,
}

impl BeardifierBox {
    /// Evaluates the vanilla beard/bury density contribution at `(x, y, z)`.
    #[inline]
    pub fn contribution(&self, x: i32, y: i32, z: i32) -> f64 {
        let dx = if self.junction {
            x - self.min_x
        } else {
            (self.min_x - x).max(0).max(x - self.max_x)
        };
        let dz = if self.junction {
            z - self.min_z
        } else {
            (self.min_z - z).max(0).max(z - self.max_z)
        };
        let ground = self.min_y + self.ground_level_delta;
        let offset = y - ground;
        if self.bury {
            let distance = ((dx * dx + dz * dz) as f32 + (offset as f32 * 0.5).powi(2)).sqrt();
            return (1.0 - distance / 6.0).max(0.0) as f64;
        }
        let dy = if self.beard_box {
            (ground - y).max(0).max(y - self.max_y)
        } else {
            offset
        };
        if !(-12..12).contains(&dx) || !(-12..12).contains(&dy) || !(-12..12).contains(&dz) {
            return 0.0;
        }
        // Paper Beardifier.getBeardContribution. The exponential uses distance
        // to the box, while the signed term always measures distance to ground.
        let horizontal = dx * dx + dz * dz;
        let kernel = (-((horizontal as f64) + (dy as f64 + 0.5).powi(2)) / 16.0).exp() as f32;
        let vertical = offset as f32 + 0.5;
        let half = ((horizontal as f32 + vertical * vertical) * 0.5) as f64;
        let inv = f64::from_bits(6910469410427058090 - (half.to_bits() >> 1));
        let inv = (inv * (1.5 - 0.5 * half * inv * inv)) as f32;
        let scale = if self.junction { 0.4 } else { 0.8 };
        (-vertical * inv * 0.5 * kernel * scale) as f64
    }
}

/// Cubic Hermite spline (`minecraft:spline`).
#[derive(Debug, Clone)]
pub struct CubicSpline {
    pub coordinate: NodeId,
    pub points: Vec<SplinePoint>,
}

#[derive(Debug, Clone)]
pub struct SplinePoint {
    pub location: f64,
    pub value: SplineValue,
    pub derivative: f64,
}

#[derive(Debug, Clone)]
pub enum SplineValue {
    Constant(f64),
    Nested(u16), // index into DensityArena::splines
}

/// Flat arena density function operator.
#[derive(Debug, Clone)]
pub enum DensityOp {
    Constant(f64),
    Add(NodeId, NodeId),
    Sub(NodeId, NodeId),
    Mul(NodeId, NodeId),
    Div(NodeId, NodeId),
    Min(NodeId, NodeId),
    Max(NodeId, NodeId),
    Abs(NodeId),
    Square(NodeId),
    Cube(NodeId),
    HalfNegative(NodeId),
    QuarterNegative(NodeId),
    Squeeze(NodeId),
    Negate(NodeId),
    Clamp {
        input: NodeId,
        min: f64,
        max: f64,
    },
    Lerp {
        alpha: NodeId,
        first: NodeId,
        second: NodeId,
    },
    Gradient {
        axis: Axis,
        from_coord: f64,
        to_coord: f64,
        from_val: f64,
        to_val: f64,
    },
    RangeChoice {
        input: NodeId,
        min_inc: f64,
        max_exc: f64,
        in_range: NodeId,
        out_range: NodeId,
    },
    IntervalSelect {
        input: NodeId,
        thresholds: Vec<f64>,
        functions: Vec<NodeId>,
    },
    Spline(u16),
    DistanceToPoint {
        metric: DistanceMetric,
        point: [f64; 3],
    },
    EndOuterIslands,
    Noise {
        noise_idx: u16,
        xz_scale: f64,
        y_scale: f64,
        shift_x: Option<NodeId>,
        shift_z: Option<NodeId>,
    },
    OldBlendedNoise(u16),
    ShiftA(u16),
    ShiftB(u16),
    Interpolated {
        slot: u16,
        input: NodeId,
        cell_xz: u8,
        cell_y: u8,
    },
    Cache2d {
        slot: u16,
        input: NodeId,
    },
    Cache3d {
        slot: u16,
        input: NodeId,
    },
    Slice {
        axis: Axis,
        coord: i32,
        input: NodeId,
    },
    FindTopSurface {
        density: NodeId,
        lower_bound: NodeId,
        upper_bound: NodeId,
        cell_height: i32,
    },
    Beardifier,
    BlendAlpha,
    BlendOffset,
    BlendDensity(NodeId),
}

/// Noise parameter definition loaded from `worldgen/noise/*.json`.
#[derive(Debug, Clone)]
pub struct NoiseDef {
    pub base_octave: i32,
    pub base_amplitude: f64,
    pub octave_count: usize,
    pub amplitude_modifiers: Vec<f64>,
}

/// Raw JSON definitions of all `worldgen/noise/` and `worldgen/density_function/` assets.
#[derive(Debug, Clone, Default)]
pub struct DensityDataPack {
    pub noises: HashMap<String, NoiseDef>,
    pub functions: HashMap<String, Value>,
}

impl DensityDataPack {
    /// Loads all `worldgen/noise/*.json` and `worldgen/density_function/**/*.json` from a
    /// vanilla datapack directory (e.g. `assets/vanilla/26.3/data`).
    pub fn load_from_datapack(data_dir: &Path) -> Self {
        let noise_dir = data_dir.join("minecraft/worldgen/noise");
        let df_dir = data_dir.join("minecraft/worldgen/density_function");
        let (noises, functions) = rayon::join(
            || {
                let mut map = HashMap::new();
                if noise_dir.is_dir() {
                    for (id, val) in load_json_tree_parallel(&noise_dir) {
                        let def = NoiseDef {
                            base_octave: val
                                .get("base_octave")
                                .and_then(Value::as_i64)
                                .unwrap_or(-6) as i32,
                            base_amplitude: val
                                .get("base_amplitude")
                                .and_then(Value::as_f64)
                                .unwrap_or(1.0),
                            octave_count: val
                                .get("octave_count")
                                .and_then(Value::as_u64)
                                .unwrap_or(1) as usize,
                            amplitude_modifiers: val
                                .get("amplitude_modifiers")
                                .and_then(Value::as_array)
                                .map(|arr| arr.iter().filter_map(Value::as_f64).collect())
                                .unwrap_or_default(),
                        };
                        map.insert(format!("minecraft:{id}"), def);
                    }
                }
                map
            },
            || {
                let mut map = HashMap::new();
                if df_dir.is_dir() {
                    for (id, val) in load_json_tree_parallel(&df_dir) {
                        map.insert(format!("minecraft:{id}"), val);
                    }
                }
                map
            },
        );
        Self { noises, functions }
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

fn load_json_tree_parallel(root: &Path) -> Vec<(String, Value)> {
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
            Some((id, val))
        })
        .collect()
}

/// Compiled flat arena of density functions for a given world seed.
#[derive(Debug, Clone)]
pub struct DensityArena {
    pub ops: Vec<DensityOp>,
    pub depends_on_y: Vec<bool>,
    pub splines: Vec<CubicSpline>,
    pub noises: Vec<NormalNoise>,
    pub noise_names: HashMap<String, u16>,
    pub blended_noises: Vec<BlendedNoise>,
    pub end_islands: EndIslandNoise,
    pub named: HashMap<String, NodeId>,
    pub cache2d_count: usize,
    pub cache3d_count: usize,
    pub interpolated_specs: Vec<(NodeId, u8, u8)>, // (input, cell_xz, cell_y)
    pub use_legacy_random: bool,
}

impl DensityArena {
    /// Compiles a `DensityDataPack` for `seed` into a flat arena (Xoroshiro RNG, Overworld default).
    pub fn compile(seed: i64, pack: &DensityDataPack) -> Result<Self, String> {
        Self::compile_with_random_mode(seed, pack, false)
    }

    /// Compiles a `DensityDataPack` for `seed` with explicit `use_legacy_random`
    /// (`false` for Overworld, `true` for Nether & The End).
    pub fn compile_with_random_mode(
        seed: i64,
        pack: &DensityDataPack,
        use_legacy_random: bool,
    ) -> Result<Self, String> {
        let mut arena = Self {
            ops: Vec::with_capacity(512),
            depends_on_y: Vec::with_capacity(512),
            splines: Vec::new(),
            noises: Vec::new(),
            noise_names: HashMap::new(),
            blended_noises: Vec::new(),
            end_islands: EndIslandNoise::new(seed),
            named: HashMap::new(),
            cache2d_count: 0,
            cache3d_count: 0,
            interpolated_specs: Vec::new(),
            use_legacy_random,
        };

        let mut names: Vec<&String> = pack.functions.keys().collect();
        names.sort();
        for name in names {
            arena.compile_named(seed, pack, name)?;
        }
        Ok(arena)
    }

    /// Compiles an inline JSON density function expression (e.g. from `noise_settings/*.json`)
    /// into this arena and returns its `NodeId`.
    pub fn compile_inline(
        &mut self,
        seed: i64,
        pack: &DensityDataPack,
        val: &Value,
    ) -> Result<NodeId, String> {
        self.compile_value(seed, pack, val)
    }

    /// Resolves a named density function (e.g. `"minecraft:overworld/final_density"`).
    pub fn get_named(&self, name: &str) -> Option<NodeId> {
        let key = normalize_id(name);
        self.named.get(&key).copied()
    }

    fn push_op(&mut self, op: DensityOp, dep_y: bool) -> NodeId {
        let id = NodeId(self.ops.len() as u16);
        self.ops.push(op);
        self.depends_on_y.push(dep_y);
        id
    }

    pub fn get_or_build_noise(&mut self, seed: i64, pack: &DensityDataPack, name: &str) -> u16 {
        let key = normalize_id(name);
        if let Some(&idx) = self.noise_names.get(&key) {
            return idx;
        }
        let def = pack.noises.get(&key).cloned().unwrap_or(NoiseDef {
            base_octave: -6,
            base_amplitude: 1.0,
            octave_count: 1,
            amplitude_modifiers: Vec::new(),
        });
        let noise = if key == "minecraft:nether/temperature" {
            NormalNoise::from_legacy_nether_biome(
                VanillaRandom::Legacy(LegacyRandomSource::new(seed)),
                def.base_octave,
                def.base_amplitude,
                def.octave_count,
                &def.amplitude_modifiers,
            )
        } else if key == "minecraft:nether/vegetation" {
            NormalNoise::from_legacy_nether_biome(
                VanillaRandom::Legacy(LegacyRandomSource::new(seed.wrapping_add(1))),
                def.base_octave,
                def.base_amplitude,
                def.octave_count,
                &def.amplitude_modifiers,
            )
        } else {
            let root_rng = VanillaPositionalRandom::from_world_seed(seed, self.use_legacy_random);
            NormalNoise::from_vanilla_random(
                root_rng.from_hash_of(&key),
                def.base_octave,
                def.base_amplitude,
                def.octave_count,
                &def.amplitude_modifiers,
            )
        };
        let idx = self.noises.len() as u16;
        self.noises.push(noise);
        self.noise_names.insert(key, idx);
        idx
    }

    fn compile_named(
        &mut self,
        seed: i64,
        pack: &DensityDataPack,
        name: &str,
    ) -> Result<NodeId, String> {
        let key = normalize_id(name);
        if let Some(&id) = self.named.get(&key) {
            return Ok(id);
        }
        let val = pack
            .functions
            .get(&key)
            .ok_or_else(|| format!("unknown density function reference: {key}"))?;
        let id = self.compile_value(seed, pack, val)?;
        self.named.insert(key, id);
        Ok(id)
    }

    fn compile_value(
        &mut self,
        seed: i64,
        pack: &DensityDataPack,
        val: &Value,
    ) -> Result<NodeId, String> {
        if let Some(num) = val.as_f64() {
            return Ok(self.push_op(DensityOp::Constant(num), false));
        }
        if let Some(s) = val.as_str() {
            return self.compile_named(seed, pack, s);
        }
        let obj = val
            .as_object()
            .ok_or_else(|| format!("invalid density function JSON: {val}"))?;
        let ty = obj
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("missing type in density function: {val}"))?;
        let ty_norm = normalize_id(ty);

        match ty_norm.as_str() {
            "minecraft:constant" => {
                let v = obj.get("argument").and_then(Value::as_f64).unwrap_or(0.0);
                Ok(self.push_op(DensityOp::Constant(v), false))
            }
            "minecraft:add" | "minecraft:sub" | "minecraft:mul" | "minecraft:div"
            | "minecraft:min" | "minecraft:max" => {
                let l_val = obj
                    .get("left")
                    .or_else(|| obj.get("argument1"))
                    .ok_or_else(|| format!("missing left in {ty_norm}"))?;
                let r_val = obj
                    .get("right")
                    .or_else(|| obj.get("argument2"))
                    .ok_or_else(|| format!("missing right in {ty_norm}"))?;
                let l = self.compile_value(seed, pack, l_val)?;
                let r = self.compile_value(seed, pack, r_val)?;
                let dep_y = self.depends_on_y[l.0 as usize] || self.depends_on_y[r.0 as usize];
                let op = match ty_norm.as_str() {
                    "minecraft:add" => DensityOp::Add(l, r),
                    "minecraft:sub" => DensityOp::Sub(l, r),
                    "minecraft:mul" => DensityOp::Mul(l, r),
                    "minecraft:div" => DensityOp::Div(l, r),
                    "minecraft:min" => DensityOp::Min(l, r),
                    _ => DensityOp::Max(l, r),
                };
                Ok(self.push_op(op, dep_y))
            }
            "minecraft:abs"
            | "minecraft:square"
            | "minecraft:cube"
            | "minecraft:half_negative"
            | "minecraft:quarter_negative"
            | "minecraft:squeeze"
            | "minecraft:negate"
            | "minecraft:blend_density" => {
                let inp_val = obj
                    .get("input")
                    .or_else(|| obj.get("argument"))
                    .ok_or_else(|| format!("missing input in {ty_norm}"))?;
                let inp = self.compile_value(seed, pack, inp_val)?;
                let dep_y = self.depends_on_y[inp.0 as usize];
                let op = match ty_norm.as_str() {
                    "minecraft:abs" => DensityOp::Abs(inp),
                    "minecraft:square" => DensityOp::Square(inp),
                    "minecraft:cube" => DensityOp::Cube(inp),
                    "minecraft:half_negative" => DensityOp::HalfNegative(inp),
                    "minecraft:quarter_negative" => DensityOp::QuarterNegative(inp),
                    "minecraft:squeeze" => DensityOp::Squeeze(inp),
                    "minecraft:negate" => DensityOp::Negate(inp),
                    _ => DensityOp::BlendDensity(inp),
                };
                Ok(self.push_op(op, dep_y))
            }
            "minecraft:clamp" => {
                let inp = self.compile_value(
                    seed,
                    pack,
                    obj.get("input")
                        .ok_or_else(|| "missing input in clamp".to_owned())?,
                )?;
                let min = obj.get("min").and_then(Value::as_f64).unwrap_or(f64::MIN);
                let max = obj.get("max").and_then(Value::as_f64).unwrap_or(f64::MAX);
                let dep_y = self.depends_on_y[inp.0 as usize];
                Ok(self.push_op(
                    DensityOp::Clamp {
                        input: inp,
                        min,
                        max,
                    },
                    dep_y,
                ))
            }
            "minecraft:lerp" => {
                let alpha = self.compile_value(
                    seed,
                    pack,
                    obj.get("alpha")
                        .ok_or_else(|| "missing alpha in lerp".to_owned())?,
                )?;
                let first = self.compile_value(
                    seed,
                    pack,
                    obj.get("first")
                        .ok_or_else(|| "missing first in lerp".to_owned())?,
                )?;
                let second = self.compile_value(
                    seed,
                    pack,
                    obj.get("second")
                        .ok_or_else(|| "missing second in lerp".to_owned())?,
                )?;
                let dep_y = self.depends_on_y[alpha.0 as usize]
                    || self.depends_on_y[first.0 as usize]
                    || self.depends_on_y[second.0 as usize];
                Ok(self.push_op(
                    DensityOp::Lerp {
                        alpha,
                        first,
                        second,
                    },
                    dep_y,
                ))
            }
            "minecraft:gradient" => {
                let axis = parse_axis(obj.get("axis").and_then(Value::as_str).unwrap_or("y"));
                let from_coord = obj
                    .get("from_coordinate")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let to_coord = obj
                    .get("to_coordinate")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0);
                let from_val = obj.get("from_value").and_then(Value::as_f64).unwrap_or(0.0);
                let to_val = obj.get("to_value").and_then(Value::as_f64).unwrap_or(1.0);
                Ok(self.push_op(
                    DensityOp::Gradient {
                        axis,
                        from_coord,
                        to_coord,
                        from_val,
                        to_val,
                    },
                    axis == Axis::Y,
                ))
            }
            "minecraft:range_choice" => {
                let input = self.compile_value(
                    seed,
                    pack,
                    obj.get("input")
                        .ok_or_else(|| "missing input in range_choice".to_owned())?,
                )?;
                let min_inc = obj
                    .get("min_inclusive")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let max_exc = obj
                    .get("max_exclusive")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let in_range = self.compile_value(
                    seed,
                    pack,
                    obj.get("when_in_range")
                        .ok_or_else(|| "missing when_in_range".to_owned())?,
                )?;
                let out_range = self.compile_value(
                    seed,
                    pack,
                    obj.get("when_out_of_range")
                        .ok_or_else(|| "missing when_out_of_range".to_owned())?,
                )?;
                let dep_y = self.depends_on_y[input.0 as usize]
                    || self.depends_on_y[in_range.0 as usize]
                    || self.depends_on_y[out_range.0 as usize];
                Ok(self.push_op(
                    DensityOp::RangeChoice {
                        input,
                        min_inc,
                        max_exc,
                        in_range,
                        out_range,
                    },
                    dep_y,
                ))
            }
            "minecraft:interval_select" => {
                let input = self.compile_value(
                    seed,
                    pack,
                    obj.get("input")
                        .ok_or_else(|| "missing input in interval_select".to_owned())?,
                )?;
                let thresholds: Vec<f64> = obj
                    .get("thresholds")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_f64).collect())
                    .unwrap_or_default();
                let mut functions = Vec::new();
                let mut dep_y = self.depends_on_y[input.0 as usize];
                if let Some(arr) = obj.get("functions").and_then(Value::as_array) {
                    for f in arr {
                        let fid = self.compile_value(seed, pack, f)?;
                        dep_y |= self.depends_on_y[fid.0 as usize];
                        functions.push(fid);
                    }
                }
                Ok(self.push_op(
                    DensityOp::IntervalSelect {
                        input,
                        thresholds,
                        functions,
                    },
                    dep_y,
                ))
            }
            "minecraft:spline" => {
                let spline_val = obj
                    .get("spline")
                    .ok_or_else(|| "missing spline object".to_owned())?;
                let (spline_idx, dep_y) = self.compile_spline(seed, pack, spline_val)?;
                Ok(self.push_op(DensityOp::Spline(spline_idx), dep_y))
            }
            "minecraft:distance_to_point" => {
                let metric = match obj
                    .get("metric")
                    .and_then(Value::as_str)
                    .unwrap_or("euclidean")
                {
                    "manhattan" => DistanceMetric::Manhattan,
                    "chebyshev" => DistanceMetric::Chebyshev,
                    "squared_euclidean" => DistanceMetric::SquaredEuclidean,
                    _ => DistanceMetric::Euclidean,
                };
                let pt_arr = obj.get("point").and_then(Value::as_array);
                let point = [
                    pt_arr
                        .and_then(|a| a.first())
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                    pt_arr
                        .and_then(|a| a.get(1))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                    pt_arr
                        .and_then(|a| a.get(2))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                ];
                Ok(self.push_op(DensityOp::DistanceToPoint { metric, point }, true))
            }
            "minecraft:end_outer_islands" => Ok(self.push_op(DensityOp::EndOuterIslands, false)),
            "minecraft:noise" => {
                let noise_name = obj
                    .get("noise")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing noise name".to_owned())?;
                let noise_idx = self.get_or_build_noise(seed, pack, noise_name);
                let xz_scale = obj.get("xz_scale").and_then(Value::as_f64).unwrap_or(1.0);
                let y_scale = obj.get("y_scale").and_then(Value::as_f64).unwrap_or(1.0);
                let shift_x = match obj.get("shift_x") {
                    Some(v) => Some(self.compile_value(seed, pack, v)?),
                    None => None,
                };
                let shift_z = match obj.get("shift_z") {
                    Some(v) => Some(self.compile_value(seed, pack, v)?),
                    None => None,
                };
                let dep_y = y_scale != 0.0
                    || shift_x.is_some_and(|n| self.depends_on_y[n.0 as usize])
                    || shift_z.is_some_and(|n| self.depends_on_y[n.0 as usize]);
                Ok(self.push_op(
                    DensityOp::Noise {
                        noise_idx,
                        xz_scale,
                        y_scale,
                        shift_x,
                        shift_z,
                    },
                    dep_y,
                ))
            }
            "minecraft:old_blended_noise" => {
                let xz_scale = obj.get("xz_scale").and_then(Value::as_f64).unwrap_or(0.25);
                let y_scale = obj.get("y_scale").and_then(Value::as_f64).unwrap_or(0.125);
                let xz_factor = obj.get("xz_factor").and_then(Value::as_f64).unwrap_or(80.0);
                let y_factor = obj.get("y_factor").and_then(Value::as_f64).unwrap_or(160.0);
                let smear = obj
                    .get("smear_scale_multiplier")
                    .and_then(Value::as_f64)
                    .unwrap_or(8.0);
                let idx = self.blended_noises.len() as u16;
                let rng = if self.use_legacy_random {
                    VanillaRandom::Legacy(LegacyRandomSource::new(seed))
                } else {
                    VanillaPositionalRandom::from_world_seed(seed, false)
                        .from_hash_of("minecraft:terrain")
                };
                self.blended_noises.push(BlendedNoise::from_vanilla_random(
                    rng, xz_scale, y_scale, xz_factor, y_factor, smear,
                ));
                Ok(self.push_op(DensityOp::OldBlendedNoise(idx), true))
            }
            "minecraft:shift_a" => {
                let noise_name = obj
                    .get("noise")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing noise in shift_a".to_owned())?;
                let idx = self.get_or_build_noise(seed, pack, noise_name);
                Ok(self.push_op(DensityOp::ShiftA(idx), false))
            }
            "minecraft:shift_b" => {
                let noise_name = obj
                    .get("noise")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing noise in shift_b".to_owned())?;
                let idx = self.get_or_build_noise(seed, pack, noise_name);
                Ok(self.push_op(DensityOp::ShiftB(idx), false))
            }
            "minecraft:interpolated" => {
                let inp = self.compile_value(
                    seed,
                    pack,
                    obj.get("input")
                        .ok_or_else(|| "missing input in interpolated".to_owned())?,
                )?;
                let cell_xz = obj
                    .get("cell_size_xz")
                    .and_then(Value::as_u64)
                    .unwrap_or(4)
                    .clamp(1, 16) as u8;
                let cell_y = obj
                    .get("cell_size_y")
                    .and_then(Value::as_u64)
                    .unwrap_or(8)
                    .clamp(1, 16) as u8;
                let slot = self.interpolated_specs.len() as u16;
                self.interpolated_specs.push((inp, cell_xz, cell_y));
                let dep_y = self.depends_on_y[inp.0 as usize];
                Ok(self.push_op(
                    DensityOp::Interpolated {
                        slot,
                        input: inp,
                        cell_xz,
                        cell_y,
                    },
                    dep_y,
                ))
            }
            "minecraft:cache" => {
                let inp = self.compile_value(
                    seed,
                    pack,
                    obj.get("input")
                        .ok_or_else(|| "missing input in cache".to_owned())?,
                )?;
                let dep_y = self.depends_on_y[inp.0 as usize];
                if !dep_y {
                    let slot = self.cache2d_count as u16;
                    self.cache2d_count += 1;
                    Ok(self.push_op(DensityOp::Cache2d { slot, input: inp }, false))
                } else {
                    let slot = self.cache3d_count as u16;
                    self.cache3d_count += 1;
                    Ok(self.push_op(DensityOp::Cache3d { slot, input: inp }, true))
                }
            }
            "minecraft:slice" => {
                let axis = parse_axis(obj.get("axis").and_then(Value::as_str).unwrap_or("y"));
                let coord = obj.get("coordinate").and_then(Value::as_i64).unwrap_or(0) as i32;
                let inp = self.compile_value(
                    seed,
                    pack,
                    obj.get("input")
                        .ok_or_else(|| "missing input in slice".to_owned())?,
                )?;
                let dep_y = if axis == Axis::Y {
                    false
                } else {
                    self.depends_on_y[inp.0 as usize]
                };
                Ok(self.push_op(
                    DensityOp::Slice {
                        axis,
                        coord,
                        input: inp,
                    },
                    dep_y,
                ))
            }
            "minecraft:find_top_surface" => {
                let density = self.compile_value(
                    seed,
                    pack,
                    obj.get("density")
                        .ok_or_else(|| "missing density in find_top_surface".to_owned())?,
                )?;
                let lower_bound = self.compile_value(
                    seed,
                    pack,
                    obj.get("lower_bound")
                        .ok_or_else(|| "missing lower_bound in find_top_surface".to_owned())?,
                )?;
                let upper_bound = self.compile_value(
                    seed,
                    pack,
                    obj.get("upper_bound")
                        .ok_or_else(|| "missing upper_bound in find_top_surface".to_owned())?,
                )?;
                let cell_height = obj
                    .get("cell_height")
                    .and_then(Value::as_i64)
                    .unwrap_or(8)
                    .max(1) as i32;
                Ok(self.push_op(
                    DensityOp::FindTopSurface {
                        density,
                        lower_bound,
                        upper_bound,
                        cell_height,
                    },
                    false,
                ))
            }
            "minecraft:beardifier" => Ok(self.push_op(DensityOp::Beardifier, true)),
            "minecraft:blend_alpha" => Ok(self.push_op(DensityOp::BlendAlpha, false)),
            "minecraft:blend_offset" => Ok(self.push_op(DensityOp::BlendOffset, false)),
            other => Err(format!("unsupported density function type: {other}")),
        }
    }

    fn compile_spline(
        &mut self,
        seed: i64,
        pack: &DensityDataPack,
        val: &Value,
    ) -> Result<(u16, bool), String> {
        let obj = val
            .as_object()
            .ok_or_else(|| format!("expected spline object, got {val}"))?;
        let coordinate = self.compile_value(
            seed,
            pack,
            obj.get("coordinate")
                .ok_or_else(|| "missing spline coordinate".to_owned())?,
        )?;
        let mut dep_y = self.depends_on_y[coordinate.0 as usize];
        let mut points = Vec::new();
        if let Some(arr) = obj.get("points").and_then(Value::as_array) {
            for pt in arr {
                let location = pt.get("location").and_then(Value::as_f64).unwrap_or(0.0);
                let derivative = pt.get("derivative").and_then(Value::as_f64).unwrap_or(0.0);
                let val_field = pt
                    .get("value")
                    .ok_or_else(|| "missing spline point value".to_owned())?;
                let value = if let Some(num) = val_field.as_f64() {
                    SplineValue::Constant(num)
                } else {
                    let (nested_idx, nested_dep_y) = self.compile_spline(seed, pack, val_field)?;
                    dep_y |= nested_dep_y;
                    SplineValue::Nested(nested_idx)
                };
                points.push(SplinePoint {
                    location,
                    value,
                    derivative,
                });
            }
        }
        let idx = self.splines.len() as u16;
        self.splines.push(CubicSpline { coordinate, points });
        Ok((idx, dep_y))
    }

    /// Evaluates `node` directly at world coordinate `(x, y, z)` without chunk caching.
    pub fn eval_direct(&self, node: NodeId, x: i32, y: i32, z: i32) -> f64 {
        let mut ctx = ChunkDensityContext::empty(self, x & !15, y, 16, z & !15);
        ctx.eval(node, x, y, z)
    }

    /// Returns whether `node` depends on the Y coordinate.
    #[inline]
    pub fn depends_on_y(&self, node: NodeId) -> bool {
        self.depends_on_y[node.0 as usize]
    }

    /// Recognizes `Add(Gradient(Y, ..), rhs_2d)` (e.g. `minecraft:overworld/depth`) so callers
    /// can evaluate `rhs_2d` once per column and add the linear Y gradient analytically.
    pub fn match_y_gradient_plus_2d(&self, node: NodeId) -> Option<FastYGradientPlus2d> {
        let DensityOp::Add(l, r) = *self.ops.get(node.0 as usize)? else {
            return None;
        };
        let (grad_id, rhs_2d) = if !self.depends_on_y(r) {
            (l, r)
        } else if !self.depends_on_y(l) {
            (r, l)
        } else {
            return None;
        };
        let DensityOp::Gradient {
            axis: Axis::Y,
            from_coord,
            to_coord,
            from_val,
            to_val,
        } = *self.ops.get(grad_id.0 as usize)?
        else {
            return None;
        };
        let factor = (to_val as f32 - from_val as f32) / (to_coord - from_coord) as f32;
        Some(FastYGradientPlus2d {
            from_coord,
            min_coord: from_coord.min(to_coord),
            max_coord: from_coord.max(to_coord),
            from_val: from_val as f32,
            factor,
            rhs_2d,
        })
    }

    /// If `node` is a top-level `RangeChoice(Y, [min_inc, max_exc), _, Constant(<= 0))`,
    /// returns `Some((min_inc_i32, max_exc_i32))` so callers can fast-reject out-of-range Y.
    pub fn extract_y_positive_range(&self, node: NodeId) -> Option<(i32, i32)> {
        let DensityOp::RangeChoice {
            input,
            min_inc,
            max_exc,
            out_range,
            ..
        } = self.ops.get(node.0 as usize)?
        else {
            return None;
        };
        let DensityOp::Constant(out_v) = self.ops.get(out_range.0 as usize)? else {
            return None;
        };
        if *out_v > 0.0 {
            return None;
        }
        let DensityOp::Gradient {
            axis: Axis::Y,
            from_coord,
            to_coord,
            from_val,
            to_val,
        } = self.ops.get(input.0 as usize)?
        else {
            return None;
        };
        if (*from_coord - *from_val).abs() < 1e-9
            && (*to_coord - *to_val).abs() < 1e-9
            && *from_coord <= -128.0
            && *to_coord >= 512.0
        {
            Some((min_inc.ceil() as i32, max_exc.ceil() as i32))
        } else {
            None
        }
    }

    /// If `node` is a vanilla ore-vein density (`RangeChoice(Y, RangeChoice(mask, ..))` where
    /// `mask` short-circuits to `<= 0` whenever a 4×8×4 `Interpolated` toggle is in
    /// `[min_inc, max_exc)`), returns `(toggle_slot, toggle_input, min_inc, max_exc)`.
    pub fn extract_ore_vein_toggle_interp(
        &self,
        node: NodeId,
    ) -> Option<(usize, NodeId, f32, f32)> {
        let unwrap_cache = |mut id: NodeId| -> NodeId {
            while let Some(DensityOp::Cache3d { input, .. } | DensityOp::Cache2d { input, .. }) =
                self.ops.get(id.0 as usize)
            {
                id = *input;
            }
            id
        };
        let DensityOp::RangeChoice {
            in_range: y_in,
            out_range: y_out,
            ..
        } = self.ops.get(node.0 as usize)?
        else {
            return None;
        };
        if !matches!(self.ops.get(y_out.0 as usize), Some(DensityOp::Constant(v)) if *v <= 0.0) {
            return None;
        }
        let DensityOp::RangeChoice {
            input: mask_node,
            min_inc: mask_min,
            out_range: mask_out,
            ..
        } = self.ops.get(unwrap_cache(*y_in).0 as usize)?
        else {
            return None;
        };
        if *mask_min < 0.0
            || !matches!(self.ops.get(mask_out.0 as usize), Some(DensityOp::Constant(v)) if *v <= 0.0)
        {
            return None;
        }
        let DensityOp::RangeChoice {
            input: toggle_node,
            min_inc,
            max_exc,
            in_range: toggle_in,
            ..
        } = self.ops.get(unwrap_cache(*mask_node).0 as usize)?
        else {
            return None;
        };
        if !matches!(self.ops.get(toggle_in.0 as usize), Some(DensityOp::Constant(v)) if *v < *mask_min)
        {
            return None;
        }
        match self.ops.get(unwrap_cache(*toggle_node).0 as usize)? {
            DensityOp::Interpolated {
                slot,
                input,
                cell_xz: 4,
                cell_y: 8,
            } => Some((*slot as usize, *input, *min_inc as f32, *max_exc as f32)),
            _ => None,
        }
    }

    /// Recognizes `Squeeze(Interpolated(cxz, cy))` or `Add(Squeeze(Interpolated(cxz, cy)), Beardifier)`
    /// (the exact `final_density` shape of vanilla Nether `4×8×4` and The End `8×4×8`).
    pub fn match_fast_squeezed_interp_final_density(
        &self,
        node: NodeId,
    ) -> Option<FastSqueezedInterpFinalDensity> {
        let (sq_node, has_beardifier) = match self.ops.get(node.0 as usize)? {
            DensityOp::Add(l, r)
                if matches!(self.ops.get(r.0 as usize), Some(DensityOp::Beardifier)) =>
            {
                (*l, true)
            }
            DensityOp::Add(l, r)
                if matches!(self.ops.get(l.0 as usize), Some(DensityOp::Beardifier)) =>
            {
                (*r, true)
            }
            DensityOp::Squeeze(_) => (node, false),
            _ => return None,
        };
        let DensityOp::Squeeze(interp_node) = *self.ops.get(sq_node.0 as usize)? else {
            return None;
        };
        let DensityOp::Interpolated {
            slot,
            input,
            cell_xz,
            cell_y,
        } = *self.ops.get(interp_node.0 as usize)?
        else {
            return None;
        };
        if (16 % usize::from(cell_xz)) != 0 || !(1..=16).contains(&cell_y) {
            return None;
        }
        Some(FastSqueezedInterpFinalDensity {
            slot: slot as usize,
            input,
            cell_xz,
            cell_y,
            has_beardifier,
        })
    }

    /// Recognizes vanilla 26.3 Overworld's `final_density` AST shape:
    /// `Add(Min(Squeeze(Interp4x8x4), RangeChoice(Interp4x8x4, Const, Add(Interp4x8x4, Mul(Max(Abs(Interp4x8x4), Abs(Interp4x8x4)), Const)))), Beardifier)`
    /// so `fill_vanilla_terrain` can evaluate 4×8×4 cells without per-voxel AST dispatch.
    pub fn match_fast_overworld_final_density(
        &self,
        node: NodeId,
    ) -> Option<FastOverworldFinalDensity> {
        let interp4x8 = |id: NodeId| -> Option<(usize, NodeId)> {
            match self.ops.get(id.0 as usize)? {
                DensityOp::Interpolated {
                    slot,
                    input,
                    cell_xz: 4,
                    cell_y: 8,
                } => Some((*slot as usize, *input)),
                _ => None,
            }
        };
        let DensityOp::Add(min_node, beard_node) = self.ops.get(node.0 as usize)? else {
            return None;
        };
        if !matches!(self.ops.get(beard_node.0 as usize)?, DensityOp::Beardifier) {
            return None;
        }
        let DensityOp::Min(sq_node, noodle_node) = self.ops.get(min_node.0 as usize)? else {
            return None;
        };
        let DensityOp::Squeeze(main_interp) = self.ops.get(sq_node.0 as usize)? else {
            return None;
        };
        let (main_slot, main_input) = interp4x8(*main_interp)?;
        let DensityOp::RangeChoice {
            input: toggle_interp,
            min_inc,
            max_exc,
            in_range,
            out_range,
        } = self.ops.get(noodle_node.0 as usize)?
        else {
            return None;
        };
        let (noodle_toggle_slot, noodle_toggle_input) = interp4x8(*toggle_interp)?;
        let DensityOp::Constant(in_range_val) = self.ops.get(in_range.0 as usize)? else {
            return None;
        };
        let DensityOp::Add(thick_interp, mul_node) = self.ops.get(out_range.0 as usize)? else {
            return None;
        };
        let (noodle_thick_slot, noodle_thick_input) = interp4x8(*thick_interp)?;
        let DensityOp::Mul(max_node, mul_const_node) = self.ops.get(mul_node.0 as usize)? else {
            return None;
        };
        let DensityOp::Constant(noodle_mul) = self.ops.get(mul_const_node.0 as usize)? else {
            return None;
        };
        let DensityOp::Max(abs_a, abs_b) = self.ops.get(max_node.0 as usize)? else {
            return None;
        };
        let DensityOp::Abs(a_interp) = self.ops.get(abs_a.0 as usize)? else {
            return None;
        };
        let DensityOp::Abs(b_interp) = self.ops.get(abs_b.0 as usize)? else {
            return None;
        };
        let (noodle_a_slot, noodle_a_input) = interp4x8(*a_interp)?;
        let (noodle_b_slot, noodle_b_input) = interp4x8(*b_interp)?;
        Some(FastOverworldFinalDensity {
            main_slot,
            main_input,
            noodle_toggle_slot,
            noodle_toggle_input,
            noodle_min_inc: *min_inc,
            noodle_max_exc: *max_exc,
            noodle_in_range: *in_range_val as f32,
            noodle_thick_slot,
            noodle_thick_input,
            noodle_a_slot,
            noodle_a_input,
            noodle_b_slot,
            noodle_b_input,
            noodle_mul: *noodle_mul,
        })
    }
}

/// Compiled handle for `Add(Gradient(Y), rhs_2d)` (e.g. Overworld `depth`).
#[derive(Debug, Clone, Copy)]
pub struct FastYGradientPlus2d {
    pub from_coord: f64,
    pub min_coord: f64,
    pub max_coord: f64,
    pub from_val: f32,
    pub factor: f32,
    pub rhs_2d: NodeId,
}

impl FastYGradientPlus2d {
    /// Exact IEEE-754 float equivalent of `ChunkDensityContext::eval` for `Add(Gradient(Y), rhs_2d)`
    /// given `rhs_val = ctx.eval(self.rhs_2d, x, 0, z)`.
    #[inline]
    pub fn eval_at_y(self, y: i32, rhs_val: f64) -> f32 {
        let relative = f64::from(y).clamp(self.min_coord, self.max_coord) - self.from_coord;
        let grad = f64::from(self.from_val + relative as f32 * self.factor);
        (grad + rhs_val) as f32
    }
}

/// Compiled handle for `Squeeze(Interpolated)` / `Add(Squeeze(Interpolated), Beardifier)`
/// cell-stepped `final_density` (vanilla Nether `4×8×4` and The End `8×4×8`).
#[derive(Debug, Clone, Copy)]
pub struct FastSqueezedInterpFinalDensity {
    pub slot: usize,
    pub input: NodeId,
    pub cell_xz: u8,
    pub cell_y: u8,
    pub has_beardifier: bool,
}

/// Compiled handle for vanilla Overworld's 4×8×4 cell-stepped `final_density` fast path.
#[derive(Debug, Clone, Copy)]
pub struct FastOverworldFinalDensity {
    pub main_slot: usize,
    pub main_input: NodeId,
    pub noodle_toggle_slot: usize,
    pub noodle_toggle_input: NodeId,
    pub noodle_min_inc: f64,
    pub noodle_max_exc: f64,
    pub noodle_in_range: f32,
    pub noodle_thick_slot: usize,
    pub noodle_thick_input: NodeId,
    pub noodle_a_slot: usize,
    pub noodle_a_input: NodeId,
    pub noodle_b_slot: usize,
    pub noodle_b_input: NodeId,
    pub noodle_mul: f64,
}

fn parse_axis(s: &str) -> Axis {
    match s {
        "x" => Axis::X,
        "z" => Axis::Z,
        _ => Axis::Y,
    }
}

fn normalize_id(s: &str) -> String {
    if s.contains(':') {
        s.to_owned()
    } else {
        format!("minecraft:{s}")
    }
}

/// Pre-allocated per-chunk evaluation context holding 16×16 `Cache2d` column caches,
/// `Interpolated` 3D corner grids, and optional `BeardifierBox` pieces.
pub struct ChunkDensityContext<'a> {
    arena: &'a DensityArena,
    base_x: i32,
    min_y: i32,
    height: i32,
    base_z: i32,
    /// `cache2d[slot * 256 + lz * 16 + lx]`, `f64::NAN` means not yet computed.
    /// Empty in point-query mode (`new_point`).
    cache2d: Vec<f64>,
    /// Single-column fallback/point-mode 2D cache: `point_cache2d[slot] = (x, z, value)`.
    point_cache2d: Vec<(i32, i32, f64)>,
    /// `cache3d[slot] = (x, y, z, value)`.
    cache3d: Vec<(i32, i32, i32, f64)>,
    /// Lazily populated 3D corner grids for each `Interpolated` slot.
    interp_grids: Vec<Option<InterpGrid>>,
    beardifiers: Vec<BeardifierBox>,
}

struct InterpGrid {
    cell_xz: usize,
    cell_y: usize,
    nx: usize,
    ny: usize,
    nz: usize,
    values: Vec<f32>,
    slice_ready: Vec<bool>,
    slice_min: Vec<f32>,
    slice_max: Vec<f32>,
}

/// Reusable owned scratch buffers for `ChunkDensityContext` so Rayon worker threads avoid
/// per-chunk heap allocations (`cache2d`, `point_cache2d`, `cache3d`, `interp_grids`).
#[derive(Default)]
pub struct DensityScratch {
    cache2d: Vec<f64>,
    point_cache2d: Vec<(i32, i32, f64)>,
    cache3d: Vec<(i32, i32, i32, f64)>,
    interp_grids: Vec<Option<InterpGrid>>,
    beardifiers: Vec<BeardifierBox>,
}

impl<'a> ChunkDensityContext<'a> {
    /// Creates a chunk-scoped evaluation context for chunk origin `(base_x, min_y..min_y+height, base_z)`.
    pub fn new(arena: &'a DensityArena, base_x: i32, min_y: i32, height: i32, base_z: i32) -> Self {
        Self {
            arena,
            base_x,
            min_y,
            height,
            base_z,
            cache2d: vec![f64::NAN; arena.cache2d_count * 256],
            point_cache2d: vec![(i32::MIN, i32::MIN, 0.0); arena.cache2d_count],
            cache3d: vec![(i32::MIN, i32::MIN, i32::MIN, 0.0); arena.cache3d_count],
            interp_grids: (0..arena.interpolated_specs.len()).map(|_| None).collect(),
            beardifiers: Vec::new(),
        }
    }

    /// Creates a chunk-scoped context reusing heap buffers from `scratch` (zero per-chunk allocs).
    pub fn from_scratch(
        arena: &'a DensityArena,
        scratch: &mut DensityScratch,
        base_x: i32,
        min_y: i32,
        height: i32,
        base_z: i32,
    ) -> Self {
        let mut cache2d = std::mem::take(&mut scratch.cache2d);
        let need_c2 = arena.cache2d_count * 256;
        cache2d.resize(need_c2, f64::NAN);
        cache2d.fill(f64::NAN);

        let mut point_cache2d = std::mem::take(&mut scratch.point_cache2d);
        point_cache2d.resize(arena.cache2d_count, (i32::MIN, i32::MIN, 0.0));
        point_cache2d.fill((i32::MIN, i32::MIN, 0.0));

        let mut cache3d = std::mem::take(&mut scratch.cache3d);
        cache3d.resize(arena.cache3d_count, (i32::MIN, i32::MIN, i32::MIN, 0.0));
        cache3d.fill((i32::MIN, i32::MIN, i32::MIN, 0.0));

        let mut interp_grids = std::mem::take(&mut scratch.interp_grids);
        let need_ig = arena.interpolated_specs.len();
        if interp_grids.len() != need_ig {
            interp_grids.clear();
            interp_grids.resize_with(need_ig, || None);
        } else {
            for grid in interp_grids.iter_mut().flatten() {
                grid.slice_ready.fill(false);
            }
        }

        let mut beardifiers = std::mem::take(&mut scratch.beardifiers);
        beardifiers.clear();

        Self {
            arena,
            base_x,
            min_y,
            height,
            base_z,
            cache2d,
            point_cache2d,
            cache3d,
            interp_grids,
            beardifiers,
        }
    }

    /// Returns heap buffers to `scratch` for subsequent chunk reuse on the same thread.
    pub fn into_scratch(self, scratch: &mut DensityScratch) {
        scratch.cache2d = self.cache2d;
        scratch.point_cache2d = self.point_cache2d;
        scratch.cache3d = self.cache3d;
        scratch.interp_grids = self.interp_grids;
        scratch.beardifiers = self.beardifiers;
    }

    /// Creates a lightweight point-query context without the 16×16 `cache2d` grid.
    /// Ideal for scattered column queries (`stronghold_positions`, spawn search) where
    /// each `(x, z)` is sampled once across multiple climate/density nodes without rebasing.
    pub fn new_point(arena: &'a DensityArena, min_y: i32, height: i32) -> Self {
        Self {
            arena,
            base_x: 0,
            min_y,
            height,
            base_z: 0,
            cache2d: Vec::new(),
            point_cache2d: vec![(i32::MIN, i32::MIN, 0.0); arena.cache2d_count],
            cache3d: vec![(i32::MIN, i32::MIN, i32::MIN, 0.0); arena.cache3d_count],
            interp_grids: (0..arena.interpolated_specs.len()).map(|_| None).collect(),
            beardifiers: Vec::new(),
        }
    }

    fn empty(arena: &'a DensityArena, base_x: i32, min_y: i32, height: i32, base_z: i32) -> Self {
        Self::new(arena, base_x, min_y, height, base_z)
    }

    /// Attaches structure `BeardifierBox` pieces that modulate `minecraft:beardifier` density.
    pub fn set_beardifiers(&mut self, boxes: Vec<BeardifierBox>) {
        self.beardifiers = boxes;
    }

    #[inline]
    pub fn has_beardifiers(&self) -> bool {
        !self.beardifiers.is_empty()
    }

    #[inline]
    pub fn beardifier_at(&self, x: i32, y: i32, z: i32) -> f32 {
        self.beardifiers
            .iter()
            .map(|b| b.contribution(x, y, z) as f32)
            .sum::<f32>()
    }

    /// Rebases this context to another chunk origin so a single context can be reused across
    /// unrelated point samples (invalidates chunk-origin-scoped caches without reallocating).
    pub fn rebase(&mut self, base_x: i32, base_z: i32) {
        if self.base_x == base_x && self.base_z == base_z {
            return;
        }
        self.base_x = base_x;
        self.base_z = base_z;
        self.cache2d.fill(f64::NAN);
        for grid in self.interp_grids.iter_mut().flatten() {
            grid.slice_ready.fill(false);
        }
    }

    /// Evaluates `node` at world coordinate `(x, y, z)` using chunk caches and 4×8×4 interpolation.
    pub fn eval(&mut self, node: NodeId, x: i32, y: i32, z: i32) -> f64 {
        // DensitySampler buffers store floats, including the output of each
        // intermediate node. Noise coordinates themselves retain double precision.
        let value = match &self.arena.ops[node.0 as usize] {
            DensityOp::Constant(v) => *v,
            DensityOp::Add(l, r) => self.eval(*l, x, y, z) + self.eval(*r, x, y, z),
            DensityOp::Sub(l, r) => self.eval(*l, x, y, z) - self.eval(*r, x, y, z),
            DensityOp::Mul(l, r) => {
                let lv = self.eval(*l, x, y, z);
                if lv == 0.0 {
                    0.0
                } else {
                    lv * self.eval(*r, x, y, z)
                }
            }
            DensityOp::Div(l, r) => {
                let rv = self.eval(*r, x, y, z);
                if rv.abs() < 1e-12 {
                    0.0
                } else {
                    self.eval(*l, x, y, z) / rv
                }
            }
            DensityOp::Min(l, r) => self.eval(*l, x, y, z).min(self.eval(*r, x, y, z)),
            DensityOp::Max(l, r) => self.eval(*l, x, y, z).max(self.eval(*r, x, y, z)),
            DensityOp::Abs(i) => self.eval(*i, x, y, z).abs(),
            DensityOp::Square(i) => {
                let v = self.eval(*i, x, y, z);
                v * v
            }
            DensityOp::Cube(i) => {
                let v = self.eval(*i, x, y, z);
                v * v * v
            }
            DensityOp::HalfNegative(i) => {
                let v = self.eval(*i, x, y, z);
                if v > 0.0 { v } else { v * 0.5 }
            }
            DensityOp::QuarterNegative(i) => {
                let v = self.eval(*i, x, y, z);
                if v > 0.0 { v } else { v * 0.25 }
            }
            DensityOp::Squeeze(i) => {
                let v = self.eval(*i, x, y, z).clamp(-1.0, 1.0) as f32;
                f64::from(v / 2.0 - v * v * v / 24.0)
            }
            DensityOp::Negate(i) => -self.eval(*i, x, y, z),
            DensityOp::Clamp { input, min, max } => self.eval(*input, x, y, z).clamp(*min, *max),
            DensityOp::Lerp {
                alpha,
                first,
                second,
            } => {
                let a = self.eval(*alpha, x, y, z);
                if a <= 0.0 {
                    self.eval(*first, x, y, z)
                } else if a >= 1.0 {
                    self.eval(*second, x, y, z)
                } else {
                    let f = self.eval(*first, x, y, z);
                    let s = self.eval(*second, x, y, z);
                    f64::from(f as f32 + a as f32 * (s as f32 - f as f32))
                }
            }
            DensityOp::Gradient {
                axis,
                from_coord,
                to_coord,
                from_val,
                to_val,
            } => {
                let c = match axis {
                    Axis::X => f64::from(x),
                    Axis::Y => f64::from(y),
                    Axis::Z => f64::from(z),
                };
                let factor = (*to_val as f32 - *from_val as f32) / (*to_coord - *from_coord) as f32;
                let relative =
                    c.clamp(from_coord.min(*to_coord), from_coord.max(*to_coord)) - from_coord;
                f64::from(*from_val as f32 + relative as f32 * factor)
            }
            DensityOp::RangeChoice {
                input,
                min_inc,
                max_exc,
                in_range,
                out_range,
            } => {
                let v = self.eval(*input, x, y, z);
                if v >= *min_inc && v < *max_exc {
                    self.eval(*in_range, x, y, z)
                } else {
                    self.eval(*out_range, x, y, z)
                }
            }
            DensityOp::IntervalSelect {
                input,
                thresholds,
                functions,
            } => {
                if functions.is_empty() {
                    return 0.0;
                }
                let v = self.eval(*input, x, y, z);
                let mut idx = thresholds.len();
                for (i, &t) in thresholds.iter().enumerate() {
                    if v < t {
                        idx = i;
                        break;
                    }
                }
                let chosen = functions[idx.min(functions.len() - 1)];
                self.eval(chosen, x, y, z)
            }
            DensityOp::Spline(idx) => f64::from(self.eval_spline(*idx, x, y, z)),
            DensityOp::DistanceToPoint { metric, point } => {
                let dx = f64::from(x) - point[0];
                let dy = f64::from(y) - point[1];
                let dz = f64::from(z) - point[2];
                match metric {
                    DistanceMetric::Euclidean => (dx * dx + dy * dy + dz * dz).sqrt(),
                    DistanceMetric::SquaredEuclidean => dx * dx + dy * dy + dz * dz,
                    DistanceMetric::Manhattan => dx.abs() + dy.abs() + dz.abs(),
                    DistanceMetric::Chebyshev => dx.abs().max(dy.abs()).max(dz.abs()),
                }
            }
            DensityOp::EndOuterIslands => self.arena.end_islands.sample(x, z),
            DensityOp::Noise {
                noise_idx,
                xz_scale,
                y_scale,
                shift_x,
                shift_z,
            } => {
                let sx = shift_x.map_or(0.0, |n| self.eval(n, x, y, z));
                let sz = shift_z.map_or(0.0, |n| self.eval(n, x, y, z));
                self.arena.noises[*noise_idx as usize].sample(
                    f64::from(x) * *xz_scale + sx,
                    f64::from(y) * *y_scale,
                    f64::from(z) * *xz_scale + sz,
                )
            }
            DensityOp::OldBlendedNoise(idx) => self.arena.blended_noises[*idx as usize].sample(
                f64::from(x),
                f64::from(y),
                f64::from(z),
            ),
            DensityOp::ShiftA(idx) => {
                self.arena.noises[*idx as usize].sample(
                    f64::from(x) * 0.25,
                    0.0,
                    f64::from(z) * 0.25,
                ) * 4.0
            }
            DensityOp::ShiftB(idx) => {
                self.arena.noises[*idx as usize].sample(
                    f64::from(z) * 0.25,
                    f64::from(x) * 0.25,
                    0.0,
                ) * 4.0
            }
            DensityOp::Interpolated {
                slot,
                input,
                cell_xz,
                cell_y,
            } => self.eval_interpolated(*slot as usize, *input, *cell_xz, *cell_y, x, y, z),
            DensityOp::Cache2d { slot, input } => {
                if !self.cache2d.is_empty() {
                    let lx = x - self.base_x;
                    let lz = z - self.base_z;
                    if (0..16).contains(&lx) && (0..16).contains(&lz) {
                        let idx = (*slot as usize) * 256 + (lz as usize) * 16 + (lx as usize);
                        let cached = self.cache2d[idx];
                        if !cached.is_nan() {
                            return cached;
                        }
                        let val = self.eval(*input, x, y, z);
                        self.cache2d[idx] = val;
                        return val;
                    }
                }
                let (cx, cz, cv) = self.point_cache2d[*slot as usize];
                if cx == x && cz == z {
                    return cv;
                }
                let val = self.eval(*input, x, y, z);
                self.point_cache2d[*slot as usize] = (x, z, val);
                val
            }
            DensityOp::Cache3d { slot, input } => {
                let (cx, cy, cz, cv) = self.cache3d[*slot as usize];
                if cx == x && cy == y && cz == z {
                    return cv;
                }
                let val = self.eval(*input, x, y, z);
                self.cache3d[*slot as usize] = (x, y, z, val);
                val
            }
            DensityOp::Slice { axis, coord, input } => match axis {
                Axis::X => self.eval(*input, *coord, y, z),
                Axis::Y => self.eval(*input, x, *coord, z),
                Axis::Z => self.eval(*input, x, y, *coord),
            },
            DensityOp::FindTopSurface {
                density,
                lower_bound,
                upper_bound,
                cell_height,
            } => {
                let lo = self.eval(*lower_bound, x, 0, z).floor() as i32;
                let hi = self.eval(*upper_bound, x, 0, z).floor() as i32;
                let step = (*cell_height).max(1);
                let mut top = hi.div_euclid(step) * step;
                while top >= lo {
                    if self.eval(*density, x, top, z) > 0.0 {
                        return f64::from(top);
                    }
                    top -= step;
                }
                f64::from(lo)
            }
            DensityOp::Beardifier => self
                .beardifiers
                .iter()
                .map(|b| b.contribution(x, y, z) as f32)
                .sum::<f32>() as f64,
            DensityOp::BlendAlpha => 1.0,
            DensityOp::BlendOffset => 0.0,
            DensityOp::BlendDensity(i) => self.eval(*i, x, y, z),
        };
        f64::from(value as f32)
    }

    fn eval_spline(&mut self, spline_idx: u16, x: i32, y: i32, z: i32) -> f32 {
        let spline = &self.arena.splines[spline_idx as usize];
        if spline.points.is_empty() {
            return 0.0;
        }
        let coord = self.eval(spline.coordinate, x, y, z) as f32;
        let points = &spline.points;
        if coord <= points[0].location as f32 {
            let v0 = self.eval_spline_value(&points[0].value, x, y, z);
            return v0 + points[0].derivative as f32 * (coord - points[0].location as f32);
        }
        let last = points.len() - 1;
        if coord >= points[last].location as f32 {
            let vn = self.eval_spline_value(&points[last].value, x, y, z);
            return vn + points[last].derivative as f32 * (coord - points[last].location as f32);
        }
        // Binary search segment [lo, lo + 1]
        let mut lo = 0usize;
        let mut hi = last;
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if coord < points[mid].location as f32 {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let p0 = &points[lo];
        let p1 = &points[lo + 1];
        let dx = p1.location as f32 - p0.location as f32;
        if dx.abs() < 1e-12 {
            return self.eval_spline_value(&p0.value, x, y, z);
        }
        let t = (coord - p0.location as f32) / dx;
        let v0 = self.eval_spline_value(&p0.value, x, y, z);
        let v1 = self.eval_spline_value(&p1.value, x, y, z);
        let d0 = p0.derivative as f32 * dx - (v1 - v0);
        let d1 = -p1.derivative as f32 * dx + (v1 - v0);
        // Cubic Hermite interpolation matching vanilla `CubicSpline.Multipoint`
        v0 + t * (v1 - v0) + t * (1.0 - t) * (d0 + t * (d1 - d0))
    }

    fn eval_spline_value(&mut self, val: &SplineValue, x: i32, y: i32, z: i32) -> f32 {
        match val {
            SplineValue::Constant(c) => *c as f32,
            SplineValue::Nested(idx) => self.eval_spline(*idx, x, y, z),
        }
    }

    fn ensure_interp_slice(
        &mut self,
        slot: usize,
        input: NodeId,
        cell_xz: u8,
        cell_y: u8,
        iy: usize,
    ) {
        let cxz = usize::from(cell_xz).max(1);
        let cy = usize::from(cell_y).max(1);
        let nx = 16 / cxz + 1;
        let nz = 16 / cxz + 1;
        let ny = (self.height as usize).div_ceil(cy) + 1;

        let needs_init = match &self.interp_grids[slot] {
            Some(g) => g.cell_xz != cxz || g.cell_y != cy || g.ny != ny,
            None => true,
        };
        if needs_init {
            self.interp_grids[slot] = Some(InterpGrid {
                cell_xz: cxz,
                cell_y: cy,
                nx,
                ny,
                nz,
                values: vec![0.0f32; nx * ny * nz],
                slice_ready: vec![false; ny],
                slice_min: vec![f32::INFINITY; ny],
                slice_max: vec![f32::NEG_INFINITY; ny],
            });
        }
        if self.interp_grids[slot].as_ref().unwrap().slice_ready[iy] {
            return;
        }

        let wy = self.min_y + (iy * cy) as i32;
        let mut slice_vals = [0.0f32; 25];
        let mut smin = f32::INFINITY;
        let mut smax = f32::NEG_INFINITY;
        let use_stack = nx * nz <= slice_vals.len();
        if use_stack {
            for gz in 0..nz {
                let wz = self.base_z + (gz * cxz) as i32;
                for gx in 0..nx {
                    let wx = self.base_x + (gx * cxz) as i32;
                    let v = self.eval(input, wx, wy, wz) as f32;
                    slice_vals[gz * nx + gx] = v;
                    if v < smin {
                        smin = v;
                    }
                    if v > smax {
                        smax = v;
                    }
                }
            }
            let grid = self.interp_grids[slot].as_mut().unwrap();
            let base = iy * nz * nx;
            grid.values[base..base + nz * nx].copy_from_slice(&slice_vals[..nz * nx]);
            grid.slice_min[iy] = smin;
            grid.slice_max[iy] = smax;
            grid.slice_ready[iy] = true;
        } else {
            let mut tmp = vec![0.0f32; nz * nx];
            for gz in 0..nz {
                let wz = self.base_z + (gz * cxz) as i32;
                for gx in 0..nx {
                    let wx = self.base_x + (gx * cxz) as i32;
                    let v = self.eval(input, wx, wy, wz) as f32;
                    tmp[gz * nx + gx] = v;
                    if v < smin {
                        smin = v;
                    }
                    if v > smax {
                        smax = v;
                    }
                }
            }
            let grid = self.interp_grids[slot].as_mut().unwrap();
            let base = iy * nz * nx;
            grid.values[base..base + nz * nx].copy_from_slice(&tmp);
            grid.slice_min[iy] = smin;
            grid.slice_max[iy] = smax;
            grid.slice_ready[iy] = true;
        }
    }

    /// Returns `(min, max)` corner bounds across both Y-slices (`gy`, `gy + 1`) containing `y`
    /// for a 4×8×4 `Interpolated` slot (or `None` if `(x, y, z)` is outside the chunk).
    #[inline]
    pub fn interp_y_band_bounds_4x8x4(
        &mut self,
        slot: usize,
        input: NodeId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Option<(f32, f32)> {
        let lx = x - self.base_x;
        let ly = y - self.min_y;
        let lz = z - self.base_z;
        if !(0..16).contains(&lx) || !(0..16).contains(&lz) || !(0..self.height).contains(&ly) {
            return None;
        }
        let ny = (self.height as usize).div_ceil(8) + 1;
        let gy = ((ly as usize) / 8).min(ny - 2);
        self.ensure_interp_slice(slot, input, 4, 8, gy);
        self.ensure_interp_slice(slot, input, 4, 8, gy + 1);
        let grid = self.interp_grids[slot].as_ref().unwrap();
        Some((
            grid.slice_min[gy].min(grid.slice_min[gy + 1]),
            grid.slice_max[gy].max(grid.slice_max[gy + 1]),
        ))
    }

    /// Ensures the two Y-slices (`gy`, `gy + 1`) for an arbitrary `(cell_xz, cell_y)` `Interpolated`
    /// slot are populated and returns the 8 corner values `[c000, c001, c100, c101, c010, c011, c110, c111]`.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn ensure_cell_corners(
        &mut self,
        slot: usize,
        input: NodeId,
        cell_xz: u8,
        cell_y: u8,
        gx: usize,
        gy: usize,
        gz: usize,
    ) -> [f32; 8] {
        self.ensure_interp_slice(slot, input, cell_xz, cell_y, gy);
        self.ensure_interp_slice(slot, input, cell_xz, cell_y, gy + 1);
        let grid = self.interp_grids[slot].as_ref().unwrap();
        let stride_y = grid.nz * grid.nx;
        let b0 = gy * stride_y + gz * grid.nx + gx;
        let b1 = b0 + stride_y;
        let v = &grid.values;
        [
            v[b0],
            v[b0 + grid.nx],
            v[b0 + 1],
            v[b0 + grid.nx + 1],
            v[b1],
            v[b1 + grid.nx],
            v[b1 + 1],
            v[b1 + grid.nx + 1],
        ]
    }

    /// Ensures the two Y-slices (`gy`, `gy + 1`) for a 4×8×4 `Interpolated` slot are populated
    /// and returns the 8 corner values `[c000, c001, c100, c101, c010, c011, c110, c111]`.
    #[inline]
    pub fn ensure_cell_corners_4x8x4(
        &mut self,
        slot: usize,
        input: NodeId,
        gx: usize,
        gy: usize,
        gz: usize,
    ) -> [f32; 8] {
        self.ensure_cell_corners(slot, input, 4, 8, gx, gy, gz)
    }

    /// Trilinearly interpolates a 4×8×4 cell from its 8 corners (`[dz][dx][dy]`), matching
    /// Paper 26.3 `InterpolatedFunction` float rounding bit-for-bit.
    #[inline]
    pub fn interp_cell_4x8x4(c: [f32; 8]) -> [[[f32; 8]; 4]; 4] {
        let [c000, c001, c100, c101, c010, c011, c110, c111] = c;
        let mut out = [[[0.0f32; 8]; 4]; 4];
        for (dz, z_slice) in out.iter_mut().enumerate() {
            let fz = dz as f32 * 0.25;
            let l0 = c000 + fz * (c001 - c000);
            let r0 = c100 + fz * (c101 - c100);
            let l1 = c010 + fz * (c011 - c010);
            let r1 = c110 + fz * (c111 - c110);
            for (dx, col) in z_slice.iter_mut().enumerate() {
                let fx = dx as f32 * 0.25;
                let v0 = l0 + fx * (r0 - l0);
                let v1 = l1 + fx * (r1 - l1);
                let step = (v1 - v0) * 0.125;
                let mut val = v0;
                for slot in col.iter_mut() {
                    *slot = val;
                    val += step;
                }
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_interpolated(
        &mut self,
        slot: usize,
        input: NodeId,
        cell_xz: u8,
        cell_y: u8,
        x: i32,
        y: i32,
        z: i32,
    ) -> f64 {
        let lx = x - self.base_x;
        let ly = y - self.min_y;
        let lz = z - self.base_z;
        if !(0..16).contains(&lx) || !(0..16).contains(&lz) || !(0..self.height).contains(&ly) {
            return self.eval(input, x, y, z);
        }

        let cxz = usize::from(cell_xz).max(1);
        let cy = usize::from(cell_y).max(1);
        let nx = 16 / cxz + 1;
        let ny = (self.height as usize).div_ceil(cy) + 1;
        let ux = lx as usize;
        let uy = ly as usize;
        let uz = lz as usize;
        let gx = (ux / cxz).min(nx - 2);
        let gy = (uy / cy).min(ny - 2);
        let gz = (uz / cxz).min(nx - 2);

        self.ensure_interp_slice(slot, input, cell_xz, cell_y, gy);
        self.ensure_interp_slice(slot, input, cell_xz, cell_y, gy + 1);

        let grid = self.interp_grids[slot].as_ref().unwrap();
        // InterpolatedFunction fills each column by interpolating Z then X,
        // followed by repeated float additions along Y.
        let fx = (ux - gx * grid.cell_xz) as f32 / grid.cell_xz as f32;
        let fz = (uz - gz * grid.cell_xz) as f32 / grid.cell_xz as f32;
        let at = |ix: usize, iy: usize, iz: usize| grid.values[(iy * grid.nz + iz) * grid.nx + ix];
        let plane = |iy| {
            let line = |ix| {
                let a = at(ix, iy, gz);
                a + fz * (at(ix, iy, gz + 1) - a)
            };
            let left = line(gx);
            left + fx * (line(gx + 1) - left)
        };
        let mut value = plane(gy);
        let step = (plane(gy + 1) - value) / grid.cell_y as f32;
        for _ in 0..(uy - gy * grid.cell_y) {
            value += step;
        }
        f64::from(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paper_cave_surfaces_preserve_near_zero_density() {
        let pack = DensityDataPack::load_from_datapack(Path::new("assets/vanilla/26.3/data"));
        let arena = DensityArena::compile(42, &pack).unwrap();
        let node = arena
            .get_named("minecraft:overworld/final_density")
            .unwrap();
        // Paper 26.3 sampleVolume. Rounding the noise offsets to f32 flips
        // these signs and changes subsequent vegetation placement attempts.
        for (x, y, z, expected) in [
            (67, 4, -51, -1.0794029e-6_f32),
            (83, 4, -49, -2.7664937e-6),
            (-80, -28, 77, 4.2724423e-8),
        ] {
            let mut ctx = ChunkDensityContext::new(&arena, x & !15, -64, 384, z & !15);
            assert_eq!(ctx.eval(node, x, y, z) as f32, expected);
        }
    }

    #[test]
    fn compiles_all_vanilla_26_3_density_functions_and_evaluates_overworld() {
        let data_dir = Path::new("assets/vanilla/26.3/data");
        if !data_dir.exists() {
            return;
        }
        let pack = DensityDataPack::load_from_datapack(data_dir);
        assert!(
            pack.functions.len() >= 50,
            "expected >= 50 vanilla density functions, got {}",
            pack.functions.len()
        );
        assert!(pack.noises.len() >= 25);

        let arena = DensityArena::compile(12345, &pack).expect("compile all vanilla density funcs");
        let final_density = arena
            .get_named("minecraft:overworld/final_density")
            .expect("overworld/final_density");

        let mut ctx = ChunkDensityContext::new(&arena, 0, -64, 384, 0);
        // High sky (y = 260) must be negative (air)
        assert!(
            ctx.eval(final_density, 8, 260, 8) < 0.0,
            "sky should have negative density"
        );
        // Deep underground (y = -58) should be solid rock (positive density)
        assert!(
            ctx.eval(final_density, 8, -58, 8) > 0.0,
            "deep underground should be solid"
        );

        // Verify all 16x384x16 evaluations complete cleanly and contain both air and solid
        let mut solid = 0usize;
        let mut air = 0usize;
        for y in -64..320 {
            for z in 0..16 {
                for x in 0..16 {
                    if ctx.eval(final_density, x, y, z) > 0.0 {
                        solid += 1;
                    } else {
                        air += 1;
                    }
                }
            }
        }
        assert!(
            solid > 10_000,
            "expected substantial solid terrain, got {solid}"
        );
        assert!(air > 30_000, "expected substantial sky/cave air, got {air}");
    }
}
