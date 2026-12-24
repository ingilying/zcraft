//! Pluggable chunk generation trait and built-in generators (`net.minecraft.world.level.chunk.ChunkGenerator`).

use std::sync::Arc;

use crate::core::{BlockPos, ChunkPos};

use super::chunk::{Chunk, ChunkSection, OVERWORLD_MIN_Y, OVERWORLD_SECTIONS};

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
