#![allow(clippy::too_many_arguments)]
//! Exact Paper 26.3 cave & canyon carvers (`net.minecraft.world.level.levelgen.carver`):
//! `CaveWorldCarver` (`cave`, `cave_extra_underground`, `nether_cave`) and
//! `CanyonWorldCarver` (`canyon`), plus `CarvingMask` application.

use std::sync::OnceLock;

use crate::core::{ChunkPos, GameRegistries};

use super::aquifer::NoiseBasedAquifer;
use super::chunk::Chunk;
use super::density::ChunkDensityContext;
use super::noise::{LegacyRandomSource, WorldgenRandom};

const PI_F32: f32 = std::f32::consts::PI;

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

#[inline]
fn mth_cos(v: f32) -> f32 {
    sin_table()[((v * 10430.378_f32 + 16384.0_f32) as i32 as usize) & 65535]
}

/// Exact `CarvingMask` bitset for `(x: 0..16, z: 0..16, y: min_y..=max_y)`, stored in
/// column-major `u64` words (`col = lz * 16 + lx`) so vertical application scans skip empty
/// 64-block vertical bands and uncarved columns without per-voxel polling.
pub struct CarvingMask {
    min_y: i32,
    max_y: i32,
    words_per_col: usize,
    inline_words: [u64; 256 * 6],
    overflow_words: Vec<u64>,
    col_nonempty: [bool; 256],
    any_set: bool,
}

impl CarvingMask {
    pub fn new(min_y: i32, max_y: i32) -> Self {
        let height = (max_y - min_y + 1).max(0) as usize;
        let words_per_col = height.div_ceil(64);
        let overflow_words = if words_per_col > 6 {
            vec![0u64; 256 * words_per_col]
        } else {
            Vec::new()
        };
        Self {
            min_y,
            max_y,
            words_per_col,
            inline_words: [0u64; 256 * 6],
            overflow_words,
            col_nonempty: [false; 256],
            any_set: false,
        }
    }

    #[inline]
    pub fn min_y(&self) -> i32 {
        self.min_y
    }

    #[inline]
    pub fn max_y(&self) -> i32 {
        self.max_y
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        !self.any_set
    }

    #[inline]
    fn words(&self) -> &[u64] {
        if self.words_per_col <= 6 {
            &self.inline_words[..256 * self.words_per_col]
        } else {
            &self.overflow_words
        }
    }

    #[inline]
    fn words_mut(&mut self) -> &mut [u64] {
        if self.words_per_col <= 6 {
            &mut self.inline_words[..256 * self.words_per_col]
        } else {
            &mut self.overflow_words
        }
    }

    #[inline]
    pub fn carve(&mut self, lx: usize, y: i32, lz: usize) {
        if y < self.min_y || y > self.max_y || lx >= 16 || lz >= 16 {
            return;
        }
        let col = lz * 16 + lx;
        let rel_y = (y - self.min_y) as usize;
        let word_idx = col * self.words_per_col + (rel_y >> 6);
        self.words_mut()[word_idx] |= 1u64 << (rel_y & 63);
        self.col_nonempty[col] = true;
        self.any_set = true;
    }

    #[inline]
    pub fn is_carved(&self, lx: usize, y: i32, lz: usize) -> bool {
        if y < self.min_y || y > self.max_y || lx >= 16 || lz >= 16 {
            return false;
        }
        let col = lz * 16 + lx;
        if !self.col_nonempty[col] {
            return false;
        }
        let rel_y = (y - self.min_y) as usize;
        let word_idx = col * self.words_per_col + (rel_y >> 6);
        (self.words()[word_idx] & (1u64 << (rel_y & 63))) != 0
    }

