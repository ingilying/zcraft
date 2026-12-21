//! 4-bit nibble light storage (`net.minecraft.world.level.chunk.DataLayer`), per-`BlockState`
//! light properties, and block-light BFS propagation for `ClientboundLightUpdatePacketData`.
//!
//! Propagation follows vanilla `BlockLightEngine`: a neighbour cell receives
//! `from_level - max(1, neighbour_light_dampening)`, emitter cells start at their own emission,
//! and shape-based face occlusion (`useShapeForLightOcclusion`) is intentionally ignored.

use std::collections::{HashSet, VecDeque};

use crate::core::{BitSet, ChunkPos};
use crate::protocol::PacketWriter;

use super::chunk::Chunk;

/// Byte length of one 16x16x16 4-bit nibble array (`4096 / 2`).
pub const DATA_LAYER_BYTES: usize = 2048;

/// Build-time generated per-`BlockState` light tables (see `build.rs`).
mod generated {
    include!(concat!(env!("OUT_DIR"), "/block_light.rs"));
}

/// Frozen per-`BlockState` light properties of MC 26.3 (generated at build time from
/// `assets/generated/block_light.json`).
#[derive(Debug)]
pub struct BlockLightTable;

impl BlockLightTable {
    /// Returns the process-wide frozen `BlockLightTable`.
    pub fn global() -> &'static Self {
        static INSTANCE: BlockLightTable = BlockLightTable;
        &INSTANCE
    }

    /// Light emission (`0..=15`) of a block state; `0` for unknown IDs.
    pub fn emission(&self, state_id: u32) -> u8 {
        generated::EMISSION
            .get(state_id as usize)
            .copied()
            .unwrap_or(0)
    }

    /// Light opacity (`0..=15`, `15` = fully opaque) of a block state; `15` for unknown IDs.
    pub fn dampening(&self, state_id: u32) -> u8 {
        generated::DAMPENING
            .get(state_id as usize)
            .copied()
            .unwrap_or(15)
            .min(15)
    }

    /// Whether a block state counts as a solid neighbour for Anti-Xray exposure checks
    /// (approximates Paper's `isRedstoneConductor`); `true` for unknown IDs.
    pub fn is_solid(&self, state_id: u32) -> bool {
        generated::SOLID
            .get(state_id as usize)
            .copied()
            .unwrap_or(1)
            != 0
    }

    /// Whether a block state changes block light when placed (`emission` or `dampening` differs).
    pub fn has_different_light_properties(&self, old_state: u32, new_state: u32) -> bool {
        old_state != new_state
            && (self.emission(old_state) != self.emission(new_state)
                || self.dampening(old_state) != self.dampening(new_state))
    }
}

/// 4-bit nibble array storing light levels (`0..=15`) for a 16x16x16 section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataLayer {
    data: [u8; DATA_LAYER_BYTES],
}

impl Default for DataLayer {
    fn default() -> Self {
        Self::new_filled(0)
    }
}

impl DataLayer {
    pub fn new_filled(level: u8) -> Self {
        let clamped = level & 0x0F;
        let packed = clamped | (clamped << 4);
        Self {
            data: [packed; DATA_LAYER_BYTES],
        }
    }

    #[inline]
    const fn index(x: usize, y: usize, z: usize) -> usize {
        (y << 8) | (z << 4) | x
    }

    pub fn get(&self, x: usize, y: usize, z: usize) -> u8 {
        debug_assert!(x < 16 && y < 16 && z < 16);
        let idx = Self::index(x, y, z);
        let byte = self.data[idx >> 1];
        if (idx & 1) == 0 {
            byte & 0x0F
        } else {
            (byte >> 4) & 0x0F
        }
    }

    pub fn set(&mut self, x: usize, y: usize, z: usize, level: u8) {
        debug_assert!(x < 16 && y < 16 && z < 16);
        let idx = Self::index(x, y, z);
        let byte_idx = idx >> 1;
        let clamped = level & 0x0F;
        if (idx & 1) == 0 {
            self.data[byte_idx] = (self.data[byte_idx] & 0xF0) | clamped;
        } else {
            self.data[byte_idx] = (self.data[byte_idx] & 0x0F) | (clamped << 4);
        }
    }

    pub fn is_all_zero(&self) -> bool {
        self.data.iter().all(|&b| b == 0)
    }

