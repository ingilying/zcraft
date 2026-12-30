//! 4-bit nibble light storage (`net.minecraft.world.level.chunk.DataLayer`), per-`BlockState`
//! light properties, and block-light BFS propagation for `ClientboundLightUpdatePacketData`.
//!
//! Propagation follows vanilla `BlockLightEngine`: a neighbour cell receives
//! `from_level - max(1, neighbour_light_dampening)`, emitter cells start at their own emission,
//! and shape-based face occlusion (`useShapeForLightOcclusion`) is intentionally ignored.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::core::{BitSet, BlockPos, ChunkPos};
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

    /// `BlockState.isPathfindable(LAND)` from the pinned Paper registry.
    #[inline]
    pub fn is_pathfindable_land(&self, state_id: u32) -> bool {
        generated::PATHFINDABLE_LAND
            .get(state_id as usize)
            .copied()
            .unwrap_or(0)
            != 0
    }

    /// Whether the state's empty-context collision shape occupies any space.
    #[inline]
    pub fn has_collision(&self, state_id: u32) -> bool {
        generated::COLLISION_NONEMPTY
            .get(state_id as usize)
            .copied()
            .unwrap_or(1)
            != 0
    }

    /// Paper BlockState.isRedstoneConductor at the origin in EmptyBlockGetter.
    #[inline]
    pub fn is_redstone_conductor(&self, state_id: u32) -> bool {
        generated::REDSTONE_CONDUCTOR
            .get(state_id as usize)
            .copied()
            .unwrap_or(0)
            != 0
    }

    /// `BlockStateBase.isSolidRender()` (vanilla `PlaceOnGroundDecorator` floor test).
    #[inline]
    pub fn is_solid_render(&self, state_id: u32) -> bool {
        generated::SOLID_RENDER
            .get(state_id as usize)
            .copied()
            .unwrap_or(0)
            != 0
    }

    /// `BlockStateBase.canBeReplaced()`.
    #[inline]
    pub fn is_replaceable(&self, state_id: u32) -> bool {
        generated::REPLACEABLE
            .get(state_id as usize)
            .copied()
            .unwrap_or(0)
            != 0
    }

    /// `BlockStateBase.isFaceSturdy(level, pos, Direction.UP)` (`SupportType.FULL` over the occlusion shape).
    #[inline]
    pub fn is_face_sturdy_up(&self, state_id: u32) -> bool {
        generated::FACE_STURDY_UP
            .get(state_id as usize)
            .copied()
            .unwrap_or(0)
            != 0
    }

    /// Whether the block state's collision shape has a full top face
    /// (`Block.isFaceFull(collisionShape, Direction.UP)`), matching vanilla
    /// `PlayerSpawnFinder.getLevelRespawnPos`'s floor test.
    #[inline]
    pub fn is_top_face_full(&self, state_id: u32) -> bool {
        generated::TOP_FULL
            .get(state_id as usize)
            .copied()
            .unwrap_or(0)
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
#[derive(Debug, Clone)]
pub struct DataLayer {
    data: [u8; DATA_LAYER_BYTES],
    /// Cached uniform nibble value when every cell has the same level.
    uniform: Option<u8>,
}

impl PartialEq for DataLayer {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
    }
}

impl Eq for DataLayer {}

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
            uniform: Some(clamped),
        }
    }

    fn compute_uniform(data: &[u8; DATA_LAYER_BYTES]) -> Option<u8> {
        let first = data[0];
        if (first & 0x0F) != (first >> 4) {
            return None;
        }
        data.iter().all(|&b| b == first).then_some(first & 0x0F)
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
        if self.uniform.is_some_and(|u| u != clamped) {
            self.uniform = None;
        }
    }

    pub fn is_all_zero(&self) -> bool {
        match self.uniform {
            Some(level) => level == 0,
            None => self.data.iter().all(|&b| b == 0),
        }
    }

    /// Returns the light level when every nibble in this layer has the same value.
    #[inline]
    pub fn uniform_level(&self) -> Option<u8> {
        self.uniform
    }

    pub fn as_bytes(&self) -> &[u8; DATA_LAYER_BYTES] {
        &self.data
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let data: [u8; DATA_LAYER_BYTES] = bytes.try_into().ok()?;
        let uniform = Self::compute_uniform(&data);
        Some(Self { data, uniform })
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
        let uniform = Self::compute_uniform(&data);
        Some(Self { data, uniform })
    }
}

/// Read-only block lookup across one or more loaded chunks without copying block arrays.
pub trait BlockAccess {
    /// Returns the block state at world `(x, y, z)`, or `None` when the chunk is unloaded
    /// or the position is outside the loaded vertical bounds.
    fn block_state_if_loaded(&self, x: i32, y: i32, z: i32) -> Option<u32>;
}

impl BlockAccess for Chunk {
    fn block_state_if_loaded(&self, x: i32, y: i32, z: i32) -> Option<u32> {
        if x >> 4 != self.pos().x || z >> 4 != self.pos().z {
            return None;
        }
        if y < self.min_y() || y >= self.max_y() {
            return None;
        }
        Some(self.get_block(x.rem_euclid(16) as usize, y, z.rem_euclid(16) as usize))
    }
}

/// Borrowed view over loaded chunks implementing [`BlockAccess`] with no state copies.
#[derive(Debug, Default)]
pub struct ChunkBlockView<'a> {
    chunks: HashMap<ChunkPos, &'a Chunk>,
}

impl<'a> ChunkBlockView<'a> {
    pub fn new(chunks: impl IntoIterator<Item = &'a Chunk>) -> Self {
        let mut map = HashMap::new();
        for chunk in chunks {
            map.insert(chunk.pos(), chunk);
        }
        Self { chunks: map }
    }
}

impl BlockAccess for ChunkBlockView<'_> {
    fn block_state_if_loaded(&self, x: i32, y: i32, z: i32) -> Option<u32> {
        let chunk = self.chunks.get(&ChunkPos::new(x >> 4, z >> 4))?;
        if y < chunk.min_y() || y >= chunk.max_y() {
            return None;
        }
        Some(chunk.get_block(x.rem_euclid(16) as usize, y, z.rem_euclid(16) as usize))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LightChannel {
    Block,
    Sky,
}

/// Paired decrease/increase work lists for incremental max-plus light propagation.
#[derive(Debug, Default)]
struct LightQueues {
    decrease: VecDeque<(i32, i32, i32, u8)>,
    increase: VecDeque<(i32, i32, i32, u8)>,
}

/// In-place incremental lighting engine operating directly on chunk `DataLayer` storage.
///
/// Block changes only enqueue the touched cell and propagate within the 15-block light radius.
/// A chunk's first light uses single-chunk initialization; [`Self::check_chunk_edges`] then
/// reconciles light across borders with already-loaded neighbours.
pub struct LightWorld<'a> {
    chunks: Vec<&'a mut Chunk>,
    index: HashMap<ChunkPos, usize>,
    changed: HashSet<ChunkPos>,
}

