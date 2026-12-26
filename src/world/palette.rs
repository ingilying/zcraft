//! Paletted container and non-spanning `u64` bit storage
//! (`net.minecraft.world.level.chunk.PalettedContainer` & `net.minecraft.util.SimpleBitStorage`).

use crate::protocol::{PacketReader, PacketWriter, ProtocolError, Result};

/// Fixed-width integer array packed into `u64` words without spanning word boundaries
/// (Minecraft 1.16+ `SimpleBitStorage` layout).
#[derive(Debug, Clone)]
pub struct PackedLongArray {
    bits: u8,
    len: usize,
    values_per_long: usize,
    vpl_shift: u8,
    vpl_mask: usize,
    vpl_recip: u64,
    mask: u64,
    data: Vec<u64>,
}

impl PartialEq for PackedLongArray {
    fn eq(&self, other: &Self) -> bool {
        self.bits == other.bits && self.len == other.len && self.data == other.data
    }
}

impl Eq for PackedLongArray {}

impl PackedLongArray {
    #[inline]
    fn div_params(values_per_long: usize) -> (u8, usize, u64) {
        if values_per_long.is_power_of_two() {
            (
                values_per_long.trailing_zeros() as u8,
                values_per_long - 1,
                0,
            )
        } else {
            let recip = (((1u128 << 64) / (values_per_long as u128)) + 1) as u64;
            (0, usize::MAX, recip)
        }
    }

    pub fn new(bits: u8, len: usize) -> Self {
        assert!((1..=64).contains(&bits), "bits must be in 1..=64");
        let values_per_long = 64 / usize::from(bits);
        let (vpl_shift, vpl_mask, vpl_recip) = Self::div_params(values_per_long);
        let word_count = len.div_ceil(values_per_long);
        let mask = if bits == 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        Self {
            bits,
            len,
            values_per_long,
            vpl_shift,
            vpl_mask,
            vpl_recip,
            mask,
            data: vec![0; word_count],
        }
    }

    pub fn from_raw(bits: u8, len: usize, data: Vec<u64>) -> Result<Self> {
        if !(1..=64).contains(&bits) {
            return Err(ProtocolError::NegativeLength(i32::from(bits)));
        }
        let values_per_long = 64 / usize::from(bits);
        let expected_words = len.div_ceil(values_per_long);
        if data.len() != expected_words {
            return Err(ProtocolError::FrameTooLarge {
                size: data.len(),
                max: expected_words,
            });
        }
        let (vpl_shift, vpl_mask, vpl_recip) = Self::div_params(values_per_long);
        let mask = if bits == 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        Ok(Self {
            bits,
            len,
            values_per_long,
            vpl_shift,
            vpl_mask,
            vpl_recip,
            mask,
            data,
        })
    }

    #[inline]
    pub fn bits(&self) -> u8 {
        self.bits
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn raw(&self) -> &[u64] {
        &self.data
    }

    #[inline]
    fn loc(&self, index: usize) -> (usize, usize) {
        if self.vpl_mask != usize::MAX {
            let word_idx = index >> self.vpl_shift;
            let bit_offset = (index & self.vpl_mask) * usize::from(self.bits);
            (word_idx, bit_offset)
        } else {
            let word_idx = (((index as u64 as u128) * (self.vpl_recip as u128)) >> 64) as usize;
            let rem = index - word_idx * self.values_per_long;
            (word_idx, rem * usize::from(self.bits))
        }
    }

    #[inline]
    fn get_at(&self, word_idx: usize, bit_offset: usize) -> u32 {
        ((self.data[word_idx] >> bit_offset) & self.mask) as u32
    }

    #[inline]
    fn set_at(&mut self, word_idx: usize, bit_offset: usize, value: u32) {
        let word = self.data[word_idx];
        self.data[word_idx] =
            (word & !(self.mask << bit_offset)) | ((u64::from(value) & self.mask) << bit_offset);
    }

    #[inline]
    pub fn get(&self, index: usize) -> u32 {
        debug_assert!(index < self.len);
        let (word_idx, bit_offset) = self.loc(index);
        self.get_at(word_idx, bit_offset)
    }

    #[inline]
    pub fn set(&mut self, index: usize, value: u32) -> u32 {
        debug_assert!(index < self.len);
        let (word_idx, bit_offset) = self.loc(index);
        let old = self.get_at(word_idx, bit_offset);
        self.set_at(word_idx, bit_offset, value);
        old
    }
}

/// Strategy parameters for a `PalettedContainer` (`net.minecraft.world.level.chunk.Strategy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteConfig {
    pub entry_count: usize,
    pub min_indirect_bits: u8,
    pub max_indirect_bits: u8,
    pub direct_bits: u8,
}

