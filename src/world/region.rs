//! Anvil `.mca` region file reader/writer (`net.minecraft.world.level.chunk.storage.RegionFile`).
//!
//! Layout:
//! - Sector 0 (0..4096):   1024 big-endian `u32` location entries (`(offset << 8) | sector_count`)
//! - Sector 1 (4096..8192): 1024 big-endian `u32` UNIX timestamps (seconds)
//! - Sector 2+:            Chunk payloads `[u32 length][u8 compression][payload bytes...]` padded to 4 KiB.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::read::{GzDecoder, ZlibDecoder};
use flate2::write::{GzEncoder, ZlibEncoder};
use twox_hash::XxHash32;

use crate::nbt::{NbtAccounter, NbtCompound, NbtTag, read_named_compound, write_named_root};

use super::error::{Result, WorldError};

pub const SECTOR_BYTES: usize = 4096;
pub const HEADER_SECTORS: usize = 2;
pub const HEADER_BYTES: usize = SECTOR_BYTES * HEADER_SECTORS;
pub const CHUNKS_PER_REGION: usize = 32 * 32;

/// Anvil chunk compression schemes (`RegionFileVersion`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RegionCompression {
    Gzip = 1,
    Zlib = 2,
    None = 3,
    Lz4 = 4,
}

impl RegionCompression {
    pub fn from_id(id: u8) -> Result<Self> {
        match id {
            1 => Ok(Self::Gzip),
            2 => Ok(Self::Zlib),
            3 => Ok(Self::None),
            4 => Ok(Self::Lz4),
            other => Err(WorldError::UnsupportedCompression(other)),
        }
    }
}

/// An open Anvil `.mca` region file holding up to 32x32 chunks.
pub struct RegionFile {
    file: File,
    locations: [u32; CHUNKS_PER_REGION],
    timestamps: [u32; CHUNKS_PER_REGION],
    used_sectors: Vec<bool>,
}

impl RegionFile {
    /// Opens an existing `.mca` file or creates an empty initialized one.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;

        let file_len = file.metadata()?.len() as usize;
        let mut locations = [0u32; CHUNKS_PER_REGION];
        let mut timestamps = [0u32; CHUNKS_PER_REGION];

