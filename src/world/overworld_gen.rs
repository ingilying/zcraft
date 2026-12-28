#![allow(clippy::needless_range_loop)]
//! Data-driven Overworld terrain, biome, cave, ore, tree, and structure generator
//! (`net.minecraft.world.level.levelgen.NoiseBasedChunkGenerator`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};

use rayon::prelude::*;

use crate::core::{BlockPos, ChunkPos, GameRegistries};

use super::aquifer::{AquiferConfig, AquiferScratch};
use super::chunk::Chunk;
use super::climate::{ClimatePoint, ClimateRTree};
use super::density::{
    BeardifierBox, ChunkDensityContext, DensityArena, DensityDataPack, DensityScratch,
    FastOverworldFinalDensity, FastYGradientPlus2d, NodeId,
};
use super::generator::ChunkGenerator;
use super::jigsaw::{BoundingBox, JigsawPack, StructureStart};
use super::material_rule::{CompiledMaterialRules, MaterialRuleDataPack, SurfaceContext};
use super::noise::{
    BiomeZoomColumn, OctaveNoise, XoroshiroPositionalRandomFactory, biome_manager_quart,
    coord_hash, obfuscate_seed_sha256,
};
use super::ore_feature::OreFeaturePack;
use super::overworld_decor::{BiomeMask, OverworldDecorPack};
use super::stronghold::{self, StrongholdPlacement};
use super::structure::{StructureRegistry, StructureRotation};
use super::worldgen_data::{BiomeRule, OreRule, OverworldDataPack, TreeRule};

type Cell4x8x4 = [[[f32; 8]; 4]; 4];
type Climate2d = (f32, f32, f32, f32, f32);

/// Cached Jigsaw structure start lookup per `(rule_index, cell_x, cell_z)`.
type JigsawCellCache = RwLock<HashMap<(usize, i32, i32), Option<(ChunkPos, Arc<StructureStart>)>>>;

const MAX_JIGSAW_CELL_CACHE: usize = 16_384;

thread_local! {
    static OVERWORLD_DENSITY_SCRATCH: RefCell<(DensityScratch, AquiferScratch)> =
        RefCell::new((DensityScratch::default(), AquiferScratch::default()));
}

#[inline]
fn squeeze_f32(raw: f32) -> f32 {
    let v = raw.clamp(-1.0, 1.0);
    v / 2.0 - v * v * v / 24.0
}

/// Compiled MC 26.3 vanilla density + aquifer + material_rule + 6D ClimateRTree + Jigsaw pipeline.
#[derive(Debug, Clone)]
pub struct VanillaOverworldPipeline {
    arena: Arc<DensityArena>,
    final_density: NodeId,
    fast_final_density: Option<FastOverworldFinalDensity>,
    fast_depth: Option<FastYGradientPlus2d>,
    climate_2d_y_independent: bool,
    temperature: NodeId,
    vegetation: NodeId,
    continents: NodeId,
    erosion: NodeId,
    depth: NodeId,
    ridges: NodeId,
    preliminary_surface: NodeId,
    surface_noise: u16,
    surface_secondary_noise: u16,
    aquifer: Option<AquiferConfig>,
    material_rules: CompiledMaterialRules,
    jigsaw_pack: Arc<JigsawPack>,
    jigsaw_cell_cache: Arc<JigsawCellCache>,
    ore_features: Arc<OreFeaturePack>,
    decor_features: Arc<OverworldDecorPack>,
    spawn_targets: Vec<SpawnTargetPoint>,
}

/// One vanilla `spawn_target` point (`NoiseGeneratorSettings.spawnTarget`): a set of density
/// functions and quantized `Climate.Parameter` intervals used by `NoiseSpawnFinder`.
#[derive(Debug, Clone)]
struct SpawnTargetPoint {
    params: Vec<SpawnTargetParam>,
}

#[derive(Debug, Clone, Copy)]
struct SpawnTargetParam {
    node: NodeId,
    min: i64,
    max: i64,
}

/// Vanilla `Climate.quantizeCoord(float)`: `(long)(coord * 10000.0F)`.
#[inline]
fn quantize_spawn_coord(coord: f32) -> i64 {
    (coord * 10000.0_f32) as i64
}

/// Vanilla `NoiseSpawnFinder.Result`.
#[derive(Debug, Clone, Copy)]
struct SpawnSearchResult {
    location: (i32, i32),
    fitness: i64,
}

impl VanillaOverworldPipeline {
    /// Loads and compiles the full MC 26.3 Overworld density/aquifer/material_rule pipeline
    /// from `data_dir` (e.g. `assets/vanilla/26.3/data`).
    pub fn load(seed: i64, data_dir: &Path) -> Result<Self, String> {
        let ((core_res, jigsaw_pack), (ore_features, decor_features)) = rayon::join(
            || {
                rayon::join(
                    || {
                        let ((df_pack, mat_pack), settings_res) = rayon::join(
                            || {
                                rayon::join(
                                    || DensityDataPack::load_from_datapack(data_dir),
                                    || MaterialRuleDataPack::load_from_datapack(data_dir),
                                )
                            },
                            || {
                                let settings_path = data_dir
                                    .join("minecraft/worldgen/noise_settings/overworld.json");
                                let settings_text = std::fs::read_to_string(&settings_path)
                                    .map_err(|e| {
                                        format!("failed to read {}: {e}", settings_path.display())
                                    })?;
                                serde_json::from_str::<serde_json::Value>(&settings_text)
                                    .map_err(|e| format!("invalid overworld.json: {e}"))
                            },
                        );
                        let settings_json = settings_res?;
                        let mut arena = DensityArena::compile(seed, &df_pack)?;
                        let router = settings_json
                            .get("noise_router")
                            .and_then(serde_json::Value::as_object)
                            .ok_or_else(|| "missing noise_router in overworld.json".to_owned())?;
                        let mut get_router = |key: &str| -> Result<NodeId, String> {
                            let v = router
                                .get(key)
                                .ok_or_else(|| format!("missing noise_router.{key}"))?;
                            arena.compile_inline(seed, &df_pack, v)
                        };
                        let final_density = get_router("final_density")?;
                        let temperature = get_router("temperature")?;
                        let vegetation = get_router("vegetation")?;
                        let continents = get_router("continents")?;
                        let erosion = get_router("erosion")?;
                        let depth = get_router("depth")?;
                        let ridges = get_router("ridges")?;
                        let preliminary_surface = arena
                            .get_named("minecraft:overworld/preliminary_surface_level")
                            .unwrap_or(final_density);
                        let surface_noise =
                            arena.get_or_build_noise(seed, &df_pack, "minecraft:surface");
                        let surface_secondary_noise =
                            arena.get_or_build_noise(seed, &df_pack, "minecraft:surface_secondary");

                        let aquifer = AquiferConfig::compile_from_noise_settings(
                            seed,
                            &df_pack,
                            &mut arena,
                            &settings_json,
                        )?;
                        let rule_id = settings_json
                            .get("material_rule")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("minecraft:overworld");
                        let material_rules = CompiledMaterialRules::compile(
                            seed, -64, 320, rule_id, &mat_pack, &df_pack, &mut arena,
                        )?;
                        let spawn_targets = compile_spawn_targets(&arena, &settings_json);
                        let fast_final_density =
                            arena.match_fast_overworld_final_density(final_density);
                        let fast_depth = arena.match_y_gradient_plus_2d(depth);
                        let climate_2d_y_independent = !arena.depends_on_y(temperature)
                            && !arena.depends_on_y(vegetation)
                            && !arena.depends_on_y(continents)
                            && !arena.depends_on_y(erosion)
                            && !arena.depends_on_y(ridges);
                        Ok::<_, String>((
                            Arc::new(arena),
                            final_density,
                            fast_final_density,
                            fast_depth,
                            climate_2d_y_independent,
                            temperature,
                            vegetation,
                            continents,
                            erosion,
                            depth,
                            ridges,
                            preliminary_surface,
                            surface_noise,
                            surface_secondary_noise,
                            aquifer,
                            material_rules,
                            spawn_targets,
                        ))
                    },
                    || Arc::new(JigsawPack::load_from_datapack(data_dir)),
                )
            },
            || {
                rayon::join(
                    || Arc::new(OreFeaturePack::load_from_datapack(data_dir)),
                    || Arc::new(OverworldDecorPack::load_from_datapack(data_dir)),
                )
            },
        );
        let (
            arena,
            final_density,
            fast_final_density,
            fast_depth,
            climate_2d_y_independent,
            temperature,
            vegetation,
            continents,
            erosion,
            depth,
            ridges,
            preliminary_surface,
            surface_noise,
            surface_secondary_noise,
            aquifer,
            material_rules,
            spawn_targets,
        ) = core_res?;

        Ok(Self {
            arena,
            final_density,
            fast_final_density,
            fast_depth,
            climate_2d_y_independent,
            temperature,
            vegetation,
            continents,
            erosion,
            depth,
            ridges,
            preliminary_surface,
            surface_noise,
            surface_secondary_noise,
            aquifer,
            material_rules,
            jigsaw_pack,
            jigsaw_cell_cache: Arc::new(RwLock::new(HashMap::new())),
            ore_features,
            decor_features,
            spawn_targets,
        })
    }

    /// Vanilla `NoiseBasedChunkGenerator#getOrigin` → `NoiseSpawnFinder.findSpawnPosition`.
    /// Pure density-function/climate sampling (no chunks generated); returns the spawn chunk.
    pub fn find_spawn_chunk(&self) -> ChunkPos {
        if self.spawn_targets.is_empty() {
            return ChunkPos::ZERO;
        }
        let result = self.find_spawn_position();
        ChunkPos::new(result.location.0 >> 4, result.location.1 >> 4)
    }

    /// Vanilla `NoiseSpawnFinder`: starts at `(0, 0)` then runs two radial refinement passes
    /// (maxRadius 2048 / increment 512, then maxRadius 512 / increment 32).
    fn find_spawn_position(&self) -> SpawnSearchResult {
        let mut result = SpawnSearchResult {
            location: (0, 0),
            fitness: self.sample_spawn_fitness(0, 0),
        };
        self.radial_search(&mut result, 2048.0, 512.0);
        self.radial_search(&mut result, 512.0, 32.0);
        result
    }

    fn radial_search(
        &self,
        result: &mut SpawnSearchResult,
        max_radius: f32,
        radius_increment: f32,
    ) {
        let origin = result.location;
        let mut angle = 0.0_f32;
        let mut radius = radius_increment;
        let mut candidates: Vec<(i32, i32)> = Vec::new();
        while radius <= max_radius {
            let x = origin.0 + ((f64::from(angle)).sin() * f64::from(radius)) as i32;
            let z = origin.1 + ((f64::from(angle)).cos() * f64::from(radius)) as i32;
            candidates.push((x, z));
            angle += radius_increment / radius;
            if f64::from(angle) > std::f64::consts::PI * 2.0 {
                angle = 0.0;
                radius += radius_increment;
            }
        }

        // Each candidate's fitness is independent; evaluate in parallel while preserving the
        // original sequential order for strict `<` best updates (exact vanilla tie behaviour).
        let arena = &self.arena;
        let fitnesses: Vec<i64> = candidates
            .par_iter()
            .map_init(
                || ChunkDensityContext::new_point(arena, 0, 16),
                |ctx, &(x, z)| self.sample_spawn_fitness_in(ctx, x, z),
            )
            .collect();

        let mut best = *result;
        for (&(x, z), &fitness) in candidates.iter().zip(fitnesses.iter()) {
            if fitness < best.fitness {
                best.location = (x, z);
                best.fitness = fitness;
            }
        }
        *result = best;
    }

    fn sample_spawn_fitness(&self, block_x: i32, block_z: i32) -> i64 {
        let mut ctx = ChunkDensityContext::new_point(&self.arena, 0, 16);
        self.sample_spawn_fitness_in(&mut ctx, block_x, block_z)
    }

    fn sample_spawn_fitness_in(
        &self,
        ctx: &mut ChunkDensityContext<'_>,
        block_x: i32,
        block_z: i32,
    ) -> i64 {
        // Vanilla `getSpawnPositionAndFitness` evaluates density functions on the quart grid.
        let quart_x = block_x & !3;
        let quart_z = block_z & !3;

        let mut min_fitness = i64::MAX;
        for point in &self.spawn_targets {
            let mut fitness: i64 = 0;
            for param in &point.params {
                let value = quantize_spawn_coord(ctx.eval(param.node, quart_x, 0, quart_z) as f32);
                let above = value.wrapping_sub(param.max);
                let below = param.min.wrapping_sub(value);
                let distance = if above > 0 { above } else { below.max(0) };
                fitness = fitness.wrapping_add(distance.wrapping_mul(distance));
            }
            min_fitness = min_fitness.min(fitness);
        }
        let bx = i64::from(block_x);
        let bz = i64::from(block_z);
        let distance_bias = bx.wrapping_mul(bx).wrapping_add(bz.wrapping_mul(bz));
        min_fitness
            .wrapping_mul(2048_i64 * 2048_i64)
            .wrapping_add(distance_bias)
    }
}