const DIRECTIONS: [(i32, i32, i32); 6] = [
    (-1, 0, 0),
    (1, 0, 0),
    (0, -1, 0),
    (0, 1, 0),
    (0, 0, -1),
    (0, 0, 1),
];

impl<'a> LightWorld<'a> {
    pub fn new(chunks: impl IntoIterator<Item = &'a mut Chunk>) -> Self {
        let mut list = Vec::new();
        let mut index = HashMap::new();
        for chunk in chunks {
            let pos = chunk.pos();
            index.insert(pos, list.len());
            list.push(chunk);
        }
        Self {
            chunks: list,
            index,
            changed: HashSet::new(),
        }
    }

    /// Chunks whose light layers were modified by this world instance.
    pub fn changed_chunks(&self) -> &HashSet<ChunkPos> {
        &self.changed
    }

    #[inline]
    fn chunk_index(&self, pos: ChunkPos) -> Option<usize> {
        self.index.get(&pos).copied()
    }

    #[inline]
    fn get_state(&self, x: i32, y: i32, z: i32) -> Option<u32> {
        let chunk = self
            .chunks
            .get(*self.index.get(&ChunkPos::new(x >> 4, z >> 4))?)?;
        if y < chunk.min_y() || y >= chunk.max_y() {
            return None;
        }
        Some(chunk.get_block(x.rem_euclid(16) as usize, y, z.rem_euclid(16) as usize))
    }

    #[inline]
    fn get_light(&self, channel: LightChannel, x: i32, y: i32, z: i32) -> Option<u8> {
        let chunk = self
            .chunks
            .get(*self.index.get(&ChunkPos::new(x >> 4, z >> 4))?)?;
        if y < chunk.min_y() || y >= chunk.max_y() {
            return None;
        }
        let lx = x.rem_euclid(16) as usize;
        let lz = z.rem_euclid(16) as usize;
        Some(match channel {
            LightChannel::Block => chunk.block_light_at(lx, y, lz),
            LightChannel::Sky => chunk.sky_light_at(lx, y, lz),
        })
    }

    #[inline]
    fn set_light(&mut self, channel: LightChannel, x: i32, y: i32, z: i32, level: u8) {
        let Some(&idx) = self.index.get(&ChunkPos::new(x >> 4, z >> 4)) else {
            return;
        };
        let lx = x.rem_euclid(16) as usize;
        let lz = z.rem_euclid(16) as usize;
        let chunk_pos = ChunkPos::new(x >> 4, z >> 4);
        match channel {
            LightChannel::Block => self.chunks[idx].set_block_light_at(lx, y, lz, level),
            LightChannel::Sky => self.chunks[idx].set_sky_light_at(lx, y, lz, level),
        }
        self.changed.insert(chunk_pos);
    }

    /// Allocates and runs single-chunk initial lighting for `pos` when it has no light layers yet.
    /// Returns `true` when this call initialized the chunk.
    pub fn ensure_chunk_initialized(&mut self, pos: ChunkPos) -> bool {
        let Some(idx) = self.chunk_index(pos) else {
            return false;
        };
        if self.chunks[idx].is_light_initialized() {
            return false;
        }
        self.chunks[idx].reset_light_layers();
        self.initialize_block_channel(pos);
        if self.chunks[idx].has_skylight() {
            self.initialize_sky_channel(pos);
        }
        self.changed.insert(pos);
        true
    }

    fn initialize_block_channel(&mut self, pos: ChunkPos) {
        let Some(idx) = self.chunk_index(pos) else {
            return;
        };
        let table = BlockLightTable::global();
        let chunk = &mut self.chunks[idx];
        let mut queues = LightQueues::default();
        for sec in 0..chunk.sections().len() {
            // Direct palettes conservatively return true. Preserve Y/Z/X seed order.
            let blocks = chunk.sections()[sec].blocks();
            if !blocks.maybe_has(|state| table.emission(state) != 0) {
                continue;
            }
            let bottom = chunk.min_y() + sec as i32 * 16;
            for cell in 0..4096 {
                let emission = table.emission(blocks.get(cell));
                if emission > 0 {
                    let x = pos.x * 16 + (cell & 15) as i32;
                    let z = pos.z * 16 + ((cell >> 4) & 15) as i32;
                    queues
                        .increase
                        .push_back((x, bottom + (cell >> 8) as i32, z, emission));
                }
            }
        }
        // All sources must be present before the first propagation step.
        for &(x, y, z, emission) in &queues.increase {
            chunk.set_block_light_at((x & 15) as usize, y, (z & 15) as usize, emission);
        }
        self.process_increase(LightChannel::Block, &mut queues, Some(pos));
    }

