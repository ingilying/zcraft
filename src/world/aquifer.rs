#![allow(clippy::too_many_arguments)]
//! Exact Paper 26.3 local aquifer fluid-level & barrier solver
//! (`net.minecraft.world.level.levelgen.Aquifer.NoiseBasedAquifer`).
//!
//! Parses the top-level `"aquifers"` object from MC 26.3 `worldgen/noise_settings/*.json`
//! and classifies every cell via the 16×12×16 Voronoi aquifer grid, barrier pressure,
//! surface-level sampling, exclusion function, and deep lava pockets.

use std::collections::HashMap;

use serde_json::Value;

use crate::core::GameRegistries;

use super::density::{ChunkDensityContext, DensityArena, DensityDataPack, NodeId};
use super::noise::XoroshiroPositionalRandomFactory;

const WAY_BELOW_MIN_Y: i32 = -2048;

const SURFACE_SAMPLING_OFFSETS_IN_CHUNKS: [(i32, i32); 13] = [
    (0, 0),
    (-2, -1),
    (-1, -1),
    (0, -1),
    (1, -1),
    (-3, 0),
    (-2, 0),
    (-1, 0),
    (1, 0),
    (-2, 1),
    (-1, 1),
    (0, 1),
    (1, 1),
];

/// Compiled aquifer density-function handles from `noise_settings/*.json`.
#[derive(Debug, Clone)]
pub struct AquiferConfig {
    pub barrier: NodeId,
    pub exclusion: Option<NodeId>,
    pub fluid_level_floodedness: NodeId,
    pub fluid_level_spread: NodeId,
    pub lava: NodeId,
    pub surface_level: NodeId,
    pub sea_level: i32,
    pub default_block: u32,
    pub default_fluid: u32,
    pub lava_fluid: u32,
    positional_random: XoroshiroPositionalRandomFactory,
}

/// Reusable heap buffers for `NoiseBasedAquifer` so per-chunk terrain generation avoids
/// allocating and dropping four collections on every chunk.
#[derive(Default)]
pub struct AquiferScratch {
    aquifer_cache: Vec<Option<FluidStatus>>,
    aquifer_location_cache: Vec<Option<(i32, i32, i32)>>,
    surface_level_grid: Vec<i32>,
    surface_level_overflow: HashMap<(i32, i32), i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FluidStatus {
    fluid_level: i32,
    fluid_type: u32,
}

impl FluidStatus {
    #[inline]
    fn at(self, block_y: i32) -> u32 {
        if block_y < self.fluid_level {
            self.fluid_type
        } else {
            0
        }
    }
}

/// Chunk-scoped `Aquifer.NoiseBasedAquifer` matching Paper 26.3 bit-for-bit.
pub struct NoiseBasedAquifer<'a> {
    config: &'a AquiferConfig,
    positional_random: XoroshiroPositionalRandomFactory,
    aquifer_cache: Vec<Option<FluidStatus>>,
    aquifer_location_cache: Vec<Option<(i32, i32, i32)>>,
    surf_min_qx: i32,
    surf_min_qz: i32,
    surf_size_x: usize,
    surf_size_z: usize,
    surface_level_grid: Vec<i32>,
    surface_level_overflow: HashMap<(i32, i32), i32>,
    skip_sampling_above_y: i32,
    min_grid_x: i32,
    min_grid_y: i32,
    min_grid_z: i32,
    grid_size_x: usize,
    grid_size_z: usize,
    last_anchor: (i32, i32, i32),
    anchor_cells: [(usize, i32, i32); 12],
}

