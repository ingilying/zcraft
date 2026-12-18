//! Binary NBT reader/writer supporting standard named roots, MC 1.20.2+ network
//! nameless roots, Gzip/Zlib compression, and `NbtAccounter` quota/depth limits.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::{GzDecoder, ZlibDecoder};
use flate2::write::{GzEncoder, ZlibEncoder};

use super::error::{NbtError, Result};
use super::mutf8::{decode_mutf8, encode_mutf8};
use super::tag::{NbtCompound, NbtTag, TagType};

/// Default maximum nesting depth (`NbtAccounter.DEFAULT_MAX_DEPTH`).
pub const DEFAULT_MAX_DEPTH: usize = 512;

/// Default network NBT quota (2 MiB, matching `NbtAccounter.create(2097152L)`).
pub const DEFAULT_NETWORK_QUOTA: usize = 2 * 1024 * 1024;

/// Tracks NBT memory quota and nesting depth during decoding (`net.minecraft.nbt.NbtAccounter`).
#[derive(Debug, Clone)]
pub struct NbtAccounter {
    quota: usize,
    usage: usize,
    max_depth: usize,
    depth: usize,
}

impl NbtAccounter {
    pub fn unlimited() -> Self {
        Self {
            quota: usize::MAX,
            usage: 0,
            max_depth: DEFAULT_MAX_DEPTH,
            depth: 0,
        }
    }

    pub fn with_quota(quota: usize) -> Self {
        Self {
            quota,
            usage: 0,
            max_depth: DEFAULT_MAX_DEPTH,
            depth: 0,
        }
    }

    pub fn with_limits(quota: usize, max_depth: usize) -> Self {
        Self {
            quota,
            usage: 0,
            max_depth,
            depth: 0,
        }
    }

    pub fn account_bytes(&mut self, bytes: usize) -> Result<()> {
        let next = self.usage.saturating_add(bytes);
        if next > self.quota {
            return Err(NbtError::QuotaExceeded { limit: self.quota });
        }
        self.usage = next;
        Ok(())
    }

    pub fn push_depth(&mut self) -> Result<()> {
        if self.depth >= self.max_depth {
            return Err(NbtError::MaxDepthExceeded(self.max_depth));
        }
        self.depth += 1;
        Ok(())
    }

    pub fn pop_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    pub fn usage(&self) -> usize {
        self.usage
    }
}

/// Reads a standard named root NBT tag (`[tag_id][root_name][payload]`), returning `(name, tag)`.
pub fn read_named_root<R: Read>(
    reader: &mut R,
    accounter: &mut NbtAccounter,
) -> Result<(String, NbtTag)> {
    let tag_id = read_u8(reader)?;
    let tag_type = TagType::from_id(tag_id)?;
    if tag_type == TagType::End {
        return Err(NbtError::UnexpectedEndTag);
    }
    let name = read_string(reader, accounter)?;
    let tag = read_payload(reader, tag_type, accounter)?;
    Ok((name, tag))
}

/// Reads a standard named root `TAG_Compound` (used by `level.dat`, player `.dat`, structure `.nbt`).
pub fn read_named_compound<R: Read>(
    reader: &mut R,
    accounter: &mut NbtAccounter,
) -> Result<(String, NbtCompound)> {
    let (name, tag) = read_named_root(reader, accounter)?;
    match tag {
        NbtTag::Compound(c) => Ok((name, c)),
        other => Err(NbtError::ExpectedCompoundRoot(other.tag_type() as u8)),
    }
}

/// Writes a standard named root NBT tag (`[tag_id][root_name][payload]`).
pub fn write_named_root<W: Write>(writer: &mut W, name: &str, tag: &NbtTag) -> Result<()> {
    write_u8(writer, tag.tag_type() as u8)?;
    write_string(writer, name)?;
    write_payload(writer, tag)
}

/// Reads a network nameless root NBT tag (`[tag_id][payload]`, MC 1.20.2+ / 26.3 protocol).
/// Returns `Ok(None)` if the root tag is `TAG_End` (`0x00`).
pub fn read_network_root<R: Read>(
    reader: &mut R,
    accounter: &mut NbtAccounter,
) -> Result<Option<NbtTag>> {
    let tag_id = read_u8(reader)?;
    let tag_type = TagType::from_id(tag_id)?;
    if tag_type == TagType::End {
        return Ok(None);
    }
    let tag = read_payload(reader, tag_type, accounter)?;
    Ok(Some(tag))
}

/// Writes a network nameless root NBT tag (`[tag_id][payload]`).
pub fn write_network_root<W: Write>(writer: &mut W, tag: Option<&NbtTag>) -> Result<()> {
    match tag {
        None => write_u8(writer, TagType::End as u8),
        Some(tag) => {
            write_u8(writer, tag.tag_type() as u8)?;
            write_payload(writer, tag)
        }
    }
}

