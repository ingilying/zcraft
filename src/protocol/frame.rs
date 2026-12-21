//! Async packet framing with length prefixing, optional zlib compression, and optional AES-128-CFB8 encryption.
//!
//! Supports splitting into independent `PacketReaderHalf` / `PacketWriterHalf` for full-duplex
//! Play-phase I/O with reusable zlib codecs and batched wire-buffer flushing.

use bytes::{BufMut, BytesMut};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::codec::{PacketReader, varint_len};
use super::crypto::{Aes128Cfb8Cipher, Aes128Cfb8Decryptor, Aes128Cfb8Encryptor};
use super::error::{ProtocolError, Result};

/// Maximum incoming/outgoing packet payload size (2 MiB, matching vanilla/Paper).
pub const MAX_PACKET_SIZE: usize = 2 * 1024 * 1024;

/// Maximum decompressed packet payload size (8 MiB, matching `CompressionDecoder.MAXIMUM_UNCOMPRESSED_LENGTH`).
pub const MAX_UNCOMPRESSED_SIZE: usize = 8 * 1024 * 1024;

/// Maximum reusable buffer capacity retained between packets to avoid unbounded RSS growth.
const MAX_RETAINED_BUF_CAP: usize = 256 * 1024;

#[inline]
fn write_varint_mut(buf: &mut BytesMut, value: i32) {
    let mut v = value as u32;
    loop {
        if (v & !0x7F) == 0 {
            buf.put_u8(v as u8);
            return;
        }
        buf.put_u8(((v & 0x7F) as u8) | 0x80);
        v >>= 7;
    }
}

/// Independent read half of a Minecraft TCP connection framer.
///
/// Reuses its frame buffer, decompression buffer, and `flate2::Decompress` state across packets.
pub struct PacketReaderHalf {
    compression_threshold: Option<usize>,
    decryptor: Option<Aes128Cfb8Decryptor>,
    frame_buf: Vec<u8>,
    decompress_buf: Vec<u8>,
    decompressor: Decompress,
}

impl Default for PacketReaderHalf {
    fn default() -> Self {
        Self::new()
    }
}

impl PacketReaderHalf {
    pub fn new() -> Self {
        Self {
            compression_threshold: None,
            decryptor: None,
            frame_buf: Vec::with_capacity(4096),
            decompress_buf: Vec::with_capacity(4096),
            decompressor: Decompress::new(true),
        }
    }

    pub fn set_compression(&mut self, threshold: Option<usize>) {
        self.compression_threshold = threshold;
    }

    pub fn set_decryptor(&mut self, decryptor: Aes128Cfb8Decryptor) {
        self.decryptor = Some(decryptor);
    }