    pub fn as_bytes(&self) -> &[u8; DATA_LAYER_BYTES] {
        &self.data
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let data: [u8; DATA_LAYER_BYTES] = bytes.try_into().ok()?;
        Some(Self { data })
    }

    pub fn to_i8_vec(&self) -> Vec<i8> {
        self.data.iter().map(|&b| b as i8).collect()
    }

    pub fn from_i8_slice(bytes: &[i8]) -> Option<Self> {
        if bytes.len() != DATA_LAYER_BYTES {
            return None;
        }
        let mut data = [0u8; DATA_LAYER_BYTES];
        for (dst, &src) in data.iter_mut().zip(bytes.iter()) {
            *dst = src as u8;
        }
        Some(Self { data })
    }
}

/// Flat snapshot of block states (and propagated block light) covering a rectangular column
/// region spanning one or more chunks. Cells of chunks that were never copied stay air.
///
/// Region-local indexing is `((y - min_y) * size_z + (z - min_z)) * size_x + (x - min_x)`.
#[derive(Debug)]
pub struct BlockRegion {
    min_x: i32,
    min_y: i32,
    min_z: i32,
    size_x: usize,
    size_y: usize,
    size_z: usize,
    states: Vec<u16>,
    light: Vec<u8>,
    sky_light: Vec<u8>,
    /// Chunks whose block states were actually copied in (the rest of the region is air
    /// because the chunk is not loaded, not because it is empty).
    loaded_chunks: HashSet<ChunkPos>,
}

impl BlockRegion {
    /// Creates an all-air region.
    pub fn new(
        min_x: i32,
        min_y: i32,
        min_z: i32,
        size_x: usize,
        size_y: usize,
        size_z: usize,
    ) -> Self {
        let len = size_x * size_y * size_z;
        Self {
            min_x,
            min_y,
            min_z,
            size_x,
            size_y,
            size_z,
            states: vec![0; len],
            light: vec![0; len],
            sky_light: vec![0; len],
            loaded_chunks: HashSet::new(),
        }
    }

    #[inline]
    fn index_of(&self, x: i32, y: i32, z: i32) -> Option<usize> {
        let lx = x.checked_sub(self.min_x)? as usize;
        let ly = y.checked_sub(self.min_y)? as usize;
        let lz = z.checked_sub(self.min_z)? as usize;
        if lx >= self.size_x || ly >= self.size_y || lz >= self.size_z {
            return None;
        }
        Some((ly * self.size_z + lz) * self.size_x + lx)
    }

    /// Whether world position `(x, y, z)` lies inside this region.
    pub fn contains(&self, x: i32, y: i32, z: i32) -> bool {
        self.index_of(x, y, z).is_some()
    }

    /// Whether the chunk containing `(x, z)` was copied into this region.
    pub fn chunk_loaded(&self, x: i32, z: i32) -> bool {
        self.loaded_chunks.contains(&ChunkPos::new(x >> 4, z >> 4))
    }

    /// Block state at world position `(x, y, z)`; air (`0`) outside the region.
    pub fn state(&self, x: i32, y: i32, z: i32) -> u32 {
        self.index_of(x, y, z)
            .map(|i| u32::from(self.states[i]))
            .unwrap_or(0)
    }

    /// Block light level at world position `(x, y, z)`; `0` outside the region.
    pub fn light(&self, x: i32, y: i32, z: i32) -> u8 {
        self.index_of(x, y, z).map(|i| self.light[i]).unwrap_or(0)
    }

    /// Sky light level at world position `(x, y, z)`; `0` outside the region.
    pub fn sky_light(&self, x: i32, y: i32, z: i32) -> u8 {
        self.index_of(x, y, z)
            .map(|i| self.sky_light[i])
            .unwrap_or(0)
    }

