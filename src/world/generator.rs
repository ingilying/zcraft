//! Pluggable chunk generation trait and built-in generators (`net.minecraft.world.level.chunk.ChunkGenerator`).

use std::sync::{Arc, OnceLock};

use crate::core::{BlockPos, ChunkPos, GameRegistries};

use super::chunk::{Chunk, ChunkSection, OVERWORLD_MIN_Y, OVERWORLD_SECTIONS};

/// Pre-sampled `TERRAIN`-stage `WORLD_SURFACE_WG` and `OCEAN_FLOOR_WG` heightmaps for one 16×16 chunk.
///
/// Row-major `lz * 16 + lx`, storing `y + 1` of the highest matching block (or `min_y` if none).
#[derive(Debug, Clone)]
pub struct ChunkWgHeights {
    pub world_surface_wg: Box<[i32; 256]>,
    pub ocean_floor_wg: Box<[i32; 256]>,
}

impl ChunkWgHeights {
    /// Computes both `WORLD_SURFACE_WG` and `OCEAN_FLOOR_WG` for `chunk` in a single pass
    /// over non-empty sections.
    pub fn from_chunk(chunk: &Chunk) -> Self {
        static AIR_IDS: OnceLock<(u32, u32)> = OnceLock::new();
        let &(cave_air, void_air) = AIR_IDS.get_or_init(|| {
            let regs = GameRegistries::global();
            (
                regs.block_state_id("minecraft:cave_air").unwrap_or(0),
                regs.block_state_id("minecraft:void_air").unwrap_or(0),
            )
        });
        let regs = GameRegistries::global();
        let min_y = chunk.min_y();
        let sections = chunk.sections();
        let mut world_surface_wg = Box::new([min_y; 256]);
        let mut ocean_floor_wg = Box::new([min_y; 256]);

        for lz in 0..16usize {
            for lx in 0..16usize {
                let mut ws = i32::MIN;
                let mut of = i32::MIN;
                'col: for (sec_idx, sec) in sections.iter().enumerate().rev() {
                    if sec.is_empty() {
                        continue;
                    }
                    let sec_base_y = min_y + (sec_idx as i32) * 16;
                    for ly in (0..16usize).rev() {
                        let st = sec.get_block(lx, ly, lz);
                        if st == 0 {
                            continue;
                        }
                        let y_plus_1 = sec_base_y + ly as i32 + 1;
                        if ws == i32::MIN && st != cave_air && st != void_air {
                            ws = y_plus_1;
                        }
                        if of == i32::MIN && !regs.is_fluid_state(st) {
                            of = y_plus_1;
                        }
                        if ws != i32::MIN && of != i32::MIN {
                            break 'col;
                        }
                    }
                }
                let idx = lz * 16 + lx;
                world_surface_wg[idx] = if ws == i32::MIN { min_y } else { ws };
                ocean_floor_wg[idx] = if of == i32::MIN { min_y } else { of };
            }
        }

        Self {
            world_surface_wg,
            ocean_floor_wg,
        }
    }
}

/// Pluggable terrain generator bound to a world/dimension.
///
/// Supports optional two-stage generation (`TERRAIN` -> `FEATURES` / `FULL`) inspired by
/// Paper/Moonrise's `ChunkStatus` pipeline so `ChunkManager` can compute and cache each
/// chunk's expensive 3D terrain once and reuse it across neighboring chunks' decoration passes.
pub trait ChunkGenerator: Send + Sync {
    /// Generates a fully decorated chunk at `pos` standalone.
    fn generate_chunk(&self, pos: ChunkPos) -> Chunk;

    fn nearest_stronghold(&self, _origin: BlockPos) -> Option<BlockPos> {
        None
    }

    /// Chebyshev radius of cached `TERRAIN`-stage neighbor chunks needed to decorate `pos`.
    ///
    /// - `0`: single-stage generator (`Superflat`, `Void`, or non-vanilla fallback).
    /// - `1`: 3×3 terrain neighborhood (e.g. outer End islands).
    /// - `2`: 5×5 terrain neighborhood (e.g. Overworld / Nether vanilla 3D pipeline).
    fn terrain_radius(&self) -> i32 {
        0
    }

    /// Position-specific Chebyshev radius of `TERRAIN`-stage neighbors needed for `pos`.
    /// Defaults to [`Self::terrain_radius`]; generators whose cross-chunk features only run in
    /// specific regions (e.g. outer End chorus plants) can return `0` elsewhere to skip border work.
    #[inline]
    fn terrain_radius_at(&self, _pos: ChunkPos) -> i32 {
        self.terrain_radius()
    }

