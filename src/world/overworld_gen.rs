//! Data-driven Overworld terrain, biome, cave, ore, tree, and structure generator
//! (`net.minecraft.world.level.levelgen.NoiseBasedChunkGenerator`).

use std::sync::Arc;

use crate::core::{BlockPos, ChunkPos, GameRegistries};

use super::chunk::Chunk;
use super::generator::ChunkGenerator;
use super::noise::{OctaveNoise, coord_hash};
use super::structure::{StructureRegistry, StructureRotation};
use super::worldgen_data::{BiomeRule, OreRule, OverworldDataPack, TreeRule};

/// Vanilla Overworld sea level default (`Y = 63`).
pub const OVERWORLD_SEA_LEVEL: i32 = 63;

/// Deterministic data-driven Overworld terrain, biome, cave, ore, tree, and structure generator.
#[derive(Debug, Clone)]
pub struct NoiseChunkGenerator {
    seed: i64,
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
        }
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
    fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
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
}
