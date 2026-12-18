//! Pluggable chunk generation trait and built-in generators (`net.minecraft.world.level.chunk.ChunkGenerator`).

use crate::core::ChunkPos;

use super::chunk::{Chunk, ChunkSection, OVERWORLD_MIN_Y, OVERWORLD_SECTIONS};

/// Pluggable terrain generator bound to a world/dimension.
pub trait ChunkGenerator: Send + Sync {
    fn generate_chunk(&self, pos: ChunkPos) -> Chunk;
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
}

/// Empty void generator (all air sections).
#[derive(Debug, Default, Clone, Copy)]
pub struct VoidGenerator;

impl ChunkGenerator for VoidGenerator {
    fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
        Chunk::new_empty(pos, OVERWORLD_MIN_Y, OVERWORLD_SECTIONS)
    }
}