/// Auto-detects Gzip (`0x1F 0x8B`), Zlib (`0x78`), or uncompressed named root NBT from a byte slice.
pub fn read_auto_named_root(
    bytes: &[u8],
    accounter: &mut NbtAccounter,
) -> Result<(String, NbtTag)> {
    if bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B {
        let mut decoder = GzDecoder::new(bytes);
        read_named_root(&mut decoder, accounter)
    } else if bytes.len() >= 2 && bytes[0] == 0x78 && matches!(bytes[1], 0x01 | 0x5E | 0x9C | 0xDA)
    {
        let mut decoder = ZlibDecoder::new(bytes);
        read_named_root(&mut decoder, accounter)
    } else {
        let mut cursor = bytes;
        read_named_root(&mut cursor, accounter)
    }
}

/// Writes a Gzip-compressed named root NBT blob (used for `level.dat`, structure `.nbt`, player `.dat`).
pub fn write_gzip_named_root(name: &str, tag: &NbtTag) -> Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    write_named_root(&mut encoder, name, tag)?;
    Ok(encoder.finish()?)
}

/// Writes a Zlib-compressed named root NBT blob (used inside Anvil `.mca` chunks).
pub fn write_zlib_named_root(name: &str, tag: &NbtTag) -> Result<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    write_named_root(&mut encoder, name, tag)?;
    Ok(encoder.finish()?)
}

fn read_payload<R: Read>(
    reader: &mut R,
    tag_type: TagType,
    accounter: &mut NbtAccounter,
) -> Result<NbtTag> {
    match tag_type {
        TagType::End => Err(NbtError::UnexpectedEndTag),
        TagType::Byte => {
            accounter.account_bytes(1)?;
            Ok(NbtTag::Byte(read_u8(reader)? as i8))
        }
        TagType::Short => {
            accounter.account_bytes(2)?;
            Ok(NbtTag::Short(read_i16(reader)?))
        }
        TagType::Int => {
            accounter.account_bytes(4)?;
            Ok(NbtTag::Int(read_i32(reader)?))
        }
        TagType::Long => {
            accounter.account_bytes(8)?;
            Ok(NbtTag::Long(read_i64(reader)?))
        }
        TagType::Float => {
            accounter.account_bytes(4)?;
            Ok(NbtTag::Float(f32::from_bits(read_i32(reader)? as u32)))
        }
        TagType::Double => {
            accounter.account_bytes(8)?;
            Ok(NbtTag::Double(f64::from_bits(read_i64(reader)? as u64)))
        }
        TagType::ByteArray => {
            let len = read_non_negative_len(reader)?;
            accounter.account_bytes(len)?;
            let mut raw = vec![0u8; len];
            reader.read_exact(&mut raw)?;
            let signed = raw.into_iter().map(|b| b as i8).collect();
            Ok(NbtTag::ByteArray(signed))
        }
        TagType::String => Ok(NbtTag::String(read_string(reader, accounter)?)),
        TagType::List => {
            accounter.push_depth()?;
            let elem_type = TagType::from_id(read_u8(reader)?)?;
            let len = read_non_negative_len(reader)?;
            if elem_type == TagType::End && len > 0 {
                accounter.pop_depth();
                return Err(NbtError::UnexpectedEndTag);
            }
            accounter.account_bytes(len.saturating_mul(4))?;
            let mut items = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                items.push(read_payload(reader, elem_type, accounter)?);
            }
            accounter.pop_depth();
            Ok(NbtTag::List(items))
        }
        TagType::Compound => {
            accounter.push_depth()?;
            let mut map = NbtCompound::new();
            loop {
                let child_id = read_u8(reader)?;
                let child_type = TagType::from_id(child_id)?;
                if child_type == TagType::End {
                    break;
                }
                let key = read_string(reader, accounter)?;
                let val = read_payload(reader, child_type, accounter)?;
                map.insert(key, val);
            }
            accounter.pop_depth();
            Ok(NbtTag::Compound(map))
        }
        TagType::IntArray => {
            let len = read_non_negative_len(reader)?;
            accounter.account_bytes(len.saturating_mul(4))?;
            let mut out = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                out.push(read_i32(reader)?);
            }
            Ok(NbtTag::IntArray(out))
        }
        TagType::LongArray => {
            let len = read_non_negative_len(reader)?;
            accounter.account_bytes(len.saturating_mul(8))?;
            let mut out = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                out.push(read_i64(reader)?);
            }
            Ok(NbtTag::LongArray(out))
        }
    }
}