impl AquiferConfig {
    /// Compiles the `"aquifers"` section of a `noise_settings/*.json` document into `arena`.
    pub fn compile_from_noise_settings(
        seed: i64,
        pack: &DensityDataPack,
        arena: &mut DensityArena,
        settings_json: &Value,
    ) -> Result<Option<Self>, String> {
        let Some(aq) = settings_json.get("aquifers").and_then(Value::as_object) else {
            return Ok(None);
        };
        let compile_req = |arena: &mut DensityArena, key: &str| -> Result<NodeId, String> {
            let v = aq
                .get(key)
                .ok_or_else(|| format!("missing aquifers.{key} in noise_settings"))?;
            arena.compile_inline(seed, pack, v)
        };
        let barrier = compile_req(arena, "barrier")?;
        let exclusion = match aq.get("exclusion") {
            Some(v) => Some(arena.compile_inline(seed, pack, v)?),
            None => None,
        };
        let fluid_level_floodedness = compile_req(arena, "fluid_level_floodedness")?;
        let fluid_level_spread = compile_req(arena, "fluid_level_spread")?;
        let lava = compile_req(arena, "lava")?;
        let surface_level = compile_req(arena, "surface_level")?;

        let sea_level = settings_json
            .get("sea_level")
            .and_then(Value::as_i64)
            .unwrap_or(63) as i32;
        let regs = GameRegistries::global();
        let default_block_name = settings_json
            .get("default_block")
            .and_then(Value::as_str)
            .unwrap_or("minecraft:stone");
        let default_fluid_name = settings_json
            .get("default_fluid")
            .and_then(Value::as_str)
            .unwrap_or("minecraft:water");
        let default_block = regs.block_state_id(default_block_name).unwrap_or(1);
        let default_fluid = regs.block_state_id(default_fluid_name).unwrap_or(0);
        let lava_fluid = regs.block_state_id("minecraft:lava").unwrap_or(0);
        let positional_random = XoroshiroPositionalRandomFactory::from_world_seed(seed)
            .from_hash_of("minecraft:aquifer")
            .fork_positional();

        Ok(Some(Self {
            barrier,
            exclusion,
            fluid_level_floodedness,
            fluid_level_spread,
            lava,
            surface_level,
            sea_level,
            default_block,
            default_fluid,
            lava_fluid,
            positional_random,
        }))
    }

    /// Creates a chunk-scoped `NoiseBasedAquifer` matching Paper 26.3's `Aquifer.Config.create`.
    pub fn create_for_volume(
        &self,
        _seed: i64,
        ctx: &mut ChunkDensityContext<'_>,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        max_x: i32,
        max_y: i32,
        max_z: i32,
    ) -> NoiseBasedAquifer<'_> {
        let mut scratch = AquiferScratch::default();
        self.create_for_volume_from_scratch(
            &mut scratch,
            ctx,
            min_x,
            min_y,
            min_z,
            max_x,
            max_y,
            max_z,
        )
    }

    /// Creates a chunk-scoped `NoiseBasedAquifer` reusing heap buffers from `scratch`.
    pub fn create_for_volume_from_scratch(
        &self,
        scratch: &mut AquiferScratch,
        ctx: &mut ChunkDensityContext<'_>,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        max_x: i32,
        max_y: i32,
        max_z: i32,
    ) -> NoiseBasedAquifer<'_> {
        let positional_random = self.positional_random;

        let min_grid_x = grid_x(min_x - 5);
        let max_grid_x = grid_x(max_x - 5) + 1;
        let grid_size_x = (max_grid_x - min_grid_x + 1) as usize;

        let min_grid_y = grid_y(min_y + 1) - 1;
        let max_grid_y = grid_y(max_y + 1) + 1;
        let grid_size_y = (max_grid_y - min_grid_y + 1) as usize;

        let min_grid_z = grid_z(min_z - 5);
        let max_grid_z = grid_z(max_z - 5) + 1;
        let grid_size_z = (max_grid_z - min_grid_z + 1) as usize;

        let total_grid_size = grid_size_x * grid_size_y * grid_size_z;
        // Surface level queries cover `[min_grid_x - 3 ..= max_grid_x + 1]` chunks in X
        // and `[min_grid_z - 1 ..= max_grid_z + 1]` chunks in Z, sampled on the 4-block quart grid.
        let surf_min_qx = from_grid_x(min_grid_x - 3, 0) >> 2;
        let surf_max_qx = from_grid_x(max_grid_x + 1, 9) >> 2;
        let surf_min_qz = from_grid_z(min_grid_z - 1, 0) >> 2;
        let surf_max_qz = from_grid_z(max_grid_z + 1, 9) >> 2;
        let surf_size_x = (surf_max_qx - surf_min_qx + 1).max(1) as usize;
        let surf_size_z = (surf_max_qz - surf_min_qz + 1).max(1) as usize;

        let mut aquifer_cache = std::mem::take(&mut scratch.aquifer_cache);
        aquifer_cache.resize(total_grid_size, None);
        aquifer_cache.fill(None);

        let mut aquifer_location_cache = std::mem::take(&mut scratch.aquifer_location_cache);
        aquifer_location_cache.resize(total_grid_size, None);
        aquifer_location_cache.fill(None);

        let mut surface_level_grid = std::mem::take(&mut scratch.surface_level_grid);
        surface_level_grid.resize(surf_size_x * surf_size_z, i32::MIN);
        surface_level_grid.fill(i32::MIN);

        let mut surface_level_overflow = std::mem::take(&mut scratch.surface_level_overflow);
        surface_level_overflow.clear();

        let mut aquifer = NoiseBasedAquifer {
            config: self,
            positional_random,
            aquifer_cache,
            aquifer_location_cache,
            surf_min_qx,
            surf_min_qz,
            surf_size_x,
            surf_size_z,
            surface_level_grid,
            surface_level_overflow,
            skip_sampling_above_y: i32::MAX,
            min_grid_x,
            min_grid_y,
            min_grid_z,
            grid_size_x,
            grid_size_z,
            last_anchor: (i32::MIN, i32::MIN, i32::MIN),
            anchor_cells: [(0, 0, 0); 12],
        };

        let max_surface = aquifer.max_surface_level(
            ctx,
            from_grid_x(min_grid_x, 0),
            from_grid_z(min_grid_z, 0),
            from_grid_x(max_grid_x, 9),
            from_grid_z(max_grid_z, 9),
        );
        let max_adjusted = adjust_surface_level(max_surface);
        let skip_grid_y = grid_y(max_adjusted + 12) + 1;
        aquifer.skip_sampling_above_y = from_grid_y(skip_grid_y, 11) - 1;
        aquifer
    }
}