    fn initialize_sky_channel(&mut self, pos: ChunkPos) {
        let Some(idx) = self.chunk_index(pos) else {
            return;
        };
        let table = BlockLightTable::global();
        let (chunk_pos, min_y, max_y) = {
            let chunk = &self.chunks[idx];
            (chunk.pos(), chunk.min_y(), chunk.max_y())
        };
        let mut queues = LightQueues::default();
        let mut first_occluding_y = [None; 256];
        // Only a contiguous transparent prefix from the sky is guaranteed level 15.
        let chunk = &mut self.chunks[idx];
        let mut scan_top = max_y;
        for sec in (0..chunk.sections().len()).rev() {
            if chunk.sections()[sec]
                .blocks()
                .maybe_has(|state| table.dampening(state) != 0)
            {
                break;
            }
            chunk.sky_light_mut().expect("initialized sky layers")[sec] = DataLayer::new_filled(15);
            scan_top -= 16;
        }
        if scan_top == min_y {
            return;
        }

        for lz in 0..16usize {
            for lx in 0..16usize {
                let col = lz * 16 + lx;
                for y in (min_y..scan_top).rev() {
                    let state = self.chunks[idx].get_block(lx, y, lz);
                    let damp = table.dampening(state);
                    if damp == 0 {
                        self.chunks[idx].set_sky_light_at(lx, y, lz, 15);
                    } else {
                        first_occluding_y[col] = Some(y);
                        if y + 1 == max_y {
                            let level = (15 - i32::from(damp.max(1))).max(0) as u8;
                            if level > 0 {
                                self.chunks[idx].set_sky_light_at(lx, y, lz, level);
                                if level > 1 {
                                    queues.increase.push_back((
                                        chunk_pos.x * 16 + lx as i32,
                                        y,
                                        chunk_pos.z * 16 + lz as i32,
                                        level,
                                    ));
                                }
                            }
                        }
                        break;
                    }
                }
            }
        }

        for lz in 0..16usize {
            for lx in 0..16usize {
                let col = lz * 16 + lx;
                let Some(first_occ) = first_occluding_y[col] else {
                    continue; // whole column open to sky: all cells already 15
                };
                let start_y = first_occ + 1;
                if start_y >= max_y {
                    continue;
                }
                let mut max_neighbour_occ: Option<i32> = None;
                let neighbours = [
                    (lx > 0).then(|| col - 1),
                    (lx + 1 < 16).then(|| col + 1),
                    (lz > 0).then(|| col - 16),
                    (lz + 1 < 16).then(|| col + 16),
                ];
                for neighbour in neighbours.into_iter().flatten() {
                    if let Some(occ) = first_occluding_y[neighbour] {
                        max_neighbour_occ = Some(max_neighbour_occ.map_or(occ, |v| v.max(occ)));
                    }
                }
                if let Some(max_occ) = max_neighbour_occ
                    && max_occ >= start_y
                {
                    let upper = max_occ.min(max_y - 1);
                    for y in start_y..=upper {
                        queues.increase.push_back((
                            chunk_pos.x * 16 + lx as i32,
                            y,
                            chunk_pos.z * 16 + lz as i32,
                            15,
                        ));
                    }
                }
                let below_idx = start_y - 1;
                if below_idx >= min_y {
                    let below_state = self.chunks[idx].get_block(lx, below_idx, lz);
                    let below_damp = table.dampening(below_state);
                    if (1..15).contains(&below_damp)
                        && max_neighbour_occ.is_none_or(|v| v < start_y)
                    {
                        queues.increase.push_back((
                            chunk_pos.x * 16 + lx as i32,
                            start_y,
                            chunk_pos.z * 16 + lz as i32,
                            15,
                        ));
                    }
                }
            }
        }
        self.process_increase(LightChannel::Sky, &mut queues, Some(chunk_pos));
    }

    /// Reconciles this chunk's light seams with adjacent loaded neighbours using increase
    /// propagation from both sides of each shared border.
    pub fn check_chunk_edges(&mut self, pos: ChunkPos) {
        let Some(center_idx) = self.chunk_index(pos) else {
            return;
        };
        if !self.chunks[center_idx].is_light_initialized() {
            return;
        }
        let (center_min_y, center_max_y, has_skylight) = {
            let chunk = &self.chunks[center_idx];
            (chunk.min_y(), chunk.max_y(), chunk.has_skylight())
        };
        let neighbors: Vec<(ChunkPos, usize, i32, i32, i32, i32)> =
            [(1, 0), (-1, 0), (0, 1), (0, -1)]
                .into_iter()
                .filter_map(|(dx, dz)| {
                    let npos = ChunkPos::new(pos.x + dx, pos.z + dz);
                    let nidx = self.chunk_index(npos)?;
                    if !self.chunks[nidx].is_light_initialized() {
                        return None;
                    }
                    let min_y = center_min_y.max(self.chunks[nidx].min_y());
                    let max_y = center_max_y.min(self.chunks[nidx].max_y());
                    (min_y < max_y).then_some((npos, nidx, dx, dz, min_y, max_y))
                })
                .collect();
        if neighbors.is_empty() {
            return;
        }

        let table = BlockLightTable::global();
        for channel in [LightChannel::Block, LightChannel::Sky] {
            if channel == LightChannel::Sky && !has_skylight {
                continue;
            }
            let mut queues = LightQueues::default();
            for &(npos, nidx, dx, dz, min_y, max_y) in &neighbors {
                let center_chunk = &self.chunks[center_idx];
                let neighbor_chunk = &self.chunks[nidx];
                let (center_layers, neighbor_layers) = match channel {
                    LightChannel::Block => {
                        (center_chunk.block_light(), neighbor_chunk.block_light())
                    }
                    LightChannel::Sky => (center_chunk.sky_light(), neighbor_chunk.sky_light()),
                };
                let (Some(center_layers), Some(neighbor_layers)) = (center_layers, neighbor_layers)
                else {
                    continue;
                };
                let neighbor_min_y = neighbor_chunk.min_y();
                let mut y = min_y;
                while y < max_y {
                    let c_rel = y - center_min_y;
                    let n_rel = y - neighbor_min_y;
                    let c_sec = (c_rel >> 4) as usize;
                    let n_sec = (n_rel >> 4) as usize;
                    let c_ly = (c_rel & 15) as usize;
                    let n_ly = (n_rel & 15) as usize;
                    let run = (16 - c_ly).min(16 - n_ly).min((max_y - y) as usize);
                    let c_layer = &center_layers[c_sec];
                    let n_layer = &neighbor_layers[n_sec];

                    // Uniform layers with a level gap <= 1 can never lift the opposite border
                    // cell by at least one level (attenuation is always >= 1).
                    if let (Some(cl), Some(nl)) = (c_layer.uniform_level(), n_layer.uniform_level())
                        && cl <= nl.saturating_add(1)
                        && nl <= cl.saturating_add(1)
                    {
                        y += run as i32;
                        continue;
                    }

                    for dy in 0..run {
                        let wy = y + dy as i32;
                        for t in 0..16usize {
                            let (clx, clz, nlx, nlz) = match (dx, dz) {
                                (1, 0) => (15, t, 0, t),
                                (-1, 0) => (0, t, 15, t),
                                (0, 1) => (t, 15, t, 0),
                                _ => (t, 0, t, 15),
                            };
                            let center_level = c_layer.get(clx, c_ly + dy, clz);
                            let neighbor_level = n_layer.get(nlx, n_ly + dy, nlz);
                            if center_level > neighbor_level.saturating_add(1) {
                                let neighbor_state = neighbor_chunk.get_block(nlx, wy, nlz);
                                let atten = table.dampening(neighbor_state).max(1);
                                if i32::from(center_level) - i32::from(atten)
                                    > i32::from(neighbor_level)
                                {
                                    queues.increase.push_back((
                                        pos.x * 16 + clx as i32,
                                        wy,
                                        pos.z * 16 + clz as i32,
                                        center_level,
                                    ));
                                }
                            } else if neighbor_level > center_level.saturating_add(1) {
                                let center_state = center_chunk.get_block(clx, wy, clz);
                                let atten = table.dampening(center_state).max(1);
                                if i32::from(neighbor_level) - i32::from(atten)
                                    > i32::from(center_level)
                                {
                                    queues.increase.push_back((
                                        npos.x * 16 + nlx as i32,
                                        wy,
                                        npos.z * 16 + nlz as i32,
                                        neighbor_level,
                                    ));
                                }
                            }
                        }
                    }
                    y += run as i32;
                }
            }
            self.process_increase(channel, &mut queues, None);
        }
    }