    /// Builds a region covering `chunk` plus every chunk within `radius` chunks (Chebyshev)
    /// returned by `lookup`; chunks that are not available stay air.
    pub fn around<'a>(
        chunk: &Chunk,
        radius: i32,
        lookup: impl Fn(ChunkPos) -> Option<&'a Chunk>,
    ) -> Self {
        let radius = radius.max(0);
        let side = (radius * 2 + 1) as usize * 16;
        let mut region = BlockRegion::new(
            (chunk.pos().x - radius) * 16,
            chunk.min_y(),
            (chunk.pos().z - radius) * 16,
            side,
            chunk.sections().len() * 16,
            side,
        );
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                let pos = ChunkPos::new(chunk.pos().x + dx, chunk.pos().z + dz);
                if pos == chunk.pos() {
                    region.copy_chunk(chunk);
                } else if let Some(neighbour) = lookup(pos) {
                    region.copy_chunk(neighbour);
                }
            }
        }
        region
    }

    /// Copies every section of `chunk` into this region (parts outside the region are skipped).
    pub fn copy_chunk(&mut self, chunk: &Chunk) {
        self.loaded_chunks.insert(chunk.pos());
        let base_x = chunk.pos().x * 16 - self.min_x;
        let base_z = chunk.pos().z * 16 - self.min_z;
        if base_x < 0 || base_z < 0 {
            return;
        }
        let (base_x, base_z) = (base_x as usize, base_z as usize);
        if base_x + 16 > self.size_x || base_z + 16 > self.size_z {
            return;
        }

        for (sec_idx, section) in chunk.sections().iter().enumerate() {
            let Some(base_y) = (chunk.min_y() + sec_idx as i32 * 16)
                .checked_sub(self.min_y)
                .and_then(|v| usize::try_from(v).ok())
            else {
                continue;
            };
            if base_y + 16 > self.size_y {
                continue;
            }
            let single = section.blocks().single_value();
            if section.is_empty() && single.is_none_or(|v| v == 0) {
                continue; // already air
            }

            for ly in 0..16usize {
                for lz in 0..16usize {
                    let row = ((base_y + ly) * self.size_z + base_z + lz) * self.size_x + base_x;
                    match single {
                        Some(value) => {
                            let packed = value.min(u32::from(u16::MAX)) as u16;
                            self.states[row..row + 16].fill(packed);
                        }
                        None => {
                            for lx in 0..16usize {
                                let value = section.get_block(lx, ly, lz);
                                self.states[row + lx] = value.min(u32::from(u16::MAX)) as u16;
                            }
                        }
                    }
                }
            }
        }
    }

    /// Runs a breadth-first block-light propagation over the whole region, seeded by every
    /// emitting block state. Light never leaves the region bounds.
    pub fn propagate_block_light(&mut self) {
        let table = BlockLightTable::global();
        let layer = self.size_x * self.size_z;
        let mut queue: VecDeque<usize> = VecDeque::new();

        for (i, &state) in self.states.iter().enumerate() {
            let emission = table.emission(u32::from(state));
            if emission > 0 {
                self.light[i] = emission;
                queue.push_back(i);
            }
        }

        while let Some(i) = queue.pop_front() {
            let level = i32::from(self.light[i]);
            if level <= 1 {
                continue;
            }
            let x = i % self.size_x;
            let z = (i / self.size_x) % self.size_z;
            let y = i / layer;

            let mut neighbours = [0usize; 6];
            let mut count = 0;
            if x > 0 {
                neighbours[count] = i - 1;
                count += 1;
            }
            if x + 1 < self.size_x {
                neighbours[count] = i + 1;
                count += 1;
            }
            if z > 0 {
                neighbours[count] = i - self.size_x;
                count += 1;
            }
            if z + 1 < self.size_z {
                neighbours[count] = i + self.size_x;
                count += 1;
            }
            if y > 0 {
                neighbours[count] = i - layer;
                count += 1;
            }
            if y + 1 < self.size_y {
                neighbours[count] = i + layer;
                count += 1;
            }

            for &n in &neighbours[..count] {
                let opacity = i32::from(table.dampening(u32::from(self.states[n])).max(1));
                let new_level = level - opacity;
                if new_level > i32::from(self.light[n]) {
                    self.light[n] = new_level as u8;
                    if new_level > 1 {
                        queue.push_back(n);
                    }
                }
            }
        }
    }

    /// Starlight-style sky-light propagation over the whole region:
    /// 1. Direct column scan from top down sets `sky_light = 15` through all zero-dampening
    ///    blocks (air, glass, torches, fences, grass) and records each column's first occluding Y.
    /// 2. Only boundary cells adjacent to a lower/occluded neighbour column or above a
    ///    semi-transparent block (`dampening in 1..15`) are seeded into the BFS queue.
    /// 3. 3D BFS attenuates by `max(1, neighbour_dampening)` into caves, overhangs, and water.
    pub fn propagate_sky_light(&mut self) {
        self.sky_light.fill(0);
        if self.size_x == 0 || self.size_y == 0 || self.size_z == 0 {
            return;
        }
        let table = BlockLightTable::global();
        let layer = self.size_x * self.size_z;
        // First Y (from top) with dampening > 0 for each column, or -1 if open to void.
        let mut first_occluding_y = vec![-1i32; layer];
        let mut queue: VecDeque<usize> = VecDeque::new();

        // Phase 1: direct column scan top -> bottom
        for lz in 0..self.size_z {
            for lx in 0..self.size_x {
                let col_idx = lz * self.size_x + lx;
                for ly in (0..self.size_y).rev() {
                    let idx = ly * layer + col_idx;
                    let damp = table.dampening(u32::from(self.states[idx]));
                    if damp == 0 {
                        self.sky_light[idx] = 15;
                    } else {
                        first_occluding_y[col_idx] = ly as i32;
                        // If the very top cell of the region is semi-transparent (e.g. water/leaves),
                        // skylight enters from above max_y with attenuation.
                        if ly + 1 == self.size_y && damp < 15 {
                            let level = 15 - damp;
                            self.sky_light[idx] = level;
                            if level > 1 {
                                queue.push_back(idx);
                            }
                        }
                        break;
                    }
                }
            }
        }

        // Phase 2: enqueue boundary direct-sky cells
        for lz in 0..self.size_z {
            for lx in 0..self.size_x {
                let col_idx = lz * self.size_x + lx;
                let occ_y = first_occluding_y[col_idx];
                let start_y = (occ_y + 1).max(0) as usize;
                if start_y >= self.size_y {
                    continue;
                }

                // Highest occluding Y among the 4 horizontal neighbours
                let mut max_neighbour_occ = -1i32;
                if lx > 0 {
                    max_neighbour_occ = max_neighbour_occ.max(first_occluding_y[col_idx - 1]);
                }
                if lx + 1 < self.size_x {
                    max_neighbour_occ = max_neighbour_occ.max(first_occluding_y[col_idx + 1]);
                }
                if lz > 0 {
                    max_neighbour_occ =
                        max_neighbour_occ.max(first_occluding_y[col_idx - self.size_x]);
                }
                if lz + 1 < self.size_z {
                    max_neighbour_occ =
                        max_neighbour_occ.max(first_occluding_y[col_idx + self.size_x]);
                }

                // Enqueue cells at y <= max_neighbour_occ (adjacent to cliff/overhang shadow)
                let upper_seed_y = if max_neighbour_occ >= start_y as i32 {
                    (max_neighbour_occ as usize).min(self.size_y - 1)
                } else {
                    0
                };
                if max_neighbour_occ >= start_y as i32 {
                    for ly in start_y..=upper_seed_y {
                        queue.push_back(ly * layer + col_idx);
                    }
                }

                // Also enqueue the bottom-most direct-sky cell if it sits directly above a
                // semi-transparent block (dampening in 1..15) and wasn't already enqueued above.
                if start_y > 0 {
                    let below_idx = (start_y - 1) * layer + col_idx;
                    let below_damp = table.dampening(u32::from(self.states[below_idx]));
                    if (1..15).contains(&below_damp) && max_neighbour_occ < start_y as i32 {
                        queue.push_back(start_y * layer + col_idx);
                    }
                }
            }
        }

        // Phase 3: 3D BFS attenuation
        while let Some(i) = queue.pop_front() {
            let level = i32::from(self.sky_light[i]);
            if level <= 1 {
                continue;
            }
            let x = i % self.size_x;
            let z = (i / self.size_x) % self.size_z;
            let y = i / layer;

            let mut neighbours = [0usize; 6];
            let mut count = 0;
            if x > 0 {
                neighbours[count] = i - 1;
                count += 1;
            }
            if x + 1 < self.size_x {
                neighbours[count] = i + 1;
                count += 1;
            }
            if z > 0 {
                neighbours[count] = i - self.size_x;
                count += 1;
            }
            if z + 1 < self.size_z {
                neighbours[count] = i + self.size_x;
                count += 1;
            }
            if y > 0 {
                neighbours[count] = i - layer;
                count += 1;
            }
            if y + 1 < self.size_y {
                neighbours[count] = i + layer;
                count += 1;
            }

            for &n in &neighbours[..count] {
                let opacity = i32::from(table.dampening(u32::from(self.states[n])).max(1));
                let new_level = level - opacity;
                if new_level > i32::from(self.sky_light[n]) {
                    self.sky_light[n] = new_level as u8;
                    if new_level > 1 {
                        queue.push_back(n);
                    }
                }
            }
        }
    }

    /// Copies the sky light of the chunk column at `pos` into one `DataLayer` per section.
    /// Sections or cells outside the region stay dark.
    pub fn extract_sky_light(
        &self,
        pos: ChunkPos,
        min_y: i32,
        section_count: usize,
    ) -> Vec<DataLayer> {
        let mut layers = Vec::with_capacity(section_count);
        for sec_idx in 0..section_count {
            let mut layer = DataLayer::new_filled(0);
            let base_y = min_y + sec_idx as i32 * 16;
            for ly in 0..16 {
                for lz in 0..16 {
                    for lx in 0..16 {
                        let level = self.sky_light(
                            pos.x * 16 + lx as i32,
                            base_y + ly as i32,
                            pos.z * 16 + lz as i32,
                        );
                        if level > 0 {
                            layer.set(lx, ly, lz, level);
                        }
                    }
                }
            }
            layers.push(layer);
        }
        layers
    }

    /// Copies the block light of the chunk column at `pos` into one `DataLayer` per section.
    /// Sections or cells outside the region stay dark.
    pub fn extract_block_light(
        &self,
        pos: ChunkPos,
        min_y: i32,
        section_count: usize,
    ) -> Vec<DataLayer> {
        let mut layers = Vec::with_capacity(section_count);
        for sec_idx in 0..section_count {
            let mut layer = DataLayer::new_filled(0);
            let base_y = min_y + sec_idx as i32 * 16;
            for ly in 0..16 {
                for lz in 0..16 {
                    for lx in 0..16 {
                        let level = self.light(
                            pos.x * 16 + lx as i32,
                            base_y + ly as i32,
                            pos.z * 16 + lz as i32,
                        );
                        if level > 0 {
                            layer.set(lx, ly, lz, level);
                        }
                    }
                }
            }
            layers.push(layer);
        }
        layers
    }
}

