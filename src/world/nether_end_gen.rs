#![allow(clippy::needless_range_loop, clippy::type_complexity)]
//! Data-driven Nether and The End chunk generators (`minecraft:the_nether`, `minecraft:the_end`).
//!
//! Reads `min_y`, `height`, `logical_height`, `sea_level`, `default_block`, and `default_fluid`
//! from vanilla `dimension_type/*.json` and `worldgen/noise_settings/{nether,end}.json`.

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;

use crate::core::{BlockStateTable, ChunkPos, GameRegistries, Identifier};

use super::chunk::Chunk;
use super::climate::{ClimatePoint, ClimateRTree};
use super::density::{
    ChunkDensityContext, DensityArena, DensityDataPack, DensityScratch,
    FastSqueezedInterpFinalDensity, NodeId,
};
use super::dimension::{DimensionNoiseSettings, DimensionTypeDef};
use super::generator::ChunkGenerator;
use super::material_rule::{CompiledMaterialRules, MaterialRuleDataPack, SurfaceContext};
use super::noise::{
    BiomeZoomColumn, OctaveNoise, VanillaPositionalRandom, WorldgenRandom, coord_hash,
    obfuscate_seed_sha256,
};
use super::ore_feature::OreFeaturePack;
use super::overworld_decor::BiomeMask;

thread_local! {
    static DIM_DENSITY_SCRATCH: RefCell<DensityScratch> = RefCell::new(DensityScratch::default());
}

#[inline]
fn squeeze_f32(raw: f32) -> f32 {
    let v = raw.clamp(-1.0, 1.0);
    v / 2.0 - v * v * v / 24.0
}

/// Shared MC 26.3 vanilla 3D density + material_rule pipeline for Nether & The End.
#[derive(Debug, Clone)]
pub struct VanillaDimensionPipeline {
    arena: Arc<DensityArena>,
    final_density: NodeId,
    fast_final_density: Option<FastSqueezedInterpFinalDensity>,
    climate_2d_y_independent: bool,
    temperature: NodeId,
    vegetation: NodeId,
    erosion: NodeId,
    surface_noise: u16,
    surface_secondary_noise: u16,
    material_rules: CompiledMaterialRules,
    material_rules_noop: bool,
    noise_min_y: i32,
    noise_height: i32,
    sea_level: i32,
    default_block: u32,
    default_fluid: u32,
    use_legacy_random: bool,
    ore_features: Arc<OreFeaturePack>,
}

