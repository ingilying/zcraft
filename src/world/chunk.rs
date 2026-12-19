//! Chunk sections, heightmaps, and MC 26.3 chunk packet serialization
//! (`net.minecraft.world.level.chunk.{LevelChunkSection, LevelChunk}`).

use std::collections::HashMap;
use std::sync::Arc;

use crate::core::{BlockPos, ChunkPos};
use crate::nbt::NbtCompound;
use crate::protocol::{PacketReader, PacketWriter, Result};

use super::anti_xray::AntiXrayEngine;
use super::block_entity::BlockEntity;
use super::light::{BlockRegion, ChunkLightData, DataLayer};
use super::palette::{PackedLongArray, PaletteConfig, PalettedContainer};

/// Default Overworld minimum Y coordinate (`-64`).
pub const OVERWORLD_MIN_Y: i32 = -64;

/// Default Overworld section count (`24` sections = Y `-64..320`).
pub const OVERWORLD_SECTIONS: usize = 24;

/// Client-synced heightmap types (`net.minecraft.world.level.levelgen.Heightmap.Types`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum HeightmapType {
    WorldSurface = 1,
    MotionBlocking = 4,
    MotionBlockingNoLeaves = 5,
}

/// A 16x16x16 chunk section (`net.minecraft.world.level.chunk.LevelChunkSection`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkSection {
    non_empty_block_count: u16,
    fluid_count: u16,
    blocks: PalettedContainer,
    biomes: PalettedContainer,
}

impl ChunkSection {
    pub fn new_empty() -> Self {
        Self {
            non_empty_block_count: 0,
            fluid_count: 0,
            blocks: PalettedContainer::new_single(PaletteConfig::BLOCKS, 0),
            biomes: PalettedContainer::new_single(PaletteConfig::BIOMES, 0),
        }
    }

    pub fn new_filled(block_state_id: u32, biome_id: u32) -> Self {
        let non_empty_block_count = if block_state_id == 0 { 0 } else { 4096 };
        Self {
            non_empty_block_count,
            fluid_count: 0,
            blocks: PalettedContainer::new_single(PaletteConfig::BLOCKS, block_state_id),
            biomes: PalettedContainer::new_single(PaletteConfig::BIOMES, biome_id),
        }
    }

    pub fn from_parts(blocks: PalettedContainer, biomes: PalettedContainer) -> Self {
        let mut non_empty_block_count = 0u16;
        for i in 0..4096 {
            if blocks.get(i) != 0 {
                non_empty_block_count += 1;
            }
        }
        Self {
            non_empty_block_count,
            fluid_count: 0,
            blocks,
            biomes,
        }
    }

    #[inline]
    const fn block_index(x: usize, y: usize, z: usize) -> usize {
        (y << 8) | (z << 4) | x
    }

    #[inline]
    const fn biome_index(x: usize, y: usize, z: usize) -> usize {
        (y << 4) | (z << 2) | x
    }

    pub fn non_empty_block_count(&self) -> u16 {
        self.non_empty_block_count
    }

    pub fn fluid_count(&self) -> u16 {
        self.fluid_count
    }

    pub fn is_empty(&self) -> bool {
        self.non_empty_block_count == 0
    }

    pub fn get_block(&self, x: usize, y: usize, z: usize) -> u32 {
        debug_assert!(x < 16 && y < 16 && z < 16);
        self.blocks.get(Self::block_index(x, y, z))
    }

    pub fn set_block(&mut self, x: usize, y: usize, z: usize, state_id: u32) -> u32 {
        debug_assert!(x < 16 && y < 16 && z < 16);
        let old = self.blocks.set(Self::block_index(x, y, z), state_id);
        if old == 0 && state_id != 0 {
            self.non_empty_block_count += 1;
        } else if old != 0 && state_id == 0 {
            self.non_empty_block_count = self.non_empty_block_count.saturating_sub(1);
        }
        old
    }

    pub fn get_biome(&self, x: usize, y: usize, z: usize) -> u32 {
        debug_assert!(x < 4 && y < 4 && z < 4);
        self.biomes.get(Self::biome_index(x, y, z))
    }

    pub fn set_biome(&mut self, x: usize, y: usize, z: usize, biome_id: u32) -> u32 {
        debug_assert!(x < 4 && y < 4 && z < 4);
        self.biomes.set(Self::biome_index(x, y, z), biome_id)
    }

    pub fn blocks(&self) -> &PalettedContainer {
        &self.blocks
    }