        if file_len < HEADER_BYTES {
            file.set_len(HEADER_BYTES as u64)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&vec![0u8; HEADER_BYTES])?;
            file.flush()?;
            return Ok(Self {
                file,
                locations,
                timestamps,
                used_sectors: vec![true; HEADER_SECTORS],
            });
        }

        // Pad truncated trailing sector if needed
        let padded_len = file_len.div_ceil(SECTOR_BYTES) * SECTOR_BYTES;
        if padded_len != file_len {
            file.set_len(padded_len as u64)?;
        }

        let mut header = vec![0u8; HEADER_BYTES];
        file.seek(SeekFrom::Start(0))?;
        file.read_exact(&mut header)?;

        let total_sectors = padded_len / SECTOR_BYTES;
        let mut used_sectors = vec![false; total_sectors.max(HEADER_SECTORS)];
        used_sectors[0] = true;
        used_sectors[1] = true;

        for i in 0..CHUNKS_PER_REGION {
            let loc = u32::from_be_bytes(header[i * 4..i * 4 + 4].try_into().unwrap());
            let ts = u32::from_be_bytes(
                header[SECTOR_BYTES + i * 4..SECTOR_BYTES + i * 4 + 4]
                    .try_into()
                    .unwrap(),
            );
            locations[i] = loc;
            timestamps[i] = ts;

            let (offset, count) = unpack_location(loc);
            if offset >= HEADER_SECTORS && count > 0 {
                let end = offset + count;
                if end > used_sectors.len() {
                    used_sectors.resize(end, false);
                }
                for slot in &mut used_sectors[offset..end] {
                    *slot = true;
                }
            }
        }

        Ok(Self {
            file,
            locations,
            timestamps,
            used_sectors,
        })
    }

    #[inline]
    fn chunk_index(local_x: u8, local_z: u8) -> usize {
        usize::from(local_x & 31) + (usize::from(local_z & 31) << 5)
    }

    pub fn has_chunk(&self, local_x: u8, local_z: u8) -> bool {
        let (offset, count) = unpack_location(self.locations[Self::chunk_index(local_x, local_z)]);
        offset >= HEADER_SECTORS && count > 0
    }

    /// Reads and decodes a chunk's root NBT compound, returning `Ok(None)` if absent.
    pub fn read_chunk_nbt(&mut self, local_x: u8, local_z: u8) -> Result<Option<NbtCompound>> {
        let idx = Self::chunk_index(local_x, local_z);
        let (offset, count) = unpack_location(self.locations[idx]);
        if offset == 0 || count == 0 {
            return Ok(None);
        }
        if offset < HEADER_SECTORS {
            return Err(WorldError::CorruptedRegion {
                x: local_x,
                z: local_z,
                reason: format!("invalid sector offset {offset}"),
            });
        }

        self.file
            .seek(SeekFrom::Start((offset * SECTOR_BYTES) as u64))?;

        let mut prefix = [0u8; 5];
        self.file.read_exact(&mut prefix)?;
        let declared_len = u32::from_be_bytes(prefix[0..4].try_into().unwrap()) as usize;
        let compression = RegionCompression::from_id(prefix[4])?;

        if declared_len == 0 || declared_len + 4 > count * SECTOR_BYTES {
            return Err(WorldError::CorruptedRegion {
                x: local_x,
                z: local_z,
                reason: format!(
                    "declared payload length {declared_len} exceeds {count} allocated sectors"
                ),
            });
        }

        let mut payload = vec![0u8; declared_len - 1];
        self.file.read_exact(&mut payload)?;

        let mut accounter = NbtAccounter::unlimited();
        let (_, compound) = match compression {
            RegionCompression::Gzip => {
                let mut dec = GzDecoder::new(payload.as_slice());
                read_named_compound(&mut dec, &mut accounter)?
            }
            RegionCompression::Zlib => {
                let mut dec = ZlibDecoder::new(payload.as_slice());
                read_named_compound(&mut dec, &mut accounter)?
            }
            RegionCompression::None => {
                let mut cursor = payload.as_slice();
                read_named_compound(&mut cursor, &mut accounter)?
            }
            RegionCompression::Lz4 => {
                let decompressed = decompress_lz4_java(&payload)?;
                let mut cursor = decompressed.as_slice();
                read_named_compound(&mut cursor, &mut accounter)?
            }
        };

        Ok(Some(compound))
    }

    /// Encodes and writes a chunk's root NBT compound using Zlib (default Anvil compression).
    pub fn write_chunk_nbt(&mut self, local_x: u8, local_z: u8, root: &NbtCompound) -> Result<()> {
        self.write_chunk_nbt_with_compression(local_x, local_z, root, RegionCompression::Zlib)
    }

    /// Encodes and writes a chunk's root NBT compound with the chosen compression scheme.
    pub fn write_chunk_nbt_with_compression(
        &mut self,
        local_x: u8,
        local_z: u8,
        root: &NbtCompound,
        compression: RegionCompression,
    ) -> Result<()> {
        let tag = NbtTag::Compound(root.clone());
        let compressed = match compression {
            RegionCompression::Gzip => {
                let mut enc = GzEncoder::new(Vec::new(), Compression::default());
                write_named_root(&mut enc, "", &tag)?;
                enc.finish()?
            }
            RegionCompression::Zlib => {
                let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
                write_named_root(&mut enc, "", &tag)?;
                enc.finish()?
            }
            RegionCompression::None => {
                let mut buf = Vec::new();
                write_named_root(&mut buf, "", &tag)?;
                buf
            }
            RegionCompression::Lz4 => {
                let mut raw = Vec::new();
                write_named_root(&mut raw, "", &tag)?;
                compress_lz4_java(&raw)
            }
        };

        let total_bytes = 4 + 1 + compressed.len();
        let needed_sectors = total_bytes.div_ceil(SECTOR_BYTES);
        if needed_sectors > 255 {
            return Err(WorldError::ChunkTooLarge {
                sectors: needed_sectors,
            });
        }

        let idx = Self::chunk_index(local_x, local_z);
        let (old_offset, old_count) = unpack_location(self.locations[idx]);

        let target_offset = if old_offset >= HEADER_SECTORS && old_count == needed_sectors {
            old_offset
        } else {
            if old_offset >= HEADER_SECTORS && old_count > 0 {
                for slot in &mut self.used_sectors[old_offset..old_offset + old_count] {
                    *slot = false;
                }
            }
            self.allocate_sectors(needed_sectors)
        };

        // Write chunk payload padded to full sector boundary
        let mut sector_buf = vec![0u8; needed_sectors * SECTOR_BYTES];
        let payload_len = (compressed.len() + 1) as u32;
        sector_buf[0..4].copy_from_slice(&payload_len.to_be_bytes());
        sector_buf[4] = compression as u8;
        sector_buf[5..5 + compressed.len()].copy_from_slice(&compressed);

        self.file
            .seek(SeekFrom::Start((target_offset * SECTOR_BYTES) as u64))?;
        self.file.write_all(&sector_buf)?;

        // Update header entry & timestamp
        let packed_loc = pack_location(target_offset, needed_sectors);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as u32;

        self.locations[idx] = packed_loc;
        self.timestamps[idx] = now;
        self.write_header_entry(idx, packed_loc, now)?;
        self.file.flush()?;
        Ok(())
    }

    /// Removes a chunk from the region header and frees its sectors.
    pub fn delete_chunk(&mut self, local_x: u8, local_z: u8) -> Result<()> {
        let idx = Self::chunk_index(local_x, local_z);
        let (old_offset, old_count) = unpack_location(self.locations[idx]);
        if old_offset >= HEADER_SECTORS && old_count > 0 {
            for slot in &mut self.used_sectors[old_offset..old_offset + old_count] {
                *slot = false;
            }
        }
        self.locations[idx] = 0;
        self.timestamps[idx] = 0;
        self.write_header_entry(idx, 0, 0)?;
        self.file.flush()?;
        Ok(())
    }

    fn allocate_sectors(&mut self, count: usize) -> usize {
        let mut run_start = None;
        let mut run_len = 0;
        for (i, &used) in self.used_sectors.iter().enumerate().skip(HEADER_SECTORS) {
            if !used {
                if run_start.is_none() {
                    run_start = Some(i);
                }
                run_len += 1;
                if run_len == count {
                    let start = run_start.unwrap();
                    for slot in &mut self.used_sectors[start..start + count] {
                        *slot = true;
                    }
                    return start;
                }
            } else {
                run_start = None;
                run_len = 0;
            }
        }

        let start = self.used_sectors.len();
        self.used_sectors.resize(start + count, true);
        start
    }

    fn write_header_entry(&mut self, idx: usize, packed_loc: u32, timestamp: u32) -> Result<()> {
        self.file.seek(SeekFrom::Start((idx * 4) as u64))?;
        self.file.write_all(&packed_loc.to_be_bytes())?;
        self.file
            .seek(SeekFrom::Start((SECTOR_BYTES + idx * 4) as u64))?;
        self.file.write_all(&timestamp.to_be_bytes())?;
        Ok(())
    }
}