impl VanillaDimensionPipeline {
    pub fn load(seed: i64, data_dir: &Path, settings_name: &str) -> Result<Self, String> {
        let settings_path = data_dir.join(format!(
            "minecraft/worldgen/noise_settings/{settings_name}.json"
        ));
        let settings_text = std::fs::read_to_string(&settings_path)
            .map_err(|e| format!("failed to read {}: {e}", settings_path.display()))?;
        let settings_json: serde_json::Value = serde_json::from_str(&settings_text)
            .map_err(|e| format!("invalid {settings_name}.json: {e}"))?;

        let use_legacy_random = settings_json
            .get("legacy_random_source")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let noise_min_y = settings_json
            .pointer("/noise/min_y")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0) as i32;
        let noise_height = settings_json
            .pointer("/noise/height")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(128) as i32;
        let sea_level = settings_json
            .get("sea_level")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0) as i32;
        let default_block_name = settings_json
            .get("default_block")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("minecraft:stone");
        let default_fluid_name = settings_json
            .get("default_fluid")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("minecraft:air");

        let ((df_pack, mat_pack), ore_features) = rayon::join(
            || {
                rayon::join(
                    || DensityDataPack::load_from_datapack(data_dir),
                    || MaterialRuleDataPack::load_from_datapack(data_dir),
                )
            },
            || Arc::new(OreFeaturePack::load_from_datapack(data_dir)),
        );
        let mut arena = DensityArena::compile_with_random_mode(seed, &df_pack, use_legacy_random)?;
        let router = settings_json
            .get("noise_router")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| format!("missing noise_router in {settings_name}.json"))?;
        let mut get_router = |key: &str| -> Result<NodeId, String> {
            let v = router
                .get(key)
                .ok_or_else(|| format!("missing noise_router.{key}"))?;
            arena.compile_inline(seed, &df_pack, v)
        };
        let final_density = get_router("final_density")?;
        let temperature = get_router("temperature")?;
        let vegetation = get_router("vegetation")?;
        let erosion = get_router("erosion")?;
        let surface_noise = arena.get_or_build_noise(seed, &df_pack, "minecraft:surface");
        let surface_secondary_noise =
            arena.get_or_build_noise(seed, &df_pack, "minecraft:surface_secondary");

        let rule_id = settings_json
            .get("material_rule")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("minecraft:nether");
        let material_rules = CompiledMaterialRules::compile(
            seed,
            noise_min_y,
            noise_min_y + noise_height,
            rule_id,
            &mat_pack,
            &df_pack,
            &mut arena,
        )?;
        let default_block = default_state(default_block_name);
        let default_fluid = default_state(default_fluid_name);
        let fast_final_density = arena.match_fast_squeezed_interp_final_density(final_density);
        let climate_2d_y_independent =
            !arena.depends_on_y(temperature) && !arena.depends_on_y(vegetation);
        let material_rules_noop = material_rules.is_noop_for_default_block(default_block);

        Ok(Self {
            arena: Arc::new(arena),
            final_density,
            fast_final_density,
            climate_2d_y_independent,
            temperature,
            vegetation,
            erosion,
            surface_noise,
            surface_secondary_noise,
            material_rules,
            material_rules_noop,
            noise_min_y,
            noise_height,
            sea_level,
            default_block,
            default_fluid,
            use_legacy_random,
            ore_features,
        })
    }

    fn fill_chunk(&self, seed: i64, pos: ChunkPos, chunk: &mut Chunk, is_end: bool) {
        DIM_DENSITY_SCRATCH.with(|cell| {
            let mut scratch = cell.borrow_mut();
            let base_wx = pos.x * 16;
            let base_wz = pos.z * 16;
            let mut ctx = ChunkDensityContext::from_scratch(
                &self.arena,
                &mut scratch,
                base_wx,
                self.noise_min_y,
                self.noise_height,
                base_wz,
            );
            self.fill_chunk_with_ctx(seed, pos, chunk, is_end, &mut ctx);
            ctx.into_scratch(&mut scratch);
        });
    }

    fn fill_chunk_with_ctx(
        &self,
        seed: i64,
        pos: ChunkPos,
        chunk: &mut Chunk,
        is_end: bool,
        ctx: &mut ChunkDensityContext<'_>,
    ) {
        let base_wx = pos.x * 16;
        let base_wz = pos.z * 16;
        let height = self.noise_height;
        let height_usize = height as usize;
        let min_y = self.noise_min_y;
        let max_y = min_y + height - 1;

        // 1. Sample 3D biomes
        let regs = GameRegistries::global();
        let nether_climate = ClimateRTree::nether();
        let mut chunk_biome_mask = BiomeMask::default();
        if is_end {
            // End biomes depend only on chunk coordinates `(wx >> 4, wz >> 4)`, constant across the chunk.
            let sx = i64::from(pos.x);
            let sz = i64::from(pos.z);
            let biome_id = if sx * sx + sz * sz <= 4096 {
                biome_id_or_zero("minecraft:the_end")
            } else {
                let weird_x = (pos.x * 2 + 1) * 8;
                let weird_z = (pos.z * 2 + 1) * 8;
                let e = ctx.eval(self.erosion, weird_x, 0, weird_z);
                if e > 0.25 {
                    biome_id_or_zero("minecraft:end_highlands")
                } else if e >= -0.0625 {
                    biome_id_or_zero("minecraft:end_midlands")
                } else if e < -0.21875 {
                    biome_id_or_zero("minecraft:small_end_islands")
                } else {
                    biome_id_or_zero("minecraft:end_barrens")
                }
            };
            chunk_biome_mask.insert(biome_id);
            for section in chunk.sections_mut() {
                section.set_uniform_biome(biome_id);
            }
        } else if self.climate_2d_y_independent {
            // Nether temperature & vegetation are 2D (`y_scale = 0.0`): evaluate 16 quart columns
            // once instead of `16 sections × 64 = 1,024` times.
            let mut col_biomes = [[0u32; 4]; 4];
            let mut first = u32::MAX;
            let mut uniform = true;
            for bz in 0..4usize {
                let wz = base_wz + (bz as i32) * 4;
                for bx in 0..4usize {
                    let wx = base_wx + (bx as i32) * 4;
                    let pt = ClimatePoint::from_floats(
                        ctx.eval(self.temperature, wx, 0, wz) as f32,
                        ctx.eval(self.vegetation, wx, 0, wz) as f32,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                    );
                    let b = nether_climate.sample(pt);
                    if first == u32::MAX {
                        first = b;
                    } else if b != first {
                        uniform = false;
                    }
                    chunk_biome_mask.insert(b);
                    col_biomes[bz][bx] = b;
                }
            }
            for section in chunk.sections_mut() {
                section.set_uniform_biome(first);
                if !uniform {
                    for by in 0..4usize {
                        for bz in 0..4usize {
                            for bx in 0..4usize {
                                let b = col_biomes[bz][bx];
                                if b != first {
                                    section.set_biome(bx, by, bz, b);
                                }
                            }
                        }
                    }
                }
            }
        } else {
            for (sec_idx, section) in chunk.sections_mut().iter_mut().enumerate() {
                let sec_base_y = min_y + (sec_idx as i32) * 16;
                for by in 0..4 {
                    let wy = sec_base_y + (by as i32) * 4;
                    for bz in 0..4 {
                        let wz = base_wz + (bz as i32) * 4;
                        for bx in 0..4 {
                            let wx = base_wx + (bx as i32) * 4;
                            let pt = ClimatePoint::from_floats(
                                ctx.eval(self.temperature, wx, wy, wz) as f32,
                                ctx.eval(self.vegetation, wx, wy, wz) as f32,
                                0.0,
                                0.0,
                                0.0,
                                0.0,
                            );
                            let b = nether_climate.sample(pt);
                            chunk_biome_mask.insert(b);
                            section.set_biome(bx, by, bz, b);
                        }
                    }
                }
            }
        }

        // 2. Pass 1 (`doFill`)
        let mut world_surface = [[min_y; 16]; 16];
        let mut any_non_air = false;
        if let Some(fast) = self.fast_final_density {
            let cxz = usize::from(fast.cell_xz);
            let cy = usize::from(fast.cell_y);
            let nx_cells = 16 / cxz;
            let nz_cells = 16 / cxz;
            let ny_cells = height_usize.div_ceil(cy);
            let has_beard = fast.has_beardifier && ctx.has_beardifiers();
            let inv_xz = 1.0f32 / (cxz as f32);
            let inv_y = 1.0f32 / (cy as f32);

            for gy in (0..ny_cells).rev() {
                let cell_y_min = min_y + (gy * cy) as i32;
                let y_span = (max_y - cell_y_min + 1).clamp(0, cy as i32) as usize;
                let cell_top_y = cell_y_min + (y_span as i32) - 1;

                for gz in 0..nz_cells {
                    let cell_z = gz * cxz;
                    for gx in 0..nx_cells {
                        let cell_x = gx * cxz;
                        let corners = ctx.ensure_cell_corners(
                            fast.slot,
                            fast.input,
                            fast.cell_xz,
                            fast.cell_y,
                            gx,
                            gy,
                            gz,
                        );
                        // Pure air cell above sea level (covers open Nether caverns & End void).
                        if !has_beard
                            && cell_y_min >= self.sea_level
                            && corners.iter().all(|&v| v < -1e-4)
                        {
                            continue;
                        }
                        // Pure solid cell (`default_block` = netherrack / end_stone, non-fluid).
                        if !has_beard && corners.iter().all(|&v| v > 1e-4) {
                            any_non_air = true;
                            let rel_base = (cell_y_min - chunk.min_y()) as usize;
                            let sec_idx = rel_base >> 4;
                            let ly0 = rel_base & 15;
                            if sec_idx < chunk.sections().len() && ly0 + y_span <= 16 {
                                let sec = &mut chunk.sections_mut()[sec_idx];
                                for dz in 0..cxz {
                                    let lz = cell_z + dz;
                                    for dx in 0..cxz {
                                        let lx = cell_x + dx;
                                        if world_surface[lz][lx] == min_y {
                                            world_surface[lz][lx] = cell_top_y;
                                        }
                                        for dy in 0..y_span {
                                            sec.set_fresh_non_fluid(
                                                lx,
                                                ly0 + dy,
                                                lz,
                                                self.default_block,
                                            );
                                        }
                                    }
                                }
                            } else {
                                for dz in 0..cxz {
                                    let lz = cell_z + dz;
                                    for dx in 0..cxz {
                                        let lx = cell_x + dx;
                                        if world_surface[lz][lx] == min_y {
                                            world_surface[lz][lx] = cell_top_y;
                                        }
                                        for dy in 0..y_span {
                                            chunk.set_block(
                                                lx,
                                                cell_y_min + dy as i32,
                                                lz,
                                                self.default_block,
                                            );
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        // Pure submerged fluid cell (e.g. Nether lava ocean `y < 32`).
                        if !has_beard
                            && self.default_fluid != 0
                            && cell_top_y < self.sea_level
                            && corners.iter().all(|&v| v < -1e-4)
                        {
                            any_non_air = true;
                            for dz in 0..cxz {
                                let lz = cell_z + dz;
                                for dx in 0..cxz {
                                    let lx = cell_x + dx;
                                    if world_surface[lz][lx] == min_y {
                                        world_surface[lz][lx] = cell_top_y;
                                    }
                                    for dy in 0..y_span {
                                        chunk.set_block(
                                            lx,
                                            cell_y_min + dy as i32,
                                            lz,
                                            self.default_fluid,
                                        );
                                    }
                                }
                            }
                            continue;
                        }

                        let [c000, c001, c100, c101, c010, c011, c110, c111] = corners;
                        for dz in 0..cxz {
                            let lz = cell_z + dz;
                            let wz = base_wz + lz as i32;
                            let fz = (dz as f32) * inv_xz;
                            let l0 = c000 + fz * (c001 - c000);
                            let r0 = c100 + fz * (c101 - c100);
                            let l1 = c010 + fz * (c011 - c010);
                            let r1 = c110 + fz * (c111 - c110);
                            for dx in 0..cxz {
                                let lx = cell_x + dx;
                                let wx = base_wx + lx as i32;
                                let fx = (dx as f32) * inv_xz;
                                let v0 = l0 + fx * (r0 - l0);
                                let v1 = l1 + fx * (r1 - l1);
                                let step = (v1 - v0) * inv_y;
                                let mut col_vals = [0.0f32; 16];
                                let mut val = v0;
                                for slot in &mut col_vals[..y_span] {
                                    *slot = val;
                                    val += step;
                                }
                                for dy in (0..y_span).rev() {
                                    let y = cell_y_min + dy as i32;
                                    let sq = squeeze_f32(col_vals[dy]);
                                    let density = if has_beard {
                                        f64::from(
                                            (f64::from(sq)
                                                + f64::from(ctx.beardifier_at(wx, y, wz)))
                                                as f32,
                                        )
                                    } else {
                                        f64::from(sq)
                                    };
                                    let state = if density > 0.0 {
                                        self.default_block
                                    } else if y < self.sea_level {
                                        self.default_fluid
                                    } else {
                                        0
                                    };
                                    if state != 0 {
                                        any_non_air = true;
                                        chunk.set_block(lx, y, lz, state);
                                        if world_surface[lz][lx] == min_y {
                                            world_surface[lz][lx] = y;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            for lz in 0..16usize {
                let wz = base_wz + lz as i32;
                for lx in 0..16usize {
                    let wx = base_wx + lx as i32;
                    for dy in (0..height_usize).rev() {
                        let y = min_y + dy as i32;
                        let density = ctx.eval(self.final_density, wx, y, wz);
                        let state = if density > 0.0 {
                            self.default_block
                        } else if y < self.sea_level {
                            self.default_fluid
                        } else {
                            0
                        };
                        if state != 0 {
                            any_non_air = true;
                            chunk.set_block(lx, y, lz, state);
                            if world_surface[lz][lx] == min_y {
                                world_surface[lz][lx] = y;
                            }
                        }
                    }
                }
            }
        }

        // 3. Pass 2 (`MaterialSystem.buildSurface`): skip completely for dimensions whose
        //    material rule is an unconditional `default_block` (e.g. `minecraft:end`) or empty void.
        if self.material_rules_noop || !any_non_air {
            return;
        }
        // MaterialSystem evaluates biome conditions through BiomeManager. Its
        // jittered nearest quart can be one cell beyond any horizontal edge.
        let zoom_seed = obfuscate_seed_sha256(seed);
        let mut surface_biomes = [[0u32; 6]; 6];
        let zoom_nether = !is_end && self.climate_2d_y_independent;
        if zoom_nether {
            for (z, row) in surface_biomes.iter_mut().enumerate() {
                for (x, biome) in row.iter_mut().enumerate() {
                    *biome = if (1..=4).contains(&x) && (1..=4).contains(&z) {
                        chunk.sections()[0].get_biome(x - 1, 0, z - 1)
                    } else {
                        let wx = base_wx + (x as i32 - 1) * 4;
                        let wz = base_wz + (z as i32 - 1) * 4;
                        let id = nether_climate.sample(ClimatePoint::from_floats(
                            ctx.eval(self.temperature, wx, 0, wz) as f32,
                            ctx.eval(self.vegetation, wx, 0, wz) as f32,
                            0.0,
                            0.0,
                            0.0,
                            0.0,
                        ));
                        chunk_biome_mask.insert(id);
                        id
                    };
                }
            }
        }
        let mixed = zoom_nether
            && surface_biomes
                .iter()
                .flatten()
                .any(|&b| b != surface_biomes[0][0]);
        let noise_random = VanillaPositionalRandom::from_world_seed(seed, self.use_legacy_random);
        let mut stone_depth_below_col = vec![0i32; height_usize];
        let mut col_states = vec![0u32; height_usize];
        for lz in 0..16usize {
            let wz = base_wz + lz as i32;
            for lx in 0..16usize {
                let wx = base_wx + lx as i32;
                let top_dy = ((world_surface[lz][lx] - min_y) as usize).min(height_usize - 1);
                if top_dy == 0 && chunk.get_block(lx, min_y, lz) == 0 {
                    continue;
                }
                let h_n = world_surface[lz.saturating_sub(1)][lx];
                let h_s = world_surface[(lz + 1).min(15)][lx];
                let h_w = world_surface[lz][lx.saturating_sub(1)];
                let h_e = world_surface[lz][(lx + 1).min(15)];
                let steep = (h_s - h_n).abs() >= 4 || (h_e - h_w).abs() >= 4;

                let surface_noise_val = self.arena.noises[self.surface_noise as usize].sample(
                    f64::from(wx),
                    0.0,
                    f64::from(wz),
                );
                let surface_depth =
                    (surface_noise_val * 2.75 + 3.0 + noise_random.at(wx, 0, wz).next_f64() * 0.25)
                        as i32;
                let surface_secondary = self.arena.noises[self.surface_secondary_noise as usize]
                    .sample(f64::from(wx), 0.0, f64::from(wz));

                let mut below_run = 0i32;
                for dy in 0..=top_dy {
                    let y = min_y + dy as i32;
                    let st = chunk.get_block(lx, y, lz);
                    col_states[dy] = st;
                    let is_solid = st != 0 && !regs.is_fluid_state(st);
                    if is_solid {
                        below_run += 1;
                        stone_depth_below_col[dy] = below_run;
                    } else {
                        below_run = 0;
                        stone_depth_below_col[dy] = 0;
                    }
                }

                let mut zoom = mixed.then(|| BiomeZoomColumn::new(zoom_seed, wx, wz));
                let mut stone_depth_above = 0i32;
                let mut water_height = i32::MIN;
                for dy in (0..=top_dy).rev() {
                    let y = min_y + dy as i32;
                    let old = col_states[dy];
                    if old == 0 {
                        stone_depth_above = 0;
                        water_height = i32::MIN;
                    } else if regs.is_fluid_state(old) {
                        if water_height == i32::MIN {
                            water_height = y + 1;
                        }
                    } else {
                        stone_depth_above += 1;
                        let sec_idx = dy >> 4;
                        let surf_ctx = SurfaceContext {
                            x: wx,
                            y,
                            z: wz,
                            stone_depth_above,
                            stone_depth_below: stone_depth_below_col[dy],
                            water_height,
                            surface_depth,
                            surface_secondary,
                            preliminary_surface: 0,
                            steep,
                            biome_id: 0,
                        };
                        let evaluated = {
                            let sections = chunk.sections();
                            let mut get_biome = |_: &mut ChunkDensityContext<'_>| {
                                if let Some(column) = &mut zoom {
                                    let (qx, _, qz) = column.quart_at_y(y);
                                    surface_biomes[(qz - pos.z * 4 + 1) as usize]
                                        [(qx - pos.x * 4 + 1) as usize]
                                } else {
                                    sections[sec_idx].get_biome(lx >> 2, (dy & 15) >> 2, lz >> 2)
                                }
                            };
                            self.material_rules.evaluate_lazy_biome(
                                &surf_ctx,
                                ctx,
                                Some(&chunk_biome_mask),
                                &mut get_biome,
                            )
                        };
                        if let Some(new_state) = evaluated
                            && new_state != old
                        {
                            chunk.set_block(lx, y, lz, new_state);
                        }
                    }
                }
            }
        }
    }
}

fn default_state(name: &str) -> u32 {
    GameRegistries::global().block_state_id(name).unwrap_or(0)
}

fn biome_id_or_zero(name: &str) -> u32 {
    let regs = GameRegistries::global();
    Identifier::parse(name)
        .ok()
        .and_then(|id| regs.biomes.id_of(&id))
        .unwrap_or(0)
}

/// Deterministic 3D Perlin noise generator for `minecraft:the_nether`.
pub struct NetherChunkGenerator {
    seed: i64,
    min_y: i32,
    section_count: usize,
    roof_y: i32,
    sea_level: i32,
    terrain_noise: OctaveNoise,
    detail_noise: OctaveNoise,
    bedrock: u32,
    default_block: u32,
    default_fluid: u32,
    soul_sand: u32,
    gravel: u32,
    nether_quartz_ore: u32,
    glowstone: u32,
    biome_nether_wastes: u32,
    vanilla_pipeline: Option<Arc<VanillaDimensionPipeline>>,
}

impl NetherChunkGenerator {
    pub fn new(seed: i64, dim_type: &DimensionTypeDef, settings: &DimensionNoiseSettings) -> Self {
        let s = seed as u64;
        Self {
            seed,
            min_y: dim_type.min_y,
            section_count: dim_type.section_count(),
            roof_y: (settings.min_y + settings.height - 1).clamp(64, dim_type.max_y() - 1),
            sea_level: settings.sea_level,
            terrain_noise: OctaveNoise::new(
                (s ^ 0xA1B2_C3D4_E5F6_0123) as i64,
                -5,
                &[1.0, 0.5, 0.25],
            ),
            detail_noise: OctaveNoise::new((s ^ 0x1234_5678_9ABC_DEF0) as i64, -3, &[1.0, 0.5]),
            bedrock: default_state("minecraft:bedrock"),
            default_block: default_state(&settings.default_block),
            default_fluid: default_state(&settings.default_fluid),
            soul_sand: default_state("minecraft:soul_sand"),
            gravel: default_state("minecraft:gravel"),
            nether_quartz_ore: default_state("minecraft:nether_quartz_ore"),
            glowstone: default_state("minecraft:glowstone"),
            biome_nether_wastes: biome_id_or_zero("minecraft:nether_wastes"),
            vanilla_pipeline: None,
        }
    }

    pub fn with_vanilla_density_pipeline(mut self, data_dir: &Path) -> Self {
        match VanillaDimensionPipeline::load(self.seed, data_dir, "nether") {
            Ok(pipe) => self.vanilla_pipeline = Some(Arc::new(pipe)),
            Err(err) => tracing::warn!(
                path = %data_dir.display(),
                error = %err,
                "failed to load vanilla Nether 3D pipeline; falling back to legacy noise"
            ),
        }
        self
    }
}

impl ChunkGenerator for NetherChunkGenerator {
    fn terrain_radius(&self) -> i32 {
        if self.vanilla_pipeline.is_some() {
            2
        } else {
            0
        }
    }

    fn generate_terrain(&self, pos: ChunkPos) -> Chunk {
        if let Some(pipe) = &self.vanilla_pipeline {
            let mut c = Chunk::new_empty(pos, self.min_y, self.section_count);
            c.set_has_skylight(false);
            pipe.fill_chunk(self.seed, pos, &mut c, false);
            super::carver::apply_nether_carvers(
                self.seed,
                pos,
                pipe.noise_min_y,
                pipe.noise_height,
                pipe.sea_level,
                pipe.default_fluid,
                &mut c,
            );
            return c;
        }
        self.generate_chunk(pos)
    }

    fn generate_chunk_with_terrain(
        &self,
        pos: ChunkPos,
        get_terrain: &dyn Fn(ChunkPos) -> std::sync::Arc<Chunk>,
    ) -> Chunk {
        if let Some(pipe) = &self.vanilla_pipeline {
            let mut grid: Vec<Chunk> = Vec::with_capacity(25);
            for dz in -2..=2 {
                for dx in -2..=2 {
                    let cp = ChunkPos::new(pos.x + dx, pos.z + dz);
                    grid.push((*get_terrain(cp)).clone());
                }
            }
            super::nether_vegetation::apply_basalt_pillars(
                self.seed,
                pos,
                pipe.noise_min_y,
                pipe.noise_height,
                &mut grid,
            );
            super::nether_fortress::apply_nether_fortresses(
                self.seed,
                pos,
                pipe.noise_min_y,
                pipe.noise_height,
                &mut grid,
            );
            pipe.ore_features.apply_nether_ores(
                self.seed,
                pos,
                pipe.noise_min_y,
                pipe.noise_height,
                &mut grid,
            );
            super::nether_vegetation::apply_nether_vegetation(
                self.seed,
                pos,
                pipe.noise_min_y,
                pipe.noise_height,
                &mut grid,
            );
            return grid.swap_remove(12);
        }
        self.generate_chunk(pos)
    }

    fn supports_staged_decoration(&self) -> bool {
        self.vanilla_pipeline.is_some()
    }

    fn decorate_single_chunk(
        &self,
        pos: ChunkPos,
        grid_3x3: &mut [Chunk],
        _world_surface_wg: &[i32],
        ocean_floor_wg: &[i32],
    ) {
        if let Some(pipe) = &self.vanilla_pipeline {
            super::nether_vegetation::apply_basalt_pillars(
                self.seed,
                pos,
                pipe.noise_min_y,
                pipe.noise_height,
                grid_3x3,
            );
            super::nether_fortress::apply_nether_fortresses_single_chunk(
                self.seed,
                pos,
                pipe.noise_min_y,
                pipe.noise_height,
                grid_3x3,
            );
            pipe.ore_features.apply_nether_ores_single_chunk(
                self.seed,
                pos,
                pipe.noise_min_y,
                pipe.noise_height,
                grid_3x3,
                ocean_floor_wg,
            );
            super::nether_vegetation::apply_nether_vegetation_single_chunk(
                self.seed,
                pos,
                pipe.noise_min_y,
                pipe.noise_height,
                grid_3x3,
            );
        }
    }

    fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
        if self.vanilla_pipeline.is_some() {
            if self.terrain_radius_at(pos) == 0 {
                return self.generate_terrain(pos);
            }
            return self.generate_chunk_with_terrain(pos, &|cp| {
                std::sync::Arc::new(self.generate_terrain(cp))
            });
        }
        let mut chunk = Chunk::new_empty(pos, self.min_y, self.section_count);
        chunk.set_has_skylight(false);
        let base_x = pos.x * 16;
        let base_z = pos.z * 16;

        // Fill biome palette across all sections
        for sec in chunk.sections_mut() {
            for bx in 0..4 {
                for by in 0..4 {
                    for bz in 0..4 {
                        sec.set_biome(bx, by, bz, self.biome_nether_wastes);
                    }
                }
            }
        }

        let roof = self.roof_y;
        for lx in 0..16 {
            let wx = base_x + lx as i32;
            for lz in 0..16 {
                let wz = base_z + lz as i32;
                let floor_bedrock = (coord_hash(self.seed, wx, 0, wz) % 4) as i32 + 1;
                let roof_bedrock = roof - (coord_hash(self.seed, wx, 127, wz) % 4) as i32;

                // Ensure a safe spawn clearing around (0, 64, 0)
                let near_origin = (-4..=4).contains(&wx) && (-4..=4).contains(&wz);

                for y in self.min_y..=roof {
                    let state = if y < self.min_y + floor_bedrock || y >= roof_bedrock {
                        self.bedrock
                    } else if near_origin {
                        if y <= 63 || y >= roof - 6 {
                            self.default_block
                        } else {
                            0
                        }
                    } else {
                        // 3D cavern density: solid near floor and ceiling, hollow in middle
                        let mid = (roof as f64) * 0.5;
                        let dist_from_mid = ((y as f64) - mid).abs() / mid;
                        let bias = (dist_from_mid * dist_from_mid) * 1.4 - 0.55;
                        let n = self.terrain_noise.sample3d(
                            wx as f64 * 0.75,
                            y as f64 * 1.5,
                            wz as f64 * 0.75,
                        ) * 0.65;
                        let density = bias + n;

                        if density > 0.0 {
                            let h = coord_hash(self.seed, wx, y, wz);
                            if y <= self.sea_level + 3
                                && self.detail_noise.sample2d(wx as f64, wz as f64) > 0.35
                            {
                                if (h & 1) == 0 {
                                    self.soul_sand
                                } else {
                                    self.gravel
                                }
                            } else if h.is_multiple_of(97) {
                                self.nether_quartz_ore
                            } else if y > roof - 20 && h.is_multiple_of(131) {
                                self.glowstone
                            } else {
                                self.default_block
                            }
                        } else if y < self.sea_level {
                            self.default_fluid
                        } else {
                            0
                        }
                    };

                    if state != 0 {
                        let _ = chunk.set_block(lx, y, lz, state);
                    }
                }
            }
        }

        chunk.mark_clean();
        chunk
    }
}

/// Deterministic 10 obsidian pillar specs `(center_x, center_z, radius, top_y)` placed around
/// `(0, 0)` at radius `42` in `minecraft:the_end` (matching vanilla `SpikeFeature`).
pub fn end_pillar_specs(seed: i64) -> [(i32, i32, i32, i32); 10] {
    let mut order = [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    let mut s = (seed as u64) ^ 0xE1D0_5B1C_CAFE_1234;
    for i in (1..10).rev() {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let j = ((s >> 33) as usize) % (i + 1);
        order.swap(i, j);
    }
    let mut specs = [(0, 0, 2, 76); 10];
    for (i, &height_idx) in order.iter().enumerate() {
        let angle = 2.0 * std::f64::consts::PI * (i as f64) / 10.0;
        let cx = (42.0 * angle.cos()).round() as i32;
        let cz = (42.0 * angle.sin()).round() as i32;
        let radius = 2 + (height_idx as i32) / 3;
        let top_y = 76 + (height_idx as i32) * 3;
        specs[i] = (cx, cz, radius, top_y);
    }
    specs
}

/// Deterministic floating-island generator for `minecraft:the_end`.
pub struct EndChunkGenerator {
    seed: i64,
    min_y: i32,
    section_count: usize,
    island_noise: OctaveNoise,
    default_block: u32,
    obsidian: u32,
    bedrock: u32,
    biome_the_end: u32,
    vanilla_pipeline: Option<Arc<VanillaDimensionPipeline>>,
}

impl EndChunkGenerator {
    pub fn new(seed: i64, dim_type: &DimensionTypeDef, settings: &DimensionNoiseSettings) -> Self {
        let s = seed as u64;
        Self {
            seed,
            min_y: dim_type.min_y,
            section_count: dim_type.section_count(),
            island_noise: OctaveNoise::new(
                (s ^ 0xE1D0_5EED_CAFE_BABE) as i64,
                -6,
                &[1.0, 0.5, 0.25],
            ),
            default_block: default_state(&settings.default_block),
            obsidian: default_state("minecraft:obsidian"),
            bedrock: default_state("minecraft:bedrock"),
            biome_the_end: biome_id_or_zero("minecraft:the_end"),
            vanilla_pipeline: None,
        }
    }

    pub fn with_vanilla_density_pipeline(mut self, data_dir: &Path) -> Self {
        match VanillaDimensionPipeline::load(self.seed, data_dir, "end") {
            Ok(pipe) => self.vanilla_pipeline = Some(Arc::new(pipe)),
            Err(err) => tracing::warn!(
                path = %data_dir.display(),
                error = %err,
                "failed to load vanilla End 3D pipeline; falling back to legacy noise"
            ),
        }
        self
    }
}

impl ChunkGenerator for EndChunkGenerator {
    fn terrain_radius(&self) -> i32 {
        if self.vanilla_pipeline.is_some() {
            1
        } else {
            0
        }
    }

    #[inline]
    fn terrain_radius_at(&self, pos: ChunkPos) -> i32 {
        if self.vanilla_pipeline.is_some()
            && i64::from(pos.x) * i64::from(pos.x) + i64::from(pos.z) * i64::from(pos.z) > 4000
        {
            1
        } else {
            0
        }
    }

    fn generate_terrain(&self, pos: ChunkPos) -> Chunk {
        if let Some(pipe) = &self.vanilla_pipeline {
            let mut chunk = Chunk::new_empty(pos, self.min_y, self.section_count);
            chunk.set_has_skylight(false);
            pipe.fill_chunk(self.seed, pos, &mut chunk, true);
            return chunk;
        }
        self.generate_chunk(pos)
    }

    fn generate_chunk_with_terrain(
        &self,
        pos: ChunkPos,
        get_terrain: &dyn Fn(ChunkPos) -> std::sync::Arc<Chunk>,
    ) -> Chunk {
        if self.vanilla_pipeline.is_some() {
            // Outer End islands (`cx^2 + cz^2 > 4096`) can have chorus plants spilling across
            // adjacent chunks (`maxHorizontalSpread = 8`), so decorate on a 3x3 chunk grid.
            let dist_sq = i64::from(pos.x) * i64::from(pos.x) + i64::from(pos.z) * i64::from(pos.z);
            if dist_sq > 4000 {
                let mut grid: Vec<Chunk> = Vec::with_capacity(9);
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        let cp = ChunkPos::new(pos.x + dx, pos.z + dz);
                        grid.push((*get_terrain(cp)).clone());
                    }
                }
                place_end_chorus_plants(self.seed, pos, &mut grid);
                return grid.swap_remove(4);
            }
            return (*get_terrain(pos)).clone();
        }
        self.generate_chunk(pos)
    }

    fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
        if self.vanilla_pipeline.is_some() {
            if self.terrain_radius_at(pos) == 0 {
                return self.generate_terrain(pos);
            }
            return self.generate_chunk_with_terrain(pos, &|cp| {
                std::sync::Arc::new(self.generate_terrain(cp))
            });
        }
        let mut chunk = Chunk::new_empty(pos, self.min_y, self.section_count);
        chunk.set_has_skylight(false);
        let base_x = pos.x * 16;
        let base_z = pos.z * 16;

        for sec in chunk.sections_mut() {
            for bx in 0..4 {
                for by in 0..4 {
                    for bz in 0..4 {
                        sec.set_biome(bx, by, bz, self.biome_the_end);
                    }
                }
            }
        }

        for lx in 0..16 {
            let wx = base_x + lx as i32;
            for lz in 0..16 {
                let wz = base_z + lz as i32;
                let dist = ((wx as f64).hypot(wz as f64)).max(0.0);

                // Safe obsidian arrival platform at (0, 64, 0)
                if (-2..=2).contains(&wx) && (-2..=2).contains(&wz) {
                    let _ = chunk.set_block(lx, 64, lz, self.obsidian);
                }

                // Main central End island (r <= 72) or outer islands (r >= 256)
                let height_val: f64 = if dist <= 72.0 {
                    let falloff = 1.0 - (dist / 72.0).powi(2);
                    let n = self.island_noise.sample2d(wx as f64, wz as f64) * 0.25;
                    falloff + n
                } else if dist >= 256.0 {
                    self.island_noise.sample2d(wx as f64 * 0.6, wz as f64 * 0.6) - 0.15
                } else {
                    -1.0
                };

                if height_val > 0.05 {
                    let top_y = (56.0 + height_val * 10.0).round() as i32;
                    let bottom_y = (56.0 - height_val * 18.0).round().max(12.0) as i32;
                    for y in bottom_y..=top_y {
                        if y == 64 && (-2..=2).contains(&wx) && (-2..=2).contains(&wz) {
                            continue;
                        }
                        let _ = chunk.set_block(lx, y, lz, self.default_block);
                    }
                }
            }
        }

        // Stamp 10 obsidian pillars with bedrock crystal caps
        let pillars = end_pillar_specs(self.seed);
        for &(px, pz, pr, top_y) in &pillars {
            if px + pr < base_x
                || px - pr > base_x + 15
                || pz + pr < base_z
                || pz - pr > base_z + 15
            {
                continue;
            }
            for lx in 0..16 {
                let wx = base_x + lx as i32;
                let dx = wx - px;
                for lz in 0..16 {
                    let wz = base_z + lz as i32;
                    let dz = wz - pz;
                    if dx * dx + dz * dz <= pr * pr {
                        for y in 48..top_y {
                            let _ = chunk.set_block(lx, y, lz, self.obsidian);
                        }
                        if dx == 0 && dz == 0 {
                            let _ = chunk.set_block(lx, top_y, lz, self.bedrock);
                        }
                    }
                }
            }
        }

        // Central unlit bedrock exit fountain frame around (0, 62..=66, 0)
        if base_x <= 3 && base_x + 15 >= -3 && base_z <= 3 && base_z + 15 >= -3 {
            for lx in 0..16 {
                let wx = base_x + lx as i32;
                for lz in 0..16 {
                    let wz = base_z + lz as i32;
                    let d2 = wx * wx + wz * wz;
                    if d2 <= 9 && !(wx == 0 && wz == 0) {
                        let _ = chunk.set_block(lx, 62, lz, self.bedrock);
                    }
                    if (5..=10).contains(&d2) {
                        let _ = chunk.set_block(lx, 63, lz, self.bedrock);
                    }
                    if wx == 0 && wz == 0 {
                        for y in 62..=66 {
                            if y != 64 {
                                let _ = chunk.set_block(lx, y, lz, self.bedrock);
                            }
                        }
                    }
                }
            }
        }

        chunk.mark_clean();
        chunk
    }
}

/// Exact Paper 26.3 `ChorusPlantFeature` + `ChorusFlowerBlock.generatePlant` over a 3x3 chunk grid
/// centered on `center_pos` (index 4).
fn place_end_chorus_plants(seed: i64, center_pos: ChunkPos, grid: &mut [Chunk]) {
    let end_highlands = biome_id_or_zero("minecraft:end_highlands");
    let end_stone = default_state("minecraft:end_stone");
    let chorus_flower_age5 = BlockStateTable::global()
        .state_id(
            "minecraft:chorus_flower",
            &[("age".to_owned(), "5".to_owned())],
        )
        .unwrap_or_else(|| default_state("minecraft:chorus_flower"));
    let regs = GameRegistries::global();
    let plant_range = regs
        .block_state_range("minecraft:chorus_plant")
        .map(|(f, c, _)| (f, f + c))
        .unwrap_or((0, 0));
    let flower_range = regs
        .block_state_range("minecraft:chorus_flower")
        .map(|(f, c, _)| (f, f + c))
        .unwrap_or((0, 0));

    let is_chorus_plant = |st: u32| st >= plant_range.0 && st < plant_range.1;
    let is_chorus_flower = |st: u32| st >= flower_range.0 && st < flower_range.1;
    let connects = |st: u32, is_down: bool| {
        is_chorus_plant(st) || is_chorus_flower(st) || (is_down && st == end_stone)
    };

    let min_cx = center_pos.x - 1;
    let min_cz = center_pos.z - 1;
    let get_block = |grid: &[Chunk], wx: i32, wy: i32, wz: i32| -> u32 {
        if !(0..256).contains(&wy) {
            return 0;
        }
        let cx = wx.div_euclid(16) - min_cx;
        let cz = wz.div_euclid(16) - min_cz;
        if !(0..3).contains(&cx) || !(0..3).contains(&cz) {
            return 0;
        }
        grid[(cz * 3 + cx) as usize].get_block(
            wx.rem_euclid(16) as usize,
            wy,
            wz.rem_euclid(16) as usize,
        )
    };
    let set_block = |grid: &mut [Chunk], wx: i32, wy: i32, wz: i32, st: u32| {
        if !(0..256).contains(&wy) {
            return;
        }
        let cx = wx.div_euclid(16) - min_cx;
        let cz = wz.div_euclid(16) - min_cz;
        if (0..3).contains(&cx) && (0..3).contains(&cz) {
            grid[(cz * 3 + cx) as usize].set_block(
                wx.rem_euclid(16) as usize,
                wy,
                wz.rem_euclid(16) as usize,
                st,
            );
        }
    };
    let plant_state_at = |grid: &[Chunk], wx: i32, wy: i32, wz: i32| -> u32 {
        let down = connects(get_block(grid, wx, wy - 1, wz), true);
        let up = connects(get_block(grid, wx, wy + 1, wz), false);
        let north = connects(get_block(grid, wx, wy, wz - 1), false);
        let east = connects(get_block(grid, wx + 1, wy, wz), false);
        let south = connects(get_block(grid, wx, wy, wz + 1), false);
        let west = connects(get_block(grid, wx - 1, wy, wz), false);
        let b = |v: bool| if v { "true" } else { "false" }.to_owned();
        BlockStateTable::global()
            .state_id(
                "minecraft:chorus_plant",
                &[
                    ("down".to_owned(), b(down)),
                    ("east".to_owned(), b(east)),
                    ("north".to_owned(), b(north)),
                    ("south".to_owned(), b(south)),
                    ("up".to_owned(), b(up)),
                    ("west".to_owned(), b(west)),
                ],
            )
            .unwrap_or_else(|| default_state("minecraft:chorus_plant"))
    };

    const DIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)]; // NORTH, EAST, SOUTH, WEST
    let all_neighbors_empty =
        |grid: &[Chunk], wx: i32, wy: i32, wz: i32, skip_dir: Option<usize>| -> bool {
            for (i, &(dx, dz)) in DIRS.iter().enumerate() {
                if skip_dir == Some(i) {
                    continue;
                }
                if get_block(grid, wx + dx, wy, wz + dz) != 0 {
                    return false;
                }
            }
            true
        };

    #[allow(clippy::too_many_arguments)]
    fn grow_recursive(
        grid: &mut [Chunk],
        cur: (i32, i32, i32),
        start: (i32, i32, i32),
        rng: &mut WorldgenRandom,
        depth: i32,
        chorus_flower_age5: u32,
        get_block: &dyn Fn(&[Chunk], i32, i32, i32) -> u32,
        set_block: &dyn Fn(&mut [Chunk], i32, i32, i32, u32),
        plant_state_at: &dyn Fn(&[Chunk], i32, i32, i32) -> u32,
        all_neighbors_empty: &dyn Fn(&[Chunk], i32, i32, i32, Option<usize>) -> bool,
    ) {
        let mut height = rng.next_u32_bounded(4) as i32 + 1;
        if depth == 0 {
            height += 1;
        }
        for i in 0..height {
            let ty = cur.1 + i + 1;
            if !all_neighbors_empty(grid, cur.0, ty, cur.2, None) {
                return;
            }
            let st = plant_state_at(grid, cur.0, ty, cur.2);
            set_block(grid, cur.0, ty, cur.2, st);
            let st_below = plant_state_at(grid, cur.0, ty - 1, cur.2);
            set_block(grid, cur.0, ty - 1, cur.2, st_below);
        }

        let mut placed_stem = false;
        if depth < 4 {
            let mut stems = rng.next_u32_bounded(4) as i32;
            if depth == 0 {
                stems += 1;
            }
            for _ in 0..stems {
                let dir_idx = rng.next_u32_bounded(4) as usize;
                let (dx, dz) = DIRS[dir_idx];
                let opp_idx = (dir_idx + 2) % 4;
                let tx = cur.0 + dx;
                let ty = cur.1 + height;
                let tz = cur.2 + dz;
                if (tx - start.0).abs() < 8
                    && (tz - start.2).abs() < 8
                    && get_block(grid, tx, ty, tz) == 0
                    && get_block(grid, tx, ty - 1, tz) == 0
                    && all_neighbors_empty(grid, tx, ty, tz, Some(opp_idx))
                {
                    placed_stem = true;
                    let st = plant_state_at(grid, tx, ty, tz);
                    set_block(grid, tx, ty, tz, st);
                    let st_prev = plant_state_at(grid, cur.0, ty, cur.2);
                    set_block(grid, cur.0, ty, cur.2, st_prev);
                    grow_recursive(
                        grid,
                        (tx, ty, tz),
                        start,
                        rng,
                        depth + 1,
                        chorus_flower_age5,
                        get_block,
                        set_block,
                        plant_state_at,
                        all_neighbors_empty,
                    );
                }
            }
        }

        if !placed_stem {
            set_block(grid, cur.0, cur.1 + height, cur.2, chorus_flower_age5);
        }
    }

    // Iterate 3x3 chunks in sorted (cz, cx) order matching PaperFullWorldgenDump
    for dz in 0..3 {
        for dx in 0..3 {
            let cx = min_cx + dx;
            let cz = min_cz + dz;
            let origin_x = cx * 16;
            let origin_z = cz * 16;
            let mut rng = WorldgenRandom::new_xoroshiro(0);
            let dec_seed = rng.set_decoration_seed(seed, origin_x, origin_z);
            // `minecraft:chorus_plant` is step 9 (VEGETAL_DECORATION), index 0 in end_highlands
            rng.set_feature_seed(dec_seed, 0, 9);

            // Placement: CountPlacement(UniformInt(0, 4)) -> InSquare -> Heightmap(MOTION_BLOCKING) -> BiomeFilter
            let count = rng.next_u32_bounded(5);
            for _ in 0..count {
                let ox = origin_x + rng.next_u32_bounded(16) as i32;
                let oz = origin_z + rng.next_u32_bounded(16) as i32;
                // MOTION_BLOCKING heightmap: y above highest non-air block
                let mut top_y = 0i32;
                for y in (0..128).rev() {
                    if get_block(grid, ox, y, oz) != 0 {
                        top_y = y + 1;
                        break;
                    }
                }
                if top_y <= 0 || top_y >= 128 {
                    continue;
                }
                // BiomeFilter: check biome at (ox, top_y, oz) is end_highlands
                let sec_idx = (top_y >> 4) as usize;
                let c_idx = (dz * 3 + dx) as usize;
                let biome_id = grid[c_idx].sections()[sec_idx].get_biome(
                    ((ox & 15) >> 2) as usize,
                    ((top_y & 15) >> 2) as usize,
                    ((oz & 15) >> 2) as usize,
                );
                if biome_id != end_highlands {
                    continue;
                }
                if get_block(grid, ox, top_y, oz) == 0
                    && get_block(grid, ox, top_y - 1, oz) == end_stone
                {
                    let st = plant_state_at(grid, ox, top_y, oz);
                    set_block(grid, ox, top_y, oz, st);
                    grow_recursive(
                        grid,
                        (ox, top_y, oz),
                        (ox, top_y, oz),
                        &mut rng,
                        0,
                        chorus_flower_age5,
                        &get_block,
                        &set_block,
                        &plant_state_at,
                        &all_neighbors_empty,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::dimension::DimensionTypeRegistry;

    #[test]
    fn nether_generator_produces_16_sections_with_bedrock_floor_and_ceiling() {
        let dim = DimensionTypeDef::nether_default();
        let settings = DimensionNoiseSettings::nether_default();
        let generator = NetherChunkGenerator::new(42, &dim, &settings);
        let chunk = generator.generate_chunk(ChunkPos::new(0, 0));

        assert_eq!(chunk.min_y(), 0);
        assert_eq!(chunk.sections().len(), 16);

        let bedrock = default_state("minecraft:bedrock");
        assert_eq!(chunk.get_block(0, 0, 0), bedrock);
        assert_eq!(chunk.get_block(0, 127, 0), bedrock);
        // Safe clearing around (0, 64, 0)
        assert_eq!(chunk.get_block(0, 64, 0), 0);
    }

    #[test]
    fn end_generator_produces_16_sections_with_main_island_and_obsidian_platform() {
        let dim = DimensionTypeDef::end_default();
        let settings = DimensionNoiseSettings::end_default();
        let generator = EndChunkGenerator::new(42, &dim, &settings);
        let chunk = generator.generate_chunk(ChunkPos::new(0, 0));

        assert_eq!(chunk.min_y(), 0);
        assert_eq!(chunk.sections().len(), 16);

        let obsidian = default_state("minecraft:obsidian");
        let end_stone = default_state("minecraft:end_stone");
        assert_eq!(chunk.get_block(0, 64, 0), obsidian);
        assert_eq!(chunk.get_block(10, 56, 10), end_stone);

        // Void gap chunk at (10, 0) -> x = 160..176 should be completely empty
        let void_chunk = generator.generate_chunk(ChunkPos::new(10, 0));
        assert!(void_chunk.sections().iter().all(|s| s.is_empty()));
    }

    #[test]
    fn loads_nether_and_end_noise_settings_from_vanilla_datapack_if_present() {
        let data_dir = std::path::Path::new("assets/vanilla/26.3/data");
        if !data_dir.exists() {
            return;
        }
        let dims = DimensionTypeRegistry::load_from_datapack(data_dir);
        let nether_settings =
            DimensionNoiseSettings::load_from_datapack(data_dir, "nether").unwrap();
        assert_eq!(nether_settings.sea_level, 32);
        assert_eq!(nether_settings.default_block, "minecraft:netherrack");
        assert_eq!(nether_settings.default_fluid, "minecraft:lava");

        let end_settings = DimensionNoiseSettings::load_from_datapack(data_dir, "end").unwrap();
        assert_eq!(end_settings.sea_level, 0);
        assert_eq!(end_settings.default_block, "minecraft:end_stone");

        let nether_gen = NetherChunkGenerator::new(1337, &dims.nether(), &nether_settings);
        assert_eq!(
            nether_gen
                .generate_chunk(ChunkPos::new(0, 0))
                .sections()
                .len(),
            16
        );
    }
}