/// Encoded light section masks and nibble arrays for `ClientboundLightUpdatePacketData`.
#[derive(Debug, Clone)]
pub struct ChunkLightData {
    pub sky_y_mask: BitSet,
    pub block_y_mask: BitSet,
    pub empty_sky_y_mask: BitSet,
    pub empty_block_y_mask: BitSet,
    pub sky_updates: Vec<DataLayer>,
    pub block_updates: Vec<DataLayer>,
}

impl ChunkLightData {
    /// Packs precomputed per-section block light and optional sky light layers for `chunk`.
    /// When `!chunk.has_skylight()`, all `empty_sky_y_mask` bits are set and no `sky_updates`
    /// are sent. When `chunk.has_skylight()` and `sky_light` is `None`, single-chunk Starlight
    /// sky-light propagation is computed automatically.
    /// Produces `sections.len() + 2` light sections (`min_section - 1 ..= max_section + 1`).
    pub fn compute_with_sky(
        chunk: &Chunk,
        block_light: &[DataLayer],
        sky_light: Option<&[DataLayer]>,
    ) -> Self {
        let section_count = chunk.sections().len();
        assert_eq!(
            block_light.len(),
            section_count,
            "block light layers must align 1:1 with chunk sections"
        );
        let light_sections = section_count + 2;

        let mut sky_y_mask = BitSet::repeat(false, light_sections);
        let mut block_y_mask = BitSet::repeat(false, light_sections);
        let mut empty_sky_y_mask = BitSet::repeat(false, light_sections);
        let mut empty_block_y_mask = BitSet::repeat(false, light_sections);
        let mut sky_updates = Vec::new();
        let mut block_updates = Vec::new();

        let fallback_sky: Option<Vec<DataLayer>> = if chunk.has_skylight() && sky_light.is_none() {
            let mut region = BlockRegion::around(chunk, 0, |_| None);
            region.propagate_sky_light();
            Some(region.extract_sky_light(chunk.pos(), chunk.min_y(), section_count))
        } else {
            None
        };
        let resolved_sky = if chunk.has_skylight() {
            sky_light.or(fallback_sky.as_deref())
        } else {
            None
        };

        for light_idx in 0..light_sections {
            if light_idx == 0 || light_idx == light_sections - 1 {
                // Below world bottom / above world top -> no block light
                empty_block_y_mask.set(light_idx, true);
            } else {
                let layer = &block_light[light_idx - 1];
                if layer.is_all_zero() {
                    empty_block_y_mask.set(light_idx, true);
                } else {
                    block_y_mask.set(light_idx, true);
                    block_updates.push(layer.clone());
                }
            }

            if !chunk.has_skylight() {
                empty_sky_y_mask.set(light_idx, true);
                continue;
            }

            if light_idx == 0 {
                // Below world bottom -> dark
                empty_sky_y_mask.set(light_idx, true);
                continue;
            }
            if light_idx == light_sections - 1 {
                // Above world top -> full skylight (15)
                sky_y_mask.set(light_idx, true);
                sky_updates.push(DataLayer::new_filled(15));
                continue;
            }

            let layer = &resolved_sky.expect("skylight layers present")[light_idx - 1];
            if layer.is_all_zero() {
                empty_sky_y_mask.set(light_idx, true);
            } else {
                sky_y_mask.set(light_idx, true);
                sky_updates.push(layer.clone());
            }
        }

        Self {
            sky_y_mask,
            block_y_mask,
            empty_sky_y_mask,
            empty_block_y_mask,
            sky_updates,
            block_updates,
        }
    }