    pub fn biomes(&self) -> &PalettedContainer {
        &self.biomes
    }

    /// Serializes this section matching MC 26.3 `LevelChunkSection.write`:
    /// `i16 nonEmptyBlockCount`, `i16 fluidCount`, `blocks`, `biomes`.
    pub fn write_network(&self, w: &mut PacketWriter) {
        w.write_i16(self.non_empty_block_count as i16);
        w.write_i16(self.fluid_count as i16);
        self.blocks.write_network(w);
        self.biomes.write_network(w);
    }

    /// Serializes this section matching MC 26.3 `LevelChunkSection.write` using an
    /// alternative block state container (e.g. an Anti-Xray obfuscated copy).
    pub fn write_network_with_blocks(&self, w: &mut PacketWriter, blocks: &PalettedContainer) {
        w.write_i16(self.non_empty_block_count as i16);
        w.write_i16(self.fluid_count as i16);
        blocks.write_network(w);
        self.biomes.write_network(w);
    }

    /// Deserializes a section from MC 26.3 network format.
    pub fn read_network(r: &mut PacketReader<'_>) -> Result<Self> {
        let non_empty_block_count = r.read_i16()? as u16;
        let fluid_count = r.read_i16()? as u16;
        let blocks = PalettedContainer::read_network(r, PaletteConfig::BLOCKS)?;
        let biomes = PalettedContainer::read_network(r, PaletteConfig::BIOMES)?;
        Ok(Self {
            non_empty_block_count,
            fluid_count,
            blocks,
            biomes,
        })
    }
}

/// A full 16x(N*16)x16 chunk column (`net.minecraft.world.level.chunk.LevelChunk`).
#[derive(Debug, Clone)]
pub struct Chunk {
    pos: ChunkPos,
    min_y: i32,
    sections: Vec<ChunkSection>,
    block_entities: HashMap<BlockPos, BlockEntity>,
    dirty: bool,
    cached_packet: Option<Arc<[u8]>>,
    /// Last propagated block light of this chunk (transient, not persisted).
    block_light: Option<Vec<DataLayer>>,
    /// Entity NBT of entities unloaded together with this chunk (persisted as `entities`).
    saved_entities: Vec<NbtCompound>,
}

impl PartialEq for Chunk {
    fn eq(&self, other: &Self) -> bool {
        self.pos == other.pos
            && self.min_y == other.min_y
            && self.sections == other.sections
            && self.block_entities == other.block_entities
    }
}

impl Eq for Chunk {}

impl Chunk {
    pub fn new_empty(pos: ChunkPos, min_y: i32, section_count: usize) -> Self {
        Self {
            pos,
            min_y,
            sections: (0..section_count)
                .map(|_| ChunkSection::new_empty())
                .collect(),
            block_entities: HashMap::new(),
            dirty: false,
            cached_packet: None,
            block_light: None,
            saved_entities: Vec::new(),
        }
    }

    pub fn from_parts(pos: ChunkPos, min_y: i32, sections: Vec<ChunkSection>) -> Self {
        Self {
            pos,
            min_y,
            sections,
            block_entities: HashMap::new(),
            dirty: false,
            cached_packet: None,
            block_light: None,
            saved_entities: Vec::new(),
        }
    }

    pub fn block_entities(&self) -> &HashMap<BlockPos, BlockEntity> {
        &self.block_entities
    }

    pub fn set_block_entity(&mut self, pos: BlockPos, entity: BlockEntity) {
        self.block_entities.insert(pos, entity);
        self.dirty = true;
        self.cached_packet = None;
    }

    pub fn remove_block_entity(&mut self, pos: BlockPos) -> Option<BlockEntity> {
        let removed = self.block_entities.remove(&pos);
        if removed.is_some() {
            self.dirty = true;
            self.cached_packet = None;
        }
        removed
    }

    pub fn pos(&self) -> ChunkPos {
        self.pos
    }

    pub fn min_y(&self) -> i32 {
        self.min_y
    }

    pub fn max_y(&self) -> i32 {
        self.min_y + (self.sections.len() as i32) * 16
    }

    pub fn sections(&self) -> &[ChunkSection] {
        &self.sections
    }