/// Parses `noise_settings.spawn_target` into quantized `SpawnTargetPoint`s.
fn compile_spawn_targets(
    arena: &DensityArena,
    settings_json: &serde_json::Value,
) -> Vec<SpawnTargetPoint> {
    let mut targets = Vec::new();
    let Some(list) = settings_json
        .get("spawn_target")
        .and_then(serde_json::Value::as_array)
    else {
        return targets;
    };
    for point in list {
        let Some(obj) = point.as_object() else {
            continue;
        };
        let mut params = Vec::with_capacity(obj.len());
        for (name, range) in obj {
            let Some(node) = arena.get_named(name) else {
                tracing::warn!(density_function = %name, "unknown spawn_target density function");
                continue;
            };
            let Some(range) = range.as_array() else {
                continue;
            };
            let min = range
                .first()
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(-1.0);
            let max = range
                .get(1)
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(1.0);
            params.push(SpawnTargetParam {
                node,
                min: quantize_spawn_coord(min as f32),
                max: quantize_spawn_coord(max as f32),
            });
        }
        targets.push(SpawnTargetPoint { params });
    }
    targets
}

/// Vanilla Overworld sea level default (`Y = 63`).
pub const OVERWORLD_SEA_LEVEL: i32 = 63;

/// Deterministic data-driven Overworld terrain, biome, cave, ore, tree, and structure generator.
#[derive(Debug, Clone)]
pub struct NoiseChunkGenerator {
    seed: i64,
    zoom_seed: i64,
    min_y: i32,
    section_count: usize,
    sea_level: i32,
    bedrock: u32,
    deepslate: u32,
    cobblestone: u32,
    sand: u32,
    default_block: u32,
    default_fluid: u32,
    continentalness: OctaveNoise,
    erosion: OctaveNoise,
    peaks: OctaveNoise,
    temperature: OctaveNoise,
    humidity: OctaveNoise,
    caves: OctaveNoise,
    ores: Vec<OreRule>,
    trees: Vec<TreeRule>,
    biomes: Vec<BiomeRule>,
    ocean_idx: usize,
    hills_idx: usize,
    desert_idx: usize,
    snowy_idx: usize,
    forest_idx: usize,
    plains_idx: usize,
    structures: Arc<StructureRegistry>,
    vanilla_pipeline: Option<Arc<VanillaOverworldPipeline>>,
    spawn_origin_chunk: OnceLock<ChunkPos>,
    stronghold_placement: Option<StrongholdPlacement>,
    stronghold_positions: OnceLock<Vec<ChunkPos>>,
}

impl NoiseChunkGenerator {
    pub fn new(seed: i64) -> Self {
        Self::from_datapack(
            seed,
            OverworldDataPack::default_fallback(),
            Arc::new(StructureRegistry::empty()),
        )
    }

    pub fn with_structures(seed: i64, structures: Arc<StructureRegistry>) -> Self {
        Self::from_datapack(seed, OverworldDataPack::default_fallback(), structures)
    }

    /// Builds a generator fully driven by vanilla `OverworldDataPack` JSONs and `StructureRegistry`.
    pub fn from_datapack(
        seed: i64,
        pack: OverworldDataPack,
        structures: Arc<StructureRegistry>,
    ) -> Self {
        let regs = GameRegistries::global();
        let b = |name: &str| regs.block_state_id(name).unwrap_or(1);

        let find_biome = |id: &str| pack.biomes.iter().position(|r| r.id == id).unwrap_or(0);
        let plains_idx = find_biome("minecraft:plains");
        let forest_idx = find_biome("minecraft:forest");
        let desert_idx = find_biome("minecraft:desert");
        let snowy_idx = find_biome("minecraft:snowy_plains");
        let hills_idx = find_biome("minecraft:windswept_hills");
        let ocean_idx = find_biome("minecraft:ocean");

        Self {
            seed,
            zoom_seed: obfuscate_seed_sha256(seed),
            min_y: pack.dimension.min_y,
            section_count: pack.dimension.section_count(),
            sea_level: pack.sea_level,
            bedrock: b("minecraft:bedrock"),
            deepslate: b("minecraft:deepslate"),
            cobblestone: b("minecraft:cobblestone"),
            sand: b("minecraft:sand"),
            default_block: pack.default_block,
            default_fluid: pack.default_fluid,
            continentalness: pack.continentalness.build(seed ^ 0x1111_2222_3333_4444),
            erosion: pack.erosion.build(seed ^ 0x2222_3333_4444_5555),
            peaks: pack.ridge.build(seed ^ 0x3333_4444_5555_6666),
            temperature: pack.temperature.build(seed ^ 0x4444_5555_6666_7777),
            humidity: pack.vegetation.build(seed ^ 0x5555_6666_7777_8888),
            caves: pack.cave_entrance.build(seed ^ 0x6666_7777_8888_9999),
            ores: pack.ores,
            trees: pack.trees,
            biomes: pack.biomes,
            ocean_idx,
            hills_idx,
            desert_idx,
            snowy_idx,
            forest_idx,
            plains_idx,
            structures,
            vanilla_pipeline: None,
            spawn_origin_chunk: OnceLock::new(),
            stronghold_placement: None,
            stronghold_positions: OnceLock::new(),
        }
    }

    /// Attaches the full MC 26.3 vanilla `DensityFunction` + `ClimateRTree` + `Aquifer` +
    /// `MaterialRule` 3D pipeline loaded from `data_dir` (e.g. `assets/vanilla/26.3/data`).
    pub fn with_vanilla_density_pipeline(mut self, data_dir: &Path) -> Self {
        self.stronghold_placement = StrongholdPlacement::load(data_dir);
        self.stronghold_positions = OnceLock::new();
        match VanillaOverworldPipeline::load(self.seed, data_dir) {
            Ok(pipeline) => self.vanilla_pipeline = Some(Arc::new(pipeline)),
            Err(err) => tracing::warn!(
                path = %data_dir.display(),
                error = %err,
                "failed to load vanilla 3D density pipeline; falling back to 2D noise generator"
            ),
        }
        self
    }

    pub fn stronghold_positions(&self) -> &[ChunkPos] {
        self.stronghold_positions.get_or_init(|| {
            let Some(placement) = &self.stronghold_placement else {
                return Vec::new();
            };
            let Some(pipe) = &self.vanilla_pipeline else {
                return placement.positions(self.seed, |chunk, _| chunk);
            };
            let height = (self.section_count * 16) as i32;
            let preferred = BiomeMask::from_set(&placement.preferred_biomes);
            let climate = ClimateRTree::overworld();
            // Chunk finalizers can occupy every Rayon worker waiting on this
            // OnceLock. Its initializer must never join work on that same pool.
            // Partition the ordered candidates once and keep each RNG with its ring slot.
            let mut candidates = placement.candidates(self.seed);
            let workers = rayon::current_num_threads()
                .min(std::thread::available_parallelism().map_or(1, usize::from));
            let batch = candidates.len().div_ceil(workers).max(1);
            std::thread::scope(|scope| {
                for group in candidates.chunks_mut(batch) {
                    scope.spawn(|| {
                        let mut ctx =
                            ChunkDensityContext::new_point(&pipe.arena, self.min_y, height);
                        for (chunk, random) in group {
                            let ox = chunk.x * 16 + 8;
                            let oz = chunk.z * 16 + 8;
                            let mut selected = *chunk;
                            let mut found = 0u32;
                            let mut leaf = None;
                            // Preserve exact `(dz, dx)` order so `ClimateRTree::sample_cached`
                            // maintains vanilla's exact tie-breaking leaf preference.
                            for dz in -28..=28 {
                                let z = oz + 4 * dz;
                                for dx in -28..=28 {
                                    let x = ox + 4 * dx;
                                    let biome = climate.sample_cached(
                                        ClimatePoint::from_floats(
                                            ctx.eval(pipe.temperature, x, 0, z) as f32,
                                            ctx.eval(pipe.vegetation, x, 0, z) as f32,
                                            ctx.eval(pipe.continents, x, 0, z) as f32,
                                            ctx.eval(pipe.erosion, x, 0, z) as f32,
                                            ctx.eval(pipe.depth, x, 0, z) as f32,
                                            ctx.eval(pipe.ridges, x, 0, z) as f32,
                                        ),
                                        &mut leaf,
                                    );
                                    if preferred.contains(biome) {
                                        found += 1;
                                        if found == 1 || random.next_u32_bounded(found) == 0 {
                                            selected = BlockPos::new(x, 0, z).chunk_pos();
                                        }
                                    }
                                }
                            }
                            *chunk = selected;
                        }
                    });
                }
            });
            candidates.into_iter().map(|(pos, _)| pos).collect()
        })
    }

    /// Samples the 3D vanilla terrain surface Y at `(wx, wz)` using `preliminary_surface`
    /// and a coarse-to-fine `final_density` scan, reusing `ctx`.
    fn sample_vanilla_surface_y_in(
        &self,
        ctx: &mut ChunkDensityContext<'_>,
        pipe: &VanillaOverworldPipeline,
        wx: i32,
        wz: i32,
    ) -> i32 {
        let height = (self.section_count * 16) as i32;
        let max_y = self.min_y + height - 1;
        ctx.rebase(wx & !15, wz & !15);
        let prelim = ctx.eval(pipe.preliminary_surface, wx, 0, wz).floor() as i32;
        let scan_top = (prelim + 48).clamp(self.min_y, max_y);
        let mut y = scan_top;
        while y >= self.min_y {
            if ctx.eval(pipe.final_density, wx, y, wz) > 0.0 {
                // Refine upward up to 3 blocks to find the exact top solid block
                let mut top = y;
                for up in (y + 1)..=(y + 3).min(scan_top) {
                    if ctx.eval(pipe.final_density, wx, up, wz) > 0.0 {
                        top = up;
                    } else {
                        break;
                    }
                }
                return top;
            }
            y -= 4;
        }
        prelim.clamp(self.min_y, max_y)
    }

    /// Samples the 3D vanilla biome ID string at `(wx, wy, wz)` via `ClimateRTree`, reusing `ctx`.
    fn sample_vanilla_biome_name_in(
        &self,
        ctx: &mut ChunkDensityContext<'_>,
        pipe: &VanillaOverworldPipeline,
        wx: i32,
        wy: i32,
        wz: i32,
    ) -> String {
        ctx.rebase(wx & !15, wz & !15);
        let pt = ClimatePoint::from_floats(
            ctx.eval(pipe.temperature, wx, wy, wz) as f32,
            ctx.eval(pipe.vegetation, wx, wy, wz) as f32,
            ctx.eval(pipe.continents, wx, wy, wz) as f32,
            ctx.eval(pipe.erosion, wx, wy, wz) as f32,
            ctx.eval(pipe.depth, wx, wy, wz) as f32,
            ctx.eval(pipe.ridges, wx, wy, wz) as f32,
        );
        let biome_id = ClimateRTree::overworld().sample(pt);
        GameRegistries::global()
            .biome_name(biome_id)
            .unwrap_or_else(|| "minecraft:plains".to_owned())
    }

    /// NoiseBasedChunkGenerator.getBaseColumn samples a single unmodified column.
    fn base_column(&self, pipe: &VanillaOverworldPipeline, x: i32, z: i32) -> Vec<u32> {
        let height = (self.section_count * 16) as i32;
        let mut ctx = ChunkDensityContext::new(&pipe.arena, x & !15, self.min_y, height, z & !15);
        let mut aquifer = pipe.aquifer.as_ref().map(|aq| {
            aq.create_for_volume(
                self.seed,
                &mut ctx,
                x,
                self.min_y,
                z,
                x,
                self.min_y + height - 1,
                z,
            )
        });
        let mut column = vec![0; height as usize];
        for y in (self.min_y..self.min_y + height).rev() {
            let density = ctx.eval(pipe.final_density, x, y, z);
            column[(y - self.min_y) as usize] = match &mut aquifer {
                Some(aq) => aq
                    .compute_substance(&mut ctx, x, y, z, density)
                    .unwrap_or(self.default_block),
                None if density > 0.0 => self.default_block,
                None if y < self.sea_level => self.default_fluid,
                None => 0,
            };
        }
        column
    }