#[inline]
const fn unpack_location(entry: u32) -> (usize, usize) {
    ((entry >> 8) as usize, (entry & 0xFF) as usize)
}

#[inline]
const fn pack_location(offset: usize, count: usize) -> u32 {
    ((offset as u32) << 8) | ((count as u32) & 0xFF)
}

// ============================================================================
// Java lz4-java (`LZ4BlockInputStream` / `LZ4BlockOutputStream`) codec
// ============================================================================

const LZ4_MAGIC: &[u8; 8] = b"LZ4Block";
const LZ4_HEADER_LEN: usize = 21;
const LZ4_METHOD_RAW: u8 = 0x10;
const LZ4_METHOD_COMPRESSED: u8 = 0x20;
const LZ4_DEFAULT_BLOCK_SIZE: usize = 64 * 1024;
const LZ4_DEFAULT_LEVEL: u8 = 6; // log2(65536) - 10 = 6
const LZ4_XXHASH_SEED: u32 = 0x9747_B28C;

fn lz4_java_checksum(data: &[u8]) -> u32 {
    XxHash32::oneshot(LZ4_XXHASH_SEED, data) & 0x0FFF_FFFF
}

/// Encodes `input` into `net.jpountz.lz4.LZ4BlockOutputStream` wire format.
fn compress_lz4_java(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() + LZ4_HEADER_LEN * 2);

    for chunk in input.chunks(LZ4_DEFAULT_BLOCK_SIZE) {
        let checksum = lz4_java_checksum(chunk);
        let compressed = lz4_flex::block::compress(chunk);

        let (method, payload): (u8, &[u8]) = if compressed.len() < chunk.len() {
            (LZ4_METHOD_COMPRESSED, &compressed)
        } else {
            (LZ4_METHOD_RAW, chunk)
        };

        out.extend_from_slice(LZ4_MAGIC);
        out.push(method | LZ4_DEFAULT_LEVEL);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(payload);
    }

    // End-of-stream empty block header
    out.extend_from_slice(LZ4_MAGIC);
    out.push(LZ4_METHOD_RAW | LZ4_DEFAULT_LEVEL);
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