#[inline]
fn grid_x(block_coord: i32) -> i32 {
    block_coord >> 4
}

#[inline]
fn from_grid_x(grid_coord: i32, offset: i32) -> i32 {
    (grid_coord << 4) + offset
}

#[inline]
fn grid_y(block_coord: i32) -> i32 {
    block_coord.div_euclid(12)
}

#[inline]
fn from_grid_y(grid_coord: i32, offset: i32) -> i32 {
    grid_coord * 12 + offset
}

#[inline]
fn grid_z(block_coord: i32) -> i32 {
    block_coord >> 4
}

#[inline]
fn from_grid_z(grid_coord: i32, offset: i32) -> i32 {
    (grid_coord << 4) + offset
}

#[inline]
fn adjust_surface_level(preliminary_surface_level: i32) -> i32 {
    preliminary_surface_level + 8
}

#[inline]
fn similarity(dist_sq_1: i32, dist_sq_2: i32) -> f64 {
    1.0 - f64::from(dist_sq_2 - dist_sq_1) / 25.0
}

#[inline]
fn clamped_map(val: f64, from_min: f64, from_max: f64, to_min: f64, to_max: f64) -> f64 {
    let t = ((val - from_min) / (from_max - from_min)).clamp(0.0, 1.0);
    to_min + t * (to_max - to_min)
}

#[inline]
fn map(val: f64, from_min: f64, from_max: f64, to_min: f64, to_max: f64) -> f64 {
    let t = (val - from_min) / (from_max - from_min);
    to_min + t * (to_max - to_min)
}

impl<'a> NoiseBasedAquifer<'a> {
    /// Returns internal heap allocations back into `scratch` for reuse on the next chunk.
    pub fn into_scratch(self, scratch: &mut AquiferScratch) {
        scratch.aquifer_cache = self.aquifer_cache;
        scratch.aquifer_location_cache = self.aquifer_location_cache;
        scratch.surface_level_grid = self.surface_level_grid;
        scratch.surface_level_overflow = self.surface_level_overflow;
    }

    /// Returns the Y coordinate above which `compute_substance` unconditionally returns
    /// global fluid (air above sea level) without local Voronoi aquifer sampling.
    #[inline]
    pub fn skip_sampling_above_y(&self) -> i32 {
        self.skip_sampling_above_y
    }

    #[inline]
    fn global_fluid(&self, block_y: i32) -> FluidStatus {
        if block_y < self.config.sea_level.min(-54) {
            FluidStatus {
                fluid_level: -54,
                fluid_type: self.config.lava_fluid,
            }
        } else {
            FluidStatus {
                fluid_level: self.config.sea_level,
                fluid_type: self.config.default_fluid,
            }
        }
    }

    #[inline]
    fn get_index(&self, gx: i32, gy: i32, gz: i32) -> usize {
        let x = (gx - self.min_grid_x) as usize;
        let y = (gy - self.min_grid_y) as usize;
        let z = (gz - self.min_grid_z) as usize;
        (y * self.grid_size_z + z) * self.grid_size_x + x
    }

