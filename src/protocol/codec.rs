//! Binary `StreamCodec` primitives (`FriendlyByteBuf` / `ByteBufCodecs`).

use bytes::{Buf, BufMut, BytesMut};
use uuid::Uuid;

use crate::core::{BitSet, BlockPos, Identifier, Vec3};
use crate::nbt::{
    DEFAULT_NETWORK_QUOTA, NbtAccounter, NbtTag, read_network_root, write_network_root,
};

use super::error::{ProtocolError, Result};

/// Reads Minecraft protocol primitives sequentially from a byte slice.
pub struct PacketReader<'a> {
    buf: &'a [u8],
}

impl<'a> PacketReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len()
    }

    pub fn read_u8(&mut self) -> Result<u8> {
        if self.buf.is_empty() {
            return Err(ProtocolError::UnexpectedEof);
        }
        Ok(self.buf.get_u8())
    }

    pub fn read_bool(&mut self) -> Result<bool> {
        Ok(self.read_u8()? != 0)
    }

    pub fn read_u16(&mut self) -> Result<u16> {
        if self.buf.len() < 2 {
            return Err(ProtocolError::UnexpectedEof);
        }
        Ok(self.buf.get_u16())
    }

    pub fn read_i16(&mut self) -> Result<i16> {
        if self.buf.len() < 2 {
            return Err(ProtocolError::UnexpectedEof);
        }
        Ok(self.buf.get_i16())
    }

    pub fn read_i32(&mut self) -> Result<i32> {
        if self.buf.len() < 4 {
            return Err(ProtocolError::UnexpectedEof);
        }
        Ok(self.buf.get_i32())
    }

    pub fn read_i64(&mut self) -> Result<i64> {
        if self.buf.len() < 8 {
            return Err(ProtocolError::UnexpectedEof);
        }
        Ok(self.buf.get_i64())
    }

    pub fn read_f32(&mut self) -> Result<f32> {
        if self.buf.len() < 4 {
            return Err(ProtocolError::UnexpectedEof);
        }
        Ok(self.buf.get_f32())
    }

    pub fn read_f64(&mut self) -> Result<f64> {
        if self.buf.len() < 8 {
            return Err(ProtocolError::UnexpectedEof);
        }
        Ok(self.buf.get_f64())
    }

    pub fn read_varint(&mut self) -> Result<i32> {
        let mut value: i32 = 0;
        let mut shift = 0;
        loop {
            let byte = self.read_u8()?;
            value |= ((byte & 0x7F) as i32) << shift;
            if (byte & 0x80) == 0 {
                return Ok(value);
            }
            shift += 7;
            if shift >= 35 {
                return Err(ProtocolError::VarIntTooBig);
            }
        }
    }

    pub fn read_varlong(&mut self) -> Result<i64> {
        let mut value: i64 = 0;
        let mut shift = 0;
        loop {
            let byte = self.read_u8()?;
            value |= ((byte & 0x7F) as i64) << shift;
            if (byte & 0x80) == 0 {
                return Ok(value);
            }
            shift += 7;
            if shift >= 70 {
                return Err(ProtocolError::VarLongTooBig);
            }
        }
    }

    pub fn read_bytes(&mut self, len: usize) -> Result<Vec<u8>> {
        if self.buf.len() < len {
            return Err(ProtocolError::UnexpectedEof);
        }
        let out = self.buf[..len].to_vec();
        self.buf.advance(len);
        Ok(out)
    }

    pub fn read_byte_array(&mut self, max_len: usize) -> Result<Vec<u8>> {
        let len = self.read_varint()?;
        if len < 0 {
            return Err(ProtocolError::NegativeLength(len));
        }
        let len = len as usize;
        if len > max_len {
            return Err(ProtocolError::FrameTooLarge {
                size: len,
                max: max_len,
            });
        }
        self.read_bytes(len)
    }

    pub fn read_string(&mut self, max_utf16_chars: usize) -> Result<String> {
        let byte_len = self.read_varint()?;
        if byte_len < 0 {
            return Err(ProtocolError::NegativeLength(byte_len));
        }
        let byte_len = byte_len as usize;
        let max_bytes = max_utf16_chars.saturating_mul(3);
        if byte_len > max_bytes {
            return Err(ProtocolError::StringTooLong {
                len: byte_len,
                max: max_bytes,
            });
        }
        let raw = self.read_bytes(byte_len)?;
        let s = String::from_utf8(raw)?;
        if s.encode_utf16().count() > max_utf16_chars {
            return Err(ProtocolError::StringTooLong {
                len: s.len(),
                max: max_utf16_chars,
            });
        }
        Ok(s)
    }

    pub fn read_identifier(&mut self) -> Result<Identifier> {
        let s = self.read_string(32767)?;
        Ok(Identifier::parse(&s)?)
    }

    pub fn read_uuid(&mut self) -> Result<Uuid> {
        if self.buf.len() < 16 {
            return Err(ProtocolError::UnexpectedEof);
        }
        let mut raw = [0u8; 16];
        self.buf.copy_to_slice(&mut raw);
        Ok(Uuid::from_bytes(raw))
    }

    pub fn read_block_pos(&mut self) -> Result<BlockPos> {
        Ok(BlockPos::from_long(self.read_i64()?))
    }

    pub fn read_vec3(&mut self) -> Result<Vec3> {
        Ok(Vec3::new(
            self.read_f64()?,
            self.read_f64()?,
            self.read_f64()?,
        ))
    }

    /// Decodes `Vec3.LP_STREAM_CODEC` (`LpVec3.read`).
    pub fn read_lp_vec3(&mut self) -> Result<Vec3> {
        let lowest = self.read_u8()?;
        if lowest == 0 {
            return Ok(Vec3::ZERO);
        }
        let middle = self.read_u8()?;
        let highest = self.read_i32()? as u32 as u64;
        let buffer = (highest << 16) | (u64::from(middle) << 8) | u64::from(lowest);
        let mut scale = u64::from(lowest & 3);
        if lowest & 4 == 4 {
            scale |= (self.read_varint()? as u32 as u64) << 2;
        }
        let unpack =
            |value: u64| -> f64 { ((value & 32767).min(32766) as f64) * 2.0 / 32766.0 - 1.0 };
        Ok(Vec3::new(
            unpack(buffer >> 3) * scale as f64,
            unpack(buffer >> 18) * scale as f64,
            unpack(buffer >> 33) * scale as f64,
        ))
    }

    pub fn read_network_nbt(&mut self) -> Result<Option<NbtTag>> {
        let mut accounter = NbtAccounter::with_quota(DEFAULT_NETWORK_QUOTA);
        Ok(read_network_root(&mut self.buf, &mut accounter)?)
    }
}

