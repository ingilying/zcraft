//! 4-bit nibble light storage (`net.minecraft.world.level.chunk.DataLayer`) and basic
//! per-chunk skylight initialization for `ClientboundLightUpdatePacketData`.

use crate::core::BitSet;
use crate::protocol::PacketWriter;

use super::chunk::Chunk;

/// Byte length of one 16x16x16 4-bit nibble array (`4096 / 2`).
pub const DATA_LAYER_BYTES: usize = 2048;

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
    /// Computes direct column skylight from `chunk`'s heightmap (light level `15` above
    /// the highest non-air block in each column, `0` at/below solid blocks).
    /// Produces `sections.len() + 2` light sections (`min_section - 1 ..= max_section + 1`).
    pub fn compute_skylight(chunk: &Chunk) -> Self {
        let section_count = chunk.sections().len();
        let light_sections = section_count + 2;

        let mut sky_y_mask = BitSet::repeat(false, light_sections);
        let block_y_mask = BitSet::repeat(false, light_sections);
        let mut empty_sky_y_mask = BitSet::repeat(false, light_sections);
        let mut empty_block_y_mask = BitSet::repeat(false, light_sections);
        let mut sky_updates = Vec::new();

        let heightmap = chunk.compute_heightmap();

        for light_idx in 0..light_sections {
            // All block light sections start empty
            empty_block_y_mask.set(light_idx, true);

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

            let sec_idx = light_idx - 1;
            let sec_bottom_rel = (sec_idx * 16) as u32;
            let mut layer = DataLayer::new_filled(0);

            for z in 0..16 {
                for x in 0..16 {
                    let surface_rel = heightmap.get(z * 16 + x);
                    for ly in 0..16 {
                        if sec_bottom_rel + ly as u32 >= surface_rel {
                            layer.set(x, ly, z, 15);
                        }
                    }
                }
            }

            if layer.is_all_zero() {
                empty_sky_y_mask.set(light_idx, true);
            } else {
                sky_y_mask.set(light_idx, true);
                sky_updates.push(layer);
            }
        }

        Self {
            sky_y_mask,
            block_y_mask,
            empty_sky_y_mask,
            empty_block_y_mask,
            sky_updates,
            block_updates: Vec::new(),
        }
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ChunkPos;
    use crate::world::generator::{ChunkGenerator, SuperflatGenerator};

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
        let light = ChunkLightData::compute_skylight(&chunk);
        // Bottom section (light_idx 1) is solid stone -> dark; sections 2..=25 (24 sections) are lit
        assert!(light.empty_sky_y_mask[0]);
        assert!(light.empty_sky_y_mask[1]);
        assert!(light.sky_y_mask[2]);
        assert_eq!(light.sky_updates.len(), 24);
        assert_eq!(light.sky_updates[0].get(0, 0, 0), 15);
    }
}