    #[inline]
    fn surf_index(&self, qx: i32, qz: i32) -> Option<usize> {
        let ix = qx - self.surf_min_qx;
        let iz = qz - self.surf_min_qz;
        if ix >= 0
            && iz >= 0
            && (ix as usize) < self.surf_size_x
            && (iz as usize) < self.surf_size_z
        {
            Some((iz as usize) * self.surf_size_x + (ix as usize))
        } else {
            None
        }
    }

    fn surface_level(
        &mut self,
        ctx: &mut ChunkDensityContext<'_>,
        block_x: i32,
        block_z: i32,
    ) -> i32 {
        let qx = block_x >> 2;
        let qz = block_z >> 2;
        if let Some(idx) = self.surf_index(qx, qz) {
            let cached = self.surface_level_grid[idx];
            if cached != i32::MIN {
                return cached;
            }
            let v = ctx
                .eval(self.config.surface_level, qx << 2, 0, qz << 2)
                .floor() as i32;
            self.surface_level_grid[idx] = v;
            return v;
        }
        let bx = qx << 2;
        let bz = qz << 2;
        if let Some(&v) = self.surface_level_overflow.get(&(bx, bz)) {
            return v;
        }
        let v = ctx.eval(self.config.surface_level, bx, 0, bz).floor() as i32;
        self.surface_level_overflow.insert((bx, bz), v);
        v
    }

    fn max_surface_level(
        &mut self,
        ctx: &mut ChunkDensityContext<'_>,
        min_x: i32,
        min_z: i32,
        max_x: i32,
        max_z: i32,
    ) -> i32 {
        let min_qx = min_x >> 2;
        let max_qx = max_x >> 2;
        let min_qz = min_z >> 2;
        let max_qz = max_z >> 2;
        let mut max_y = i32::MIN;
        for qz in min_qz..=max_qz {
            let bz = qz << 2;
            for qx in min_qx..=max_qx {
                let bx = qx << 2;
                let s = ctx.eval(self.config.surface_level, bx, 0, bz).floor() as i32;
                if let Some(idx) = self.surf_index(qx, qz) {
                    self.surface_level_grid[idx] = s;
                } else {
                    self.surface_level_overflow.insert((bx, bz), s);
                }
                if s > max_y {
                    max_y = s;
                }
            }
        }
        max_y
    }

