//! Chunk sections, heightmaps, and MC 26.3 chunk packet serialization
//! (`net.minecraft.world.level.chunk.{LevelChunkSection, LevelChunk}`).

use std::collections::HashMap;
use std::sync::OnceLock;

use bytes::Bytes;

use crate::core::{BlockPos, ChunkPos, GameRegistries, TagRegistry};
use crate::nbt::{NbtCompound, NbtTag};
use crate::protocol::{PacketReader, PacketWriter, Result};

use super::anti_xray::AntiXrayEngine;
use super::block_entity::BlockEntity;
use super::jigsaw::BoundingBox;
use super::light::{BlockLightTable, ChunkBlockView, ChunkLightData, DataLayer, LightWorld};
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

/// Per-`BlockState` bitflags for vanilla `Heightmap.Types` predicates, precomputed once
/// from block tags / fluid ranges so per-column heightmap scans avoid string lookups.
struct HeightmapFlags {
    flags: Vec<u8>,
}

const HM_NOT_AIR: u8 = 1;
const HM_MOTION_IN_HEIGHTMAP: u8 = 2;
const HM_FLUID: u8 = 4;

impl HeightmapFlags {
    fn global() -> &'static Self {
        static INSTANCE: OnceLock<HeightmapFlags> = OnceLock::new();
        INSTANCE.get_or_init(Self::build)
    }

    fn build() -> Self {
        let regs = GameRegistries::global();
        let tags = TagRegistry::global();
        let total = regs.total_block_states() as usize;
        let mut flags = vec![0u8; total];
        for (_, ident, _) in regs.blocks.iter() {
            let name = ident.to_string();
            let not_air = !matches!(
                name.as_str(),
                "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
            );
            let motion = tags.has_block_tag("minecraft:blocks_motion_in_heightmap", &name);
            let Some((first, count, _)) = regs.block_state_range(&name) else {
                continue;
            };
            for id in first..first + count {
                let mut f = 0u8;
                if not_air {
                    f |= HM_NOT_AIR;
                }
                if motion {
                    f |= HM_MOTION_IN_HEIGHTMAP;
                }
                if regs.is_fluid_state(id) {
                    f |= HM_FLUID;
                }
                if let Some(slot) = flags.get_mut(id as usize) {
                    *slot = f;
                }
            }
        }
        Self { flags }
    }

    #[inline]
    fn get(&self, state_id: u32) -> u8 {
        self.flags.get(state_id as usize).copied().unwrap_or(0)
    }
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
        let fluid_count = if crate::core::GameRegistries::global().is_fluid_state(block_state_id) {
            4096
        } else {
            0
        };
        Self {
            non_empty_block_count,
            fluid_count,
            blocks: PalettedContainer::new_single(PaletteConfig::BLOCKS, block_state_id),
            biomes: PalettedContainer::new_single(PaletteConfig::BIOMES, biome_id),
        }
    }

    pub fn from_parts(blocks: PalettedContainer, biomes: PalettedContainer) -> Self {
        let regs = crate::core::GameRegistries::global();
        let mut non_empty_block_count = 0u16;
        let mut fluid_count = 0u16;
        for i in 0..4096 {
            let state = blocks.get(i);
            if state != 0 {
                non_empty_block_count += 1;
                if regs.is_fluid_state(state) {
                    fluid_count += 1;
                }
            }
        }
        Self {
            non_empty_block_count,
            fluid_count,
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
        if old != state_id {
            let regs = crate::core::GameRegistries::global();
            let old_fluid = regs.is_fluid_state(old);
            let new_fluid = regs.is_fluid_state(state_id);
            if !old_fluid && new_fluid {
                self.fluid_count += 1;
            } else if old_fluid && !new_fluid {
                self.fluid_count = self.fluid_count.saturating_sub(1);
            }
        }
        old
    }

    #[inline]
    pub fn get_biome(&self, x: usize, y: usize, z: usize) -> u32 {
        debug_assert!(x < 4 && y < 4 && z < 4);
        self.biomes.get(Self::biome_index(x, y, z))
    }

    #[inline]
    pub fn set_biome(&mut self, x: usize, y: usize, z: usize, biome_id: u32) -> u32 {
        debug_assert!(x < 4 && y < 4 && z < 4);
        self.biomes.set(Self::biome_index(x, y, z), biome_id)
    }

    /// Sets all 64 biome cells of this section to a single uniform `biome_id` in O(1),
    /// keeping `PaletteStorage::Single(biome_id)` so `biomes().single_value()` returns `Some`.
    #[inline]
    pub fn set_uniform_biome(&mut self, biome_id: u32) {
        self.biomes.set_uniform(biome_id);
    }

    /// Sets all 4,096 blocks of this section to a single non-fluid `state_id` in O(1).
    #[inline]
    pub fn fill_uniform_non_fluid(&mut self, state_id: u32) {
        debug_assert!(!crate::core::GameRegistries::global().is_fluid_state(state_id));
        self.blocks.set_uniform(state_id);
        self.non_empty_block_count = if state_id == 0 { 0 } else { 4096 };
        self.fluid_count = 0;
    }

    /// Writes a non-fluid `state_id` into an assumed-empty cell during initial terrain fill
    /// without repeated registry fluid-range lookups.
    #[inline]
    pub fn set_fresh_non_fluid(&mut self, x: usize, y: usize, z: usize, state_id: u32) {
        debug_assert!(x < 16 && y < 16 && z < 16 && state_id != 0);
        debug_assert!(!crate::core::GameRegistries::global().is_fluid_state(state_id));
        let old = self.blocks.set(Self::block_index(x, y, z), state_id);
        if old == 0 {
            self.non_empty_block_count += 1;
        }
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

/// Progress is measured in half-block steps. The chunk owns the authoritative
/// state so unloading cannot leave a stale animation in the level.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PistonMove {
    pub moved_state: u32,
    pub facing: crate::core::Direction,
    pub extending: bool,
    pub progress: u8,
}

impl PistonMove {
    pub fn new(moved_state: u32, facing: crate::core::Direction, extending: bool) -> Self {
        Self {
            moved_state,
            facing,
            extending,
            progress: 0,
        }
    }
}

impl Chunk {
    pub(crate) fn advance_piston(&mut self, pos: BlockPos) {
        if let Some(mv) = self.piston_destinations.get_mut(&pos) {
            mv.progress += 1;
            self.dirty = true;
        }
    }
}

/// A full 16x(N*16)x16 chunk column (`net.minecraft.world.level.chunk.LevelChunk`).
#[derive(Debug, Clone)]
pub struct Chunk {
    pos: ChunkPos,
    min_y: i32,
    sections: Vec<ChunkSection>,
    block_entities: HashMap<BlockPos, BlockEntity>,
    /// Moving piston block entities. Cleared on any replacement.
    pub(crate) piston_destinations: HashMap<BlockPos, PistonMove>,
    dirty: bool,
    cached_packet: Option<Bytes>,
    /// Whether this chunk's dimension has skylight (`true` for Overworld, `false` for Nether/End).
    has_skylight: bool,
    /// Last propagated block light of this chunk (persisted in Anvil `BlockLight`).
    block_light: Option<Vec<DataLayer>>,
    /// Last propagated sky light of this chunk (persisted in Anvil `SkyLight`).
    sky_light: Option<Vec<DataLayer>>,
    /// Block changes made after this chunk first received light, waiting for incremental update.
    pending_light_updates: Vec<(BlockPos, u32, u32)>,
    /// Entity NBT of entities unloaded together with this chunk (persisted as `entities`).
    saved_entities: Vec<NbtCompound>,
    /// Structure starts anchored in this chunk (`structure_id -> BoundingBox`), persisted in Anvil `structures.starts`.
    structure_starts: HashMap<String, BoundingBox>,
    /// Structure references overlapping this chunk (`structure_id -> origin chunks`), persisted in Anvil `structures.References`.
    structure_references: HashMap<String, Vec<ChunkPos>>,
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
            piston_destinations: HashMap::new(),
            dirty: false,
            cached_packet: None,
            has_skylight: true,
            block_light: None,
            sky_light: None,
            pending_light_updates: Vec::new(),
            saved_entities: Vec::new(),
            structure_starts: HashMap::new(),
            structure_references: HashMap::new(),
        }
    }

    pub fn from_parts(pos: ChunkPos, min_y: i32, sections: Vec<ChunkSection>) -> Self {
        Self {
            pos,
            min_y,
            sections,
            block_entities: HashMap::new(),
            piston_destinations: HashMap::new(),
            dirty: false,
            cached_packet: None,
            has_skylight: true,
            block_light: None,
            sky_light: None,
            pending_light_updates: Vec::new(),
            saved_entities: Vec::new(),
            structure_starts: HashMap::new(),
            structure_references: HashMap::new(),
        }
    }

    pub fn block_entities(&self) -> &HashMap<BlockPos, BlockEntity> {
        &self.block_entities
    }

    pub fn block_entity(&self, pos: BlockPos) -> Option<&BlockEntity> {
        self.block_entities.get(&pos)
    }

    pub fn block_entity_mut(&mut self, pos: BlockPos) -> Option<&mut BlockEntity> {
        if self.block_entities.contains_key(&pos) {
            self.dirty = true;
            self.cached_packet = None;
        }
        self.block_entities.get_mut(&pos)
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
        self.cached_packet = None;
        self.block_light = None;
        self.sky_light = None;
        self.pending_light_updates.clear();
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
            if !self.piston_destinations.is_empty() {
                self.piston_destinations.remove(&BlockPos::new(
                    self.pos.x * 16 + (local_x & 15) as i32,
                    y,
                    self.pos.z * 16 + (local_z & 15) as i32,
                ));
            }
            self.dirty = true;
            self.cached_packet = None;
            if self.block_light.is_some() || self.sky_light.is_some() {
                self.pending_light_updates.push((
                    BlockPos::new((local_x & 15) as i32, y, (local_z & 15) as i32),
                    old,
                    state_id,
                ));
            }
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

    /// Fast block write for a freshly allocated `doFill` chunk (no initialized light or cached
    /// packet) when `state_id` is known to be a non-zero, non-fluid block (e.g. `default_block`).
    #[inline]
    pub fn fill_cell_4x8x4_fresh_non_fluid(
        &mut self,
        cell_x: usize,
        cell_y_min: i32,
        y_span: usize,
        cell_z: usize,
        state_id: u32,
    ) {
        debug_assert!(self.block_light.is_none() && self.sky_light.is_none());
        let rel_base = (cell_y_min - self.min_y) as usize;
        let sec_idx = rel_base >> 4;
        let ly0 = rel_base & 15;
        if sec_idx < self.sections.len() && ly0 + y_span <= 16 {
            let sec = &mut self.sections[sec_idx];
            for dz in 0..4usize {
                let lz = cell_z + dz;
                for dx in 0..4usize {
                    let lx = cell_x + dx;
                    for dy in 0..y_span {
                        sec.set_fresh_non_fluid(lx, ly0 + dy, lz, state_id);
                    }
                }
            }
            self.dirty = true;
        } else {
            for dz in 0..4usize {
                let lz = cell_z + dz;
                for dx in 0..4usize {
                    let lx = cell_x + dx;
                    for dy in 0..y_span {
                        self.set_block(lx, cell_y_min + dy as i32, lz, state_id);
                    }
                }
            }
        }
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

    /// Motion-blocking surface and biome for a precipitation sample.
    pub(crate) fn precipitation_surface(&self, x: usize, z: usize) -> Option<(i32, u32, u32)> {
        let flags = HeightmapFlags::global();
        for (idx, section) in self.sections.iter().enumerate().rev() {
            if section.is_empty() {
                continue;
            }
            for y in (0..16).rev() {
                let state = section.get_block(x, y, z);
                if flags.get(state) & (HM_MOTION_IN_HEIGHTMAP | HM_FLUID) != 0 {
                    return Some((
                        self.min_y + (idx * 16 + y) as i32,
                        state,
                        section.get_biome(x >> 2, y >> 2, z >> 2),
                    ));
                }
            }
        }
        None
    }

    /// Vanilla `PlayerSpawnFinder.getLevelRespawnPos` for one column: primes the live
    /// `WORLD_SURFACE` / `MOTION_BLOCKING` / `OCEAN_FLOOR` heightmaps for `(local_x, local_z)`
    /// on the fly and scans for a fluid-free block whose collision shape has a full top face.
    /// Returns the standing feet Y, or `None` when the column is open water / empty.
    pub fn spawn_surface_y(&self, local_x: usize, local_z: usize) -> Option<i32> {
        let flags = HeightmapFlags::global();
        let light = BlockLightTable::global();
        let min_y = self.min_y;
        let local_x = local_x & 15;
        let local_z = local_z & 15;

        let mut world_surface: Option<i32> = None;
        let mut motion_blocking: Option<i32> = None;
        let mut ocean_floor: Option<i32> = None;

        'sections: for (sec_idx, section) in self.sections.iter().enumerate().rev() {
            if section.is_empty() {
                continue;
            }
            for local_y in (0..16usize).rev() {
                let y = min_y + (sec_idx * 16 + local_y) as i32;
                let state = section.get_block(local_x, local_y, local_z);
                let f = flags.get(state);
                if f & HM_NOT_AIR != 0 && world_surface.is_none() {
                    world_surface = Some(y);
                }
                if f & HM_MOTION_IN_HEIGHTMAP != 0 && ocean_floor.is_none() {
                    ocean_floor = Some(y);
                }
                if f & (HM_MOTION_IN_HEIGHTMAP | HM_FLUID) != 0 && motion_blocking.is_none() {
                    motion_blocking = Some(y);
                }
                if world_surface.is_some() && motion_blocking.is_some() && ocean_floor.is_some() {
                    break 'sections;
                }
            }
        }

        let top_y = motion_blocking.unwrap_or(min_y - 1);
        if top_y < min_y {
            return None;
        }
        let surface = world_surface.unwrap_or(min_y - 1);
        let ocean = ocean_floor.unwrap_or(min_y - 1);
        if surface <= top_y && surface > ocean {
            return None;
        }

        for y in (min_y..=top_y + 1).rev() {
            let state = self.get_block(local_x, y, local_z);
            if flags.get(state) & HM_FLUID != 0 {
                break;
            }
            if light.is_top_face_full(state) {
                return Some(y + 1);
            }
        }
        None
    }

    /// Vanilla `PlayerSpawnFinder.getSpawnPosInChunk`: first valid standing position in the
    /// chunk, scanning `x` outer ascending and `z` inner ascending like vanilla.
    pub fn find_spawn_pos_in_chunk(&self) -> Option<BlockPos> {
        for local_x in 0..16usize {
            for local_z in 0..16usize {
                if let Some(y) = self.spawn_surface_y(local_x, local_z) {
                    return Some(BlockPos::new(
                        self.pos.x * 16 + local_x as i32,
                        y,
                        self.pos.z * 16 + local_z as i32,
                    ));
                }
            }
        }
        None
    }

    /// Returns the already-cached encoded chunk packet if valid (usable under a shared read lock).
    pub fn get_cached_packet(&self) -> Option<Bytes> {
        self.cached_packet.clone()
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

    pub fn structure_starts(&self) -> &HashMap<String, BoundingBox> {
        &self.structure_starts
    }

    pub fn set_structure_start(&mut self, structure_id: String, bbox: BoundingBox) {
        self.structure_starts.insert(structure_id, bbox);
        self.dirty = true;
    }

    pub fn structure_references(&self) -> &HashMap<String, Vec<ChunkPos>> {
        &self.structure_references
    }

    pub fn add_structure_reference(&mut self, structure_id: &str, origin_chunk: ChunkPos) {
        let list = self
            .structure_references
            .entry(structure_id.to_owned())
            .or_default();
        if !list.contains(&origin_chunk) {
            list.push(origin_chunk);
            self.dirty = true;
        }
    }

    /// Returns every structure ID anchored in this chunk whose bounding box contains `pos`.
    pub fn active_structures_at(&self, pos: BlockPos) -> Vec<&str> {
        self.structure_starts
            .iter()
            .filter(|(_, bb)| bb.contains(pos))
            .map(|(id, _)| id.as_str())
            .collect()
    }

    /// Drops the cached encoded chunk packet so it is rebuilt on next send.
    /// Propagated light layers are kept for incremental seam/correction updates.
    pub fn invalidate_cached_packet(&mut self) {
        self.cached_packet = None;
    }

    /// Stores an encoded chunk packet body as the shared zero-copy cache entry.
    pub fn set_cached_packet(&mut self, body: impl Into<Bytes>) {
        self.cached_packet = Some(body.into());
    }

    /// Whether this chunk's dimension has skylight (`true` for Overworld, `false` for Nether/End).
    pub fn has_skylight(&self) -> bool {
        self.has_skylight
    }

    /// Sets whether this chunk's dimension has skylight.
    pub fn set_has_skylight(&mut self, has_skylight: bool) {
        if self.has_skylight != has_skylight {
            self.has_skylight = has_skylight;
            self.cached_packet = None;
            if !has_skylight {
                self.sky_light = None;
            }
        }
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

    /// Last propagated per-section sky light of this chunk, if known.
    pub fn sky_light(&self) -> Option<&[DataLayer]> {
        self.sky_light.as_deref()
    }

    /// Stores freshly propagated per-section sky light and invalidates the packet cache.
    pub fn set_sky_light(&mut self, layers: Vec<DataLayer>) {
        self.sky_light = Some(layers);
        self.cached_packet = None;
    }

    /// Mutable block-light layers for in-place propagation.
    pub fn block_light_mut(&mut self) -> Option<&mut [DataLayer]> {
        self.cached_packet = None;
        self.block_light.as_deref_mut()
    }

    /// Mutable sky-light layers for in-place propagation.
    pub fn sky_light_mut(&mut self) -> Option<&mut [DataLayer]> {
        self.cached_packet = None;
        self.sky_light.as_deref_mut()
    }

    /// Whether both required light channels have storage allocated.
    pub fn is_light_initialized(&self) -> bool {
        self.block_light.is_some() && (!self.has_skylight || self.sky_light.is_some())
    }

    /// Allocates fresh zeroed DataLayer storage for this chunk's required channels.
    pub(crate) fn reset_light_layers(&mut self) {
        let count = self.sections.len();
        self.block_light = Some(vec![DataLayer::default(); count]);
        self.sky_light = self.has_skylight.then(|| vec![DataLayer::default(); count]);
        self.pending_light_updates.clear();
        self.cached_packet = None;
    }

    /// Block light at chunk-local `(x, y, z)`; `0` when uninitialized or out of bounds.
    pub fn block_light_at(&self, local_x: usize, y: i32, local_z: usize) -> u8 {
        let Some((sec_idx, ly)) = self.section_coords(y) else {
            return 0;
        };
        let Some(layer) = self.block_light.as_ref().and_then(|l| l.get(sec_idx)) else {
            return 0;
        };
        layer.get(local_x & 15, ly, local_z & 15)
    }

    /// Sky light at chunk-local `(x, y, z)`; `0` when uninitialized or out of bounds.
    pub fn sky_light_at(&self, local_x: usize, y: i32, local_z: usize) -> u8 {
        if !self.has_skylight {
            return 0;
        }
        let Some((sec_idx, ly)) = self.section_coords(y) else {
            return 0;
        };
        let Some(layer) = self.sky_light.as_ref().and_then(|l| l.get(sec_idx)) else {
            return 0;
        };
        layer.get(local_x & 15, ly, local_z & 15)
    }

    pub(crate) fn set_block_light_at(&mut self, local_x: usize, y: i32, local_z: usize, level: u8) {
        let Some((sec_idx, ly)) = self.section_coords(y) else {
            return;
        };
        let Some(layer) = self.block_light.as_mut().and_then(|l| l.get_mut(sec_idx)) else {
            return;
        };
        layer.set(local_x & 15, ly, local_z & 15, level);
        self.cached_packet = None;
    }

    pub(crate) fn set_sky_light_at(&mut self, local_x: usize, y: i32, local_z: usize, level: u8) {
        if !self.has_skylight {
            return;
        }
        let Some((sec_idx, ly)) = self.section_coords(y) else {
            return;
        };
        let Some(layer) = self.sky_light.as_mut().and_then(|l| l.get_mut(sec_idx)) else {
            return;
        };
        layer.set(local_x & 15, ly, local_z & 15, level);
        self.cached_packet = None;
    }

    /// Drains pending block changes recorded after light initialization.
    pub(crate) fn take_pending_light_updates(&mut self) -> Vec<(BlockPos, u32, u32)> {
        std::mem::take(&mut self.pending_light_updates)
    }

    /// Whether block edits are waiting for incremental light propagation.
    pub fn has_pending_light_updates(&self) -> bool {
        !self.pending_light_updates.is_empty()
    }

    /// Runs single-chunk initial block and sky lighting in place.
    pub fn initialize_light(&mut self) {
        let pos = self.pos;
        let _ = LightWorld::new(std::iter::once(self)).ensure_chunk_initialized(pos);
    }

    /// Returns a cached zero-copy `Bytes` of the encoded MC 26.3
    /// `ClientboundLevelChunkWithLightPacket` body, initializing light on first access.
    pub fn cached_chunk_with_light_packet(&mut self) -> Bytes {
        if let Some(cached) = &self.cached_packet {
            return cached.clone();
        }
        if !self.is_light_initialized() {
            self.initialize_light();
        }
        let encoded = self.initialized_packet(None).freeze();
        self.cached_packet = Some(encoded.clone());
        encoded
    }

    /// Encodes the full MC 26.3 `ClientboundLevelChunkWithLightPacket` body using this
    /// chunk's in-place DataLayers, running single-chunk initialization if needed.
    pub fn encode_chunk_with_light_packet(&self) -> Vec<u8> {
        if !self.is_light_initialized() {
            let mut standalone = self.clone();
            standalone.initialize_light();
            return standalone.encode_chunk_with_light_packet();
        }
        self.initialized_packet(None).into()
    }

    pub(super) fn initialized_packet(
        &self,
        anti_xray: Option<(&AntiXrayEngine, &ChunkBlockView<'_>)>,
    ) -> bytes::BytesMut {
        debug_assert!(self.is_light_initialized());
        let block_layers = self.block_light.as_deref().unwrap_or(&[]);
        let sky_layers = self.sky_light.as_deref();
        let light = ChunkLightData::compute_with_sky(self, block_layers, sky_layers);
        self.chunk_packet_buffer(&light, anti_xray)
    }

    /// Encodes the full MC 26.3 `ClientboundLevelChunkWithLightPacket` body with precomputed
    /// light data and optional Anti-Xray obfuscation of the block sections.
    pub fn encode_chunk_packet(
        &self,
        light: &ChunkLightData,
        anti_xray: Option<(&AntiXrayEngine, &ChunkBlockView<'_>)>,
    ) -> Vec<u8> {
        self.chunk_packet_buffer(light, anti_xray).into()
    }

    fn chunk_packet_buffer(
        &self,
        light: &ChunkLightData,
        anti_xray: Option<(&AntiXrayEngine, &ChunkBlockView<'_>)>,
    ) -> bytes::BytesMut {
        // Serialize sections first to size the retained packet buffer.
        let mut sec_buf = PacketWriter::with_capacity(self.sections.len() * 1024);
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
        let layers = light.sky_updates.len() + light.block_updates.len();
        let capacity =
            sec_buf.as_slice().len() + layers * (super::light::DATA_LAYER_BYTES + 2) + 1024;
        let mut w = PacketWriter::with_capacity(capacity);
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
        w.write_byte_array(sec_buf.as_slice());

        // 3. Block entities: packed XZ (u8), y (i16), type (VarInt), OPTIONAL_COMPOUND_TAG
        //    (`FriendlyByteBuf.writeNbt`: 0x0A compound or 0x00 TAG_End, no boolean prefix).
        w.write_varint(self.block_entities.len() as i32);
        let tables = crate::core::GameplayTables::global();
        for (be_pos, be) in &self.block_entities {
            let packed = ((be_pos.x & 15) << 4 | (be_pos.z & 15)) as u8;
            w.write_u8(packed);
            w.write_i16(be_pos.y as i16);
            let type_name = match be {
                BlockEntity::Jukebox { .. } => "minecraft:jukebox",
                BlockEntity::Chest { .. } => "minecraft:chest",
                BlockEntity::Sign { .. } => "minecraft:sign",
                BlockEntity::Furnace { .. } => "minecraft:furnace",
                BlockEntity::Hopper { .. } => "minecraft:hopper",
                BlockEntity::BrewingStand { .. } => "minecraft:brewing_stand",
                BlockEntity::Beehive { .. } => "minecraft:beehive",
                BlockEntity::Beacon { .. } => "minecraft:beacon",
            };
            w.write_varint(tables.block_entity_type_id(type_name).unwrap_or(0) as i32);
            let tag = be.to_nbt(*be_pos);
            w.write_network_nbt(Some(&NbtTag::Compound(tag)))
                .expect("block entity NBT must be valid homogeneous NBT");
        }

        // 4. Light update data
        light.write_network(&mut w);

        w.into_bytes()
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

    #[test]
    fn vanilla_spawn_surface_follows_heightmap_and_full_top_face_rules() {
        use crate::core::GameRegistries;
        use crate::world::BlockLightTable;

        let regs = GameRegistries::global();
        let stone = regs.block_state_id("minecraft:stone").unwrap();
        let water = regs.block_state_id("minecraft:water").unwrap();
        let poppy = regs.block_state_id("minecraft:poppy").unwrap();
        let slab = regs.block_state_id("minecraft:oak_slab").unwrap();
        let farmland = regs.block_state_id("minecraft:farmland").unwrap();
        let light = BlockLightTable::global();
        assert!(light.is_top_face_full(stone));
        assert!(!light.is_top_face_full(water));
        assert!(!light.is_top_face_full(slab));
        assert!(!light.is_top_face_full(farmland));

        let mut chunk = Chunk::new_empty(ChunkPos::new(2, -3), -64, 24);
        // Stone floor at y=-50 with water on top: heightmap rejects open water columns.
        chunk.set_block(0, -50, 0, stone);
        chunk.set_block(0, -49, 0, water);
        assert_eq!(chunk.spawn_surface_y(0, 0), None);

        // Non-motion flower above ground: scan from MOTION_BLOCKING+1 returns the ground top.
        chunk.set_block(0, -49, 0, poppy);
        assert_eq!(chunk.spawn_surface_y(0, 0), Some(-49));

        // Bottom slab is motion-blocking but not full-face; floor falls through to stone below.
        chunk.set_block(0, -49, 0, slab);
        assert_eq!(chunk.spawn_surface_y(0, 0), Some(-49));

        // Plain stone floor: standing position is directly above it.
        chunk.set_block(0, -49, 0, 0);
        assert_eq!(chunk.spawn_surface_y(0, 0), Some(-49));
        // Empty column has no MOTION_BLOCKING top (`topY < minY`) and is rejected.
        chunk.set_block(0, -50, 0, 0);
        assert_eq!(chunk.spawn_surface_y(0, 0), None);
        // Chunk scan order is x-outer / z-inner ascending.
        chunk.set_block(0, -50, 1, stone);
        chunk.set_block(1, -50, 0, stone);
        assert_eq!(
            chunk.find_spawn_pos_in_chunk(),
            Some(BlockPos::new(2 * 16, -49, -3 * 16 + 1))
        );
    }

    #[test]
    fn superflat_generator_spawn_height_matches_floor_top() {
        use crate::world::generator::{ChunkGenerator, SuperflatGenerator};

        let generator = SuperflatGenerator::default();
        assert_eq!(generator.spawn_height(OVERWORLD_MIN_Y, 24 * 16), -48);
        assert_eq!(generator.spawn_origin_chunk(), ChunkPos::ZERO);
        let chunk = generator.generate_chunk(ChunkPos::ZERO);
        assert_eq!(
            chunk.find_spawn_pos_in_chunk(),
            Some(BlockPos::new(0, -48, 0))
        );
    }

    #[test]
    fn chunk_packet_encodes_block_entities_without_extra_bool_prefix() {
        use crate::world::generator::{ChunkGenerator, SuperflatGenerator};

        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        let sign_pos = BlockPos::new(3, -48, 5);
        chunk.set_block_entity(
            sign_pos,
            BlockEntity::Sign {
                front_lines: [
                    "Line 1".to_owned(),
                    String::new(),
                    "Line 3".to_owned(),
                    String::new(),
                ],
                back_lines: Default::default(),
            },
        );
        let body = chunk.encode_chunk_with_light_packet();
        let mut r = PacketReader::new(&body);
        assert_eq!(r.read_i32().unwrap(), 0);
        assert_eq!(r.read_i32().unwrap(), 0);
        let hm_count = r.read_varint().unwrap();
        for _ in 0..hm_count {
            let _ = r.read_varint().unwrap();
            let len = r.read_varint().unwrap();
            for _ in 0..len {
                let _ = r.read_i64().unwrap();
            }
        }
        let sec_len = r.read_varint().unwrap() as usize;
        let _ = r.read_bytes(sec_len).unwrap();

        // Block entities list (`OPTIONAL_COMPOUND_TAG` starts directly with `0x0A` Compound).
        assert_eq!(r.read_varint().unwrap(), 1);
        assert_eq!(r.read_u8().unwrap(), (3 << 4) | 5);
        assert_eq!(r.read_i16().unwrap(), -48);
        let _type_id = r.read_varint().unwrap();
        let Some(NbtTag::Compound(tag)) = r.read_network_nbt().unwrap() else {
            panic!("expected OPTIONAL_COMPOUND_TAG without boolean prefix");
        };
        assert_eq!(tag.get_string("id"), Some("minecraft:sign"));
    }
}