impl PaletteConfig {
    /// 16x16x16 block states per chunk section (indirect 4..=8 bits, direct 15 bits).
    pub const BLOCKS: Self = Self {
        entry_count: 4096,
        min_indirect_bits: 4,
        max_indirect_bits: 8,
        // MC 26.3 has 35,723 block states -> ceil(log2(35723)) = 16 bits.
        direct_bits: 16,
    };

    /// 4x4x4 biome cells per chunk section (indirect 1..=3 bits, direct 7 bits for 67 biomes).
    pub const BIOMES: Self = Self {
        entry_count: 64,
        min_indirect_bits: 1,
        max_indirect_bits: 3,
        direct_bits: 7,
    };
}

/// Storage backing for `PalettedContainer`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PaletteStorage {
    Single(u32),
    Indirect {
        palette: Vec<u32>,
        storage: PackedLongArray,
    },
    Direct {
        storage: PackedLongArray,
    },
}

/// Compact paletted container for chunk block states or biomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PalettedContainer {
    config: PaletteConfig,
    inner: PaletteStorage,
}

impl PalettedContainer {
    pub fn new_single(config: PaletteConfig, value: u32) -> Self {
        Self {
            config,
            inner: PaletteStorage::Single(value),
        }
    }

    pub fn config(&self) -> PaletteConfig {
        self.config
    }

    pub fn bits_per_entry(&self) -> u8 {
        match &self.inner {
            PaletteStorage::Single(_) => 0,
            PaletteStorage::Indirect { storage, .. } => storage.bits(),
            PaletteStorage::Direct { storage } => storage.bits(),
        }
    }

    /// Returns the single stored value when the whole container holds one distinct value.
    pub fn single_value(&self) -> Option<u32> {
        match &self.inner {
            PaletteStorage::Single(v) => Some(*v),
            _ => None,
        }
    }

    /// Fast palette-level predicate check (`PalettedContainer.maybeHas`).
    /// Returns `false` if no entry in the palette matches `predicate`; returns `true` for
    /// `Direct` storage without scanning all 4096 entries.
    pub fn maybe_has(&self, mut predicate: impl FnMut(u32) -> bool) -> bool {
        match &self.inner {
            PaletteStorage::Single(v) => predicate(*v),
            PaletteStorage::Indirect { palette, .. } => palette.iter().any(|&v| predicate(v)),
            PaletteStorage::Direct { .. } => true,
        }
    }

    /// Resets the entire container to a single uniform value in O(1).
    #[inline]
    pub fn set_uniform(&mut self, value: u32) {
        self.inner = PaletteStorage::Single(value);
    }

    #[inline]
    pub fn get(&self, index: usize) -> u32 {
        debug_assert!(index < self.config.entry_count);
        match &self.inner {
            PaletteStorage::Single(v) => *v,
            PaletteStorage::Indirect { palette, storage } => palette[storage.get(index) as usize],
            PaletteStorage::Direct { storage } => storage.get(index),
        }
    }

    /// Sets the value at `index`, returning the previous global ID.
    /// Automatically promotes `Single -> Indirect -> Direct` when distinct values grow.
    #[inline]
    pub fn set(&mut self, index: usize, value: u32) -> u32 {
        debug_assert!(index < self.config.entry_count);
        match &mut self.inner {
            PaletteStorage::Single(current) => {
                let current_val = *current;
                if current_val == value {
                    return current_val;
                }
                let mut storage =
                    PackedLongArray::new(self.config.min_indirect_bits, self.config.entry_count);
                storage.set(index, 1);
                self.inner = PaletteStorage::Indirect {
                    palette: vec![current_val, value],
                    storage,
                };
                current_val
            }
            PaletteStorage::Indirect { palette, storage } => {
                let (word_idx, bit_offset) = storage.loc(index);
                let old_local = storage.get_at(word_idx, bit_offset) as usize;
                let old = palette[old_local];
                if old == value {
                    return old;
                }
                if let Some(pos) = palette.iter().position(|&v| v == value) {
                    storage.set_at(word_idx, bit_offset, pos as u32);
                    old
                } else {
                    let next_local = palette.len();
                    let capacity = 1usize << storage.bits();
                    if next_local < capacity {
                        palette.push(value);
                        storage.set_at(word_idx, bit_offset, next_local as u32);
                        old
                    } else {
                        self.grow_indirect_and_set(index, value);
                        old
                    }
                }
            }
            PaletteStorage::Direct { storage } => storage.set(index, value),
        }
    }