    /// Exact Paper 26.3 `NoiseBasedAquifer.computeSubstance(blockX, blockY, blockZ, density)`.
    /// Returns `None` for solid default block (`stone`), or `Some(state_id)` for air/water/lava.
    pub fn compute_substance(
        &mut self,
        ctx: &mut ChunkDensityContext<'_>,
        block_x: i32,
        block_y: i32,
        block_z: i32,
        density: f64,
    ) -> Option<u32> {
        if density > 0.0 {
            return None;
        }

        let global = self.global_fluid(block_y);
        if block_y > self.skip_sampling_above_y {
            return Some(global.at(block_y));
        }
        if global.at(block_y) == self.config.lava_fluid {
            return Some(self.config.lava_fluid);
        }

        let y_anchor = grid_y(block_y + 1);
        let anchor_key = (block_x, y_anchor, block_z);
        if self.last_anchor != anchor_key {
            let x_anchor = grid_x(block_x - 5);
            let z_anchor = grid_z(block_z - 5);
            let mut k = 0usize;
            for x1 in 0..=1 {
                let sgx = x_anchor + x1;
                for y1 in -1..=1 {
                    let sgy = y_anchor + y1;
                    for z1 in 0..=1 {
                        let sgz = z_anchor + z1;
                        let idx = self.get_index(sgx, sgy, sgz);
                        let (lx, ly, lz) = match self.aquifer_location_cache[idx] {
                            Some(loc) => loc,
                            None => {
                                let mut r = self.positional_random.at(sgx, sgy, sgz);
                                let loc = (
                                    from_grid_x(sgx, r.next_u32_bounded(10) as i32),
                                    from_grid_y(sgy, r.next_u32_bounded(9) as i32),
                                    from_grid_z(sgz, r.next_u32_bounded(10) as i32),
                                );
                                self.aquifer_location_cache[idx] = Some(loc);
                                loc
                            }
                        };
                        let dx = lx - block_x;
                        let dz = lz - block_z;
                        self.anchor_cells[k] = (idx, ly, dx * dx + dz * dz);
                        k += 1;
                    }
                }
            }
            self.last_anchor = anchor_key;
        }

        let mut d1 = i32::MAX;
        let mut d2 = i32::MAX;
        let mut d3 = i32::MAX;
        let mut i1 = 0usize;
        let mut i2 = 0usize;
        let mut i3 = 0usize;

        for &(idx, ly, horiz_sq) in &self.anchor_cells {
            let dy = ly - block_y;
            let dist = horiz_sq + dy * dy;
            if d1 >= dist {
                i3 = i2;
                i2 = i1;
                i1 = idx;
                d3 = d2;
                d2 = d1;
                d1 = dist;
            } else if d2 >= dist {
                i3 = i2;
                i2 = idx;
                d3 = d2;
                d2 = dist;
            } else if d3 >= dist {
                i3 = idx;
                d3 = dist;
            }
        }

        let s1 = self.get_aquifer_status(ctx, i1);
        let sim12 = similarity(d1, d2);
        let fluid_state = s1.at(block_y);
        if sim12 <= 0.0 {
            return Some(fluid_state);
        }

        if fluid_state == self.config.default_fluid
            && self.global_fluid(block_y - 1).at(block_y - 1) == self.config.lava_fluid
        {
            return Some(fluid_state);
        }

        let mut barrier_noise_cache: Option<f64> = None;
        let s2 = self.get_aquifer_status(ctx, i2);
        let b12 = sim12
            * self.calculate_pressure(
                ctx,
                block_x,
                block_y,
                block_z,
                &mut barrier_noise_cache,
                s1,
                s2,
            );
        if density + b12 > 0.0 {
            return None;
        }

        let s3 = self.get_aquifer_status(ctx, i3);
        let sim13 = similarity(d1, d3);
        if sim13 > 0.0 {
            let b13 = sim12
                * sim13
                * self.calculate_pressure(
                    ctx,
                    block_x,
                    block_y,
                    block_z,
                    &mut barrier_noise_cache,
                    s1,
                    s3,
                );
            if density + b13 > 0.0 {
                return None;
            }
        }

        let sim23 = similarity(d2, d3);
        if sim23 > 0.0 {
            let b23 = sim12
                * sim23
                * self.calculate_pressure(
                    ctx,
                    block_x,
                    block_y,
                    block_z,
                    &mut barrier_noise_cache,
                    s2,
                    s3,
                );
            if density + b23 > 0.0 {
                return None;
            }
        }

        Some(fluid_state)
    }

    fn calculate_pressure(
        &self,
        ctx: &mut ChunkDensityContext<'_>,
        block_x: i32,
        block_y: i32,
        block_z: i32,
        barrier_cache: &mut Option<f64>,
        s1: FluidStatus,
        s2: FluidStatus,
    ) -> f64 {
        let t1 = s1.at(block_y);
        let t2 = s2.at(block_y);
        let lava = self.config.lava_fluid;
        let water = self.config.default_fluid;
        if (t1 == lava && t2 == water) || (t1 == water && t2 == lava) {
            return 2.0;
        }

        let fluid_y_diff = (s1.fluid_level - s2.fluid_level).abs();
        if fluid_y_diff == 0 {
            return 0.0;
        }

        let avg_y = 0.5 * f64::from(s1.fluid_level + s2.fluid_level);
        let above_avg = f64::from(block_y) + 0.5 - avg_y;
        let base_val = f64::from(fluid_y_diff) / 2.0;
        let dist_to_mid = base_val - above_avg.abs();
        let gradient = if above_avg > 0.0 {
            if dist_to_mid > 0.0 {
                dist_to_mid / 1.5
            } else {
                dist_to_mid / 2.5
            }
        } else {
            let cp = 3.0 + dist_to_mid;
            if cp > 0.0 { cp / 3.0 } else { cp / 10.0 }
        };

        let noise_val = if (-2.0..=2.0).contains(&gradient) {
            match *barrier_cache {
                Some(v) => v,
                None => {
                    let v = ctx.eval(self.config.barrier, block_x, block_y, block_z);
                    *barrier_cache = Some(v);
                    v
                }
            }
        } else {
            0.0
        };

        2.0 * (noise_val + gradient)
    }