    /// Visits every carved `wy` in column `(lx, lz)` in strictly descending `wy` order.
    #[inline]
    fn for_each_carved_in_col_desc(&self, lx: usize, lz: usize, mut f: impl FnMut(i32)) {
        let col = lz * 16 + lx;
        if !self.col_nonempty[col] {
            return;
        }
        let base = col * self.words_per_col;
        let words = &self.words()[base..base + self.words_per_col];
        for (w_idx, &word) in words.iter().enumerate().rev() {
            let mut w = word;
            while w != 0 {
                let bit = 63 - (w.leading_zeros() as usize);
                w &= !(1u64 << bit);
                let wy = self.min_y + ((w_idx * 64 + bit) as i32);
                f(wy);
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum FloatProv {
    Const(f32),
    Uniform(f32, f32),
    Trapezoid(f32, f32, f32),
}

impl FloatProv {
    #[inline]
    fn sample(self, rng: &mut WorldgenRandom) -> f32 {
        match self {
            Self::Const(v) => v,
            Self::Uniform(min, max) => min + rng.next_f32() * (max - min),
            Self::Trapezoid(min, max, plateau) => {
                let range = max - min;
                let plateau_start = (range - plateau) / 2.0;
                let plateau_end = range - plateau_start;
                min + rng.next_f32() * plateau_end + rng.next_f32() * plateau_start
            }
        }
    }

    #[inline]
    fn sample_legacy(self, rng: &mut LegacyRandomSource) -> f32 {
        match self {
            Self::Const(v) => v,
            Self::Uniform(min, max) => min + rng.next_f32() * (max - min),
            Self::Trapezoid(min, max, plateau) => {
                let range = max - min;
                let plateau_start = (range - plateau) / 2.0;
                let plateau_end = range - plateau_start;
                min + rng.next_f32() * plateau_end + rng.next_f32() * plateau_start
            }
        }
    }
}

#[inline]
fn sample_very_biased_to_bottom(rng: &mut WorldgenRandom, min: i32, max: i32) -> i32 {
    let span = (max - min + 1).max(1) as u32;
    let a = rng.next_u32_bounded(span) + 1;
    let b = rng.next_u32_bounded(a) + 1;
    min + rng.next_u32_bounded(b) as i32
}

#[inline]
fn sample_uniform_y(rng: &mut WorldgenRandom, min_y: i32, max_y: i32) -> i32 {
    min_y + rng.next_u32_bounded((max_y - min_y + 1).max(1) as u32) as i32
}

#[inline]
fn can_reach(pos: ChunkPos, x: f64, z: f64, step: i32, total: i32, thickness: f32) -> bool {
    let x_mid = f64::from(pos.x * 16 + 8);
    let z_mid = f64::from(pos.z * 16 + 8);
    let xd = x - x_mid;
    let zd = z - z_mid;
    let remaining = f64::from(total - step);
    let rr = f64::from(thickness) + 2.0 + 16.0;
    xd * xd + zd * zd - remaining * remaining <= rr * rr
}

#[allow(clippy::too_many_arguments)]
fn carve_ellipsoid(
    pos: ChunkPos,
    x: f64,
    y: f64,
    z: f64,
    h_rad: f64,
    v_rad: f64,
    output: &mut CarvingMask,
    skip: &dyn Fn(f64, f64, f64, i32) -> bool,
) {
    let center_x = f64::from(pos.x * 16 + 8);
    let center_z = f64::from(pos.z * 16 + 8);
    let max_delta = 16.0 + h_rad * 2.0;
    if (x - center_x).abs() > max_delta || (z - center_z).abs() > max_delta {
        return;
    }
    let chunk_min_x = pos.x * 16;
    let chunk_min_z = pos.z * 16;
    let min_x = ((x - h_rad).floor() as i32 - chunk_min_x - 1).max(0);
    let max_x = ((x + h_rad).floor() as i32 - chunk_min_x).min(15);
    let min_y = ((y - v_rad).floor() as i32 - 1).max(output.min_y());
    let max_y = ((y + v_rad).floor() as i32 + 1).min(output.max_y());
    let min_z = ((z - h_rad).floor() as i32 - chunk_min_z - 1).max(0);
    let max_z = ((z + h_rad).floor() as i32 - chunk_min_z).min(15);

    for lx in min_x..=max_x {
        let wx = chunk_min_x + lx;
        let xd = (f64::from(wx) + 0.5 - x) / h_rad;
        for lz in min_z..=max_z {
            let wz = chunk_min_z + lz;
            let zd = (f64::from(wz) + 0.5 - z) / h_rad;
            if xd * xd + zd * zd >= 1.0 {
                continue;
            }
            for wy in (min_y + 1..=max_y).rev() {
                let yd = (f64::from(wy) - 0.5 - y) / v_rad;
                if !skip(xd, yd, zd, wy) {
                    output.carve(lx as usize, wy, lz as usize);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CaveConfig {
    probability: f32,
    y_min: i32,
    y_max: i32,
    count_max: i32,
    thickness: FloatProv,
    weird_thickness_bias: bool,
    room_v_mult: FloatProv,
    h_mult: FloatProv,
    v_mult: FloatProv,
    start_v_mult: FloatProv,
    floor_level: FloatProv,
}

impl CaveConfig {
    fn overworld_cave(min_y: i32) -> Self {
        Self {
            probability: 0.15,
            y_min: min_y + 8,
            y_max: 180,
            count_max: 14,
            thickness: FloatProv::Trapezoid(0.0, 3.0, 1.0),
            weird_thickness_bias: true,
            room_v_mult: FloatProv::Uniform(0.1, 0.9),
            h_mult: FloatProv::Uniform(0.7, 1.4),
            v_mult: FloatProv::Uniform(0.8, 1.3),
            start_v_mult: FloatProv::Const(1.0),
            floor_level: FloatProv::Uniform(-1.0, -0.4),
        }
    }

    fn overworld_cave_extra(min_y: i32) -> Self {
        Self {
            probability: 0.07,
            y_min: min_y + 8,
            y_max: 47,
            ..Self::overworld_cave(min_y)
        }
    }

    fn nether_cave(max_gen_y: i32) -> Self {
        Self {
            probability: 0.2,
            y_min: 0,
            // VerticalAnchor.belowTop(1) = (min_y + height - 1) - 1 = max_gen_y - 2 (= 126)
            y_max: max_gen_y - 2,
            count_max: 9,
            thickness: FloatProv::Trapezoid(0.0, 6.0, 2.0),
            weird_thickness_bias: false,
            room_v_mult: FloatProv::Const(0.5),
            h_mult: FloatProv::Const(1.0),
            v_mult: FloatProv::Const(1.0),
            start_v_mult: FloatProv::Const(5.0),
            floor_level: FloatProv::Const(-0.7),
        }
    }

    fn carve(
        &self,
        rng: &mut WorldgenRandom,
        target: ChunkPos,
        source: ChunkPos,
        output: &mut CarvingMask,
    ) {
        let max_dist = (4 * 2 - 1) * 16; // 112
        let cave_count = sample_very_biased_to_bottom(rng, 0, self.count_max);
        for _ in 0..cave_count {
            let x = f64::from(source.x * 16 + rng.next_u32_bounded(16) as i32);
            let y = f64::from(sample_uniform_y(rng, self.y_min, self.y_max));
            let z = f64::from(source.z * 16 + rng.next_u32_bounded(16) as i32);
            let h_mult = f64::from(self.h_mult.sample(rng));
            let v_mult = f64::from(self.v_mult.sample(rng));
            let start_v_mult = f64::from(self.start_v_mult.sample(rng));
            let floor_level = f64::from(self.floor_level.sample(rng));
            let skip = |xd: f64, yd: f64, zd: f64, _wy: i32| {
                yd <= floor_level || xd * xd + yd * yd + zd * zd >= 1.0
            };

            let mut tunnels = 1;
            if rng.next_u32_bounded(4) == 0 {
                let y_scale = f64::from(self.room_v_mult.sample(rng));
                let thickness = 1.0 + rng.next_f32() * 6.0;
                let h_rad = 1.5 + f64::from(mth_sin(PI_F32 / 2.0) * thickness);
                let v_rad = h_rad * y_scale;
                carve_ellipsoid(target, x + 1.0, y, z, h_rad, v_rad, output, &skip);
                tunnels += rng.next_u32_bounded(4) as i32;
            }

            for _ in 0..tunnels {
                let h_rot = rng.next_f32() * (PI_F32 * 2.0);
                let v_rot = (rng.next_f32() - 0.5) / 4.0;
                let mut thickness = self.thickness.sample(rng);
                if self.weird_thickness_bias && rng.next_u32_bounded(10) == 0 {
                    thickness *= rng.next_f32() * rng.next_f32() * 3.0 + 1.0;
                }
                let dist = max_dist - rng.next_u32_bounded((max_dist / 4) as u32) as i32;
                let tunnel_seed = rng.next_i64();
                Self::create_tunnel(
                    target,
                    tunnel_seed,
                    x,
                    y,
                    z,
                    h_mult,
                    v_mult,
                    thickness,
                    h_rot,
                    v_rot,
                    0,
                    dist,
                    start_v_mult,
                    output,
                    &skip,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn create_tunnel(
        target: ChunkPos,
        tunnel_seed: i64,
        mut x: f64,
        mut y: f64,
        mut z: f64,
        h_mult: f64,
        v_mult: f64,
        thickness: f32,
        mut h_rot: f32,
        mut v_rot: f32,
        step: i32,
        dist: i32,
        y_scale: f64,
        output: &mut CarvingMask,
        skip: &dyn Fn(f64, f64, f64, i32) -> bool,
    ) {
        let mut rng = LegacyRandomSource::new(tunnel_seed);
        let split_point = rng.next_u32_bounded((dist / 2) as u32) as i32 + dist / 4;
        let steep = rng.next_u32_bounded(6) == 0;
        let mut y_rota = 0.0_f32;
        let mut x_rota = 0.0_f32;

        for cur in step..dist {
            let h_rad = 1.5 + f64::from(mth_sin(PI_F32 * (cur as f32) / (dist as f32)) * thickness);
            let v_rad = h_rad * y_scale;
            let cos_x = mth_cos(v_rot);
            x += f64::from(mth_cos(h_rot) * cos_x);
            y += f64::from(mth_sin(v_rot));
            z += f64::from(mth_sin(h_rot) * cos_x);
            v_rot *= if steep { 0.92 } else { 0.7 };
            v_rot += x_rota * 0.1;
            h_rot += y_rota * 0.1;
            x_rota *= 0.9;
            y_rota *= 0.75;
            x_rota += (rng.next_f32() - rng.next_f32()) * rng.next_f32() * 2.0;
            y_rota += (rng.next_f32() - rng.next_f32()) * rng.next_f32() * 4.0;

            if cur == split_point && thickness > 1.0 {
                let s1 = rng.next_i64();
                let t1 = rng.next_f32() * 0.5 + 0.5;
                Self::create_tunnel(
                    target,
                    s1,
                    x,
                    y,
                    z,
                    h_mult,
                    v_mult,
                    t1,
                    h_rot - PI_F32 / 2.0,
                    v_rot / 3.0,
                    cur,
                    dist,
                    1.0,
                    output,
                    skip,
                );
                let s2 = rng.next_i64();
                let t2 = rng.next_f32() * 0.5 + 0.5;
                Self::create_tunnel(
                    target,
                    s2,
                    x,
                    y,
                    z,
                    h_mult,
                    v_mult,
                    t2,
                    h_rot + PI_F32 / 2.0,
                    v_rot / 3.0,
                    cur,
                    dist,
                    1.0,
                    output,
                    skip,
                );
                return;
            }

            if rng.next_u32_bounded(4) != 0 {
                if !can_reach(target, x, z, cur, dist, thickness) {
                    return;
                }
                carve_ellipsoid(
                    target,
                    x,
                    y,
                    z,
                    h_rad * h_mult,
                    v_rad * v_mult,
                    output,
                    skip,
                );
            }
        }
    }
}

fn carve_overworld_canyon(
    rng: &mut WorldgenRandom,
    min_gen_y: i32,
    gen_depth: i32,
    target: ChunkPos,
    source: ChunkPos,
    output: &mut CarvingMask,
) {
    let max_dist = (4 * 2 - 1) * 16; // 112
    let mut x = f64::from(source.x * 16 + rng.next_u32_bounded(16) as i32);
    let mut y = f64::from(sample_uniform_y(rng, 10, 67));
    let mut z = f64::from(source.z * 16 + rng.next_u32_bounded(16) as i32);
    let mut h_rot = rng.next_f32() * (PI_F32 * 2.0);
    let mut v_rot = FloatProv::Uniform(-0.125, 0.125).sample(rng);
    let y_scale = 3.0_f64;
    let thickness = FloatProv::Trapezoid(0.0, 6.0, 2.0).sample(rng);
    let dist = (f32::from(max_dist as u16) * FloatProv::Uniform(0.75, 1.0).sample(rng)) as i32;
    let tunnel_seed = rng.next_i64();

    let mut trng = LegacyRandomSource::new(tunnel_seed);
    let mut width_factors = vec![1.0_f32; gen_depth as usize];
    let mut wf = 1.0_f32;
    for (idx, slot) in width_factors.iter_mut().enumerate() {
        if idx == 0 || trng.next_u32_bounded(3) == 0 {
            wf = 1.0 + trng.next_f32() * trng.next_f32();
        }
        *slot = wf * wf;
    }

    let mut y_rota = 0.0_f32;
    let mut x_rota = 0.0_f32;
    let h_factor_prov = FloatProv::Uniform(0.75, 1.0);

    for cur in 0..dist {
        let mut h_rad = 1.5 + f64::from(mth_sin((cur as f32) * PI_F32 / (dist as f32)) * thickness);
        let mut v_rad = h_rad * y_scale;
        h_rad *= f64::from(h_factor_prov.sample_legacy(&mut trng));
        let rand_between = 0.75_f32 + trng.next_f32() * 0.25_f32;
        v_rad *= f64::from(rand_between);

        let xc = mth_cos(v_rot);
        let xs = mth_sin(v_rot);
        x += f64::from(mth_cos(h_rot) * xc);
        y += f64::from(xs);
        z += f64::from(mth_sin(h_rot) * xc);
        v_rot *= 0.7;
        v_rot += x_rota * 0.05;
        h_rot += y_rota * 0.05;
        x_rota *= 0.8;
        y_rota *= 0.5;
        x_rota += (trng.next_f32() - trng.next_f32()) * trng.next_f32() * 2.0;
        y_rota += (trng.next_f32() - trng.next_f32()) * trng.next_f32() * 4.0;

        if trng.next_u32_bounded(4) != 0 {
            if !can_reach(target, x, z, cur, dist, thickness) {
                return;
            }
            let skip = |xd: f64, yd: f64, zd: f64, wy: i32| {
                let y_idx = (wy - min_gen_y - 1).clamp(0, gen_depth - 1) as usize;
                (xd * xd + zd * zd) * f64::from(width_factors[y_idx]) + yd * yd / 6.0 >= 1.0
            };
            carve_ellipsoid(target, x, y, z, h_rad, v_rad, output, &skip);
        }
    }
}

/// Runs Paper 26.3 Overworld carvers (`cave`, `cave_extra_underground`, `canyon`) and applies
/// the resulting `CarvingMask` through `NoiseBasedAquifer`.
pub fn apply_overworld_carvers<F>(
    seed: i64,
    pos: ChunkPos,
    min_y: i32,
    gen_depth: i32,
    sea_level: i32,
    default_fluid: u32,
    chunk: &mut Chunk,
    ctx: &mut ChunkDensityContext<'_>,
    aquifer: Option<&mut NoiseBasedAquifer<'_>>,
    mut top_material: F,
) where
    F: FnMut(&Chunk, &mut ChunkDensityContext<'_>, i32, i32, i32, bool) -> Option<u32>,
{
    let max_carve_y = min_y + gen_depth - 1 - 7;
    let mut mask = CarvingMask::new(min_y + 1, max_carve_y);
    let cave = CaveConfig::overworld_cave(min_y);
    let cave_extra = CaveConfig::overworld_cave_extra(min_y);
    let mut rng = WorldgenRandom::new_legacy(0);

    for dx in -8..=8 {
        for dz in -8..=8 {
            let src = ChunkPos::new(pos.x + dx, pos.z + dz);
            // Index 0: cave
            rng.set_large_feature_seed(seed, src.x, src.z);
            if rng.next_f32() <= cave.probability {
                cave.carve(&mut rng, pos, src, &mut mask);
            }
            // Index 1: cave_extra_underground
            rng.set_large_feature_seed(seed.wrapping_add(1), src.x, src.z);
            if rng.next_f32() <= cave_extra.probability {
                cave_extra.carve(&mut rng, pos, src, &mut mask);
            }
            // Index 2: canyon
            rng.set_large_feature_seed(seed.wrapping_add(2), src.x, src.z);
            if rng.next_f32() <= 0.01 {
                carve_overworld_canyon(&mut rng, min_y, gen_depth, pos, src, &mut mask);
            }
        }
    }

    if mask.is_empty() {
        return;
    }

    let regs = GameRegistries::global();
    let bedrock = regs.block_state_id("minecraft:bedrock").unwrap_or(0);
    let grass_block = regs.block_state_id("minecraft:grass_block").unwrap_or(0);
    let mycelium = regs.block_state_id("minecraft:mycelium").unwrap_or(0);
    let dirt = regs.block_state_id("minecraft:dirt").unwrap_or(0);
    let base_wx = pos.x * 16;
    let base_wz = pos.z * 16;

    let mut aq_opt = aquifer;
    for lz in 0..16usize {
        let wz = base_wz + lz as i32;
        for lx in 0..16usize {
            let wx = base_wx + lx as i32;
            let mut has_grass = false;
            mask.for_each_carved_in_col_desc(lx, lz, |wy| {
                let cur = chunk.get_block(lx, wy, lz);
                if cur == bedrock {
                    return;
                }
                if cur == grass_block || cur == mycelium {
                    has_grass = true;
                }
                let carved_state = match &mut aq_opt {
                    Some(aq) => aq.compute_substance(ctx, wx, wy, wz, 0.0),
                    None => Some(if wy < sea_level { default_fluid } else { 0 }),
                };
                if let Some(st) = carved_state {
                    chunk.set_block(lx, wy, lz, st);
                    if has_grass && wy > min_y {
                        let below = chunk.get_block(lx, wy - 1, lz);
                        if below == dirt {
                            let under_fluid = regs.is_fluid_state(st);
                            if let Some(top) = top_material(chunk, ctx, wx, wy - 1, wz, under_fluid)
                            {
                                chunk.set_block(lx, wy - 1, lz, top);
                            }
                        }
                    }
                }
            });
        }
    }
}

/// Runs Paper 26.3 Nether carver (`nether_cave`) and applies the resulting `CarvingMask`.
pub fn apply_nether_carvers(
    seed: i64,
    pos: ChunkPos,
    min_y: i32,
    gen_depth: i32,
    sea_level: i32,
    default_fluid: u32,
    chunk: &mut Chunk,
) {
    let max_carve_y = min_y + gen_depth - 1 - 7;
    let mut mask = CarvingMask::new(min_y + 1, max_carve_y);
    let nether_cave = CaveConfig::nether_cave(min_y + gen_depth);
    let mut rng = WorldgenRandom::new_legacy(0);

    for dx in -8..=8 {
        for dz in -8..=8 {
            let src = ChunkPos::new(pos.x + dx, pos.z + dz);
            rng.set_large_feature_seed(seed, src.x, src.z);
            if rng.next_f32() <= nether_cave.probability {
                nether_cave.carve(&mut rng, pos, src, &mut mask);
            }
        }
    }

    if mask.is_empty() {
        return;
    }

    let bedrock = GameRegistries::global()
        .block_state_id("minecraft:bedrock")
        .unwrap_or(0);
    for lz in 0..16usize {
        for lx in 0..16usize {
            mask.for_each_carved_in_col_desc(lx, lz, |wy| {
                if chunk.get_block(lx, wy, lz) == bedrock {
                    return;
                }
                let st = if wy < sea_level { default_fluid } else { 0 };
                chunk.set_block(lx, wy, lz, st);
            });
        }
    }
}