    /// Computes Starlight sky light for `chunk` (when `chunk.has_skylight()`) and packs the
    /// given per-section block light layers.
    pub fn compute(chunk: &Chunk, block_light: &[DataLayer]) -> Self {
        Self::compute_with_sky(chunk, block_light, chunk.sky_light())
    }

    /// Writes `ClientboundLightUpdatePacketData` wire payload.
    pub fn write_network(&self, w: &mut PacketWriter) {
        w.write_bitset(&self.sky_y_mask);
        w.write_bitset(&self.block_y_mask);
        w.write_bitset(&self.empty_sky_y_mask);
        w.write_bitset(&self.empty_block_y_mask);

        w.write_varint(self.sky_updates.len() as i32);
        for layer in &self.sky_updates {
            w.write_byte_array(layer.as_bytes());
        }

        w.write_varint(self.block_updates.len() as i32);
        for layer in &self.block_updates {
            w.write_byte_array(layer.as_bytes());
        }
    }

    /// Encodes a full MC 26.3 `ClientboundLightUpdatePacket` body (`varint x`, `varint z`, light).
    pub fn encode_light_update_packet(&self, pos: ChunkPos) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(4096);
        w.write_varint(pos.x);
        w.write_varint(pos.z);
        self.write_network(&mut w);
        w.into_bytes().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::GameRegistries;
    use crate::world::generator::{ChunkGenerator, SuperflatGenerator};

