//! Async packet framing with length prefixing, optional zlib compression, and optional AES-128-CFB8 encryption.

use std::io::{Read, Write};

use bytes::BytesMut;
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::codec::{PacketReader, PacketWriter};
use super::crypto::Aes128Cfb8Cipher;
use super::error::{ProtocolError, Result};

/// Maximum incoming/outgoing packet payload size (2 MiB, matching vanilla/Paper).
pub const MAX_PACKET_SIZE: usize = 2 * 1024 * 1024;

/// Maximum decompressed packet payload size (8 MiB, matching `CompressionDecoder.MAXIMUM_UNCOMPRESSED_LENGTH`).
pub const MAX_UNCOMPRESSED_SIZE: usize = 8 * 1024 * 1024;

/// Stateful Minecraft TCP connection framer.
pub struct PacketFramer {
    compression_threshold: Option<usize>,
    cipher: Option<Aes128Cfb8Cipher>,
}

impl Default for PacketFramer {
    fn default() -> Self {
        Self::new()
    }
}

impl PacketFramer {
    pub fn new() -> Self {
        Self {
            compression_threshold: None,
            cipher: None,
        }
    }

    pub fn set_compression(&mut self, threshold: Option<usize>) {
        self.compression_threshold = threshold;
    }

    pub fn enable_encryption(&mut self, shared_secret: &[u8; 16]) {
        self.cipher = Some(Aes128Cfb8Cipher::new(shared_secret));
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

        let mut frame = vec![0u8; frame_len];
        reader.read_exact(&mut frame).await?;
        if let Some(cipher) = &mut self.cipher {
            cipher.decrypt_in_place(&mut frame);
        }

        let raw_payload = if self.compression_threshold.is_some() {
            let mut r = PacketReader::new(&frame);
            let uncompressed_len = r.read_varint()?;
            if uncompressed_len < 0 {
                return Err(ProtocolError::NegativeLength(uncompressed_len));
            }
            let uncompressed_len = uncompressed_len as usize;
            let remaining = r.read_bytes(r.remaining())?;
            if uncompressed_len == 0 {
                remaining
            } else {
                if uncompressed_len > MAX_UNCOMPRESSED_SIZE {
                    return Err(ProtocolError::FrameTooLarge {
                        size: uncompressed_len,
                        max: MAX_UNCOMPRESSED_SIZE,
                    });
                }
                let mut decoder = ZlibDecoder::new(remaining.as_slice());
                let mut decompressed = Vec::with_capacity(uncompressed_len.min(65536));
                decoder.read_to_end(&mut decompressed)?;
                if decompressed.len() != uncompressed_len {
                    return Err(ProtocolError::DecompressSizeMismatch {
                        expected: uncompressed_len,
                        actual: decompressed.len(),
                    });
                }
                decompressed
            }
        } else {
            frame
        };

        let mut r = PacketReader::new(&raw_payload);
        let packet_id = r.read_varint()?;
        let body = r.read_bytes(r.remaining())?;
        Ok((packet_id, body))
    }

    /// Encodes and writes one complete packet frame `(packet_id, body)`.
    pub async fn write_packet<W: AsyncWrite + Unpin>(
        &mut self,
        writer: &mut W,
        packet_id: i32,
        body: &[u8],
    ) -> Result<()> {
        let mut inner = PacketWriter::with_capacity(body.len() + 5);
        inner.write_varint(packet_id);
        inner.write_raw_bytes(body);
        let payload = inner.into_bytes();

        let mut out = PacketWriter::with_capacity(payload.len() + 10);
        if let Some(threshold) = self.compression_threshold {
            if payload.len() >= threshold {
                let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(&payload)?;
                let compressed = encoder.finish()?;

                let mut comp_frame = PacketWriter::with_capacity(compressed.len() + 5);
                comp_frame.write_varint(payload.len() as i32);
                comp_frame.write_raw_bytes(&compressed);
                let comp_bytes = comp_frame.into_bytes();

                out.write_varint(comp_bytes.len() as i32);
                out.write_raw_bytes(&comp_bytes);
            } else {
                let mut uncomp_frame = PacketWriter::with_capacity(payload.len() + 1);
                uncomp_frame.write_varint(0);
                uncomp_frame.write_raw_bytes(&payload);
                let uncomp_bytes = uncomp_frame.into_bytes();

                out.write_varint(uncomp_bytes.len() as i32);
                out.write_raw_bytes(&uncomp_bytes);
            }
        } else {
            out.write_varint(payload.len() as i32);
            out.write_raw_bytes(&payload);
        }

        let mut wire: BytesMut = out.into_bytes();
        if let Some(cipher) = &mut self.cipher {
            cipher.encrypt_in_place(&mut wire);
        }
        writer.write_all(&wire).await?;
        writer.flush().await?;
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
            if let Some(cipher) = &mut self.cipher {
                cipher.decrypt_in_place(&mut buf);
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
}