    pub fn sections_mut(&mut self) -> &mut [ChunkSection] {
        self.invalidate_cached_packet();
        &mut self.sections
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_clean(&mut self) {
        self.dirty = false;
    }

    pub fn get_block(&self, local_x: usize, y: i32, local_z: usize) -> u32 {
        let Some((sec_idx, local_y)) = self.section_coords(y) else {
            return 0;
        };
        self.sections[sec_idx].get_block(local_x & 15, local_y, local_z & 15)
    }

    /// Sets a block state at `(local_x, y, local_z)` and returns the previous state ID,
    /// or `None` if `y` is outside this chunk's vertical bounds.
    pub fn set_block(
        &mut self,
        local_x: usize,
        y: i32,
        local_z: usize,
        state_id: u32,
    ) -> Option<u32> {
        let (sec_idx, local_y) = self.section_coords(y)?;
        let old = self.sections[sec_idx].set_block(local_x & 15, local_y, local_z & 15, state_id);
        if old != state_id {
            self.dirty = true;
            // Keep `block_light`: it is the last light clients were given and is needed to
            // decide whether a `ClientboundLightUpdatePacket` must be sent after re-propagation.
            self.cached_packet = None;
        }
        Some(old)
    }

    fn section_coords(&self, y: i32) -> Option<(usize, usize)> {
        if y < self.min_y {
            return None;
        }
        let rel = (y - self.min_y) as usize;
        let sec_idx = rel >> 4;
        if sec_idx >= self.sections.len() {
            return None;
        }
        Some((sec_idx, rel & 15))
    }

    /// Computes a packed heightmap (`256` columns, `ceil(log2(height + 1))` bits per entry)
    /// recording the highest non-air block `(y - min_y + 1)` per `(x, z)` column.
    pub fn compute_heightmap(&self) -> PackedLongArray {
        let total_height = (self.sections.len() * 16) as u32;
        let bits = (u32::BITS - total_height.leading_zeros()).max(1) as u8;
        let mut arr = PackedLongArray::new(bits, 256);

        for z in 0..16 {
            for x in 0..16 {
                let mut height = 0u32;
                'column: for (sec_idx, section) in self.sections.iter().enumerate().rev() {
                    if section.is_empty() {
                        continue;
                    }
                    for local_y in (0..16).rev() {
                        if section.get_block(x, local_y, z) != 0 {
                            height = (sec_idx * 16 + local_y + 1) as u32;
                            break 'column;
                        }
                    }
                }
                arr.set(z * 16 + x, height);
            }
        }
        arr
    }

    /// Returns the already-cached encoded chunk packet if valid (usable under a shared read lock).
    pub fn get_cached_packet(&self) -> Option<Arc<[u8]>> {
        self.cached_packet.as_ref().map(Arc::clone)
    }

    /// Entity NBT stored with this chunk while its entities are unloaded.
    pub fn saved_entities(&self) -> &[NbtCompound] {
        &self.saved_entities
    }

    /// Stores entity NBT to be persisted with this chunk (marks the chunk dirty).
    pub fn set_saved_entities(&mut self, entities: Vec<NbtCompound>) {
        self.saved_entities = entities;
        self.dirty = true;
    }

    /// Removes and returns the entity NBT stored with this chunk.
    pub fn take_saved_entities(&mut self) -> Vec<NbtCompound> {
        std::mem::take(&mut self.saved_entities)
    }

    /// Drops the cached encoded chunk packet (and its block light) so it is rebuilt on next send.
    pub fn invalidate_cached_packet(&mut self) {
        self.cached_packet = None;
        self.block_light = None;
    }

    /// Stores an encoded chunk packet body as the shared cache entry.
    pub fn set_cached_packet(&mut self, body: Vec<u8>) {
        self.cached_packet = Some(Arc::from(body));
    }

    /// Last propagated per-section block light of this chunk, if known.
    pub fn block_light(&self) -> Option<&[DataLayer]> {
        self.block_light.as_deref()
    }

    /// Stores freshly propagated per-section block light and invalidates the packet cache.
    pub fn set_block_light(&mut self, layers: Vec<DataLayer>) {
        self.block_light = Some(layers);
        self.cached_packet = None;
    }

    /// Returns a cached zero-copy `Arc<[u8]>` of the encoded MC 26.3
    /// `ClientboundLevelChunkWithLightPacket` body, computing and caching it on first access.
    pub fn cached_chunk_with_light_packet(&mut self) -> Arc<[u8]> {
        if let Some(cached) = &self.cached_packet {
            return Arc::clone(cached);
        }
        let encoded: Arc<[u8]> = self.encode_chunk_with_light_packet().into();
        self.cached_packet = Some(Arc::clone(&encoded));
        encoded
    }

