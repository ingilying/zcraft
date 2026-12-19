//! Natural Overworld terrain, biome, cave, ore, tree, and building generator
//! (`net.minecraft.world.level.levelgen.NoiseBasedChunkGenerator`).

use std::sync::Arc;

use crate::core::{BlockPos, ChunkPos, GameRegistries};

use super::chunk::{Chunk, OVERWORLD_MIN_Y, OVERWORLD_SECTIONS};
use super::generator::ChunkGenerator;
use super::noise::{OctaveNoise, coord_hash};
use super::structure::{StructureRegistry, StructureRotation};

/// Vanilla Overworld sea level (`Y = 63`).
pub const OVERWORLD_SEA_LEVEL: i32 = 63;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverworldBiome {
    Ocean,
    Plains,
    Forest,
    Desert,
    SnowyPlains,
    WindsweptHills,
}

impl OverworldBiome {
    pub fn identifier(self) -> &'static str {
        match self {
            Self::Ocean => "minecraft:ocean",
            Self::Plains => "minecraft:plains",
            Self::Forest => "minecraft:forest",
            Self::Desert => "minecraft:desert",
            Self::SnowyPlains => "minecraft:snowy_plains",
            Self::WindsweptHills => "minecraft:windswept_hills",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PaletteIds {
    bedrock: u32,
    stone: u32,
    deepslate: u32,
    dirt: u32,
    grass_block: u32,
    sand: u32,
    sandstone: u32,
    snow_block: u32,
    gravel: u32,
    water: u32,
    coal_ore: u32,
    iron_ore: u32,
    gold_ore: u32,
    diamond_ore: u32,
    deepslate_diamond_ore: u32,
    oak_log: u32,
    oak_leaves: u32,
    birch_log: u32,
    birch_leaves: u32,
    cobblestone: u32,
    // Biomes
    biome_ocean: u32,
    biome_plains: u32,
    biome_forest: u32,
    biome_desert: u32,
    biome_snowy_plains: u32,
    biome_hills: u32,
}

impl PaletteIds {
    fn load() -> Self {
        let regs = GameRegistries::global();
        let b = |name: &str| regs.block_state_id(name).unwrap_or(1);
        let bio = |name: &str| regs.biome_id(name).unwrap_or(0);
        Self {
            bedrock: b("minecraft:bedrock"),
            stone: b("minecraft:stone"),
            deepslate: b("minecraft:deepslate"),
            dirt: b("minecraft:dirt"),
            grass_block: b("minecraft:grass_block"),
            sand: b("minecraft:sand"),
            sandstone: b("minecraft:sandstone"),
            snow_block: b("minecraft:snow_block"),
            gravel: b("minecraft:gravel"),
            water: b("minecraft:water"),
            coal_ore: b("minecraft:coal_ore"),
            iron_ore: b("minecraft:iron_ore"),
            gold_ore: b("minecraft:gold_ore"),
            diamond_ore: b("minecraft:diamond_ore"),
            deepslate_diamond_ore: b("minecraft:deepslate_diamond_ore"),
            oak_log: b("minecraft:oak_log"),
            oak_leaves: b("minecraft:oak_leaves"),
            birch_log: b("minecraft:birch_log"),
            birch_leaves: b("minecraft:birch_leaves"),
            cobblestone: b("minecraft:cobblestone"),
            biome_ocean: bio("minecraft:ocean"),
            biome_plains: bio("minecraft:plains"),
            biome_forest: bio("minecraft:forest"),
            biome_desert: bio("minecraft:desert"),
            biome_snowy_plains: bio("minecraft:snowy_plains"),
            biome_hills: bio("minecraft:windswept_hills"),
        }
    }

    fn biome_id(&self, kind: OverworldBiome) -> u32 {
        match kind {
            OverworldBiome::Ocean => self.biome_ocean,
            OverworldBiome::Plains => self.biome_plains,
            OverworldBiome::Forest => self.biome_forest,
            OverworldBiome::Desert => self.biome_desert,
            OverworldBiome::SnowyPlains => self.biome_snowy_plains,
            OverworldBiome::WindsweptHills => self.biome_hills,
        }
    }
}

/// Deterministic multi-octave Overworld terrain, biome, cave, ore, tree, and data-driven structure generator.
#[derive(Debug, Clone)]
pub struct NoiseChunkGenerator {
    seed: i64,
    ids: PaletteIds,
    continentalness: OctaveNoise,
    erosion: OctaveNoise,
    peaks: OctaveNoise,
    temperature: OctaveNoise,
    humidity: OctaveNoise,
    caves: OctaveNoise,
    structures: Arc<StructureRegistry>,
}

impl NoiseChunkGenerator {
    pub fn new(seed: i64) -> Self {
        Self::with_structures(seed, Arc::new(StructureRegistry::empty()))
    }

    pub fn with_structures(seed: i64, structures: Arc<StructureRegistry>) -> Self {
        Self {
            seed,
            ids: PaletteIds::load(),
            continentalness: OctaveNoise::new(seed ^ 0x1111_2222_3333_4444, -9, &[1.0, 0.5, 0.25]),
            erosion: OctaveNoise::new(seed ^ 0x2222_3333_4444_5555, -8, &[1.0, 0.5, 0.25]),
            peaks: OctaveNoise::new(seed ^ 0x3333_4444_5555_6666, -7, &[1.0, 0.5, 0.25, 0.125]),
            temperature: OctaveNoise::new(seed ^ 0x4444_5555_6666_7777, -10, &[1.0, 0.5]),
            humidity: OctaveNoise::new(seed ^ 0x5555_6666_7777_8888, -10, &[1.0, 0.5]),
            caves: OctaveNoise::new(seed ^ 0x6666_7777_8888_9999, -6, &[1.0, 0.5]),
            structures,
        }
    }

    pub fn seed(&self) -> i64 {
        self.seed
    }

    /// Samples deterministic surface height `Y` and biome at world column `(wx, wz)`.
    pub fn sample_column(&self, wx: i32, wz: i32) -> (i32, OverworldBiome) {
        let fx = f64::from(wx);
        let fz = f64::from(wz);

        let cont = self.continentalness.sample2d(fx, fz); // [-1, 1]
        let eros = self.erosion.sample2d(fx, fz);
        let peak = self.peaks.sample2d(fx, fz);
        let temp = self.temperature.sample2d(fx, fz);
        let humid = self.humidity.sample2d(fx, fz);

        // Base elevation from continentalness + ridge relief damped by erosion
        let base = 66.0 + cont * 26.0;
        let relief = (1.0 - eros.abs() * 0.6) * (peak.abs() * 22.0 + peak * 8.0);
        let surface_y = (base + relief).round().clamp(-48.0, 180.0) as i32;

        let biome = if surface_y < OVERWORLD_SEA_LEVEL - 2 {
            OverworldBiome::Ocean
        } else if surface_y > 92 {
            OverworldBiome::WindsweptHills
        } else if temp > 0.25 && humid < 0.05 {
            OverworldBiome::Desert
        } else if temp < -0.25 {
            OverworldBiome::SnowyPlains
        } else if humid > 0.15 {
            OverworldBiome::Forest
        } else {
            OverworldBiome::Plains
        };

        (surface_y, biome)
    }

    fn pick_underground_block(&self, wx: i32, y: i32, wz: i32) -> u32 {
        let h = coord_hash(self.seed ^ 0x7777_8888_9999_AAAA, wx, y, wz);
        let roll = h & 0x3FF; // 0..1023
        if (-60..=16).contains(&y) && roll < 3 {
            return if y < 0 {
                self.ids.deepslate_diamond_ore
            } else {
                self.ids.diamond_ore
            };
        }
        if (-56..=32).contains(&y) && roll < 9 {
            return self.ids.gold_ore;
        }
        if (-32..=64).contains(&y) && roll < 22 {
            return self.ids.iron_ore;
        }
        if (0..=96).contains(&y) && roll < 38 {
            return self.ids.coal_ore;
        }
        if y < 0 {
            self.ids.deepslate
        } else {
            self.ids.stone
        }
    }

    fn place_trees(
        &self,
        chunk: &mut Chunk,
        heights: &[[i32; 16]; 16],
        biomes: &[[OverworldBiome; 16]; 16],
    ) {
        let base_wx = chunk.pos().x * 16;
        let base_wz = chunk.pos().z * 16;

        // Keep trees inside [2..14) so 5x5 canopy stays cleanly within the chunk
        for lz in 2..14 {
            for lx in 2..14 {
                let biome = biomes[lz][lx];
                let chance: u64 = match biome {
                    OverworldBiome::Forest => 18,
                    OverworldBiome::Plains => 95,
                    _ => continue,
                };
                let surface_y = heights[lz][lx];
                if surface_y <= OVERWORLD_SEA_LEVEL {
                    continue;
                }
                let wx = base_wx + lx as i32;
                let wz = base_wz + lz as i32;
                let h = coord_hash(self.seed ^ 0x4AFE_BABE_1234_5678, wx, surface_y, wz);
                if !h.is_multiple_of(chance) {
                    continue;
                }

                let is_birch = (h >> 16).is_multiple_of(3);
                let (log, leaves) = if is_birch {
                    (self.ids.birch_log, self.ids.birch_leaves)
                } else {
                    (self.ids.oak_log, self.ids.oak_leaves)
                };
                let trunk_h = 4 + ((h >> 8) % 3) as i32;

                // Trunk
                for dy in 1..=trunk_h {
                    chunk.set_block(lx, surface_y + dy, lz, log);
                }
                // Canopy (2 layers radius 2, 1 layer radius 1, top cap)
                for dy in (trunk_h - 1)..=(trunk_h + 1) {
                    let radius: i32 = if dy == trunk_h + 1 { 1 } else { 2 };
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
                                chunk.set_block(nx, surface_y + dy, nz, leaves);
                            }
                        }
                    }
                }
            }
        }
    }

    fn place_structures(&self, chunk: &mut Chunk) {
        if self.structures.is_empty() {
            return;
        }
        let pos = chunk.pos();
        let min_wx = pos.x * 16;
        let max_wx = min_wx + 15;
        let min_wz = pos.z * 16;
        let max_wz = min_wz + 15;

        for rule in self.structures.rules() {
            let spacing = rule.spacing.max(1);
            let grid_x = pos.x.div_euclid(spacing);
            let grid_z = pos.z.div_euclid(spacing);

            // Check this cell and neighbors so multi-chunk templates stitch seamlessly across borders
            for dz in -1..=1 {
                for dx in -1..=1 {
                    let struct_chunk = rule.chunk_in_cell(self.seed, grid_x + dx, grid_z + dz);
                    let cell_hash =
                        coord_hash(self.seed ^ rule.salt, struct_chunk.x, 0, struct_chunk.z);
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
                    let (surface_y, biome) = self.sample_column(origin_wx, origin_wz);
                    if surface_y <= OVERWORLD_SEA_LEVEL + 1
                        || !rule.matches_biome(biome.identifier())
                    {
                        continue;
                    }

                    let rot = StructureRotation::from_hash(cell_hash >> 8);
                    let (foot_x, foot_z) = rot.rotated_footprint(tpl.size[0], tpl.size[2]);
                    let origin = BlockPos::new(origin_wx, surface_y + rule.y_offset, origin_wz);

                    // Fill foundation pillars under the footprint on sloped terrain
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
                                while fill_y >= OVERWORLD_MIN_Y + 4
                                    && (chunk.get_block(lx, fill_y, lz) == 0
                                        || chunk.get_block(lx, fill_y, lz) == self.ids.water)
                                {
                                    chunk.set_block(lx, fill_y, lz, self.ids.cobblestone);
                                    fill_y -= 1;
                                }
                            }
                        }
                    }

                    tpl.place_in_chunk(chunk, origin, rot, self.seed ^ rule.salt);
                }
            }
        }
    }
}