    fn state(name: &str) -> u32 {
        GameRegistries::global()
            .block_state_id(name)
            .unwrap_or_else(|| panic!("missing block {name}"))
    }

    /// Builds a single-chunk region from `chunk` (no neighbours).
    fn region_of(chunk: &Chunk) -> BlockRegion {
        BlockRegion::around(chunk, 0, |_| None)
    }

    #[test]
    fn data_layer_nibble_get_set() {
        let mut layer = DataLayer::new_filled(0);
        assert!(layer.is_all_zero());

        layer.set(0, 0, 0, 15);
        layer.set(1, 0, 0, 7);
        layer.set(15, 15, 15, 12);
        assert!(!layer.is_all_zero());
        assert_eq!(layer.get(0, 0, 0), 15);
        assert_eq!(layer.get(1, 0, 0), 7);
        assert_eq!(layer.get(2, 0, 0), 0);
        assert_eq!(layer.get(15, 15, 15), 12);
    }

    #[test]
    fn superflat_skylight_illuminates_above_floor() {
        let chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        let block_light = vec![DataLayer::default(); chunk.sections().len()];
        let light = ChunkLightData::compute(&chunk, &block_light);
        // Bottom section (light_idx 1) is solid stone -> dark; sections 2..=25 (24 sections) are lit
        assert!(light.empty_sky_y_mask[0]);
        assert!(light.empty_sky_y_mask[1]);
        assert!(light.sky_y_mask[2]);
        assert_eq!(light.sky_updates.len(), 24);
        assert_eq!(light.sky_updates[0].get(0, 0, 0), 15);
    }

