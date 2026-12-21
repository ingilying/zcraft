//! Data-driven Nether and The End chunk generators (`minecraft:the_nether`, `minecraft:the_end`).
//!
//! Reads `min_y`, `height`, `logical_height`, `sea_level`, `default_block`, and `default_fluid`
//! from vanilla `dimension_type/*.json` and `worldgen/noise_settings/{nether,end}.json`.

use crate::core::{ChunkPos, GameRegistries, Identifier};

use super::chunk::Chunk;
use super::dimension::{DimensionNoiseSettings, DimensionTypeDef};
use super::generator::ChunkGenerator;
use super::noise::{OctaveNoise, coord_hash};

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
        }
    }
}

impl ChunkGenerator for NetherChunkGenerator {
    fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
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
        }
    }
}

impl ChunkGenerator for EndChunkGenerator {
    fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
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