    fn get_aquifer_status(&mut self, ctx: &mut ChunkDensityContext<'_>, idx: usize) -> FluidStatus {
        if let Some(status) = self.aquifer_cache[idx] {
            return status;
        }
        let (x, y, z) = self.aquifer_location_cache[idx].expect("location populated");
        let status = self.compute_fluid(ctx, x, y, z);
        self.aquifer_cache[idx] = Some(status);
        status
    }

    fn compute_fluid(
        &mut self,
        ctx: &mut ChunkDensityContext<'_>,
        x: i32,
        y: i32,
        z: i32,
    ) -> FluidStatus {
        let global = self.global_fluid(y);
        let mut lowest_prelim = i32::MAX;
        let top_cell = y + 12;
        let bottom_cell = y - 12;
        let mut center_under_global = false;

        for (ox, oz) in SURFACE_SAMPLING_OFFSETS_IN_CHUNKS {
            let sx = x + (ox << 4);
            let sz = z + (oz << 4);
            let surf = self.surface_level(ctx, sx, sz);
            let adj = adjust_surface_level(surf);
            let start = ox == 0 && oz == 0;
            if start && bottom_cell > adj {
                return global;
            }

            let pokes_above = top_cell > adj;
            if pokes_above || start {
                let global_at_surf = self.global_fluid(adj);
                if global_at_surf.at(adj) != 0 {
                    if start {
                        center_under_global = true;
                    }
                    if pokes_above {
                        return global_at_surf;
                    }
                }
            }

            lowest_prelim = lowest_prelim.min(surf);
        }

        let fluid_level =
            self.compute_surface_level(ctx, x, y, z, global, lowest_prelim, center_under_global);
        let fluid_type = self.compute_fluid_type(ctx, x, y, z, global, fluid_level);
        FluidStatus {
            fluid_level,
            fluid_type,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_surface_level(
        &self,
        ctx: &mut ChunkDensityContext<'_>,
        x: i32,
        y: i32,
        z: i32,
        global: FluidStatus,
        lowest_surface: i32,
        center_under_global: bool,
    ) -> i32 {
        let (partial, full) = if let Some(excl) = self.config.exclusion
            && ctx.eval(excl, x, y, z) > 0.0
        {
            (-1.0, -1.0)
        } else {
            let dist_below = f64::from(adjust_surface_level(lowest_surface) - y);
            let factor = if center_under_global {
                clamped_map(dist_below, 0.0, 64.0, 1.0, 0.0)
            } else {
                0.0
            };
            let floodedness = ctx
                .eval(self.config.fluid_level_floodedness, x, y, z)
                .clamp(-1.0, 1.0);
            let full_thresh = map(factor, 1.0, 0.0, -0.3, 0.8);
            let part_thresh = map(factor, 1.0, 0.0, -0.8, 0.4);
            (floodedness - part_thresh, floodedness - full_thresh)
        };

        if full > 0.0 {
            global.fluid_level
        } else if partial > 0.0 {
            self.compute_randomized_fluid_surface_level(ctx, x, y, z, lowest_surface)
        } else {
            WAY_BELOW_MIN_Y
        }
    }

    fn compute_randomized_fluid_surface_level(
        &self,
        ctx: &mut ChunkDensityContext<'_>,
        x: i32,
        y: i32,
        z: i32,
        lowest_surface: i32,
    ) -> i32 {
        let cx = x.div_euclid(16);
        let cy = y.div_euclid(40);
        let cz = z.div_euclid(16);
        let mid_y = cy * 40 + 20;
        let spread = ctx.eval(self.config.fluid_level_spread, cx, cy, cz) * 10.0;
        let quantized = (spread / 3.0).floor() as i32 * 3;
        (mid_y + quantized).min(lowest_surface)
    }

    fn compute_fluid_type(
        &self,
        ctx: &mut ChunkDensityContext<'_>,
        x: i32,
        y: i32,
        z: i32,
        global: FluidStatus,
        fluid_level: i32,
    ) -> u32 {
        let mut fluid_type = global.fluid_type;
        if fluid_level <= -10
            && fluid_level != WAY_BELOW_MIN_Y
            && global.fluid_type != self.config.lava_fluid
        {
            let cx = x.div_euclid(64);
            let cy = y.div_euclid(40);
            let cz = z.div_euclid(64);
            if ctx.eval(self.config.lava, cx, cy, cz).abs() > 0.3 {
                fluid_type = self.config.lava_fluid;
            }
        }
        fluid_type
    }
}