    /// Drains pending block mutations for `pos`, coalescing repeated edits per cell, and
    /// applies dual-queue incremental light updates for both channels.
    pub fn apply_pending_changes(&mut self, pos: ChunkPos) -> usize {
        let Some(&idx) = self.index.get(&pos) else {
            return 0;
        };
        let pending = self.chunks[idx].take_pending_light_updates();
        if pending.is_empty() {
            return 0;
        }
        let changes: Vec<(BlockPos, u32, u32)> = pending
            .into_iter()
            .map(|(local, old_state, new_state)| {
                (
                    BlockPos::new(pos.x * 16 + local.x, local.y, pos.z * 16 + local.z),
                    old_state,
                    new_state,
                )
            })
            .collect();
        let count = changes.len();
        self.apply_block_changes(&changes);
        count
    }

    /// Applies a batch of block state transitions to block light and sky light. Repeated edits
    /// at the same position are coalesced to their first old and last new state.
    pub fn apply_block_changes(&mut self, changes: &[(BlockPos, u32, u32)]) {
        let table = BlockLightTable::global();
        let mut coalesced: HashMap<BlockPos, (u32, u32)> = HashMap::new();
        for &(pos, old_state, new_state) in changes {
            coalesced
                .entry(pos)
                .and_modify(|entry| entry.1 = new_state)
                .or_insert((old_state, new_state));
        }
        let mut normalized: Vec<(BlockPos, u32, u32)> = coalesced
            .into_iter()
            .map(|(pos, (old_state, new_state))| (pos, old_state, new_state))
            .collect();
        normalized.sort_by_key(|(pos, _, _)| (pos.x, pos.y, pos.z));

        let block_changes: Vec<BlockPos> = normalized
            .iter()
            .filter(|(_, old, new)| table.has_different_light_properties(*old, *new))
            .map(|(pos, _, _)| *pos)
            .collect();
        if !block_changes.is_empty() {
            self.apply_block_batch(&block_changes);
        }
        let sky_changes: Vec<(BlockPos, u32, u32)> = normalized
            .iter()
            .copied()
            .filter(|(pos, old, new)| {
                self.get_state(pos.x, pos.y, pos.z).is_some()
                    && old != new
                    && table.dampening(*old) != table.dampening(*new)
            })
            .collect();
        if !sky_changes.is_empty() {
            self.apply_sky_batch(&sky_changes);
        }
    }

    fn apply_block_batch(&mut self, cells: &[BlockPos]) {
        let mut queues = LightQueues::default();
        for pos in cells {
            if let Some(old) = self.get_light(LightChannel::Block, pos.x, pos.y, pos.z)
                && old > 0
            {
                self.set_light(LightChannel::Block, pos.x, pos.y, pos.z, 0);
                queues.decrease.push_back((pos.x, pos.y, pos.z, old));
            }
        }
        self.process_decrease(LightChannel::Block, &mut queues);

        let table = BlockLightTable::global();
        for pos in cells {
            let Some(state) = self.get_state(pos.x, pos.y, pos.z) else {
                continue;
            };
            let source = table.emission(state);
            if source > 0 {
                queues.increase.push_back((pos.x, pos.y, pos.z, source));
            }
            let atten = i32::from(table.dampening(state).max(1));
            for (dx, dy, dz) in DIRECTIONS {
                if let Some(neighbour) =
                    self.get_light(LightChannel::Block, pos.x + dx, pos.y + dy, pos.z + dz)
                {
                    let level = i32::from(neighbour) - atten;
                    if level > 0 {
                        queues
                            .increase
                            .push_back((pos.x, pos.y, pos.z, level as u8));
                    }
                }
            }
        }
        self.process_increase(LightChannel::Block, &mut queues, None);
    }

    fn apply_sky_batch(&mut self, changes: &[(BlockPos, u32, u32)]) {
        let table = BlockLightTable::global();
        let by_pos: HashMap<(i32, i32, i32), (u32, u32)> = changes
            .iter()
            .map(|(pos, old, new)| ((pos.x, pos.y, pos.z), (*old, *new)))
            .collect();
        let mut columns: HashSet<(i32, i32)> =
            changes.iter().map(|(pos, _, _)| (pos.x, pos.z)).collect();
        let mut column_list: Vec<(i32, i32)> = columns.drain().collect();
        column_list.sort_unstable();

        // Recompute direct-sky sources for every changed column using the old state for
        // changed cells above and the new state for clear-above propagation.
        let mut affected: HashMap<(i32, i32, i32), u8> = HashMap::new();
        for (x, z) in column_list {
            let Some(&cpos) = self.index.get(&ChunkPos::new(x >> 4, z >> 4)) else {
                continue;
            };
            let min_y = self.chunks[cpos].min_y();
            let max_y = self.chunks[cpos].max_y();
            let mut old_clear_above = true;
            let mut new_clear_above = true;
            for y in (min_y..max_y).rev() {
                let Some(current_state) = self.get_state(x, y, z) else {
                    continue;
                };
                let (old_state, new_state) = by_pos
                    .get(&(x, y, z))
                    .copied()
                    .unwrap_or((current_state, current_state));
                let old_damp = table.dampening(old_state);
                let new_damp = table.dampening(new_state);
                let old_source = Self::sky_source(old_damp, old_clear_above, y, max_y);
                let new_source = Self::sky_source(new_damp, new_clear_above, y, max_y);
                if old_source != new_source || old_damp != new_damp {
                    affected.insert((x, y, z), new_source);
                }
                old_clear_above &= old_damp == 0;
                new_clear_above &= new_damp == 0;
            }
        }
        if affected.is_empty() {
            return;
        }
        let mut cells: Vec<((i32, i32, i32), u8)> = affected.into_iter().collect();
        cells.sort_by_key(|(p, _)| *p);

        let mut queues = LightQueues::default();
        for &((x, y, z), _) in &cells {
            if let Some(old) = self.get_light(LightChannel::Sky, x, y, z)
                && old > 0
            {
                self.set_light(LightChannel::Sky, x, y, z, 0);
                queues.decrease.push_back((x, y, z, old));
            }
        }
        self.process_decrease(LightChannel::Sky, &mut queues);

        for &((x, y, z), new_source) in &cells {
            if new_source > 0 {
                queues.increase.push_back((x, y, z, new_source));
            }
            let Some(state) = self.get_state(x, y, z) else {
                continue;
            };
            let atten = i32::from(table.dampening(state).max(1));
            for (dx, dy, dz) in DIRECTIONS {
                if let Some(neighbour) = self.get_light(LightChannel::Sky, x + dx, y + dy, z + dz) {
                    let level = i32::from(neighbour) - atten;
                    if level > 0 {
                        queues.increase.push_back((x, y, z, level as u8));
                    }
                }
            }
        }
        self.process_increase(LightChannel::Sky, &mut queues, None);
    }