    /// Generates ONLY the base terrain (biomes + 3D density + aquifer + material surface rules,
    /// without trees/structures/features) for 1:1 parity testing against Paper 26.3's
    /// `NoiseBasedChunkGenerator` (`fillBiomesFromNoise` + `doFill` + `buildSurface`).
    pub fn generate_terrain_chunk(&self, pos: ChunkPos) -> Chunk {
        let Some(pipe) = &self.vanilla_pipeline else {
            return self.generate_chunk(pos);
        };
        let mut chunk = Chunk::new_empty(pos, self.min_y, self.section_count);
        let base_wx = pos.x * 16;
        let base_wz = pos.z * 16;
        let height = (self.section_count * 16) as i32;
        let mut ctx = ChunkDensityContext::new(&pipe.arena, base_wx, self.min_y, height, base_wz);
        let mut aq_scratch = AquiferScratch::default();
        self.fill_vanilla_terrain(
            pos,
            pipe,
            &mut chunk,
            &mut ctx,
            &mut aq_scratch,
            false,
            false,
        );
        chunk
    }

    /// Runs Paper 26.3's exact terrain pipeline (`fillBiomesFromNoise`, `doFill` with
    /// `NoiseBasedAquifer`, `MaterialSystem.buildSurface`, and optional `generateCarvers`) into `chunk`.
    #[allow(clippy::too_many_arguments)]
    fn fill_vanilla_terrain(
        &self,
        pos: ChunkPos,
        pipe: &VanillaOverworldPipeline,
        chunk: &mut Chunk,
        ctx: &mut ChunkDensityContext<'_>,
        aq_scratch: &mut AquiferScratch,
        place_ores: bool,
        run_carvers: bool,
    ) -> ([[i32; 16]; 16], [[usize; 16]; 16]) {
        let base_wx = pos.x * 16;
        let base_wz = pos.z * 16;
        let height = (self.section_count * 16) as i32;
        let max_y = self.min_y + height - 1;
        let height_usize = height as usize;

        // 1. Sample 3D biomes into each section's 4x4x4 container via 6D ClimateRTree
        let climate = ClimateRTree::overworld();
        let mut sec_biome_masks: Vec<BiomeMask> = Vec::with_capacity(self.section_count);
        if pipe.climate_2d_y_independent {
            // Hoist the 5 Y-independent climate noises (+ optional 2D depth offset) across all
            // 96 quart heights per column.
            let mut col_climate = [(0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f64); 16];
            for bz in 0..4usize {
                let wz = base_wz + (bz as i32) * 4;
                for bx in 0..4usize {
                    let wx = base_wx + (bx as i32) * 4;
                    let depth_rhs = pipe
                        .fast_depth
                        .map_or(0.0, |fd| ctx.eval(fd.rhs_2d, wx, 0, wz));
                    col_climate[bz * 4 + bx] = (
                        ctx.eval(pipe.temperature, wx, 0, wz) as f32,
                        ctx.eval(pipe.vegetation, wx, 0, wz) as f32,
                        ctx.eval(pipe.continents, wx, 0, wz) as f32,
                        ctx.eval(pipe.erosion, wx, 0, wz) as f32,
                        ctx.eval(pipe.ridges, wx, 0, wz) as f32,
                        depth_rhs,
                    );
                }
            }
            for (sec_idx, section) in chunk.sections_mut().iter_mut().enumerate() {
                let sec_base_y = self.min_y + (sec_idx as i32) * 16;
                let mut cells = [0u32; 64];
                let mut mask = BiomeMask::default();
                let mut first = u32::MAX;
                let mut uniform = true;
                for by in 0..4usize {
                    let wy = sec_base_y + (by as i32) * 4;
                    for bz in 0..4usize {
                        let wz = base_wz + (bz as i32) * 4;
                        for bx in 0..4usize {
                            let (temp, veg, cont, eros, ridge, depth_rhs) =
                                col_climate[bz * 4 + bx];
                            let depth = match pipe.fast_depth {
                                Some(fd) => fd.eval_at_y(wy, depth_rhs),
                                None => {
                                    let wx = base_wx + (bx as i32) * 4;
                                    ctx.eval(pipe.depth, wx, wy, wz) as f32
                                }
                            };
                            let pt = ClimatePoint::from_floats(temp, veg, cont, eros, depth, ridge);
                            let b = climate.sample(pt);
                            if first == u32::MAX {
                                first = b;
                            } else if b != first {
                                uniform = false;
                            }
                            mask.insert(b);
                            cells[(by << 4) | (bz << 2) | bx] = b;
                        }
                    }
                }
                if uniform {
                    section.set_uniform_biome(first);
                } else {
                    section.set_uniform_biome(first);
                    for by in 0..4usize {
                        for bz in 0..4usize {
                            for bx in 0..4usize {
                                let b = cells[(by << 4) | (bz << 2) | bx];
                                if b != first {
                                    section.set_biome(bx, by, bz, b);
                                }
                            }
                        }
                    }
                }
                sec_biome_masks.push(mask);
            }
        } else {
            for (sec_idx, section) in chunk.sections_mut().iter_mut().enumerate() {
                let sec_base_y = self.min_y + (sec_idx as i32) * 16;
                let mut mask = BiomeMask::default();
                for by in 0..4 {
                    let wy = sec_base_y + (by as i32) * 4;
                    for bz in 0..4 {
                        let wz = base_wz + (bz as i32) * 4;
                        for bx in 0..4 {
                            let wx = base_wx + (bx as i32) * 4;
                            let pt = ClimatePoint::from_floats(
                                ctx.eval(pipe.temperature, wx, wy, wz) as f32,
                                ctx.eval(pipe.vegetation, wx, wy, wz) as f32,
                                ctx.eval(pipe.continents, wx, wy, wz) as f32,
                                ctx.eval(pipe.erosion, wx, wy, wz) as f32,
                                ctx.eval(pipe.depth, wx, wy, wz) as f32,
                                ctx.eval(pipe.ridges, wx, wy, wz) as f32,
                            );
                            let b = climate.sample(pt);
                            mask.insert(b);
                            section.set_biome(bx, by, bz, b);
                        }
                    }
                }
                sec_biome_masks.push(mask);
            }
        }

        // 2. Pass 1 (`doFill`): 3D final_density + exact Paper 26.3 NoiseBasedAquifer
        let mut aquifer = pipe.aquifer.as_ref().map(|aq| {
            aq.create_for_volume_from_scratch(
                aq_scratch,
                ctx,
                base_wx,
                self.min_y,
                base_wz,
                base_wx + 15,
                max_y,
                base_wz + 15,
            )
        });
        let mut world_surface = [[self.min_y; 16]; 16];
        if let Some(fast) = pipe.fast_final_density {
            let ny_cells = height_usize.div_ceil(8);
            let has_beard = ctx.has_beardifiers();
            let skip_above_y = aquifer
                .as_ref()
                .map_or(self.sea_level - 1, |aq| aq.skip_sampling_above_y());
            let noodle_in_dominates = fast.noodle_in_range > 0.5;
            let mut deferred_upper_half_solid: Option<usize> = None;

            for gy in (0..ny_cells).rev() {
                let cell_y_min = self.min_y + (gy * 8) as i32;
                let y_span = (max_y - cell_y_min + 1).clamp(0, 8) as usize;
                let cell_above_aquifer =
                    !has_beard && cell_y_min > skip_above_y && cell_y_min >= self.sea_level;
                let mut slice_solid_mask: u16 = 0;

                for gz in 0..4usize {
                    let cell_z = gz * 4;
                    for gx in 0..4usize {
                        let cell_x = gx * 4;
                        let main_corners = ctx.ensure_cell_corners_4x8x4(
                            fast.main_slot,
                            fast.main_input,
                            gx,
                            gy,
                            gz,
                        );
                        // Pure sky cell above aquifer sampling ceiling: guaranteed air, skip
                        // trilinear math, noodle cave noises, and aquifer lookup.
                        if cell_above_aquifer && main_corners.iter().all(|&v| v < -1e-4) {
                            continue;
                        }

                        let nt_corners = ctx.ensure_cell_corners_4x8x4(
                            fast.noodle_toggle_slot,
                            fast.noodle_toggle_input,
                            gx,
                            gy,
                            gz,
                        );
                        let no_noodle = noodle_in_dominates
                            && nt_corners.iter().all(|&v| {
                                let vf = f64::from(v);
                                vf >= fast.noodle_min_inc && vf < fast.noodle_max_exc - 1e-4
                            });

                        // Pure underground solid cell: guaranteed density > 0.0 -> default_block.
                        if !has_beard && no_noodle && main_corners.iter().all(|&v| v > 1e-4) {
                            let cell_top_y = cell_y_min + (y_span as i32) - 1;
                            for dz in 0..4usize {
                                let lz = cell_z + dz;
                                for dx in 0..4usize {
                                    let lx = cell_x + dx;
                                    if world_surface[lz][lx] == self.min_y {
                                        world_surface[lz][lx] = cell_top_y;
                                    }
                                }
                            }
                            slice_solid_mask |= 1u16 << (gz * 4 + gx);
                            continue;
                        }

                        let main_vals = ChunkDensityContext::interp_cell_4x8x4(main_corners);
                        if no_noodle {
                            for dz in 0..4usize {
                                let lz = cell_z + dz;
                                let wz = base_wz + lz as i32;
                                for dx in 0..4usize {
                                    let lx = cell_x + dx;
                                    let wx = base_wx + lx as i32;
                                    for dy in (0..y_span).rev() {
                                        let y = cell_y_min + dy as i32;
                                        let sq = squeeze_f32(main_vals[dz][dx][dy]);
                                        let density = if has_beard {
                                            f64::from(
                                                (f64::from(sq)
                                                    + f64::from(ctx.beardifier_at(wx, y, wz)))
                                                    as f32,
                                            )
                                        } else {
                                            f64::from(sq)
                                        };
                                        let state = match &mut aquifer {
                                            Some(aq) => aq
                                                .compute_substance(ctx, wx, y, wz, density)
                                                .unwrap_or(self.default_block),
                                            None => {
                                                if density > 0.0 {
                                                    self.default_block
                                                } else if y < self.sea_level {
                                                    self.default_fluid
                                                } else {
                                                    0
                                                }
                                            }
                                        };
                                        if state != 0 {
                                            chunk.set_block(lx, y, lz, state);
                                            if world_surface[lz][lx] == self.min_y {
                                                world_surface[lz][lx] = y;
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            let nt_vals = ChunkDensityContext::interp_cell_4x8x4(nt_corners);
                            let mut noodle_detail: Option<(Cell4x8x4, Cell4x8x4, Cell4x8x4)> = None;
                            for dz in 0..4usize {
                                let lz = cell_z + dz;
                                let wz = base_wz + lz as i32;
                                for dx in 0..4usize {
                                    let lx = cell_x + dx;
                                    let wx = base_wx + lx as i32;
                                    for dy in (0..y_span).rev() {
                                        let y = cell_y_min + dy as i32;
                                        let sq = squeeze_f32(main_vals[dz][dx][dy]);
                                        let nt = f64::from(nt_vals[dz][dx][dy]);
                                        let noodle_val = if nt >= fast.noodle_min_inc
                                            && nt < fast.noodle_max_exc
                                        {
                                            fast.noodle_in_range
                                        } else {
                                            let (thick, na, nb) =
                                                noodle_detail.get_or_insert_with(|| {
                                                    let tc = ctx.ensure_cell_corners_4x8x4(
                                                        fast.noodle_thick_slot,
                                                        fast.noodle_thick_input,
                                                        gx,
                                                        gy,
                                                        gz,
                                                    );
                                                    let ac = ctx.ensure_cell_corners_4x8x4(
                                                        fast.noodle_a_slot,
                                                        fast.noodle_a_input,
                                                        gx,
                                                        gy,
                                                        gz,
                                                    );
                                                    let bc = ctx.ensure_cell_corners_4x8x4(
                                                        fast.noodle_b_slot,
                                                        fast.noodle_b_input,
                                                        gx,
                                                        gy,
                                                        gz,
                                                    );
                                                    (
                                                        ChunkDensityContext::interp_cell_4x8x4(tc),
                                                        ChunkDensityContext::interp_cell_4x8x4(ac),
                                                        ChunkDensityContext::interp_cell_4x8x4(bc),
                                                    )
                                                });
                                            let m = na[dz][dx][dy].abs().max(nb[dz][dx][dy].abs());
                                            let mul = if m == 0.0 {
                                                0.0f32
                                            } else {
                                                (f64::from(m) * fast.noodle_mul) as f32
                                            };
                                            (f64::from(thick[dz][dx][dy]) + f64::from(mul)) as f32
                                        };
                                        let min_val = sq.min(noodle_val);
                                        let density = if has_beard {
                                            f64::from(
                                                (f64::from(min_val)
                                                    + f64::from(ctx.beardifier_at(wx, y, wz)))
                                                    as f32,
                                            )
                                        } else {
                                            f64::from(min_val)
                                        };
                                        let state = match &mut aquifer {
                                            Some(aq) => aq
                                                .compute_substance(ctx, wx, y, wz, density)
                                                .unwrap_or(self.default_block),
                                            None => {
                                                if density > 0.0 {
                                                    self.default_block
                                                } else if y < self.sea_level {
                                                    self.default_fluid
                                                } else {
                                                    0
                                                }
                                            }
                                        };
                                        if state != 0 {
                                            chunk.set_block(lx, y, lz, state);
                                            if world_surface[lz][lx] == self.min_y {
                                                world_surface[lz][lx] = y;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Commit pure-solid 4×8×4 cells for `gy`, coalescing paired odd+even halves into
                // an O(1) uniform section fill whenever an entire 16×16×16 section is solid rock.
                if y_span == 8 && (gy & 1) == 1 && slice_solid_mask == u16::MAX {
                    deferred_upper_half_solid = Some(gy);
                } else {
                    if let Some(upper_gy) = deferred_upper_half_solid.take() {
                        if upper_gy == gy + 1 && y_span == 8 && slice_solid_mask == u16::MAX {
                            chunk.sections_mut()[gy >> 1]
                                .fill_uniform_non_fluid(self.default_block);
                            continue;
                        }
                        let upper_y_min = self.min_y + (upper_gy * 8) as i32;
                        for gz in 0..4usize {
                            for gx in 0..4usize {
                                chunk.fill_cell_4x8x4_fresh_non_fluid(
                                    gx * 4,
                                    upper_y_min,
                                    8,
                                    gz * 4,
                                    self.default_block,
                                );
                            }
                        }
                    }
                    let mut m = slice_solid_mask;
                    while m != 0 {
                        let bit = m.trailing_zeros() as usize;
                        m &= m - 1;
                        chunk.fill_cell_4x8x4_fresh_non_fluid(
                            (bit & 3) * 4,
                            cell_y_min,
                            y_span,
                            (bit >> 2) * 4,
                            self.default_block,
                        );
                    }
                }
            }
            if let Some(upper_gy) = deferred_upper_half_solid.take() {
                let upper_y_min = self.min_y + (upper_gy * 8) as i32;
                for gz in 0..4usize {
                    for gx in 0..4usize {
                        chunk.fill_cell_4x8x4_fresh_non_fluid(
                            gx * 4,
                            upper_y_min,
                            8,
                            gz * 4,
                            self.default_block,
                        );
                    }
                }
            }
        } else {
            for lz in 0..16usize {
                let wz = base_wz + lz as i32;
                for lx in 0..16usize {
                    let wx = base_wx + lx as i32;
                    for dy in (0..height_usize).rev() {
                        let y = self.min_y + dy as i32;
                        let density = ctx.eval(pipe.final_density, wx, y, wz);
                        let state = match &mut aquifer {
                            Some(aq) => aq
                                .compute_substance(ctx, wx, y, wz, density)
                                .unwrap_or(self.default_block),
                            None => {
                                if density > 0.0 {
                                    self.default_block
                                } else if y < self.sea_level {
                                    self.default_fluid
                                } else {
                                    0
                                }
                            }
                        };
                        if state != 0 {
                            chunk.set_block(lx, y, lz, state);
                            if world_surface[lz][lx] == self.min_y {
                                world_surface[lz][lx] = y;
                            }
                        }
                    }
                }
            }
        }

        // 3. Pass 2 (`MaterialSystem.buildSurface`): apply material rules on top of doFill blocks
        let regs = GameRegistries::global();
        let noise_random = XoroshiroPositionalRandomFactory::from_world_seed(self.seed);
        let mut heights = [[self.min_y; 16]; 16];
        let mut biome_indices = [[self.plains_idx; 16]; 16];
        let mut prelim_grid = [[self.min_y; 16]; 16];
        let mut surface_depth_grid = [[0i32; 16]; 16];
        let mut surface_secondary_grid = [[0.0f64; 16]; 16];
        let mut stone_depth_below_col = vec![0i32; height_usize];
        let mut col_states = vec![0u32; height_usize];
        let sec_single_biome: Vec<Option<u32>> = chunk
            .sections()
            .iter()
            .map(|sec| sec.biomes().single_value())
            .collect();
        let sec_count = sec_single_biome.len();
        let mut sec_window_masks: Vec<BiomeMask> = Vec::with_capacity(sec_count);
        for i in 0..sec_count {
            let mut m = sec_biome_masks[i].clone();
            if i > 0 {
                m.union_with(&sec_biome_masks[i - 1]);
            }
            if i + 1 < sec_count {
                m.union_with(&sec_biome_masks[i + 1]);
            }
            sec_window_masks.push(m);
        }
        // Paper `MaterialSystem.buildSurface` passes `biomeManager::getBiome` to
        // `MaterialRuleContext`, so biome conditions (e.g. underground `sulfur_caves`)
        // use the zoomed BiomeManager lookup, not the raw quart-cell container entry.
        let zoom_seed = self.zoom_seed;
        let min_qy = self.min_y >> 2;
        let max_qy = (self.min_y + height - 1) >> 2;
        let qy_count = (max_qy - min_qy + 1) as usize;
        let chunk_qx0 = base_wx >> 2;
        let chunk_qz0 = base_wz >> 2;
        // `biome_manager_quart` offsets by at most ±1 quart cell, so exterior lookups fit
        // in a compact 6×6×qy_count flat grid (zero HashMap allocations).
        let ext_qx0 = chunk_qx0 - 1;
        let ext_qz0 = chunk_qz0 - 1;
        let mut ext_biomes = vec![u32::MAX; 36 * qy_count];
        let mut ext_climate_2d: [Option<Climate2d>; 36] = [None; 36];

        // MaterialSystem samples `minecraft:overworld/chunk_surface_level`, which wraps
        // `preliminary_surface_level` in Interpolated(cell_size_xz=16, cell_size_y=1).
        // Cells align with chunk boundaries, so all 16x16 columns share these 4 corners.
        let prelim_c00 = ctx.eval(pipe.preliminary_surface, base_wx, 0, base_wz) as f32;
        let prelim_c10 = ctx.eval(pipe.preliminary_surface, base_wx + 16, 0, base_wz) as f32;
        let prelim_c01 = ctx.eval(pipe.preliminary_surface, base_wx, 0, base_wz + 16) as f32;
        let prelim_c11 = ctx.eval(pipe.preliminary_surface, base_wx + 16, 0, base_wz + 16) as f32;

        for lz in 0..16usize {
            let wz = base_wz + lz as i32;
            for lx in 0..16usize {
                let wx = base_wx + lx as i32;
                let fx = lx as f32 / 16.0;
                let fz = lz as f32 / 16.0;
                let prelim_v0 = prelim_c00 + fz * (prelim_c01 - prelim_c00);
                let prelim_v1 = prelim_c10 + fz * (prelim_c11 - prelim_c10);
                let prelim = (prelim_v0 + fx * (prelim_v1 - prelim_v0)).floor() as i32;
                prelim_grid[lz][lx] = prelim;

                // Surface gradient (steepness) from WORLD_SURFACE_WG matching MaterialSystem
                let h_n = world_surface[lz.saturating_sub(1)][lx];
                let h_s = world_surface[(lz + 1).min(15)][lx];
                let h_w = world_surface[lz][lx.saturating_sub(1)];
                let h_e = world_surface[lz][(lx + 1).min(15)];
                let gradient_x = h_e - h_w;
                let gradient_z = h_s - h_n;
                let steep = gradient_x <= -4 || gradient_z >= 4;

                let surface_noise_val = pipe.arena.noises[pipe.surface_noise as usize].sample(
                    f64::from(wx),
                    0.0,
                    f64::from(wz),
                );
                let surface_depth =
                    (surface_noise_val * 2.75 + 3.0 + noise_random.at(wx, 0, wz).next_f64() * 0.25)
                        as i32;
                let surface_secondary = pipe.arena.noises[pipe.surface_secondary_noise as usize]
                    .sample(f64::from(wx), 0.0, f64::from(wz));
                surface_depth_grid[lz][lx] = surface_depth;
                surface_secondary_grid[lz][lx] = surface_secondary;

                let top_dy = ((world_surface[lz][lx] - self.min_y) as usize).min(height_usize - 1);
                let interior_xz = (2..14).contains(&lx) && (2..14).contains(&lz);

                // Precompute stone_depth_below and cache column block states in a single pass
                let mut below_run = 0i32;
                for dy in 0..=top_dy {
                    let y = self.min_y + dy as i32;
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

                let mut stone_depth_above = 0i32;
                let mut water_height = i32::MIN;
                let mut top_solid_y = self.min_y;
                let mut zoom_col = BiomeZoomColumn::new(zoom_seed, wx, wz);

                for dy in (0..=top_dy).rev() {
                    let y = self.min_y + dy as i32;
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
                        if top_solid_y == self.min_y {
                            top_solid_y = y;
                        }
                        let sec_idx_y = dy >> 4;
                        let ly_sec = dy & 15;
                        let fast_biome = if interior_xz {
                            sec_single_biome[sec_idx_y].filter(|&b| {
                                (ly_sec >= 2
                                    || sec_idx_y == 0
                                    || sec_single_biome[sec_idx_y - 1] == Some(b))
                                    && (ly_sec < 14
                                        || sec_idx_y + 1 >= sec_count
                                        || sec_single_biome[sec_idx_y + 1] == Some(b))
                            })
                        } else {
                            None
                        };
                        let possible_biomes = if interior_xz {
                            if (2..14).contains(&ly_sec) {
                                Some(&sec_biome_masks[sec_idx_y])
                            } else {
                                Some(&sec_window_masks[sec_idx_y])
                            }
                        } else {
                            None
                        };
                        let surf_ctx = SurfaceContext {
                            x: wx,
                            y,
                            z: wz,
                            stone_depth_above,
                            stone_depth_below: stone_depth_below_col[dy],
                            water_height,
                            surface_depth,
                            surface_secondary,
                            preliminary_surface: prelim,
                            steep,
                            biome_id: fast_biome.unwrap_or(0),
                        };
                        let evaluated = {
                            let sections = chunk.sections();
                            let mut resolve_biome = |df_ctx: &mut ChunkDensityContext<'_>| -> u32 {
                                if let Some(b) = fast_biome {
                                    return b;
                                }
                                let (qx, qy, qz) = zoom_col.quart_at_y(y);
                                let qy = qy.clamp(min_qy, max_qy);
                                if (chunk_qx0..chunk_qx0 + 4).contains(&qx)
                                    && (chunk_qz0..chunk_qz0 + 4).contains(&qz)
                                {
                                    let rel_qy = qy - min_qy;
                                    let sec_idx = (rel_qy >> 2) as usize;
                                    let local_qy = (rel_qy & 3) as usize;
                                    sections[sec_idx].get_biome(
                                        (qx - chunk_qx0) as usize,
                                        local_qy,
                                        (qz - chunk_qz0) as usize,
                                    )
                                } else {
                                    let col_ix = (qx - ext_qx0) as usize;
                                    let col_iz = (qz - ext_qz0) as usize;
                                    let rel_qy = (qy - min_qy) as usize;
                                    if col_ix < 6 && col_iz < 6 {
                                        let col_slot = col_iz * 6 + col_ix;
                                        let cell_slot = col_slot * qy_count + rel_qy;
                                        let cached = ext_biomes[cell_slot];
                                        if cached != u32::MAX {
                                            cached
                                        } else {
                                            let wxq = qx * 4;
                                            let wyq = qy * 4;
                                            let wzq = qz * 4;
                                            let pt = if pipe.climate_2d_y_independent {
                                                let (temp, veg, cont, eros, ridge) =
                                                    *ext_climate_2d[col_slot].get_or_insert_with(
                                                        || {
                                                            (
                                                                df_ctx.eval(
                                                                    pipe.temperature,
                                                                    wxq,
                                                                    0,
                                                                    wzq,
                                                                )
                                                                    as f32,
                                                                df_ctx.eval(
                                                                    pipe.vegetation,
                                                                    wxq,
                                                                    0,
                                                                    wzq,
                                                                )
                                                                    as f32,
                                                                df_ctx.eval(
                                                                    pipe.continents,
                                                                    wxq,
                                                                    0,
                                                                    wzq,
                                                                )
                                                                    as f32,
                                                                df_ctx.eval(
                                                                    pipe.erosion,
                                                                    wxq,
                                                                    0,
                                                                    wzq,
                                                                )
                                                                    as f32,
                                                                df_ctx.eval(
                                                                    pipe.ridges,
                                                                    wxq,
                                                                    0,
                                                                    wzq,
                                                                )
                                                                    as f32,
                                                            )
                                                        },
                                                    );
                                                let depth =
                                                    df_ctx.eval(pipe.depth, wxq, wyq, wzq) as f32;
                                                ClimatePoint::from_floats(
                                                    temp, veg, cont, eros, depth, ridge,
                                                )
                                            } else {
                                                ClimatePoint::from_floats(
                                                    df_ctx.eval(pipe.temperature, wxq, wyq, wzq)
                                                        as f32,
                                                    df_ctx.eval(pipe.vegetation, wxq, wyq, wzq)
                                                        as f32,
                                                    df_ctx.eval(pipe.continents, wxq, wyq, wzq)
                                                        as f32,
                                                    df_ctx.eval(pipe.erosion, wxq, wyq, wzq) as f32,
                                                    df_ctx.eval(pipe.depth, wxq, wyq, wzq) as f32,
                                                    df_ctx.eval(pipe.ridges, wxq, wyq, wzq) as f32,
                                                )
                                            };
                                            let sampled = climate.sample(pt);
                                            ext_biomes[cell_slot] = sampled;
                                            sampled
                                        }
                                    } else {
                                        let wxq = qx * 4;
                                        let wyq = qy * 4;
                                        let wzq = qz * 4;
                                        let pt = ClimatePoint::from_floats(
                                            df_ctx.eval(pipe.temperature, wxq, wyq, wzq) as f32,
                                            df_ctx.eval(pipe.vegetation, wxq, wyq, wzq) as f32,
                                            df_ctx.eval(pipe.continents, wxq, wyq, wzq) as f32,
                                            df_ctx.eval(pipe.erosion, wxq, wyq, wzq) as f32,
                                            df_ctx.eval(pipe.depth, wxq, wyq, wzq) as f32,
                                            df_ctx.eval(pipe.ridges, wxq, wyq, wzq) as f32,
                                        );
                                        climate.sample(pt)
                                    }
                                }
                            };
                            pipe.material_rules.evaluate_lazy_biome(
                                &surf_ctx,
                                ctx,
                                possible_biomes,
                                &mut resolve_biome,
                            )
                        };
                        let new_state = match evaluated {
                            Some(st) => st,
                            None if place_ores => self.pick_underground_block(wx, y, wz),
                            None => old,
                        };
                        if new_state != old {
                            chunk.set_block(lx, y, lz, new_state);
                        }
                    }
                }

                heights[lz][lx] = top_solid_y;
                let rel_y = (top_solid_y - self.min_y).max(0);
                let sec_idx = (rel_y >> 4).min((self.section_count - 1) as i32) as usize;
                let top_biome_id = chunk.sections()[sec_idx].get_biome(
                    lx >> 2,
                    ((rel_y & 15) >> 2) as usize,
                    lz >> 2,
                );
                biome_indices[lz][lx] = self
                    .biomes
                    .iter()
                    .position(|b| b.biome_id == top_biome_id)
                    .unwrap_or(self.plains_idx);
            }
        }

        if run_carvers {
            let regs = GameRegistries::global();
            let air_ids = [
                0u32,
                regs.block_state_id("minecraft:cave_air").unwrap_or(2),
                regs.block_state_id("minecraft:void_air").unwrap_or(3),
            ];
            let chunk_qx0 = base_wx >> 2;
            let chunk_qz0 = base_wz >> 2;
            let min_qy = self.min_y >> 2;
            let max_qy = (self.min_y + height - 1) >> 2;
            let mut top_material = |chunk: &Chunk,
                                    df_ctx: &mut ChunkDensityContext<'_>,
                                    x: i32,
                                    y: i32,
                                    z: i32,
                                    under_fluid: bool|
             -> Option<u32> {
                let lx = (x - base_wx).clamp(0, 15) as usize;
                let lz = (z - base_wz).clamp(0, 15) as usize;
                let prelim = prelim_grid[lz][lx];
                let surface_depth = surface_depth_grid[lz][lx];
                let surface_secondary = surface_secondary_grid[lz][lx];
                let height_at = |tx: i32, tz: i32| -> i32 {
                    let tlx = tx.clamp(0, 15) as usize;
                    let tlz = tz.clamp(0, 15) as usize;
                    let start_y = world_surface[tlz][tlx];
                    for ty in (self.min_y..=start_y).rev() {
                        let st = chunk.get_block(tlx, ty, tlz);
                        if !air_ids.contains(&st) {
                            return ty;
                        }
                    }
                    self.min_y - 1
                };
                let gradient_x =
                    height_at(lx as i32 + 1, lz as i32) - height_at(lx as i32 - 1, lz as i32);
                let gradient_z =
                    height_at(lx as i32, lz as i32 + 1) - height_at(lx as i32, lz as i32 - 1);
                let steep = gradient_x <= -4 || gradient_z >= 4;
                let (qx, qy, qz) = biome_manager_quart(zoom_seed, x, y, z);
                let qy = qy.clamp(min_qy, max_qy);
                let rel_qy = qy - min_qy;
                let sec_idx = (rel_qy >> 2) as usize;
                let local_qy = (rel_qy & 3) as usize;
                let biome_id = chunk.sections()[sec_idx].get_biome(
                    (qx - chunk_qx0).clamp(0, 3) as usize,
                    local_qy,
                    (qz - chunk_qz0).clamp(0, 3) as usize,
                );
                let surf_ctx = SurfaceContext {
                    x,
                    y,
                    z,
                    stone_depth_above: 1,
                    stone_depth_below: 1,
                    water_height: if under_fluid { y + 1 } else { i32::MIN },
                    surface_depth,
                    surface_secondary,
                    preliminary_surface: prelim,
                    steep,
                    biome_id,
                };
                pipe.material_rules.evaluate(&surf_ctx, df_ctx)
            };
            super::carver::apply_overworld_carvers(
                self.seed,
                pos,
                self.min_y,
                height,
                self.sea_level,
                self.default_fluid,
                chunk,
                ctx,
                aquifer.as_mut(),
                &mut top_material,
            );
        }

        if let Some(aq) = aquifer {
            aq.into_scratch(aq_scratch);
        }

        (heights, biome_indices)
    }

    /// Collects overlapping Jigsaw structures and their Beardifier boxes for `pos`.
    #[allow(clippy::type_complexity)]
    fn collect_active_jigsaws(
        &self,
        pos: ChunkPos,
        pipe: &VanillaOverworldPipeline,
    ) -> (
        Vec<BeardifierBox>,
        Vec<(String, ChunkPos, Arc<StructureStart>)>,
    ) {
        let base_wx = pos.x * 16;
        let base_wz = pos.z * 16;
        let height = (self.section_count * 16) as i32;
        let max_y = self.min_y + height;
        let chunk_bb = BoundingBox::new(
            base_wx,
            self.min_y,
            base_wz,
            base_wx + 15,
            max_y - 1,
            base_wz + 15,
        );
        let mut beardifiers: Vec<BeardifierBox> = Vec::new();
        let mut active_jigsaws: Vec<(String, ChunkPos, Arc<StructureStart>)> = Vec::new();
        let mut reuse_ctx: Option<ChunkDensityContext<'_>> = None;
        for (rule_idx, rule) in self.structures.rules().iter().enumerate() {
            if !pipe.jigsaw_pack.structures.contains_key(&rule.id) {
                continue;
            }
            let spacing = rule.spacing.max(1);
            let grid_x = pos.x.div_euclid(spacing);
            let grid_z = pos.z.div_euclid(spacing);
            for dz in -1..=1 {
                for dx in -1..=1 {
                    let cx = grid_x + dx;
                    let cz = grid_z + dz;
                    let struct_chunk = rule.chunk_in_cell(self.seed, cx, cz);
                    if (struct_chunk.x - pos.x).abs() > 6 || (struct_chunk.z - pos.z).abs() > 6 {
                        continue;
                    }
                    let key = (rule_idx, cx, cz);
                    let cached = {
                        pipe.jigsaw_cell_cache
                            .read()
                            .expect("jigsaw_cell_cache lock poisoned")
                            .get(&key)
                            .cloned()
                    };
                    let resolved = if let Some(entry) = cached {
                        entry
                    } else {
                        let origin_wx = struct_chunk.x * 16;
                        let origin_wz = struct_chunk.z * 16;
                        let ctx = reuse_ctx.get_or_insert_with(|| {
                            ChunkDensityContext::new(
                                &pipe.arena,
                                origin_wx & !15,
                                self.min_y,
                                height,
                                origin_wz & !15,
                            )
                        });
                        let surface_y =
                            self.sample_vanilla_surface_y_in(ctx, pipe, origin_wx, origin_wz);
                        let computed = if surface_y <= self.sea_level + 1 {
                            None
                        } else {
                            let biome_id = self.sample_vanilla_biome_name_in(
                                ctx, pipe, origin_wx, surface_y, origin_wz,
                            );
                            if !rule.matches_biome(&biome_id) {
                                None
                            } else {
                                let start_pos = BlockPos::new(origin_wx, surface_y, origin_wz);
                                pipe.jigsaw_pack
                                    .get_or_assemble_start(
                                        self.seed,
                                        &rule.id,
                                        cx,
                                        cz,
                                        start_pos,
                                        // WORLD_SURFACE_WG includes the water above submerged terrain.
                                        |wx, wz| {
                                            self.sample_vanilla_surface_y_in(ctx, pipe, wx, wz)
                                                .max(self.sea_level - 1)
                                        },
                                    )
                                    .map(|start| (struct_chunk, start))
                            }
                        };
                        let mut guard = pipe
                            .jigsaw_cell_cache
                            .write()
                            .expect("jigsaw_cell_cache lock poisoned");
                        if guard.len() >= MAX_JIGSAW_CELL_CACHE {
                            guard.clear();
                        }
                        guard.entry(key).or_insert_with(|| computed.clone()).clone()
                    };

                    if let Some((sc, start)) = resolved
                        && start.bbox.intersects(&chunk_bb)
                    {
                        beardifiers.extend(start.beardifier_boxes().into_iter().filter(|b| {
                            let radius = if b.junction { 11 } else { 12 };
                            b.min_x <= chunk_bb.max_x + radius
                                && b.max_x >= chunk_bb.min_x - radius
                                && b.min_z <= chunk_bb.max_z + radius
                                && b.max_z >= chunk_bb.min_z - radius
                        }));
                        active_jigsaws.push((rule.id.clone(), sc, start));
                    }
                }
            }
        }
        (beardifiers, active_jigsaws)
    }

    /// Generates only the `TERRAIN`-stage chunk at `pos` (3D density + aquifer + carvers + surface).
    fn generate_terrain_vanilla_3d(&self, pos: ChunkPos, pipe: &VanillaOverworldPipeline) -> Chunk {
        let mut chunk = Chunk::new_empty(pos, self.min_y, self.section_count);
        let base_wx = pos.x * 16;
        let base_wz = pos.z * 16;
        let height = (self.section_count * 16) as i32;
        let (beardifiers, _) = self.collect_active_jigsaws(pos, pipe);

        OVERWORLD_DENSITY_SCRATCH.with(|cell| {
            let mut guard = cell.borrow_mut();
            let (density_scratch, aq_scratch) = &mut *guard;
            let mut ctx = ChunkDensityContext::from_scratch(
                &pipe.arena,
                density_scratch,
                base_wx,
                self.min_y,
                height,
                base_wz,
            );
            if !beardifiers.is_empty() {
                ctx.set_beardifiers(beardifiers);
            }
            self.fill_vanilla_terrain(pos, pipe, &mut chunk, &mut ctx, aq_scratch, false, true);
            ctx.into_scratch(density_scratch);
        });
        chunk
    }

    /// Generates a full chunk using pre-generated `TERRAIN`-stage chunks from `get_terrain`.
    fn generate_chunk_vanilla_3d_with_terrain(
        &self,
        pos: ChunkPos,
        pipe: &VanillaOverworldPipeline,
        get_terrain: &dyn Fn(ChunkPos) -> Arc<Chunk>,
    ) -> Chunk {
        let height = (self.section_count * 16) as i32;

        // Assemble 5x5 terrain grid from cached TERRAIN-stage chunks so each of the
        // 3x3 decorated chunks around `pos` has a full 3x3 WorldGenRegion without recomputing noise.
        let mut ore_grid: Vec<Chunk> = Vec::with_capacity(25);
        for dz in -2..=2 {
            for dx in -2..=2 {
                let npos = ChunkPos::new(pos.x + dx, pos.z + dz);
                ore_grid.push((*get_terrain(npos)).clone());
            }
        }
        let ocean_floor_wg =
            super::ore_feature::snapshot_ocean_floor_wg(self.min_y, height, &ore_grid);
        let world_surface_wg =
            super::overworld_features::snapshot_world_surface_wg(self.min_y, height, &ore_grid);
        let present_biomes = super::overworld_decor::BiomeMask::from_grid(&ore_grid);
        let zoom_seed = self.zoom_seed;
        let mut prepared_mineshafts = super::mineshaft::PreparedMineshafts::collect(
            self.seed,
            pos,
            self.min_y,
            height,
            self.sea_level,
        );
        for dz in -1..=1 {
            for dx in -1..=1 {
                let cx = pos.x + dx;
                let cz = pos.z + dz;
                prepared_mineshafts.apply_chunk(
                    self.seed,
                    pos,
                    self.min_y,
                    height,
                    &mut ore_grid,
                    cx,
                    cz,
                );
                pipe.decor_features.apply_step_chunk_with_biomes(
                    1,
                    self.seed,
                    zoom_seed,
                    pos,
                    self.min_y,
                    height,
                    &mut ore_grid,
                    cx,
                    cz,
                    &present_biomes,
                );
                pipe.decor_features.apply_step_chunk_with_biomes(
                    2,
                    self.seed,
                    zoom_seed,
                    pos,
                    self.min_y,
                    height,
                    &mut ore_grid,
                    cx,
                    cz,
                    &present_biomes,
                );
                super::overworld_features::apply_overworld_step3_monster_rooms_chunk_with_zoom(
                    self.seed,
                    zoom_seed,
                    pos,
                    self.min_y,
                    height,
                    &mut ore_grid,
                    cx,
                    cz,
                );
                pipe.decor_features.apply_step_chunk_with_biomes(
                    3,
                    self.seed,
                    zoom_seed,
                    pos,
                    self.min_y,
                    height,
                    &mut ore_grid,
                    cx,
                    cz,
                    &present_biomes,
                );
                let current = ChunkPos::new(cx, cz);
                pipe.decor_features.place_portals(
                    &mut super::overworld_decor::DecoGrid::new(
                        self.seed,
                        pos,
                        self.min_y,
                        height,
                        &mut ore_grid,
                    ),
                    self.seed,
                    current,
                    |x, z| self.base_column(pipe, x, z),
                );
                let (_, starts) = self.collect_active_jigsaws(current, pipe);
                let surface = std::array::from_fn(|i| {
                    let x = (dx + 2) as usize * 16 + i % 16;
                    let z = (dz + 2) as usize * 16 + i / 16;
                    world_surface_wg[z * 80 + x]
                });
                for (_, _, start) in starts {
                    let chunk = &mut ore_grid[((dz + 2) * 5 + dx + 2) as usize];
                    start.stamp_with_surface(
                        chunk,
                        &pipe.jigsaw_pack,
                        self.structures.loot_tables(),
                        self.seed,
                        Some(&surface),
                    );
                    let mut world = super::overworld_decor::DecoGrid::new(
                        self.seed,
                        pos,
                        self.min_y,
                        height,
                        &mut ore_grid,
                    );
                    pipe.decor_features
                        .place_village_features(&mut world, self.seed, current, &start);
                }
                pipe.decor_features.apply_step_chunk_with_biomes(
                    4,
                    self.seed,
                    zoom_seed,
                    pos,
                    self.min_y,
                    height,
                    &mut ore_grid,
                    cx,
                    cz,
                    &present_biomes,
                );
                pipe.ore_features.apply_overworld_step_chunk_with_biomes(
                    6,
                    self.seed,
                    zoom_seed,
                    pos,
                    self.min_y,
                    height,
                    &mut ore_grid,
                    &ocean_floor_wg,
                    cx,
                    cz,
                    &present_biomes,
                );
                pipe.decor_features.apply_step_chunk_with_biomes(
                    7,
                    self.seed,
                    zoom_seed,
                    pos,
                    self.min_y,
                    height,
                    &mut ore_grid,
                    cx,
                    cz,
                    &present_biomes,
                );
                pipe.ore_features.apply_overworld_step_chunk_with_biomes(
                    7,
                    self.seed,
                    zoom_seed,
                    pos,
                    self.min_y,
                    height,
                    &mut ore_grid,
                    &ocean_floor_wg,
                    cx,
                    cz,
                    &present_biomes,
                );
                pipe.ore_features.apply_overworld_step_chunk_with_biomes(
                    8,
                    self.seed,
                    zoom_seed,
                    pos,
                    self.min_y,
                    height,
                    &mut ore_grid,
                    &ocean_floor_wg,
                    cx,
                    cz,
                    &present_biomes,
                );
                super::overworld_features::apply_overworld_step9_chunk_with_biomes(
                    &pipe.decor_features,
                    self.seed,
                    zoom_seed,
                    pos,
                    self.min_y,
                    height,
                    &mut ore_grid,
                    &world_surface_wg,
                    &ocean_floor_wg,
                    cx,
                    cz,
                    &present_biomes,
                );
            }
        }
        let mut chunk = ore_grid.swap_remove(12);

        self.place_structures_filtered(&mut chunk, Some(&pipe.jigsaw_pack));
        Self::cover_cold_surfaces(&mut chunk);
        chunk
    }

    /// Decorates ONLY the center chunk `pos` (index `4`) inside a mutable 3×3 prototype grid,
    /// using pre-sampled `TERRAIN`-stage `48×48` heightmaps so each chunk is decorated once
    /// across its entire lifetime rather than 9× redundantly.
    fn decorate_single_chunk_vanilla_3d(
        &self,
        pos: ChunkPos,
        pipe: &VanillaOverworldPipeline,
        grid_3x3: &mut [Chunk],
        world_surface_wg: &[i32],
        ocean_floor_wg: &[i32],
    ) {
        debug_assert_eq!(grid_3x3.len(), 9);
        debug_assert_eq!(world_surface_wg.len(), 48 * 48);
        debug_assert_eq!(ocean_floor_wg.len(), 48 * 48);

        let height = (self.section_count * 16) as i32;
        let present_biomes = super::overworld_decor::BiomeMask::from_grid(grid_3x3);
        let zoom_seed = self.zoom_seed;
        let wg_heights = Some((world_surface_wg, ocean_floor_wg));

        let mut prepared_mineshafts = super::mineshaft::PreparedMineshafts::collect_for_chunk(
            self.seed,
            pos,
            self.min_y,
            height,
            self.sea_level,
        );
        prepared_mineshafts.apply_chunk(self.seed, pos, self.min_y, height, grid_3x3, pos.x, pos.z);
        pipe.decor_features
            .apply_step_chunk_with_biomes_and_heights(
                1,
                self.seed,
                zoom_seed,
                pos,
                self.min_y,
                height,
                grid_3x3,
                pos.x,
                pos.z,
                &present_biomes,
                wg_heights,
            );
        pipe.decor_features
            .apply_step_chunk_with_biomes_and_heights(
                2,
                self.seed,
                zoom_seed,
                pos,
                self.min_y,
                height,
                grid_3x3,
                pos.x,
                pos.z,
                &present_biomes,
                wg_heights,
            );
        super::overworld_features::apply_overworld_step3_monster_rooms_chunk_with_zoom(
            self.seed, zoom_seed, pos, self.min_y, height, grid_3x3, pos.x, pos.z,
        );
        pipe.decor_features
            .apply_step_chunk_with_biomes_and_heights(
                3,
                self.seed,
                zoom_seed,
                pos,
                self.min_y,
                height,
                grid_3x3,
                pos.x,
                pos.z,
                &present_biomes,
                wg_heights,
            );
        {
            let mut portal_world =
                super::overworld_decor::DecoGrid::new(self.seed, pos, self.min_y, height, grid_3x3);
            portal_world.zoom_seed = zoom_seed;
            portal_world.wg_heights = wg_heights;
            pipe.decor_features
                .place_portals(&mut portal_world, self.seed, pos, |x, z| {
                    self.base_column(pipe, x, z)
                });
        }
        let (_, starts) = self.collect_active_jigsaws(pos, pipe);
        if !starts.is_empty() {
            let surface = std::array::from_fn(|i| {
                let x = 16 + i % 16;
                let z = 16 + i / 16;
                world_surface_wg[z * 48 + x]
            });
            for (_, _, start) in starts {
                start.stamp_with_surface(
                    &mut grid_3x3[4],
                    &pipe.jigsaw_pack,
                    self.structures.loot_tables(),
                    self.seed,
                    Some(&surface),
                );
                let mut world = super::overworld_decor::DecoGrid::new(
                    self.seed, pos, self.min_y, height, grid_3x3,
                );
                world.zoom_seed = zoom_seed;
                world.wg_heights = wg_heights;
                pipe.decor_features
                    .place_village_features(&mut world, self.seed, pos, &start);
            }
        }
        pipe.decor_features
            .apply_step_chunk_with_biomes_and_heights(
                4,
                self.seed,
                zoom_seed,
                pos,
                self.min_y,
                height,
                grid_3x3,
                pos.x,
                pos.z,
                &present_biomes,
                wg_heights,
            );
        pipe.ore_features.apply_overworld_step_chunk_with_biomes(
            6,
            self.seed,
            zoom_seed,
            pos,
            self.min_y,
            height,
            grid_3x3,
            ocean_floor_wg,
            pos.x,
            pos.z,
            &present_biomes,
        );
        pipe.decor_features
            .apply_step_chunk_with_biomes_and_heights(
                7,
                self.seed,
                zoom_seed,
                pos,
                self.min_y,
                height,
                grid_3x3,
                pos.x,
                pos.z,
                &present_biomes,
                wg_heights,
            );
        pipe.ore_features.apply_overworld_step_chunk_with_biomes(
            7,
            self.seed,
            zoom_seed,
            pos,
            self.min_y,
            height,
            grid_3x3,
            ocean_floor_wg,
            pos.x,
            pos.z,
            &present_biomes,
        );
        pipe.ore_features.apply_overworld_step_chunk_with_biomes(
            8,
            self.seed,
            zoom_seed,
            pos,
            self.min_y,
            height,
            grid_3x3,
            ocean_floor_wg,
            pos.x,
            pos.z,
            &present_biomes,
        );
        super::overworld_features::apply_overworld_step9_chunk_with_biomes(
            &pipe.decor_features,
            self.seed,
            zoom_seed,
            pos,
            self.min_y,
            height,
            grid_3x3,
            world_surface_wg,
            ocean_floor_wg,
            pos.x,
            pos.z,
            &present_biomes,
        );
    }

    /// Generates a full chunk standalone using the vanilla 3D density/aquifer/material pipeline.
    fn generate_chunk_vanilla_3d(&self, pos: ChunkPos, pipe: &VanillaOverworldPipeline) -> Chunk {
        self.generate_chunk_vanilla_3d_with_terrain(pos, pipe, &|npos| {
            Arc::new(self.generate_terrain_vanilla_3d(npos, pipe))
        })
    }

    pub fn seed(&self) -> i64 {
        self.seed
    }

    pub fn sea_level(&self) -> i32 {
        self.sea_level
    }

    /// Samples deterministic surface height `Y` and biome index at world column `(wx, wz)`.
    pub fn sample_column(&self, wx: i32, wz: i32) -> (i32, usize) {
        let fx = f64::from(wx);
        let fz = f64::from(wz);

        let cont = self.continentalness.sample2d(fx, fz);
        let eros = self.erosion.sample2d(fx, fz);
        let peak = self.peaks.sample2d(fx, fz);
        let temp = self.temperature.sample2d(fx, fz);
        let humid = self.humidity.sample2d(fx, fz);

        let base = f64::from(self.sea_level + 3) + cont * 26.0;
        let relief = (1.0 - eros.abs() * 0.6) * (peak.abs() * 22.0 + peak * 8.0);
        let max_surface = f64::from(self.min_y + (self.section_count as i32) * 16 - 40);
        let surface_y = (base + relief)
            .round()
            .clamp(f64::from(self.min_y + 16), max_surface) as i32;

        let biome_idx = if surface_y < self.sea_level - 2 {
            self.ocean_idx
        } else if surface_y > self.sea_level + 29 {
            self.hills_idx
        } else if temp > 0.25 && humid < 0.05 {
            self.desert_idx
        } else if temp < -0.25 {
            self.snowy_idx
        } else if humid > 0.15 {
            self.forest_idx
        } else {
            self.plains_idx
        };

        (surface_y, biome_idx)
    }

    fn pick_underground_block(&self, wx: i32, y: i32, wz: i32) -> u32 {
        let h = coord_hash(self.seed ^ 0x7777_8888_9999_AAAA, wx, y, wz);
        let mut cursor = h & 0x3FF; // 0..1023
        for ore in &self.ores {
            if (ore.min_y..=ore.max_y).contains(&y) {
                if cursor < ore.density_per_1024 {
                    return if y < 0 {
                        ore.deepslate_ore_state
                    } else {
                        ore.stone_ore_state
                    };
                }
                cursor = cursor.saturating_sub(ore.density_per_1024);
            }
        }
        if y < 0 {
            self.deepslate
        } else {
            self.default_block
        }
    }

    fn place_trees(
        &self,
        chunk: &mut Chunk,
        heights: &[[i32; 16]; 16],
        biome_indices: &[[usize; 16]; 16],
    ) {
        if self.trees.is_empty() {
            return;
        }
        let base_wx = chunk.pos().x * 16;
        let base_wz = chunk.pos().z * 16;

        for lz in 3..13 {
            for lx in 3..13 {
                let biome = &self.biomes[biome_indices[lz][lx]];
                let Some(chance) = biome.tree_density_chance else {
                    continue;
                };
                let surface_y = heights[lz][lx];
                if surface_y <= self.sea_level {
                    continue;
                }
                let wx = base_wx + lx as i32;
                let wz = base_wz + lz as i32;
                let h = coord_hash(self.seed ^ 0x4AFE_BABE_1234_5678, wx, surface_y, wz);
                if !h.is_multiple_of(chance) {
                    continue;
                }

                let tree = &self.trees[((h >> 16) as usize) % self.trees.len()];
                let trunk_h =
                    tree.base_height + ((h >> 8) % u64::from(tree.height_rand.max(1))) as i32;

                for dy in 1..=trunk_h {
                    chunk.set_block(lx, surface_y + dy, lz, tree.trunk_state);
                }
                for dy in (trunk_h - 1)..=(trunk_h + 1) {
                    let radius = if dy == trunk_h + 1 {
                        1
                    } else {
                        tree.canopy_radius.min(2)
                    };
                    for dz in -radius..=radius {
                        for dx in -radius..=radius {
                            if dx == 0 && dz == 0 && dy <= trunk_h {
                                continue;
                            }
                            if dx.abs() == radius && dz.abs() == radius && dy >= trunk_h {
                                continue;
                            }
                            let nx = (lx as i32 + dx) as usize;
                            let nz = (lz as i32 + dz) as usize;
                            if chunk.get_block(nx, surface_y + dy, nz) == 0 {
                                chunk.set_block(nx, surface_y + dy, nz, tree.foliage_state);
                            }
                        }
                    }
                }
            }
        }
    }

    fn place_igloo(&self, chunk: &mut Chunk, anchor: BlockPos, rot: StructureRotation, hash: u64) {
        // IglooPieces rotates every part about the same vertical ladder axis.
        let place = |chunk: &mut Chunk, id: &str, x, z, dy| {
            if let Some(t) = self.structures.template(id) {
                let (rx, rz) = rot.transform(x, z, t.size[0], t.size[2]);
                t.place_in_chunk(
                    chunk,
                    anchor.offset(-rx, dy, -rz),
                    rot,
                    self.seed,
                    Some(self.structures.loot_tables()),
                );
            }
        };
        let depth = 4 + ((hash >> 1) & 7) as i32;
        let basement = hash & 1 == 1 && anchor.y - 3 * (depth + 1) >= self.min_y;
        if basement {
            place(chunk, "minecraft:igloo/bottom", 3, 7, -3 * (depth + 1));
            for i in 1..depth {
                place(chunk, "minecraft:igloo/middle", 1, 1, -3 * i);
            }
        }
        place(chunk, "minecraft:igloo/top", 3, 5, 0);
        if !basement && anchor.chunk_pos() == chunk.pos() {
            let (x, _, z) = anchor.section_local();
            chunk.set_block(
                x as usize,
                anchor.y,
                z as usize,
                GameRegistries::global()
                    .block_state_id("minecraft:snow_block")
                    .unwrap(),
            );
        }
    }

    fn cover_cold_surfaces(chunk: &mut Chunk) {
        let regs = GameRegistries::global();
        let snow = regs.block_state_id("minecraft:snow").unwrap();
        let table = crate::core::BlockStateTable::global();
        for z in 0..16 {
            for x in 0..16 {
                let Some((y, below, biome)) = chunk.precipitation_surface(x, z) else {
                    continue;
                };
                let pos = BlockPos::new(
                    chunk.pos().x * 16 + x as i32,
                    y + 1,
                    chunk.pos().z * 16 + z as i32,
                );
                if pos.y >= chunk.max_y()
                    || chunk.get_block(x, pos.y, z) != 0
                    || !super::climate::precipitation_temperature(biome, pos)
                        .is_some_and(|temp| temp < 0.15)
                    || !super::placement::can_survive("minecraft:snow", snow, pos, |_| below)
                {
                    continue;
                }
                chunk.set_block(x, pos.y, z, snow);
                if table.has_property_key(below, "snowy") {
                    chunk.set_block(x, y, z, table.with_property(below, "snowy", "true"));
                }
            }
        }
    }

    fn place_structures(&self, chunk: &mut Chunk) {
        self.place_structures_filtered(chunk, None);
    }

    fn place_structures_filtered(&self, chunk: &mut Chunk, skip_jigsaw: Option<&JigsawPack>) {
        stronghold::stamp(chunk, self.stronghold_positions(), self.seed);
        if self.structures.is_empty() {
            return;
        }
        let pos = chunk.pos();
        let min_wx = pos.x * 16;
        let max_wx = min_wx + 15;
        let min_wz = pos.z * 16;
        let max_wz = min_wz + 15;

        for rule in self.structures.rules() {
            if let Some(jp) = skip_jigsaw
                && (jp.structures.contains_key(&rule.id)
                    || rule.id.starts_with("minecraft:ruined_portal"))
            {
                continue;
            }
            let spacing = rule.spacing.max(1);
            let grid_x = pos.x.div_euclid(spacing);
            let grid_z = pos.z.div_euclid(spacing);

            for dz in -1..=1 {
                for dx in -1..=1 {
                    let struct_chunk = rule.chunk_in_cell(self.seed, grid_x + dx, grid_z + dz);
                    let cell_hash =
                        coord_hash(self.seed ^ rule.salt, struct_chunk.x, 0, struct_chunk.z);
                    if rule.id == "minecraft:igloo" {
                        if (struct_chunk.x - pos.x).abs() > 1 || (struct_chunk.z - pos.z).abs() > 1
                        {
                            continue;
                        }
                        let rot = StructureRotation::from_hash(cell_hash >> 8);
                        let x = struct_chunk.x * 16 + 6;
                        let z = struct_chunk.z * 16 + 8;
                        let (dx, dz) = rot.transform(0, -5, 1, 1);
                        let (wx, wz) = (x + dx, z + dz);
                        let (y, biome) = if let Some(pipe) = &self.vanilla_pipeline {
                            let mut ctx = ChunkDensityContext::new_point(
                                &pipe.arena,
                                self.min_y,
                                (self.section_count * 16) as i32,
                            );
                            let y = self.sample_vanilla_surface_y_in(&mut ctx, pipe, wx, wz);
                            (
                                y,
                                self.sample_vanilla_biome_name_in(&mut ctx, pipe, wx, y, wz),
                            )
                        } else {
                            let (y, index) = self.sample_column(wx, wz);
                            (y, self.biomes[index].id.clone())
                        };
                        if y >= self.sea_level && rule.matches_biome(&biome) {
                            self.place_igloo(chunk, BlockPos::new(x, y, z), rot, cell_hash);
                        }
                        continue;
                    }
                    let Some(tpl_id) = rule.pick_template(cell_hash) else {
                        continue;
                    };
                    let Some(tpl) = self.structures.template(tpl_id) else {
                        continue;
                    };

                    let max_chunk_span = ((tpl.size[0].max(tpl.size[2]) + 15) / 16).max(1);
                    if (struct_chunk.x - pos.x).abs() > max_chunk_span
                        || (struct_chunk.z - pos.z).abs() > max_chunk_span
                    {
                        continue;
                    }

                    let origin_wx = struct_chunk.x * 16 + 3;
                    let origin_wz = struct_chunk.z * 16 + 3;
                    let (surface_y, biome_idx) = self.sample_column(origin_wx, origin_wz);
                    let biome_id = &self.biomes[biome_idx].id;
                    if surface_y <= self.sea_level + 1 || !rule.matches_biome(biome_id) {
                        continue;
                    }

                    let rot = StructureRotation::from_hash(cell_hash >> 8);
                    let (foot_x, foot_z) = rot.rotated_footprint(tpl.size[0], tpl.size[2]);
                    let origin = BlockPos::new(origin_wx, surface_y + rule.y_offset, origin_wz);

                    if origin.x + foot_x > min_wx
                        && origin.x <= max_wx
                        && origin.z + foot_z > min_wz
                        && origin.z <= max_wz
                    {
                        for sx in 0..foot_x {
                            for sz in 0..foot_z {
                                let wx = origin.x + sx;
                                let wz = origin.z + sz;
                                if wx < min_wx || wx > max_wx || wz < min_wz || wz > max_wz {
                                    continue;
                                }
                                let lx = (wx - min_wx) as usize;
                                let lz = (wz - min_wz) as usize;
                                let mut fill_y = origin.y - 1;
                                while fill_y >= self.min_y + 4
                                    && (chunk.get_block(lx, fill_y, lz) == 0
                                        || chunk.get_block(lx, fill_y, lz) == self.default_fluid)
                                {
                                    chunk.set_block(lx, fill_y, lz, self.cobblestone);
                                    fill_y -= 1;
                                }
                            }
                        }
                    }

                    tpl.place_in_chunk(
                        chunk,
                        origin,
                        rot,
                        self.seed ^ rule.salt,
                        Some(self.structures.loot_tables()),
                    );
                }
            }
        }
    }
}

impl ChunkGenerator for NoiseChunkGenerator {
    fn nearest_stronghold(&self, origin: BlockPos) -> Option<BlockPos> {
        stronghold::nearest(self.stronghold_positions(), origin)
    }

    fn terrain_radius(&self) -> i32 {
        if self.vanilla_pipeline.is_some() {
            2
        } else {
            0
        }
    }

    /// Vanilla `NoiseBasedChunkGenerator#getOrigin`: climate-fitness spawn chunk search
    /// (`NoiseSpawnFinder`) when the vanilla 3D pipeline with `spawn_target` is loaded.
    fn spawn_origin_chunk(&self) -> ChunkPos {
        *self.spawn_origin_chunk.get_or_init(|| {
            self.vanilla_pipeline
                .as_ref()
                .map(|pipe| pipe.find_spawn_chunk())
                .unwrap_or(ChunkPos::ZERO)
        })
    }

    fn generate_terrain(&self, pos: ChunkPos) -> Chunk {
        if let Some(pipe) = &self.vanilla_pipeline {
            return self.generate_terrain_vanilla_3d(pos, pipe);
        }
        self.generate_chunk(pos)
    }

    fn generate_chunk_with_terrain(
        &self,
        pos: ChunkPos,
        get_terrain: &dyn Fn(ChunkPos) -> Arc<Chunk>,
    ) -> Chunk {
        if let Some(pipe) = &self.vanilla_pipeline {
            return self.generate_chunk_vanilla_3d_with_terrain(pos, pipe, get_terrain);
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
        world_surface_wg: &[i32],
        ocean_floor_wg: &[i32],
    ) {
        if let Some(pipe) = &self.vanilla_pipeline {
            self.decorate_single_chunk_vanilla_3d(
                pos,
                pipe,
                grid_3x3,
                world_surface_wg,
                ocean_floor_wg,
            );
        }
    }

    fn finalize_full_chunk(&self, chunk: &mut Chunk) {
        if let Some(pipe) = &self.vanilla_pipeline {
            self.place_structures_filtered(chunk, Some(&pipe.jigsaw_pack));
            Self::cover_cold_surfaces(chunk);
        }
    }

    fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
        if let Some(pipe) = &self.vanilla_pipeline {
            return self.generate_chunk_vanilla_3d(pos, pipe);
        }
        let mut chunk = Chunk::new_empty(pos, self.min_y, self.section_count);
        let base_wx = pos.x * 16;
        let base_wz = pos.z * 16;

        let mut heights = [[0i32; 16]; 16];
        let mut biome_indices = [[0usize; 16]; 16];

        for lz in 0..16 {
            for lx in 0..16 {
                let wx = base_wx + lx as i32;
                let wz = base_wz + lz as i32;
                let (surface_y, biome_idx) = self.sample_column(wx, wz);
                heights[lz][lx] = surface_y;
                biome_indices[lz][lx] = biome_idx;
                let biome = &self.biomes[biome_idx];

                // Bedrock floor
                chunk.set_block(lx, self.min_y, lz, self.bedrock);
                for y in (self.min_y + 1)..=(self.min_y + 4) {
                    let chance = (y - self.min_y) as u64 + 1;
                    if coord_hash(self.seed, wx, y, wz).is_multiple_of(chance) {
                        chunk.set_block(lx, y, lz, self.bedrock);
                    } else {
                        chunk.set_block(lx, y, lz, self.deepslate);
                    }
                }

                // Underground rock, data-driven ores, and 3D Perlin caves
                let top_subsurface = (surface_y - 4).max(self.min_y + 5);
                let is_ocean = biome_idx == self.ocean_idx;
                for y in (self.min_y + 5)..=top_subsurface {
                    let carve = y <= surface_y - 4
                        && (!is_ocean || y < surface_y - 8)
                        && self
                            .caves
                            .sample3d(f64::from(wx), f64::from(y) * 1.4, f64::from(wz))
                            .abs()
                            < 0.045;
                    if !carve {
                        let blk = self.pick_underground_block(wx, y, wz);
                        chunk.set_block(lx, y, lz, blk);
                    }
                }

                // Biome surface layers
                let top_block = if surface_y < self.sea_level && biome_idx != self.desert_idx {
                    self.sand
                } else {
                    biome.top_block_state
                };
                for y in (top_subsurface + 1)..surface_y {
                    chunk.set_block(lx, y, lz, biome.filler_block_state);
                }
                chunk.set_block(lx, surface_y, lz, top_block);

                // Default fluid up to sea level
                if surface_y < self.sea_level {
                    for y in (surface_y + 1)..=self.sea_level {
                        chunk.set_block(lx, y, lz, self.default_fluid);
                    }
                }
            }
        }

        // Fill 4x4x4 biome cells across all sections
        for section in chunk.sections_mut() {
            for bz in 0..4 {
                for bx in 0..4 {
                    let bio_id = self.biomes[biome_indices[bz * 4][bx * 4]].biome_id;
                    for by in 0..4 {
                        section.set_biome(bx, by, bz, bio_id);
                    }
                }
            }
        }

        self.place_trees(&mut chunk, &heights, &biome_indices);
        self.place_structures(&mut chunk);
        Self::cover_cold_surfaces(&mut chunk);
        chunk
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::chunk::OVERWORLD_MIN_Y;
    use crate::world::loot_table::{LootTable, LootTableRegistry};
    use crate::world::structure::{
        StructureBlock, StructureChest, StructureRule, StructureTemplate,
    };
    use std::collections::HashMap;

    #[test]
    fn snowy_plains_cover_grass_and_upper_slabs_only() {
        let regs = GameRegistries::global();
        let table = crate::core::BlockStateTable::global();
        let mut chunk = Chunk::new_empty(ChunkPos::new(0, 0), 0, 1);
        chunk.sections_mut()[0].set_uniform_biome(regs.biome_id("minecraft:snowy_plains").unwrap());
        chunk.set_block(
            0,
            4,
            0,
            regs.block_state_id("minecraft:grass_block").unwrap(),
        );
        let slab = regs.block_state_id("minecraft:oak_slab").unwrap();
        chunk.set_block(1, 4, 0, table.with_property(slab, "type", "top"));
        chunk.set_block(2, 4, 0, table.with_property(slab, "type", "bottom"));
        NoiseChunkGenerator::cover_cold_surfaces(&mut chunk);
        let snow = regs.block_state_id("minecraft:snow").unwrap();
        assert_eq!(chunk.get_block(0, 5, 0), snow);
        assert!(table.has_property(chunk.get_block(0, 4, 0), "snowy", "true"));
        assert_eq!(chunk.get_block(1, 5, 0), snow);
        assert_eq!(chunk.get_block(2, 5, 0), 0);
    }

    #[test]
    fn igloo_ladder_connects_all_rotations() {
        let generator =
            NoiseChunkGenerator::with_structures(1, Arc::new(StructureRegistry::embedded()));
        for i in 0..4 {
            let mut chunk = Chunk::new_empty(ChunkPos::new(0, 0), 0, 6);
            let anchor = BlockPos::new(8, 64, 8);
            generator.place_igloo(&mut chunk, anchor, StructureRotation::from_hash(i), 1);
            for y in 53..64 {
                assert_eq!(
                    GameRegistries::global().block_name_static_from_state(chunk.get_block(8, y, 8)),
                    Some("minecraft:ladder")
                );
            }
            generator.place_igloo(&mut chunk, anchor, StructureRotation::from_hash(i), 0);
            assert_eq!(
                GameRegistries::global().block_name_static_from_state(chunk.get_block(8, 64, 8)),
                Some("minecraft:snow_block")
            );
        }
    }

    #[test]
    fn quantize_spawn_coord_matches_vanilla_float_cast() {
        assert_eq!(quantize_spawn_coord(-0.11), -1100);
        assert_eq!(quantize_spawn_coord(0.16), 1600);
        assert_eq!(quantize_spawn_coord(1.0), 10000);
        assert_eq!(quantize_spawn_coord(-1.0), -10000);
    }

    #[test]
    fn noise_spawn_origin_matches_vanilla_reference_seeds() {
        let dir = std::path::Path::new("assets/vanilla/26.3/data");
        if !dir
            .join("minecraft/worldgen/noise_settings/overworld.json")
            .is_file()
        {
            return;
        }
        for (seed, expected) in [
            (42i64, ChunkPos::new(-2, 0)),
            (12345, ChunkPos::new(6, -2)),
            (-1, ChunkPos::new(31, 24)),
        ] {
            let pipe = VanillaOverworldPipeline::load(seed, dir).unwrap();
            assert_eq!(pipe.find_spawn_chunk(), expected, "seed {seed}");
        }
    }

    #[test]
    fn noise_generator_produces_deterministic_terrain_biomes_and_data_driven_structures() {
        let regs = GameRegistries::global();
        let planks = regs.block_state_id("minecraft:oak_planks").unwrap();
        let chest = regs.block_state_id("minecraft:chest").unwrap();

        let loot_json = r#"{
            "type": "minecraft:chest",
            "pools": [{
                "rolls": 2,
                "entries": [{ "type": "minecraft:item", "name": "minecraft:bread" }]
            }]
        }"#;
        let mut loot_reg = LootTableRegistry::empty();
        loot_reg.insert(
            "minecraft:chests/test_loot",
            LootTable::from_json_str(loot_json).unwrap(),
        );

        let parsed = StructureTemplate {
            id: "test:outpost".to_owned(),
            size: [3, 2, 3],
            blocks: vec![
                StructureBlock {
                    x: 0,
                    y: 0,
                    z: 0,
                    state_id: planks,
                },
                StructureBlock {
                    x: 1,
                    y: 1,
                    z: 1,
                    state_id: chest,
                },
            ],
            chests: vec![StructureChest {
                pos: [1, 1, 1],
                loot_table: Some("minecraft:chests/test_loot".to_owned()),
            }],
            jigsaws: Vec::new(),
        };

        let rule = StructureRule {
            id: "test:outpost_set".to_owned(),
            templates: vec!["test:outpost".to_owned()],
            biomes: vec![
                "minecraft:plains".to_owned(),
                "minecraft:forest".to_owned(),
                "minecraft:desert".to_owned(),
                "minecraft:snowy_plains".to_owned(),
                "minecraft:windswept_hills".to_owned(),
            ],
            spacing: 8,
            separation: 2,
            salt: 99_991,
            y_offset: 0,
        };
        let mut templates = HashMap::new();
        templates.insert("test:outpost".to_owned(), parsed);
        let registry = Arc::new(
            StructureRegistry::new(templates, vec![rule.clone()]).with_loot_tables(loot_reg),
        );

        let gen_a = NoiseChunkGenerator::with_structures(1337, Arc::clone(&registry));
        let gen_b = NoiseChunkGenerator::with_structures(1337, registry);

        let c1 = gen_a.generate_chunk(ChunkPos::new(0, 0));
        let c2 = gen_b.generate_chunk(ChunkPos::new(0, 0));
        assert_eq!(
            c1.encode_chunk_with_light_packet(),
            c2.encode_chunk_with_light_packet()
        );

        let bedrock = regs.block_state_id("minecraft:bedrock").unwrap();
        assert_eq!(c1.get_block(0, OVERWORLD_MIN_Y, 0), bedrock);

        let mut found_looted_chest = false;
        for gx in -2..=2 {
            for gz in -2..=2 {
                let sc = rule.chunk_in_cell(1337, gx, gz);
                let chunk = gen_a.generate_chunk(sc);
                for be in chunk.block_entities().values() {
                    if let crate::world::BlockEntity::Chest { items } = be
                        && !items.is_empty()
                    {
                        found_looted_chest = true;
                        break;
                    }
                }
                if found_looted_chest {
                    break;
                }
            }
            if found_looted_chest {
                break;
            }
        }
        assert!(
            found_looted_chest,
            "expected data-driven structure chest populated from JSON loot table"
        );
    }

    #[test]
    fn vanilla_3d_density_aquifer_and_material_rule_generates_valid_overworld_chunk() {
        let data_dir = std::path::Path::new("assets/vanilla/26.3/data");
        if !data_dir.exists() {
            return;
        }
        let regs = GameRegistries::global();
        let vanilla_gen = NoiseChunkGenerator::new(42).with_vanilla_density_pipeline(data_dir);
        let chunk = vanilla_gen.generate_chunk(ChunkPos::new(0, 0));
        assert_eq!(chunk.sections().len(), 24);
        assert_eq!(
            chunk.get_block(8, -64, 8),
            regs.block_state_id("minecraft:bedrock").unwrap()
        );
        // Must encode cleanly as a full MC 26.3 chunk packet with 3D biomes and Starlight light
        let packet = chunk.encode_chunk_with_light_packet();
        assert!(packet.len() > 256);

        // Verify terrain quality metrics: solid ground exists, not Swiss-cheese flooded,
        // and fluid_count is tracked accurately on every section.
        let mut solid_blocks = 0usize;
        let mut dry_underground_air = 0usize;
        let mut water_blocks = 0usize;
        let water_id = regs.block_state_id("minecraft:water").unwrap();
        for (sec_idx, section) in chunk.sections().iter().enumerate() {
            let mut expected_fluids = 0u16;
            for ly in 0..16 {
                let y = -64 + (sec_idx as i32) * 16 + ly as i32;
                for lz in 0..16 {
                    for lx in 0..16 {
                        let st = section.get_block(lx, ly, lz);
                        if regs.is_fluid_state(st) {
                            expected_fluids += 1;
                        }
                        if st == water_id {
                            water_blocks += 1;
                        } else if st == 0 && y < 40 && y > -54 {
                            dry_underground_air += 1;
                        } else if st != 0 {
                            solid_blocks += 1;
                        }
                    }
                }
            }
            assert_eq!(
                section.fluid_count(),
                expected_fluids,
                "ChunkSection::fluid_count must match actual fluid blocks in section {sec_idx}"
            );
        }
        assert!(
            solid_blocks > 20_000,
            "chunk (0,0) should be predominantly solid underground, got only {solid_blocks} solid blocks (water={water_blocks}, dry_cave_air={dry_underground_air})"
        );
    }
}