/// Writes Minecraft protocol primitives sequentially into a `BytesMut` buffer.
#[derive(Debug, Default)]
pub struct PacketWriter {
    buf: BytesMut,
}

impl PacketWriter {
    pub fn new() -> Self {
        Self {
            buf: BytesMut::with_capacity(64),
        }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: BytesMut::with_capacity(cap),
        }
    }

    pub fn into_bytes(self) -> BytesMut {
        self.buf
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    pub fn write_u8(&mut self, v: u8) {
        self.buf.put_u8(v);
    }

    pub fn write_bool(&mut self, v: bool) {
        self.buf.put_u8(u8::from(v));
    }

    pub fn write_u16(&mut self, v: u16) {
        self.buf.put_u16(v);
    }

    pub fn write_i16(&mut self, v: i16) {
        self.buf.put_i16(v);
    }

    pub fn write_i32(&mut self, v: i32) {
        self.buf.put_i32(v);
    }

    pub fn write_i64(&mut self, v: i64) {
        self.buf.put_i64(v);
    }

    pub fn write_f32(&mut self, v: f32) {
        self.buf.put_f32(v);
    }

    pub fn write_f64(&mut self, v: f64) {
        self.buf.put_f64(v);
    }

    pub fn write_varint(&mut self, value: i32) {
        let mut v = value as u32;
        loop {
            if (v & !0x7F) == 0 {
                self.buf.put_u8(v as u8);
                return;
            }
            self.buf.put_u8(((v & 0x7F) as u8) | 0x80);
            v >>= 7;
        }
    }

    pub fn write_varlong(&mut self, value: i64) {
        let mut v = value as u64;
        loop {
            if (v & !0x7F) == 0 {
                self.buf.put_u8(v as u8);
                return;
            }
            self.buf.put_u8(((v & 0x7F) as u8) | 0x80);
            v >>= 7;
        }
    }

    pub fn write_raw_bytes(&mut self, data: &[u8]) {
        self.buf.put_slice(data);
    }

    pub fn write_byte_array(&mut self, data: &[u8]) {
        self.write_varint(data.len() as i32);
        self.buf.put_slice(data);
    }

    pub fn write_string(&mut self, s: &str) {
        self.write_varint(s.len() as i32);
        self.buf.put_slice(s.as_bytes());
    }

    pub fn write_identifier(&mut self, id: &Identifier) {
        self.write_string(&id.to_string());
    }

    pub fn write_uuid(&mut self, uuid: Uuid) {
        self.buf.put_slice(uuid.as_bytes());
    }

    pub fn write_block_pos(&mut self, pos: BlockPos) {
        self.write_i64(pos.as_long());
    }

    pub fn write_vec3(&mut self, v: Vec3) {
        self.write_f64(v.x);
        self.write_f64(v.y);
        self.write_f64(v.z);
    }

    /// Encodes a `BitSet` using MC 26.3's `ByteBufCodecs.BIT_SET` (`BitSet.toByteArray()`).
    pub fn write_bitset(&mut self, bits: &BitSet) {
        let mut bytes = Vec::with_capacity(bits.as_raw_slice().len() * 8);
        for &w in bits.as_raw_slice() {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        while bytes.last() == Some(&0) {
            bytes.pop();
        }
        self.write_byte_array(&bytes);
    }

    pub fn write_network_nbt(&mut self, tag: Option<&NbtTag>) -> Result<()> {
        let mut tmp = Vec::new();
        write_network_root(&mut tmp, tag)?;
        self.buf.put_slice(&tmp);
        Ok(())
    }
}

/// Returns the encoded VarInt byte length for `value`.
pub const fn varint_len(value: i32) -> usize {
    let mut v = value as u32;
    let mut len = 1;
    while (v & !0x7F) != 0 {
        v >>= 7;
        len += 1;
    }
    len
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_and_varlong_roundtrip() {
        for v in [0, 1, 127, 128, 255, 25565, i32::MAX, -1, i32::MIN] {
            let mut w = PacketWriter::new();
            w.write_varint(v);
            assert_eq!(w.as_slice().len(), varint_len(v));
            let mut r = PacketReader::new(w.as_slice());
            assert_eq!(r.read_varint().unwrap(), v);
            assert_eq!(r.remaining(), 0);
        }

        for v in [0i64, 1, -1, 123_456_789_012, i64::MAX, i64::MIN] {
            let mut w = PacketWriter::new();
            w.write_varlong(v);
            let mut r = PacketReader::new(w.as_slice());
            assert_eq!(r.read_varlong().unwrap(), v);
        }
    }
}