    fn sky_source(damp: u8, clear_above: bool, y: i32, max_y: i32) -> u8 {
        if damp == 0 && clear_above {
            15
        } else if y + 1 == max_y && damp > 0 {
            (15 - i32::from(damp.max(1))).max(0) as u8
        } else {
            0
        }
    }

    fn intrinsic_source_for_cleared(&self, channel: LightChannel, x: i32, y: i32, z: i32) -> u8 {
        let Some(state) = self.get_state(x, y, z) else {
            return 0;
        };
        let table = BlockLightTable::global();
        match channel {
            LightChannel::Block => table.emission(state),
            LightChannel::Sky => {
                let Some(&idx) = self.index.get(&ChunkPos::new(x >> 4, z >> 4)) else {
                    return 0;
                };
                if y + 1 == self.chunks[idx].max_y() {
                    let damp = table.dampening(state);
                    if damp > 0 {
                        return (15 - i32::from(damp.max(1))).max(0) as u8;
                    }
                }
                0
            }
        }
    }

    fn process_decrease(&mut self, channel: LightChannel, queues: &mut LightQueues) {
        while let Some((x, y, z, old_level)) = queues.decrease.pop_front() {
            for (dx, dy, dz) in DIRECTIONS {
                let (nx, ny, nz) = (x + dx, y + dy, z + dz);
                let Some(neighbour_level) = self.get_light(channel, nx, ny, nz) else {
                    continue;
                };
                if neighbour_level == 0 {
                    continue;
                }
                if neighbour_level < old_level {
                    self.set_light(channel, nx, ny, nz, 0);
                    let source = self.intrinsic_source_for_cleared(channel, nx, ny, nz);
                    if source > 0 {
                        queues.increase.push_back((nx, ny, nz, source));
                    }
                    queues.decrease.push_back((nx, ny, nz, neighbour_level));
                } else {
                    queues.increase.push_back((nx, ny, nz, neighbour_level));
                }
            }
        }
    }

    fn process_increase(
        &mut self,
        channel: LightChannel,
        queues: &mut LightQueues,
        limit_chunk: Option<ChunkPos>,
    ) {
        let table = BlockLightTable::global();
        let local_idx = limit_chunk.and_then(|pos| self.chunk_index(pos));
        while let Some((x, y, z, queued_level)) = queues.increase.pop_front() {
            let source_pos = ChunkPos::new(x >> 4, z >> 4);
            let Some(source_idx) = local_idx.or_else(|| self.chunk_index(source_pos)) else {
                continue;
            };
            let source = &self.chunks[source_idx];
            if !(source.min_y()..source.max_y()).contains(&y) {
                continue;
            }
            let (lx, lz) = ((x & 15) as usize, (z & 15) as usize);
            let current = match channel {
                LightChannel::Block => source.block_light_at(lx, y, lz),
                LightChannel::Sky => source.sky_light_at(lx, y, lz),
            };
            let level = queued_level.max(current);
            if level > current {
                self.set_light(channel, x, y, z, level);
            }
            if level <= 1 {
                continue;
            }
            for (dx, dy, dz) in DIRECTIONS {
                let (nx, ny, nz) = (x + dx, y + dy, z + dz);
                // Reuse the source index for interior steps. Only a seam crossing
                // needs a lookup, even when both reading and writing the neighbor.
                let pos = ChunkPos::new(nx >> 4, nz >> 4);
                let idx = if pos == source_pos {
                    source_idx
                } else if local_idx.is_some() {
                    continue;
                } else if let Some(idx) = self.chunk_index(pos) {
                    idx
                } else {
                    continue;
                };
                let chunk = &mut self.chunks[idx];
                if !(chunk.min_y()..chunk.max_y()).contains(&ny) {
                    continue;
                }
                let (lx, lz) = ((nx & 15) as usize, (nz & 15) as usize);
                let neighbour_level = match channel {
                    LightChannel::Block => chunk.block_light_at(lx, ny, lz),
                    LightChannel::Sky => chunk.sky_light_at(lx, ny, lz),
                };
                if neighbour_level >= level - 1 {
                    continue;
                }
                let atten = table.dampening(chunk.get_block(lx, ny, lz)).max(1);
                let new_level = level.saturating_sub(atten);
                if new_level > neighbour_level {
                    match channel {
                        LightChannel::Block => chunk.set_block_light_at(lx, ny, lz, new_level),
                        LightChannel::Sky => chunk.set_sky_light_at(lx, ny, lz, new_level),
                    }
                    // Local initialization marks the whole chunk after both channels finish.
                    if local_idx.is_none() {
                        self.changed.insert(pos);
                    }
                    if new_level > 1 {
                        queues.increase.push_back((nx, ny, nz, new_level));
                    }
                }
            }
        }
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
            let mut standalone = chunk.clone();
            standalone.initialize_light();
            Some(standalone.sky_light().unwrap_or(&[]).to_vec())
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

    #[test]
    fn data_layer_nibble_get_set() {
        let mut layer = DataLayer::new_filled(0);
        assert!(layer.is_all_zero());
        assert_eq!(layer.uniform_level(), Some(0));

        layer.set(0, 0, 0, 15);
        layer.set(1, 0, 0, 7);
        layer.set(15, 15, 15, 12);
        assert!(!layer.is_all_zero());
        assert_eq!(layer.uniform_level(), None);
        assert_eq!(layer.get(0, 0, 0), 15);
        assert_eq!(layer.get(1, 0, 0), 7);
        assert_eq!(layer.get(2, 0, 0), 0);
        assert_eq!(layer.get(15, 15, 15), 12);

        let filled = DataLayer::new_filled(15);
        assert_eq!(filled.uniform_level(), Some(15));
        assert_eq!(
            DataLayer::from_bytes(filled.as_bytes())
                .unwrap()
                .uniform_level(),
            Some(15)
        );
        assert_eq!(
            DataLayer::from_bytes(layer.as_bytes())
                .unwrap()
                .uniform_level(),
            None
        );
    }

    #[test]
    fn superflat_skylight_illuminates_above_floor() {
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        chunk.initialize_light();
        let block_light = chunk.block_light().unwrap().to_vec();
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
        assert!(table.has_collision(state("minecraft:glass")));
        assert!(!table.is_pathfindable_land(state("minecraft:glass")));
        assert!(!table.is_pathfindable_land(state("minecraft:stone")));
        assert!(table.is_pathfindable_land(state("minecraft:air")));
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
        chunk.initialize_light();

        assert_eq!(chunk.block_light_at(8, -48, 8), 14);
        assert_eq!(chunk.block_light_at(9, -48, 8), 13);
        assert_eq!(chunk.block_light_at(12, -48, 8), 10);
        // Stone below the torch blocks light completely
        assert_eq!(chunk.block_light_at(8, -49, 8), 0);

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
        enclosed.initialize_light();
        assert_eq!(enclosed.block_light_at(12, -48, 8), 0);
        assert_eq!(enclosed.block_light_at(11, -48, 8), 0);
    }

    #[test]
    fn block_light_propagates_across_chunk_borders() {
        let mut center = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        let mut east = SuperflatGenerator::default().generate_chunk(ChunkPos::new(1, 0));
        // Torch in the east chunk, two blocks away from the centre chunk border
        east.set_block(1, -48, 8, state("minecraft:torch"));

        center.initialize_light();
        east.initialize_light();
        {
            let mut world = LightWorld::new([&mut center, &mut east]);
            world.check_chunk_edges(ChunkPos::ZERO);
        }

        // East chunk local x=1 -> world x=17; centre chunk x=15 is two blocks away
        assert_eq!(east.block_light_at(1, -48, 8), 14);
        assert_eq!(center.block_light_at(15, -48, 8), 12);
        assert_eq!(center.block_light_at(0, -48, 8), 0);
    }

    #[test]
    fn light_update_packet_encodes_chunk_pos_and_masks() {
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::new(3, -2));
        chunk.set_block(8, -48, 8, state("minecraft:torch"));
        chunk.initialize_light();
        let layers = chunk.block_light().unwrap().to_vec();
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
        chunk.initialize_light();
        // Air below glass ceiling (y = -48, just above the stone floor at y = -49) stays at 15
        assert_eq!(chunk.sky_light_at(8, -48, 8), 15);
        assert_eq!(chunk.sky_light_at(8, -40, 8), 15);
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
        chunk.initialize_light();

        // Open sky outside overhang
        assert_eq!(chunk.sky_light_at(2, -46, 8), 15);
        // Immediately under edge of overhang (1 block in from x=2)
        assert_eq!(chunk.sky_light_at(3, -46, 8), 14);
        // Further under the overhang at x=7 (5 blocks in) -> 15 - 5 = 10
        assert_eq!(chunk.sky_light_at(7, -46, 8), 10);
        // Directly inside the stone block itself is 0
        assert_eq!(chunk.sky_light_at(7, -45, 8), 0);
    }