    fn grow_indirect_and_set(&mut self, index: usize, value: u32) {
        let PaletteStorage::Indirect { palette, storage } = &self.inner else {
            unreachable!();
        };
        let next_bits = storage.bits() + 1;
        if next_bits <= self.config.max_indirect_bits {
            let mut new_palette = palette.clone();
            let new_local = new_palette.len() as u32;
            new_palette.push(value);

            let mut new_storage = PackedLongArray::new(next_bits, self.config.entry_count);
            for i in 0..self.config.entry_count {
                new_storage.set(i, storage.get(i));
            }
            new_storage.set(index, new_local);

            self.inner = PaletteStorage::Indirect {
                palette: new_palette,
                storage: new_storage,
            };
        } else {
            let mut new_storage =
                PackedLongArray::new(self.config.direct_bits, self.config.entry_count);
            for i in 0..self.config.entry_count {
                let global_id = palette[storage.get(i) as usize];
                new_storage.set(i, global_id);
            }
            new_storage.set(index, value);
            self.inner = PaletteStorage::Direct {
                storage: new_storage,
            };
        }
    }

    /// Converts this container to Anvil disk representation `(palette_ids, optional_packed_longs)`.
    /// Single-value containers omit the `data` array (`None`), matching vanilla Anvil NBT.
    pub fn to_disk_palette(&self) -> (Vec<u32>, Option<Vec<i64>>) {
        match &self.inner {
            PaletteStorage::Single(v) => (vec![*v], None),
            PaletteStorage::Indirect { palette, storage } => (
                palette.clone(),
                Some(storage.raw().iter().map(|&w| w as i64).collect()),
            ),
            PaletteStorage::Direct { storage } => {
                // Build a deduplicated local palette for Anvil NBT storage
                let mut palette = Vec::new();
                let mut indices = Vec::with_capacity(self.config.entry_count);
                for i in 0..self.config.entry_count {
                    let val = storage.get(i);
                    let pos = match palette.iter().position(|&x| x == val) {
                        Some(p) => p as u32,
                        None => {
                            let p = palette.len() as u32;
                            palette.push(val);
                            p
                        }
                    };
                    indices.push(pos);
                }
                if palette.len() == 1 {
                    return (palette, None);
                }
                let bits = bits_for_palette_len(palette.len(), self.config.min_indirect_bits);
                let mut packed = PackedLongArray::new(bits, self.config.entry_count);
                for (i, idx) in indices.into_iter().enumerate() {
                    packed.set(i, idx);
                }
                (
                    palette,
                    Some(packed.raw().iter().map(|&w| w as i64).collect()),
                )
            }
        }
    }

    /// Reconstructs a `PalettedContainer` from Anvil disk NBT `(palette_ids, optional_packed_longs)`.
    pub fn from_disk_palette(
        config: PaletteConfig,
        palette: Vec<u32>,
        data: Option<&[i64]>,
    ) -> Result<Self> {
        if palette.is_empty() {
            return Ok(Self::new_single(config, 0));
        }
        if palette.len() == 1 || data.is_none() {
            return Ok(Self::new_single(config, palette[0]));
        }

        let raw_i64 = data.unwrap();
        let bits = bits_for_palette_len(palette.len(), config.min_indirect_bits);
        let raw_u64: Vec<u64> = raw_i64.iter().map(|&w| w as u64).collect();
        let disk_storage = PackedLongArray::from_raw(bits, config.entry_count, raw_u64)?;

        if bits <= config.max_indirect_bits {
            Ok(Self {
                config,
                inner: PaletteStorage::Indirect {
                    palette,
                    storage: disk_storage,
                },
            })
        } else {
            let mut direct = PackedLongArray::new(config.direct_bits, config.entry_count);
            for i in 0..config.entry_count {
                let local_idx = disk_storage.get(i) as usize;
                let global_id = palette.get(local_idx).copied().unwrap_or(0);
                direct.set(i, global_id);
            }
            Ok(Self {
                config,
                inner: PaletteStorage::Direct { storage: direct },
            })
        }
    }

    /// Serializes this container in MC 26.3 network format (`PalettedContainer.Data.write`):
    /// `u8 bits`, palette payload, and fixed-size big-endian `i64` array (no length VarInt).
    pub fn write_network(&self, w: &mut PacketWriter) {
        match &self.inner {
            PaletteStorage::Single(v) => {
                w.write_u8(0);
                w.write_varint(*v as i32);
            }
            PaletteStorage::Indirect { palette, storage } => {
                w.write_u8(storage.bits());
                w.write_varint(palette.len() as i32);
                for &entry in palette {
                    w.write_varint(entry as i32);
                }
                for &word in storage.raw() {
                    w.write_i64(word as i64);
                }
            }
            PaletteStorage::Direct { storage } => {
                w.write_u8(storage.bits());
                for &word in storage.raw() {
                    w.write_i64(word as i64);
                }
            }
        }
    }