    /// Reads one complete packet frame and returns `(packet_id, body_bytes)`.
    pub async fn read_packet<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
    ) -> Result<(i32, Vec<u8>)> {
        let frame_len = self.read_varint_async(reader).await?;
        if frame_len < 0 {
            return Err(ProtocolError::NegativeLength(frame_len));
        }
        let frame_len = frame_len as usize;
        if frame_len == 0 || frame_len > MAX_PACKET_SIZE {
            return Err(ProtocolError::FrameTooLarge {
                size: frame_len,
                max: MAX_PACKET_SIZE,
            });
        }

        if self.frame_buf.capacity() > MAX_RETAINED_BUF_CAP && frame_len <= MAX_RETAINED_BUF_CAP {
            self.frame_buf = Vec::with_capacity(frame_len.max(4096));
        }
        self.frame_buf.resize(frame_len, 0);
        reader.read_exact(&mut self.frame_buf).await?;
        if let Some(decryptor) = &mut self.decryptor {
            decryptor.decrypt_in_place(&mut self.frame_buf);
        }

        let payload_slice: &[u8] = if self.compression_threshold.is_some() {
            let mut r = PacketReader::new(&self.frame_buf);
            let uncompressed_len = r.read_varint()?;
            if uncompressed_len < 0 {
                return Err(ProtocolError::NegativeLength(uncompressed_len));
            }
            let uncompressed_len = uncompressed_len as usize;
            let consumed = self.frame_buf.len() - r.remaining();
            if uncompressed_len == 0 {
                &self.frame_buf[consumed..]
            } else {
                if uncompressed_len > MAX_UNCOMPRESSED_SIZE {
                    return Err(ProtocolError::FrameTooLarge {
                        size: uncompressed_len,
                        max: MAX_UNCOMPRESSED_SIZE,
                    });
                }
                self.decompress_frame_slice(consumed, uncompressed_len)?;
                &self.decompress_buf
            }
        } else {
            &self.frame_buf
        };

        let mut r = PacketReader::new(payload_slice);
        let packet_id = r.read_varint()?;
        let body = r.read_bytes(r.remaining())?;
        Ok((packet_id, body))
    }

    fn decompress_frame_slice(&mut self, offset: usize, expected_len: usize) -> Result<()> {
        let input = &self.frame_buf[offset..];
        if self.decompress_buf.capacity() > MAX_RETAINED_BUF_CAP
            && expected_len <= MAX_RETAINED_BUF_CAP
        {
            self.decompress_buf = Vec::with_capacity(expected_len.max(4096));
        }
        self.decompress_buf.clear();
        self.decompress_buf.reserve(expected_len.saturating_add(64));
        self.decompressor.reset(true);

        let mut in_offset = 0usize;
        loop {
            let before_in = self.decompressor.total_in();
            let before_out = self.decompressor.total_out();
            if self.decompress_buf.capacity() - self.decompress_buf.len() < 1024 {
                let extra = (expected_len.saturating_sub(self.decompress_buf.len())).max(4096);
                self.decompress_buf.reserve(extra);
            }
            let status = self
                .decompressor
                .decompress_vec(
                    &input[in_offset..],
                    &mut self.decompress_buf,
                    FlushDecompress::Finish,
                )
                .map_err(|e| {
                    ProtocolError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e))
                })?;
            in_offset += (self.decompressor.total_in() - before_in) as usize;
            let produced = (self.decompressor.total_out() - before_out) as usize;

            if self.decompress_buf.len() > MAX_UNCOMPRESSED_SIZE {
                return Err(ProtocolError::FrameTooLarge {
                    size: self.decompress_buf.len(),
                    max: MAX_UNCOMPRESSED_SIZE,
                });
            }

            match status {
                Status::StreamEnd => break,
                Status::Ok | Status::BufError => {
                    if produced == 0 && in_offset >= input.len() {
                        // Only fail if buffer actually had room to write into
                        if self.decompress_buf.capacity() - self.decompress_buf.len() >= 1024 {
                            return Err(ProtocolError::Io(std::io::Error::new(
                                std::io::ErrorKind::UnexpectedEof,
                                "truncated zlib stream",
                            )));
                        }
                        self.decompress_buf.reserve(4096);
                    }
                }
            }
        }

        if self.decompress_buf.len() != expected_len {
            return Err(ProtocolError::DecompressSizeMismatch {
                expected: expected_len,
                actual: self.decompress_buf.len(),
            });
        }
        Ok(())
    }

    async fn read_varint_async<R: AsyncRead + Unpin>(&mut self, reader: &mut R) -> Result<i32> {
        let mut value: i32 = 0;
        let mut shift = 0;
        let mut first = true;
        loop {
            let mut buf = [0u8; 1];
            match reader.read_exact(&mut buf).await {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && first => {
                    return Err(ProtocolError::ConnectionClosed);
                }
                Err(e) => return Err(ProtocolError::Io(e)),
            }
            first = false;
            if let Some(decryptor) = &mut self.decryptor {
                decryptor.decrypt_in_place(&mut buf);
            }
            let byte = buf[0];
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
}

/// Independent write half of a Minecraft TCP connection framer.
///
/// Reuses staging, zlib compression, and batched wire buffers so multiple packets can be
/// encoded, compressed, encrypted, and flushed in a single `write_all` + `flush` syscall.
pub struct PacketWriterHalf {
    compression_threshold: Option<usize>,
    encryptor: Option<Aes128Cfb8Encryptor>,
    compressor: Compress,
    staging_buf: BytesMut,
    compressed_buf: Vec<u8>,
    wire_buf: BytesMut,
}

impl Default for PacketWriterHalf {
    fn default() -> Self {
        Self::new()
    }
}

impl PacketWriterHalf {
    pub fn new() -> Self {
        Self {
            compression_threshold: None,
            encryptor: None,
            compressor: Compress::new(Compression::fast(), true),
            staging_buf: BytesMut::with_capacity(4096),
            compressed_buf: Vec::with_capacity(4096),
            wire_buf: BytesMut::with_capacity(8192),
        }
    }

    pub fn set_compression(&mut self, threshold: Option<usize>) {
        self.compression_threshold = threshold;
    }

    pub fn set_encryptor(&mut self, encryptor: Aes128Cfb8Encryptor) {
        self.encryptor = Some(encryptor);
    }

    /// Number of encoded wire bytes currently queued for flushing.
    pub fn wire_len(&self) -> usize {
        self.wire_buf.len()
    }

    /// Encodes one packet frame `(packet_id, body)` directly into the internal wire buffer
    /// (compressing and encrypting in place as configured) without issuing any syscall.
    pub fn encode_into_wire(&mut self, packet_id: i32, body: &[u8]) -> Result<()> {
        let id_len = varint_len(packet_id);
        let payload_len = id_len + body.len();
        let start_offset = self.wire_buf.len();

        if let Some(threshold) = self.compression_threshold {
            if payload_len >= threshold {
                self.staging_buf.clear();
                self.staging_buf.reserve(payload_len);
                write_varint_mut(&mut self.staging_buf, packet_id);
                self.staging_buf.extend_from_slice(body);

                self.compress_staging()?;
                let data_len_varint = varint_len(payload_len as i32);
                let frame_len = data_len_varint + self.compressed_buf.len();
                self.wire_buf
                    .reserve(varint_len(frame_len as i32) + frame_len);
                write_varint_mut(&mut self.wire_buf, frame_len as i32);
                write_varint_mut(&mut self.wire_buf, payload_len as i32);
                self.wire_buf.extend_from_slice(&self.compressed_buf);
            } else {
                // Uncompressed inside compressed framing: [frame_len][0][packet_id][body]
                let frame_len = 1 + payload_len;
                self.wire_buf
                    .reserve(varint_len(frame_len as i32) + frame_len);
                write_varint_mut(&mut self.wire_buf, frame_len as i32);
                self.wire_buf.put_u8(0);
                write_varint_mut(&mut self.wire_buf, packet_id);
                self.wire_buf.extend_from_slice(body);
            }
        } else {
            self.wire_buf
                .reserve(varint_len(payload_len as i32) + payload_len);
            write_varint_mut(&mut self.wire_buf, payload_len as i32);
            write_varint_mut(&mut self.wire_buf, packet_id);
            self.wire_buf.extend_from_slice(body);
        }

        if let Some(encryptor) = &mut self.encryptor {
            encryptor.encrypt_in_place(&mut self.wire_buf[start_offset..]);
        }
        Ok(())
    }

    fn compress_staging(&mut self) -> Result<()> {
        self.compressed_buf.clear();
        self.compressor.reset();
        let input = &self.staging_buf[..];
        let mut in_offset = 0usize;
        loop {
            let before_in = self.compressor.total_in();
            if self.compressed_buf.capacity() - self.compressed_buf.len() < 1024 {
                self.compressed_buf.reserve(input.len().clamp(4096, 32768));
            }
            let status = self
                .compressor
                .compress_vec(
                    &input[in_offset..],
                    &mut self.compressed_buf,
                    FlushCompress::Finish,
                )
                .map_err(|e| ProtocolError::Io(std::io::Error::other(e)))?;
            in_offset += (self.compressor.total_in() - before_in) as usize;
            match status {
                Status::StreamEnd => break,
                Status::Ok | Status::BufError => {
                    self.compressed_buf.reserve(4096);
                }
            }
        }
        Ok(())
    }

    /// Writes all queued frames in a single batched `write_all` + `flush` and clears the buffer.
    pub async fn flush_wire<W: AsyncWrite + Unpin>(&mut self, writer: &mut W) -> Result<()> {
        if self.wire_buf.is_empty() {
            return Ok(());
        }
        writer.write_all(&self.wire_buf).await?;
        writer.flush().await?;
        self.wire_buf.clear();
        if self.wire_buf.capacity() > MAX_RETAINED_BUF_CAP {
            self.wire_buf = BytesMut::with_capacity(8192);
        }
        if self.staging_buf.capacity() > MAX_RETAINED_BUF_CAP {
            self.staging_buf = BytesMut::with_capacity(4096);
        }
        if self.compressed_buf.capacity() > MAX_RETAINED_BUF_CAP {
            self.compressed_buf = Vec::with_capacity(4096);
        }
        Ok(())
    }

    /// Convenience helper: encodes a single packet and flushes immediately.
    pub async fn write_packet<W: AsyncWrite + Unpin>(
        &mut self,
        writer: &mut W,
        packet_id: i32,
        body: &[u8],
    ) -> Result<()> {
        self.encode_into_wire(packet_id, body)?;
        self.flush_wire(writer).await
    }
}

/// Stateful Minecraft TCP connection framer supporting both sequential handshake/login I/O
/// and zero-overhead splitting into `(PacketReaderHalf, PacketWriterHalf)` for Play phase.
pub struct PacketFramer {
    reader: PacketReaderHalf,
    writer: PacketWriterHalf,
}

impl Default for PacketFramer {
    fn default() -> Self {
        Self::new()
    }
}

impl PacketFramer {
    pub fn new() -> Self {
        Self {
            reader: PacketReaderHalf::new(),
            writer: PacketWriterHalf::new(),
        }
    }

    pub fn set_compression(&mut self, threshold: Option<usize>) {
        self.reader.set_compression(threshold);
        self.writer.set_compression(threshold);
    }

    pub fn enable_encryption(&mut self, shared_secret: &[u8; 16]) {
        let (dec, enc) = Aes128Cfb8Cipher::new(shared_secret).into_split();
        self.reader.set_decryptor(dec);
        self.writer.set_encryptor(enc);
    }

    /// Splits this framer into independent read and write halves, preserving compression
    /// configuration and AES-128-CFB8 stream cipher state.
    pub fn into_split(self) -> (PacketReaderHalf, PacketWriterHalf) {
        (self.reader, self.writer)
    }

    /// Reads one complete packet frame and returns `(packet_id, body_bytes)`.
    pub async fn read_packet<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
    ) -> Result<(i32, Vec<u8>)> {
        self.reader.read_packet(reader).await
    }

    /// Encodes a packet into the internal wire buffer without flushing yet.
    pub fn encode_into_wire(&mut self, packet_id: i32, body: &[u8]) -> Result<()> {
        self.writer.encode_into_wire(packet_id, body)
    }

    /// Flushes all queued wire bytes to `writer`.
    pub async fn flush_wire<W: AsyncWrite + Unpin>(&mut self, writer: &mut W) -> Result<()> {
        self.writer.flush_wire(writer).await
    }

    /// Encodes and writes one complete packet frame `(packet_id, body)`.
    pub async fn write_packet<W: AsyncWrite + Unpin>(
        &mut self,
        writer: &mut W,
        packet_id: i32,
        body: &[u8],
    ) -> Result<()> {
        self.writer.write_packet(writer, packet_id, body).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn framer_roundtrip_plain_compressed_and_encrypted() {
        let (mut client_io, mut server_io) = tokio::io::duplex(64 * 1024);
        let mut client = PacketFramer::new();
        let mut server = PacketFramer::new();

        // 1. Plain
        client
            .write_packet(&mut client_io, 0x05, b"hello")
            .await
            .unwrap();
        let (id, body) = server.read_packet(&mut server_io).await.unwrap();
        assert_eq!((id, body.as_slice()), (0x05, b"hello".as_slice()));

        // 2. Compressed (above & below threshold)
        client.set_compression(Some(16));
        server.set_compression(Some(16));

        client
            .write_packet(&mut client_io, 0x01, b"small")
            .await
            .unwrap();
        let (id, body) = server.read_packet(&mut server_io).await.unwrap();
        assert_eq!((id, body.as_slice()), (0x01, b"small".as_slice()));

        let big = vec![b'A'; 1024];
        client
            .write_packet(&mut client_io, 0x2E, &big)
            .await
            .unwrap();
        let (id, body) = server.read_packet(&mut server_io).await.unwrap();
        assert_eq!((id, body), (0x2E, big));

        // 3. Encrypted + Compressed
        let secret = [0x99u8; 16];
        client.enable_encryption(&secret);
        server.enable_encryption(&secret);

        let big2 = vec![b'Z'; 512];
        client
            .write_packet(&mut client_io, 0x10, &big2)
            .await
            .unwrap();
        let (id, body) = server.read_packet(&mut server_io).await.unwrap();
        assert_eq!((id, body), (0x10, big2));
    }

    #[tokio::test]
    async fn split_framer_concurrent_batched_compressed_encrypted_roundtrip() {
        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let mut client = PacketFramer::new();
        let mut server = PacketFramer::new();
        client.set_compression(Some(32));
        server.set_compression(Some(32));
        let secret = [0x5Au8; 16];
        client.enable_encryption(&secret);
        server.enable_encryption(&secret);

        let (mut c_read, mut c_write) = tokio::io::split(client_io);
        let (mut s_read, mut s_write) = tokio::io::split(server_io);
        let (mut c_r, mut c_w) = client.into_split();
        let (mut s_r, mut s_w) = server.into_split();

        // Send 64 batched packets (mixing below and above compression threshold) in both directions.
        let client_send = tokio::spawn(async move {
            for i in 0..64i32 {
                let payload = if i % 2 == 0 {
                    vec![i as u8; 8]
                } else {
                    vec![(i as u8).wrapping_add(1); 256]
                };
                c_w.encode_into_wire(i, &payload).unwrap();
            }
            c_w.flush_wire(&mut c_write).await.unwrap();
        });

        let server_send = tokio::spawn(async move {
            for i in 0..64i32 {
                let payload = vec![(0xF0u8).wrapping_sub(i as u8); (i as usize + 1) * 16];
                s_w.encode_into_wire(100 + i, &payload).unwrap();
            }
            s_w.flush_wire(&mut s_write).await.unwrap();
        });

        for i in 0..64i32 {
            let expected = if i % 2 == 0 {
                vec![i as u8; 8]
            } else {
                vec![(i as u8).wrapping_add(1); 256]
            };
            let (id, body) = s_r.read_packet(&mut s_read).await.unwrap();
            assert_eq!(id, i);
            assert_eq!(body, expected);
        }

        for i in 0..64i32 {
            let expected = vec![(0xF0u8).wrapping_sub(i as u8); (i as usize + 1) * 16];
            let (id, body) = c_r.read_packet(&mut c_read).await.unwrap();
            assert_eq!(id, 100 + i);
            assert_eq!(body, expected);
        }

        client_send.await.unwrap();
        server_send.await.unwrap();
    }
}