/// Decodes `net.jpountz.lz4.LZ4BlockInputStream` wire format with XXHash32 verification.
fn decompress_lz4_java(input: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut cursor = 0usize;

    while cursor < input.len() {
        if input.len() - cursor < LZ4_HEADER_LEN {
            return Err(WorldError::Lz4("truncated LZ4Block header".to_owned()));
        }
        let header = &input[cursor..cursor + LZ4_HEADER_LEN];
        cursor += LZ4_HEADER_LEN;

        if &header[0..8] != LZ4_MAGIC {
            return Err(WorldError::Lz4("invalid LZ4Block magic".to_owned()));
        }
        let method = header[8] & 0xF0;
        let compressed_len = u32::from_le_bytes(header[9..13].try_into().unwrap()) as usize;
        let original_len = u32::from_le_bytes(header[13..17].try_into().unwrap()) as usize;
        let expected_checksum = u32::from_le_bytes(header[17..21].try_into().unwrap());

        if compressed_len == 0 && original_len == 0 {
            if expected_checksum != 0 {
                return Err(WorldError::Lz4("non-zero checksum on EOF block".to_owned()));
            }
            break;
        }

        if input.len() - cursor < compressed_len {
            return Err(WorldError::Lz4("truncated LZ4Block payload".to_owned()));
        }
        let payload = &input[cursor..cursor + compressed_len];
        cursor += compressed_len;

        let block_bytes = match method {
            LZ4_METHOD_RAW => {
                if compressed_len != original_len {
                    return Err(WorldError::Lz4(
                        "raw block compressed_len != original_len".to_owned(),
                    ));
                }
                payload.to_vec()
            }
            LZ4_METHOD_COMPRESSED => lz4_flex::block::decompress(payload, original_len)
                .map_err(|e| WorldError::Lz4(e.to_string()))?,
            other => {
                return Err(WorldError::Lz4(format!(
                    "unknown LZ4Block compression method 0x{other:02x}"
                )));
            }
        };

        let actual_checksum = lz4_java_checksum(&block_bytes);
        if actual_checksum != expected_checksum {
            return Err(WorldError::Lz4(format!(
                "XXHash32 checksum mismatch (expected 0x{expected_checksum:08x}, got 0x{actual_checksum:08x})"
            )));
        }

        out.extend_from_slice(&block_bytes);
    }

    Ok(out)
}