    #[test]
    fn block_light_table_matches_vanilla_properties() {
        let table = BlockLightTable::global();
        assert_eq!(table.emission(state("minecraft:torch")), 14);
        assert_eq!(table.emission(state("minecraft:lava")), 15);
        assert_eq!(table.emission(state("minecraft:stone")), 0);
        assert_eq!(table.dampening(state("minecraft:stone")), 15);
        assert_eq!(table.dampening(state("minecraft:air")), 0);
        assert!(table.is_solid(state("minecraft:stone")));
        assert!(!table.is_solid(state("minecraft:glass")));
        // Unknown / out-of-range IDs fall back to dark + opaque
        assert_eq!(table.emission(u32::MAX), 0);
        assert_eq!(table.dampening(u32::MAX), 15);
    }

    #[test]
    fn torch_light_decays_by_one_per_block_and_is_blocked_by_stone() {
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        let torch = state("minecraft:torch");
        let stone = state("minecraft:stone");
        // Floor top is y = -49; place a torch one above it in open air
        chunk.set_block(8, -48, 8, torch);

        let mut region = region_of(&chunk);
        region.propagate_block_light();

        assert_eq!(region.light(8, -48, 8), 14);
        assert_eq!(region.light(9, -48, 8), 13);
        assert_eq!(region.light(12, -48, 8), 10);
        // Stone below the torch blocks light completely
        assert_eq!(region.light(8, -49, 8), 0);

        // A cell fully enclosed by stone receives no light
        let mut enclosed = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        enclosed.set_block(8, -48, 8, torch);
        for y in -49..-46 {
            for z in 7..10 {
                for x in 11..14 {
                    if (x, y, z) != (12, -48, 8) {
                        enclosed.set_block(x, y, z, stone);
                    }
                }
            }
        }
        let mut region = region_of(&enclosed);
        region.propagate_block_light();
        assert_eq!(region.light(12, -48, 8), 0);
        assert_eq!(region.light(11, -48, 8), 0);
    }

    #[test]
    fn block_light_propagates_across_chunk_borders() {
        let center = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        let mut east = SuperflatGenerator::default().generate_chunk(ChunkPos::new(1, 0));
        // Torch in the east chunk, two blocks away from the centre chunk border
        east.set_block(1, -48, 8, state("minecraft:torch"));

        let mut region =
            BlockRegion::new(0, center.min_y(), 0, 32, center.sections().len() * 16, 16);
        region.copy_chunk(&center);
        region.copy_chunk(&east);
        region.propagate_block_light();

        // East chunk local x=1 -> world x=17; centre chunk x=15 is two blocks away
        assert_eq!(region.light(17, -48, 8), 14);
        assert_eq!(region.light(15, -48, 8), 12);

        let layers =
            region.extract_block_light(ChunkPos::ZERO, center.min_y(), center.sections().len());
        // Section 1 covers y -48..-33; the torch light sits at local y = 0
        assert_eq!(layers[1].get(15, 0, 8), 12);
        assert_eq!(layers[1].get(0, 0, 8), 0);
    }

    #[test]
    fn light_update_packet_encodes_chunk_pos_and_masks() {
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::new(3, -2));
        chunk.set_block(8, -48, 8, state("minecraft:torch"));
        let mut region = region_of(&chunk);
        region.propagate_block_light();
        let layers = region.extract_block_light(chunk.pos(), chunk.min_y(), chunk.sections().len());
        let light = ChunkLightData::compute(&chunk, &layers);