    /// Generates only the `TERRAIN`-stage chunk at `pos` (biomes + 3D noise + aquifer + carvers + surface).
    /// Depends only on `pos` and is completely parallelizable and reusable across neighboring chunks.
    fn generate_terrain(&self, pos: ChunkPos) -> Chunk {
        self.generate_chunk(pos)
    }

    /// Generates the fully decorated chunk at `pos` using pre-generated `TERRAIN`-stage chunks
    /// fetched via `get_terrain` for all coordinates within `terrain_radius()` of `pos`.
    fn generate_chunk_with_terrain(
        &self,
        pos: ChunkPos,
        get_terrain: &dyn Fn(ChunkPos) -> Arc<Chunk>,
    ) -> Chunk {
        let _ = get_terrain;
        self.generate_chunk(pos)
    }

    /// Returns `true` when this generator supports the staged `Terrain -> Features -> Full`
    /// prototype pipeline (`decorate_single_chunk` + `finalize_full_chunk`) so `ChunkManager`
    /// decorates each chunk once instead of 9× per output chunk.
    fn supports_staged_decoration(&self) -> bool {
        false
    }

    /// Decorates ONLY the center chunk `pos` (index `4`) inside a mutable 3×3 `grid_3x3`
    /// (`dz = -1..=1`, `dx = -1..=1`), writing cross-chunk spillovers into all 9 prototype chunks.
    ///
    /// `world_surface_wg` and `ocean_floor_wg` are `48 * 48` `TERRAIN`-stage heightmap snapshots
    /// covering the 3×3 grid in row-major `(cz * 16 + lz) * 48 + (cx * 16 + lx)` order.
    fn decorate_single_chunk(
        &self,
        pos: ChunkPos,
        grid_3x3: &mut [Chunk],
        world_surface_wg: &[i32],
        ocean_floor_wg: &[i32],
    ) {
        let _ = (pos, grid_3x3, world_surface_wg, ocean_floor_wg);
    }

    /// Finalizes a chunk promoted from `Features` to `Full` once all 9 chunks in its 3×3
    /// neighborhood have finished `decorate_single_chunk` (e.g. stamping chunk-local structures).
    fn finalize_full_chunk(&self, _chunk: &mut Chunk) {}

    /// Vanilla `ChunkGenerator#getOrigin(RandomState)`: the chunk used as the world spawn
    /// origin before the 11x11 `setInitialSpawn` surface search. Defaults to `(0, 0)`.
    fn spawn_origin_chunk(&self) -> ChunkPos {
        ChunkPos::ZERO
    }

    /// Vanilla `ChunkGenerator#getSpawnHeight(LevelHeightAccessor)`: initial spawn Y used as
    /// the fallback before the 11x11 chunk spiral search. Vanilla's default is `64`.
    fn spawn_height(&self, min_y: i32, height: i32) -> i32 {
        let _ = (min_y, height);
        64
    }
}

/// Superflat generator filling the bottom section (`Y = -64..-48`) with `floor_block_state_id`.
#[derive(Debug, Clone, Copy)]
pub struct SuperflatGenerator {
    pub floor_block_state_id: u32,
}

impl Default for SuperflatGenerator {
    fn default() -> Self {
        Self {
            floor_block_state_id: 1, // minecraft:stone
        }
    }
}

impl ChunkGenerator for SuperflatGenerator {
    fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
        let mut sections = Vec::with_capacity(OVERWORLD_SECTIONS);
        sections.push(ChunkSection::new_filled(self.floor_block_state_id, 0));
        for _ in 1..OVERWORLD_SECTIONS {
            sections.push(ChunkSection::new_empty());
        }
        Chunk::from_parts(pos, OVERWORLD_MIN_Y, sections)
    }

    /// Vanilla `FlatLevelSource#getSpawnHeight`: `minY + min(height, layers)`. This generator
    /// fills exactly one 16-block-tall bottom section, so the standing layer is `min_y + 16`.
    fn spawn_height(&self, min_y: i32, height: i32) -> i32 {
        min_y + height.min(16)
    }
}

/// Empty void generator (all air sections).
#[derive(Debug, Default, Clone, Copy)]
pub struct VoidGenerator;

impl ChunkGenerator for VoidGenerator {
    fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
        Chunk::new_empty(pos, OVERWORLD_MIN_Y, OVERWORLD_SECTIONS)
    }
}