    /// Deserializes a container from MC 26.3 network format.
    pub fn read_network(r: &mut PacketReader<'_>, config: PaletteConfig) -> Result<Self> {
        let bits = r.read_u8()?;
        if bits == 0 {
            let val = r.read_varint()? as u32;
            return Ok(Self::new_single(config, val));
        }

        let values_per_long = 64 / usize::from(bits);
        let word_count = config.entry_count.div_ceil(values_per_long);

        if bits <= config.max_indirect_bits {
            let palette_len = r.read_varint()?;
            if palette_len < 0 {
                return Err(ProtocolError::NegativeLength(palette_len));
            }
            let mut palette = Vec::with_capacity(palette_len as usize);
            for _ in 0..palette_len {
                palette.push(r.read_varint()? as u32);
            }
            let mut raw = Vec::with_capacity(word_count);
            for _ in 0..word_count {
                raw.push(r.read_i64()? as u64);
            }
            let storage = PackedLongArray::from_raw(bits, config.entry_count, raw)?;
            Ok(Self {
                config,
                inner: PaletteStorage::Indirect { palette, storage },
            })
        } else {
            let mut raw = Vec::with_capacity(word_count);
            for _ in 0..word_count {
                raw.push(r.read_i64()? as u64);
            }
            let storage = PackedLongArray::from_raw(bits, config.entry_count, raw)?;
            Ok(Self {
                config,
                inner: PaletteStorage::Direct { storage },
            })
        }
    }
}

#[inline]
fn bits_for_palette_len(len: usize, min_bits: u8) -> u8 {
    let needed = if len <= 1 {
        0
    } else {
        (usize::BITS - (len - 1).leading_zeros()) as u8
    };
    needed.max(min_bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_long_array_non_spanning_roundtrip() {
        for bits in 1u8..=64 {
            let vpl = 64 / usize::from(bits);
            let arr = PackedLongArray::new(bits, 4096);
            for idx in 0..8192usize {
                let (w, off) = arr.loc(idx);
                assert_eq!(w, idx / vpl, "bits={bits} idx={idx}");
                assert_eq!(
                    off,
                    (idx % vpl) * usize::from(bits),
                    "bits={bits} idx={idx}"
                );
            }
        }
        for bits in [1u8, 3, 4, 5, 6, 7, 8, 9, 15, 16] {
            let mut arr = PackedLongArray::new(bits, 256);
            let max_val = (1u32 << bits) - 1;
            for i in 0..256 {
                let val = (i as u32 * 7) & max_val;
                arr.set(i, val);
            }
            for i in 0..256 {
                let expected = (i as u32 * 7) & max_val;
                assert_eq!(arr.get(i), expected);
            }
        }
    }

    #[test]
    fn block_palette_promotes_single_indirect_direct_and_roundtrips() {
        let mut container = PalettedContainer::new_single(PaletteConfig::BLOCKS, 0);
        assert_eq!(container.bits_per_entry(), 0);
        assert_eq!(container.get(100), 0);

        // Single -> Indirect (4 bits)
        assert_eq!(container.set(10, 1), 0);
        assert_eq!(container.bits_per_entry(), 4);
        assert_eq!(container.get(10), 1);
        assert_eq!(container.get(11), 0);

        // Exceed 4-bit capacity (16 entries) -> 5 bits
        for i in 0..20u32 {
            container.set(i as usize, i);
        }
        assert_eq!(container.bits_per_entry(), 5);
        for i in 0..20u32 {
            assert_eq!(container.get(i as usize), i);
        }

        // Exceed 8-bit capacity (256 entries) -> Direct (16 bits for MC 26.3's 35,723 states)
        for i in 0..300u32 {
            container.set(i as usize, 1000 + i);
        }
        assert_eq!(container.bits_per_entry(), 16);
        for i in 0..300u32 {
            assert_eq!(container.get(i as usize), 1000 + i);
        }

        // Network serialization roundtrip
        let mut w = PacketWriter::new();
        container.write_network(&mut w);
        let mut r = PacketReader::new(w.as_slice());
        let decoded = PalettedContainer::read_network(&mut r, PaletteConfig::BLOCKS).unwrap();
        assert_eq!(r.remaining(), 0);
        assert_eq!(decoded, container);
    }

    #[test]
    fn biome_palette_roundtrip() {
        let mut biomes = PalettedContainer::new_single(PaletteConfig::BIOMES, 0);
        assert_eq!(biomes.bits_per_entry(), 0);
        for i in 0..10u32 {
            biomes.set(i as usize, i);
        }
        // 10 distinct biomes exceeds 3-bit indirect max (8) -> Direct (7 bits for 67 biomes)
        assert_eq!(biomes.bits_per_entry(), 7);

        let mut w = PacketWriter::new();
        biomes.write_network(&mut w);
        let mut r = PacketReader::new(w.as_slice());
        let decoded = PalettedContainer::read_network(&mut r, PaletteConfig::BIOMES).unwrap();
        assert_eq!(r.remaining(), 0);
        assert_eq!(decoded, biomes);
    }
}