        let body = light.encode_light_update_packet(chunk.pos());
        let mut r = crate::protocol::PacketReader::new(&body);
        assert_eq!(r.read_varint().unwrap(), 3);
        assert_eq!(r.read_varint().unwrap(), -2);
        assert_eq!(light.block_updates.len(), 1);
        // Torch sits in section 1 -> light section index 2
        assert!(!light.empty_block_y_mask[2]);
        assert!(light.block_y_mask[2]);
    }

    #[test]
    fn glass_roof_preserves_full_skylight_underneath() {
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        let glass = state("minecraft:glass");
        // Build a glass ceiling at y = -40 across the whole chunk
        for z in 0..16 {
            for x in 0..16 {
                chunk.set_block(x, -40, z, glass);
            }
        }
        let mut region = region_of(&chunk);
        region.propagate_sky_light();
        // Air below glass ceiling (y = -48, just above the stone floor at y = -49) stays at 15
        assert_eq!(region.sky_light(8, -48, 8), 15);
        assert_eq!(region.sky_light(8, -40, 8), 15);
    }

    #[test]
    fn stone_platform_skylight_attenuates_laterally_underneath() {
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        let stone = state("minecraft:stone");
        // 10x10 solid stone overhang at y = -45 covering x = 3..=12, z = 3..=12
        for z in 3..=12 {
            for x in 3..=12 {
                chunk.set_block(x, -45, z, stone);
            }
        }
        let mut region = region_of(&chunk);
        region.propagate_sky_light();

        // Open sky outside overhang
        assert_eq!(region.sky_light(2, -46, 8), 15);
        // Immediately under edge of overhang (1 block in from x=2)
        assert_eq!(region.sky_light(3, -46, 8), 14);
        // Further under the overhang at x=7 (5 blocks in) -> 15 - 5 = 10
        assert_eq!(region.sky_light(7, -46, 8), 10);
        // Directly inside the stone block itself is 0
        assert_eq!(region.sky_light(7, -45, 8), 0);
    }

    #[test]
    fn underwater_skylight_attenuates_by_one_per_block() {
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        let water = state("minecraft:water");
        // Fill a full chunk water column from y = -48 to y = -41 (8 blocks deep)
        for y in -48..=-41 {
            for z in 0..16 {
                for x in 0..16 {
                    chunk.set_block(x, y, z, water);
                }
            }
        }
        let mut region = region_of(&chunk);
        region.propagate_sky_light();

        assert_eq!(region.sky_light(8, -40, 8), 15);
        assert_eq!(region.sky_light(8, -41, 8), 14);
        assert_eq!(region.sky_light(8, -42, 8), 13);
        assert_eq!(region.sky_light(8, -48, 8), 7);
    }

    #[test]
    fn nether_chunk_sends_no_sky_updates() {
        use crate::world::dimension::{DimensionNoiseSettings, DimensionTypeDef};
        use crate::world::nether_end_gen::NetherChunkGenerator;

        let generator = NetherChunkGenerator::new(
            42,
            &DimensionTypeDef::nether_default(),
            &DimensionNoiseSettings::nether_default(),
        );
        let chunk = generator.generate_chunk(ChunkPos::ZERO);
        assert!(!chunk.has_skylight());
        let block_light = vec![DataLayer::default(); chunk.sections().len()];
        let light = ChunkLightData::compute(&chunk, &block_light);
        assert!(light.sky_updates.is_empty());
        assert!(light.empty_sky_y_mask.iter().all(|b| *b));
        assert!(light.sky_y_mask.iter().all(|b| !*b));
    }

    #[test]
    fn anvil_roundtrip_preserves_block_and_sky_light() {
        use crate::world::anvil::{RegistryAnvilMapper, chunk_from_nbt, chunk_to_nbt};

        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        chunk.set_block(8, -48, 8, state("minecraft:torch"));
        let mut region = region_of(&chunk);
        region.propagate_block_light();
        region.propagate_sky_light();
        let block_layers =
            region.extract_block_light(chunk.pos(), chunk.min_y(), chunk.sections().len());
        let sky_layers =
            region.extract_sky_light(chunk.pos(), chunk.min_y(), chunk.sections().len());
        chunk.set_block_light(block_layers.clone());
        chunk.set_sky_light(sky_layers.clone());

        let nbt = chunk_to_nbt(&chunk, &RegistryAnvilMapper);
        assert_eq!(nbt.get_byte("isLightOn"), Some(1));
        let restored = chunk_from_nbt(&nbt, &RegistryAnvilMapper, chunk.sections().len()).unwrap();
        assert_eq!(restored.block_light(), Some(block_layers.as_slice()));
        assert_eq!(restored.sky_light(), Some(sky_layers.as_slice()));
    }
}