fn write_payload<W: Write>(writer: &mut W, tag: &NbtTag) -> Result<()> {
    match tag {
        NbtTag::Byte(v) => write_u8(writer, *v as u8),
        NbtTag::Short(v) => write_i16(writer, *v),
        NbtTag::Int(v) => write_i32(writer, *v),
        NbtTag::Long(v) => write_i64(writer, *v),
        NbtTag::Float(v) => write_i32(writer, v.to_bits() as i32),
        NbtTag::Double(v) => write_i64(writer, v.to_bits() as i64),
        NbtTag::ByteArray(vals) => {
            write_i32(writer, vals.len() as i32)?;
            for &b in vals {
                write_u8(writer, b as u8)?;
            }
            Ok(())
        }
        NbtTag::String(s) => write_string(writer, s),
        NbtTag::List(items) => {
            if items.is_empty() {
                write_u8(writer, TagType::End as u8)?;
                write_i32(writer, 0)?;
                return Ok(());
            }
            let expected = items[0].tag_type();
            write_u8(writer, expected as u8)?;
            write_i32(writer, items.len() as i32)?;
            for item in items {
                let actual = item.tag_type();
                if actual != expected {
                    return Err(NbtError::HeterogeneousList {
                        expected: expected as u8,
                        actual: actual as u8,
                    });
                }
                write_payload(writer, item)?;
            }
            Ok(())
        }
        NbtTag::Compound(map) => {
            for (k, v) in map.iter() {
                write_u8(writer, v.tag_type() as u8)?;
                write_string(writer, k)?;
                write_payload(writer, v)?;
            }
            write_u8(writer, TagType::End as u8)
        }
        NbtTag::IntArray(vals) => {
            write_i32(writer, vals.len() as i32)?;
            for &v in vals {
                write_i32(writer, v)?;
            }
            Ok(())
        }
        NbtTag::LongArray(vals) => {
            write_i32(writer, vals.len() as i32)?;
            for &v in vals {
                write_i64(writer, v)?;
            }
            Ok(())
        }
    }
}

fn read_u8<R: Read>(reader: &mut R) -> Result<u8> {
    let mut buf = [0u8; 1];
    reader.read_exact(&mut buf)?;
    Ok(buf[0])
}

fn read_u16<R: Read>(reader: &mut R) -> Result<u16> {
    let mut buf = [0u8; 2];
    reader.read_exact(&mut buf)?;
    Ok(u16::from_be_bytes(buf))
}

fn read_i16<R: Read>(reader: &mut R) -> Result<i16> {
    let mut buf = [0u8; 2];
    reader.read_exact(&mut buf)?;
    Ok(i16::from_be_bytes(buf))
}

fn read_i32<R: Read>(reader: &mut R) -> Result<i32> {
    let mut buf = [0u8; 4];
    reader.read_exact(&mut buf)?;
    Ok(i32::from_be_bytes(buf))
}

fn read_i64<R: Read>(reader: &mut R) -> Result<i64> {
    let mut buf = [0u8; 8];
    reader.read_exact(&mut buf)?;
    Ok(i64::from_be_bytes(buf))
}

fn read_non_negative_len<R: Read>(reader: &mut R) -> Result<usize> {
    let len = read_i32(reader)?;
    if len < 0 {
        return Err(NbtError::NegativeLength(len));
    }
    Ok(len as usize)
}

fn read_string<R: Read>(reader: &mut R, accounter: &mut NbtAccounter) -> Result<String> {
    let len = read_u16(reader)? as usize;
    accounter.account_bytes(len + 2)?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    decode_mutf8(&buf)
}

fn write_u8<W: Write>(writer: &mut W, v: u8) -> Result<()> {
    writer.write_all(&[v])?;
    Ok(())
}

fn write_u16<W: Write>(writer: &mut W, v: u16) -> Result<()> {
    writer.write_all(&v.to_be_bytes())?;
    Ok(())
}

fn write_i16<W: Write>(writer: &mut W, v: i16) -> Result<()> {
    writer.write_all(&v.to_be_bytes())?;
    Ok(())
}

fn write_i32<W: Write>(writer: &mut W, v: i32) -> Result<()> {
    writer.write_all(&v.to_be_bytes())?;
    Ok(())
}

fn write_i64<W: Write>(writer: &mut W, v: i64) -> Result<()> {
    writer.write_all(&v.to_be_bytes())?;
    Ok(())
}

fn write_string<W: Write>(writer: &mut W, s: &str) -> Result<()> {
    let encoded = encode_mutf8(s)?;
    write_u16(writer, encoded.len() as u16)?;
    writer.write_all(&encoded)?;
    Ok(())
}