impl ChunkGenerator for NoiseChunkGenerator {
    fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
        let mut chunk = Chunk::new_empty(pos, OVERWORLD_MIN_Y, OVERWORLD_SECTIONS);
        let base_wx = pos.x * 16;
        let base_wz = pos.z * 16;

        let mut heights = [[0i32; 16]; 16];
        let mut biomes = [[OverworldBiome::Plains; 16]; 16];

        for lz in 0..16 {
            for lx in 0..16 {
                let wx = base_wx + lx as i32;
                let wz = base_wz + lz as i32;
                let (surface_y, biome) = self.sample_column(wx, wz);
                heights[lz][lx] = surface_y;
                biomes[lz][lx] = biome;

                // Bedrock floor (-64 solid, -63..-60 scattered)
                chunk.set_block(lx, OVERWORLD_MIN_Y, lz, self.ids.bedrock);
                for y in (OVERWORLD_MIN_Y + 1)..=(OVERWORLD_MIN_Y + 4) {
                    let chance = (y - OVERWORLD_MIN_Y) as u64 + 1;
                    if coord_hash(self.seed, wx, y, wz).is_multiple_of(chance) {
                        chunk.set_block(lx, y, lz, self.ids.bedrock);
                    } else {
                        chunk.set_block(lx, y, lz, self.ids.deepslate);
                    }
                }

                // Underground stone/deepslate + ores + 3D Perlin cave carving
                let top_subsurface = (surface_y - 4).max(OVERWORLD_MIN_Y + 5);
                for y in (OVERWORLD_MIN_Y + 5)..=top_subsurface {
                    let carve = y <= surface_y - 4
                        && (biome != OverworldBiome::Ocean || y < surface_y - 8)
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

                // Biome-specific surface rules (top 4 blocks)
                let (top_block, filler_block) = match biome {
                    OverworldBiome::Desert => (self.ids.sand, self.ids.sandstone),
                    OverworldBiome::SnowyPlains => (self.ids.snow_block, self.ids.dirt),
                    OverworldBiome::WindsweptHills => (self.ids.stone, self.ids.gravel),
                    OverworldBiome::Ocean => (self.ids.sand, self.ids.dirt),
                    OverworldBiome::Plains | OverworldBiome::Forest => {
                        if surface_y < OVERWORLD_SEA_LEVEL {
                            (self.ids.sand, self.ids.dirt)
                        } else {
                            (self.ids.grass_block, self.ids.dirt)
                        }
                    }
                };
                for y in (top_subsurface + 1)..surface_y {
                    chunk.set_block(lx, y, lz, filler_block);
                }
                chunk.set_block(lx, surface_y, lz, top_block);

                // Water up to sea level
                if surface_y < OVERWORLD_SEA_LEVEL {
                    for y in (surface_y + 1)..=OVERWORLD_SEA_LEVEL {
                        chunk.set_block(lx, y, lz, self.ids.water);
                    }
                }
            }
        }

        // Fill 4x4x4 biome cells across all sections
        for section in chunk.sections_mut() {
            for bz in 0..4 {
                for bx in 0..4 {
                    let bio_id = self.ids.biome_id(biomes[bz * 4][bx * 4]);
                    for by in 0..4 {
                        section.set_biome(bx, by, bz, bio_id);
                    }
                }
            }
        }

        self.place_trees(&mut chunk, &heights, &biomes);
        self.place_structures(&mut chunk);
        chunk
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::structure::{StructureBlock, StructureRule, StructureTemplate};
    use std::collections::HashMap;

    #[test]
    fn noise_generator_produces_deterministic_terrain_biomes_and_data_driven_structures() {
        let regs = GameRegistries::global();
        let planks = regs.block_state_id("minecraft:oak_planks").unwrap();
        let chest = regs.block_state_id("minecraft:chest").unwrap();

        // Build a data-driven `.nbt` template and load it back via `StructureTemplate::from_nbt_bytes`
        let raw_nbt = StructureTemplate {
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
            chest_offsets: vec![[1, 1, 1]],
        }
        .to_nbt_bytes()
        .unwrap();
        let parsed = StructureTemplate::from_nbt_bytes("test:outpost", &raw_nbt).unwrap();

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
        let registry = Arc::new(StructureRegistry::new(templates, vec![rule.clone()]));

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

        // Verify data-driven structure placed into at least one land cell with its loot chest
        let mut found_structure_chest = false;
        for gx in -2..=2 {
            for gz in -2..=2 {
                let sc = rule.chunk_in_cell(1337, gx, gz);
                let chunk = gen_a.generate_chunk(sc);
                if !chunk.block_entities().is_empty() {
                    found_structure_chest = true;
                    break;
                }
            }
            if found_structure_chest {
                break;
            }
        }
        assert!(
            found_structure_chest,
            "expected data-driven NBT structure to place a chest in nearby land cells"
        );
    }
}