    #[test]
    fn transparent_sections_preserve_emission_and_stop_at_water() {
        let mut chunk = Chunk::new_empty(ChunkPos::new(-2, -3), -32, 4);
        let water = state("minecraft:water");
        for z in 0..16 {
            for x in 0..16 {
                chunk.set_block(x, -1, z, water);
            }
        }
        chunk.set_block(0, 16, 15, state("minecraft:torch"));
        chunk.initialize_light();
        let sky = chunk.sky_light().unwrap();
        assert_eq!(sky[3].uniform_level(), Some(15));
        assert_eq!(sky[2].uniform_level(), Some(15));
        assert_eq!(chunk.sky_light_at(8, -1, 8), 14);
        assert_eq!(chunk.sky_light_at(8, -2, 8), 13);
        assert_eq!(chunk.block_light_at(0, 16, 15), 14);
        assert_eq!(chunk.block_light_at(0, 15, 15), 13);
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
        chunk.initialize_light();

        assert_eq!(chunk.sky_light_at(8, -40, 8), 15);
        assert_eq!(chunk.sky_light_at(8, -41, 8), 14);
        assert_eq!(chunk.sky_light_at(8, -42, 8), 13);
        assert_eq!(chunk.sky_light_at(8, -48, 8), 7);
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

    fn assert_same_light(chunk: &Chunk, label: &str) {
        let mut reference = chunk.clone();
        let _ = reference.sections_mut();
        reference.initialize_light();
        assert!(
            chunk.block_light() == reference.block_light(),
            "block light mismatch after {label}"
        );
        assert!(
            chunk.sky_light() == reference.sky_light(),
            "sky light mismatch after {label}"
        );
    }

    #[test]
    fn incremental_batches_match_fresh_initialization() {
        let air = 0;
        let stone = state("minecraft:stone");
        let glass = state("minecraft:glass");
        let water = state("minecraft:water");
        let torch = state("minecraft:torch");
        let choices = [air, stone, glass, water, torch];

        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        chunk.initialize_light();
        let mut seed = 0x4d59_5df4u32;
        for step in 0..24 {
            let batch = 1 + (next_seed(&mut seed) % 4) as usize;
            for _ in 0..batch {
                let x = 2 + (next_seed(&mut seed) % 12) as usize;
                let z = 2 + (next_seed(&mut seed) % 12) as usize;
                let y = -50 + (next_seed(&mut seed) % 14) as i32;
                let state_id = choices[(next_seed(&mut seed) as usize) % choices.len()];
                chunk.set_block(x, y, z, state_id);
            }
            {
                let mut world = LightWorld::new([&mut chunk]);
                world.apply_pending_changes(ChunkPos::ZERO);
            }
            assert_same_light(&chunk, &format!("step {step}"));
        }
    }

    #[test]
    fn local_block_change_only_touches_chunks_within_light_radius() {
        let positions: Vec<ChunkPos> = (-1..=1)
            .flat_map(|dz| (-1..=1).map(move |dx| ChunkPos::new(dx, dz)))
            .collect();
        let mut chunks: Vec<Chunk> = positions
            .iter()
            .map(|&p| SuperflatGenerator::default().generate_chunk(p))
            .collect();
        {
            let mut world = LightWorld::new(chunks.iter_mut());
            for &pos in &positions {
                world.ensure_chunk_initialized(pos);
            }
            for &pos in &positions {
                world.check_chunk_edges(pos);
            }
        }

        let corner = positions
            .iter()
            .position(|p| *p == ChunkPos::new(1, 1))
            .unwrap();
        let corner_before = chunks[corner].block_light().unwrap().to_vec();
        let center = positions.iter().position(|p| *p == ChunkPos::ZERO).unwrap();
        // Torch in the middle of the centre chunk: 16 blocks (Manhattan) from chunk (1, 1).
        chunks[center].set_block(8, -48, 8, state("minecraft:torch"));
        {
            let mut world = LightWorld::new(chunks.iter_mut());
            let applied = world.apply_pending_changes(ChunkPos::ZERO);
            assert_eq!(applied, 1);
            assert!(world.changed_chunks().contains(&ChunkPos::ZERO));
            for dx in [-1, 1] {
                for dz in [-1, 1] {
                    let diagonal = ChunkPos::new(dx, dz);
                    assert!(
                        !world.changed_chunks().contains(&diagonal),
                        "diagonal chunk {diagonal:?} must stay untouched"
                    );
                }
            }
        }
        assert_eq!(chunks[corner].block_light().unwrap(), corner_before);
    }

    #[test]
    fn incremental_cross_chunk_matches_fresh_seam_reconciliation() {
        let air = 0;
        let stone = state("minecraft:stone");
        let glass = state("minecraft:glass");
        let water = state("minecraft:water");
        let torch = state("minecraft:torch");
        let choices = [air, stone, glass, water, torch];
        let center_pos = ChunkPos::ZERO;
        let east_pos = ChunkPos::new(1, 0);

        let mut center = SuperflatGenerator::default().generate_chunk(center_pos);
        let mut east = SuperflatGenerator::default().generate_chunk(east_pos);
        {
            let mut world = LightWorld::new([&mut center, &mut east]);
            world.ensure_chunk_initialized(center_pos);
            world.ensure_chunk_initialized(east_pos);
            world.check_chunk_edges(center_pos);
            world.check_chunk_edges(east_pos);
        }

        // Seed a torch on the shared border and make sure the neighbour was updated too.
        center.set_block(15, -48, 8, torch);
        {
            let mut world = LightWorld::new([&mut center, &mut east]);
            world.apply_pending_changes(center_pos);
            assert!(world.changed_chunks().contains(&center_pos));
            assert!(world.changed_chunks().contains(&east_pos));
        }
        assert!(east.block_light_at(0, -48, 8) > 0);

        let mut seed = 0x91e1_0da7u32;
        for step in 0..20 {
            let batch = 1 + (next_seed(&mut seed) % 4) as usize;
            for _ in 0..batch {
                let (chunk, x) = if next_seed(&mut seed).is_multiple_of(2) {
                    let x = if next_seed(&mut seed).is_multiple_of(2) {
                        15
                    } else {
                        next_seed(&mut seed) % 16
                    };
                    (&mut center, x as usize)
                } else {
                    let x = if next_seed(&mut seed).is_multiple_of(2) {
                        0
                    } else {
                        next_seed(&mut seed) % 16
                    };
                    (&mut east, x as usize)
                };
                let z = (next_seed(&mut seed) % 16) as usize;
                let y = -50 + (next_seed(&mut seed) % 14) as i32;
                let state_id = choices[(next_seed(&mut seed) as usize) % choices.len()];
                chunk.set_block(x, y, z, state_id);
            }
            {
                let mut world = LightWorld::new([&mut center, &mut east]);
                world.apply_pending_changes(center_pos);
                world.apply_pending_changes(east_pos);
            }

            let mut reference_center = center.clone();
            let mut reference_east = east.clone();
            reference_center.sections_mut();
            reference_east.sections_mut();
            {
                let mut world = LightWorld::new([&mut reference_center, &mut reference_east]);
                world.ensure_chunk_initialized(center_pos);
                world.ensure_chunk_initialized(east_pos);
                world.check_chunk_edges(center_pos);
                world.check_chunk_edges(east_pos);
            }
            assert_eq!(
                center.block_light(),
                reference_center.block_light(),
                "center block light mismatch at step {step}"
            );
            assert_eq!(
                east.block_light(),
                reference_east.block_light(),
                "east block light mismatch at step {step}"
            );
            assert_eq!(
                center.sky_light(),
                reference_center.sky_light(),
                "center sky light mismatch at step {step}"
            );
            assert_eq!(
                east.sky_light(),
                reference_east.sky_light(),
                "east sky light mismatch at step {step}"
            );
        }
    }

    #[test]
    fn pending_light_edits_are_not_persisted_as_stale_light() {
        use crate::world::anvil::{RegistryAnvilMapper, chunk_from_nbt, chunk_to_nbt};

        let torch = state("minecraft:torch");
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        chunk.initialize_light();
        chunk.set_block(8, -48, 8, torch);
        assert!(chunk.has_pending_light_updates());

        let nbt = chunk_to_nbt(&chunk, &RegistryAnvilMapper);
        let mut restored =
            chunk_from_nbt(&nbt, &RegistryAnvilMapper, chunk.sections().len()).unwrap();
        assert!(!restored.is_light_initialized());
        restored.initialize_light();
        assert_eq!(restored.block_light_at(8, -48, 8), 14);
        assert_same_light(&restored, "reload after pending edit");
    }

    #[test]
    fn removing_torch_and_opening_skylight_restore_light() {
        let stone = state("minecraft:stone");
        let torch = state("minecraft:torch");
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        chunk.initialize_light();

        // A roof over a 5x5 room with a torch inside, then remove torch and roof block.
        for z in 5..=9 {
            for x in 5..=9 {
                chunk.set_block(x, -45, z, stone);
            }
        }
        chunk.set_block(7, -48, 7, torch);
        {
            let mut world = LightWorld::new([&mut chunk]);
            world.apply_pending_changes(ChunkPos::ZERO);
        }
        assert!(chunk.block_light_at(7, -48, 7) > 0);
        assert_same_light(&chunk, "roof and torch placement");

        chunk.set_block(7, -48, 7, 0);
        chunk.set_block(7, -45, 7, 0);
        {
            let mut world = LightWorld::new([&mut chunk]);
            world.apply_pending_changes(ChunkPos::ZERO);
        }
        assert_same_light(&chunk, "torch removal and roof opening");
        assert_eq!(chunk.sky_light_at(7, -48, 7), 15);
    }

    #[test]
    #[ignore = "stress test; run with cargo test --release --lib light_engine_stress -- --ignored --nocapture"]
    fn light_engine_stress() {
        use std::time::{Duration, Instant};

        let air = 0;
        let stone = state("minecraft:stone");
        let glass = state("minecraft:glass");
        let water = state("minecraft:water");
        let torch = state("minecraft:torch");
        let glowstone = state("minecraft:glowstone");
        let choices = [air, stone, glass, water, torch, glowstone];

        let positions: Vec<ChunkPos> = (-1..=1)
            .flat_map(|dz| (-1..=1).map(move |dx| ChunkPos::new(dx, dz)))
            .collect();
        let mut chunks: Vec<Chunk> = positions
            .iter()
            .map(|&p| SuperflatGenerator::default().generate_chunk(p))
            .collect();

        let init_start = Instant::now();
        {
            let mut world = LightWorld::new(chunks.iter_mut());
            for &pos in &positions {
                assert!(world.ensure_chunk_initialized(pos));
            }
        }
        let init_elapsed = init_start.elapsed();
        let edge_start = Instant::now();
        {
            let mut world = LightWorld::new(chunks.iter_mut());
            for &pos in &positions {
                world.check_chunk_edges(pos);
            }
        }
        let edge_elapsed = edge_start.elapsed();
        let edge_repeat_start = Instant::now();
        let edge_checks = 50u32;
        for _ in 0..edge_checks {
            let mut world = LightWorld::new(chunks.iter_mut());
            for &pos in &positions {
                world.check_chunk_edges(pos);
            }
        }
        let edge_repeat_avg = edge_repeat_start.elapsed() / edge_checks;

        let steps = 2000u32;
        let verify_every = 200u32;
        let mut seed = 0x51a7_c0deu32;
        let mut durations: Vec<Duration> = Vec::with_capacity(steps as usize);
        let mut edits = 0usize;
        let mut applied = 0usize;
        let mut changed_chunk_total = 0usize;
        let mut verify_elapsed = Duration::ZERO;
        let mut max_changed_per_batch = 0usize;

        for step in 0..steps {
            let batch = 1 + (next_seed(&mut seed) % 4) as usize;
            let mut touched: Vec<ChunkPos> = Vec::new();
            for _ in 0..batch {
                let ci = (next_seed(&mut seed) as usize) % positions.len();
                let x = (next_seed(&mut seed) % 16) as usize;
                let z = (next_seed(&mut seed) % 16) as usize;
                let y = -50 + (next_seed(&mut seed) % 14) as i32;
                let state_id = choices[(next_seed(&mut seed) as usize) % choices.len()];
                if chunks[ci].set_block(x, y, z, state_id).is_some() {
                    edits += 1;
                    let pos = positions[ci];
                    if !touched.contains(&pos) {
                        touched.push(pos);
                    }
                }
            }
            let batch_start = Instant::now();
            {
                let mut world = LightWorld::new(chunks.iter_mut());
                for &pos in &touched {
                    applied += world.apply_pending_changes(pos);
                }
                let changed = world.changed_chunks().len();
                changed_chunk_total += changed;
                max_changed_per_batch = max_changed_per_batch.max(changed);
            }
            durations.push(batch_start.elapsed());

            if (step + 1) % verify_every == 0 {
                let verify_start = Instant::now();
                let mut references: Vec<Chunk> = chunks
                    .iter()
                    .map(|chunk| {
                        let mut copy = chunk.clone();
                        copy.sections_mut();
                        copy
                    })
                    .collect();
                {
                    let mut world = LightWorld::new(references.iter_mut());
                    for &pos in &positions {
                        world.ensure_chunk_initialized(pos);
                    }
                    for &pos in &positions {
                        world.check_chunk_edges(pos);
                    }
                }
                for (i, pos) in positions.iter().enumerate() {
                    assert_eq!(
                        chunks[i].block_light(),
                        references[i].block_light(),
                        "block light mismatch at step {} chunk {:?}",
                        step + 1,
                        pos
                    );
                    assert_eq!(
                        chunks[i].sky_light(),
                        references[i].sky_light(),
                        "sky light mismatch at step {} chunk {:?}",
                        step + 1,
                        pos
                    );
                }
                verify_elapsed += verify_start.elapsed();
            }
        }

        durations.sort_unstable();
        let total: Duration = durations.iter().sum();
        let n = durations.len();
        let p50 = durations[n / 2];
        let p95 = durations[n * 95 / 100];
        let p99 = durations[n * 99 / 100];

        let full_runs = 30u32;
        let full_start = Instant::now();
        for _ in 0..full_runs {
            for chunk in &mut chunks {
                let _ = chunk.sections_mut();
            }
            let mut world = LightWorld::new(chunks.iter_mut());
            for &pos in &positions {
                world.ensure_chunk_initialized(pos);
            }
            for &pos in &positions {
                world.check_chunk_edges(pos);
            }
        }
        let full_avg = full_start.elapsed() / full_runs;

        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        println!(
            "[stress] 3x3 init={:.3}ms edges={:.3}ms edges_repeat_avg={:.3}ms full_recompute_avg={:.3}ms",
            ms(init_elapsed),
            ms(edge_elapsed),
            ms(edge_repeat_avg),
            ms(full_avg)
        );
        println!(
            "[stress] batches={} edits={} applied={} avg_batch={:.3}ms p50={:.3}ms p95={:.3}ms p99={:.3}ms total={:.3}ms edits/s={:.0}",
            steps,
            edits,
            applied,
            ms(total) / steps as f64,
            ms(p50),
            ms(p95),
            ms(p99),
            ms(total),
            edits as f64 / total.as_secs_f64()
        );
        println!(
            "[stress] changed_chunks avg={:.2} max={} verify_avg={:.3}ms",
            changed_chunk_total as f64 / steps as f64,
            max_changed_per_batch,
            ms(verify_elapsed) / (steps / verify_every) as f64
        );
    }

    fn next_seed(seed: &mut u32) -> u32 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *seed >> 8
    }

    #[test]
    fn anvil_roundtrip_preserves_block_and_sky_light() {
        use crate::world::anvil::{RegistryAnvilMapper, chunk_from_nbt, chunk_to_nbt};

        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        chunk.set_block(8, -48, 8, state("minecraft:torch"));
        chunk.initialize_light();
        let block_layers = chunk.block_light().unwrap().to_vec();
        let sky_layers = chunk.sky_light().unwrap().to_vec();
        chunk.set_block_light(block_layers.clone());
        chunk.set_sky_light(sky_layers.clone());

        let nbt = chunk_to_nbt(&chunk, &RegistryAnvilMapper);
        assert_eq!(nbt.get_byte("isLightOn"), Some(1));
        let restored = chunk_from_nbt(&nbt, &RegistryAnvilMapper, chunk.sections().len()).unwrap();
        assert_eq!(restored.block_light(), Some(block_layers.as_slice()));
        assert_eq!(restored.sky_light(), Some(sky_layers.as_slice()));
    }
}