    /// Encodes the full MC 26.3 `ClientboundLevelChunkWithLightPacket` body, computing block
    /// light from this chunk alone (no neighbour light).
    pub fn encode_chunk_with_light_packet(&self) -> Vec<u8> {
        let mut region = BlockRegion::around(self, 1, |_| None);
        region.propagate_block_light();
        let layers = region.extract_block_light(self.pos, self.min_y, self.sections().len());
        let light = ChunkLightData::compute(self, &layers);
        self.encode_chunk_packet(&light, None)
    }

    /// Encodes the full MC 26.3 `ClientboundLevelChunkWithLightPacket` body with precomputed
    /// light data and optional Anti-Xray obfuscation of the block sections.
    pub fn encode_chunk_packet(
        &self,
        light: &ChunkLightData,
        anti_xray: Option<(&AntiXrayEngine, &BlockRegion)>,
    ) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(4096);
        w.write_i32(self.pos.x);
        w.write_i32(self.pos.z);

        // 1. Heightmaps: Map<Heightmap.Types, long[]> (MC 26.3)
        let heightmap = self.compute_heightmap();
        let hm_words = heightmap.raw();
        w.write_varint(2); // WORLD_SURFACE + MOTION_BLOCKING
        for hm_type in [HeightmapType::WorldSurface, HeightmapType::MotionBlocking] {
            w.write_varint(hm_type as i32);
            w.write_varint(hm_words.len() as i32);
            for &word in hm_words {
                w.write_i64(word as i64);
            }
        }

        // 2. Chunk section data byte array
        let mut sec_buf = PacketWriter::with_capacity(self.sections.len() * 32);
        for (idx, section) in self.sections.iter().enumerate() {
            let bottom_y = self.min_y + idx as i32 * 16;
            let obfuscated = anti_xray.and_then(|(engine, region)| {
                engine.obfuscate_section(
                    section.blocks(),
                    region,
                    self.pos.x * 16,
                    bottom_y,
                    self.pos.z * 16,
                )
            });
            match &obfuscated {
                Some(blocks) => section.write_network_with_blocks(&mut sec_buf, blocks),
                None => section.write_network(&mut sec_buf),
            }
        }
        w.write_byte_array(sec_buf.as_slice());

        // 3. Block entities (empty for now)
        w.write_varint(0);

        // 4. Light update data
        light.write_network(&mut w);

        w.into_bytes().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_section_block_counts_and_network_roundtrip() {
        let mut sec = ChunkSection::new_empty();
        assert!(sec.is_empty());

        sec.set_block(1, 2, 3, 1);
        sec.set_block(4, 5, 6, 9);
        assert_eq!(sec.non_empty_block_count(), 2);
        assert_eq!(sec.get_block(1, 2, 3), 1);
        assert_eq!(sec.get_block(4, 5, 6), 9);

        sec.set_block(1, 2, 3, 0);
        assert_eq!(sec.non_empty_block_count(), 1);

        let mut w = PacketWriter::new();
        sec.write_network(&mut w);
        let mut r = PacketReader::new(w.as_slice());
        let decoded = ChunkSection::read_network(&mut r).unwrap();
        assert_eq!(r.remaining(), 0);
        assert_eq!(decoded, sec);
    }

    #[test]
    fn chunk_superflat_heightmap_and_packet_encoding() {
        use crate::world::generator::{ChunkGenerator, SuperflatGenerator};

        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::new(2, -3));
        assert_eq!(chunk.get_block(0, -64, 0), 1);
        assert_eq!(chunk.get_block(0, -49, 0), 1);
        assert_eq!(chunk.get_block(0, -48, 0), 0);
        assert!(!chunk.is_dirty());

        // Place a pillar block at (3, 10, 5)
        chunk.set_block(3, 10, 5, 42);
        assert!(chunk.is_dirty());
        assert_eq!(chunk.get_block(3, 10, 5), 42);

        let hm = chunk.compute_heightmap();
        // Flat floor top is y=-49 => (-49 - (-64) + 1) = 16
        assert_eq!(hm.get(0), 16);
        // Pillar at (3, 10, 5) => (10 - (-64) + 1) = 75
        assert_eq!(hm.get(5 * 16 + 3), 75);

        // Verify packet header & heightmap structure decode cleanly
        let body = chunk.encode_chunk_with_light_packet();
        let mut r = PacketReader::new(&body);
        assert_eq!(r.read_i32().unwrap(), 2);
        assert_eq!(r.read_i32().unwrap(), -3);
        assert_eq!(r.read_varint().unwrap(), 2); // 2 heightmaps
    }
}
