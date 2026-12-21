//! Protocol error types.

use std::io;

use thiserror::Error;

use crate::core::IdentifierError;
use crate::nbt::NbtError;

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("unexpected EOF while decoding packet")]
    UnexpectedEof,
    #[error("VarInt exceeded maximum length (5 bytes)")]
    VarIntTooBig,
    #[error("VarLong exceeded maximum length (10 bytes)")]
    VarLongTooBig,
    #[error("packet frame too large ({size} bytes, max {max})")]
    FrameTooLarge { size: usize, max: usize },
    #[error("negative length prefix: {0}")]
    NegativeLength(i32),
    #[error("string exceeded maximum length ({len} > {max})")]
    StringTooLong { len: usize, max: usize },
    #[error("invalid UTF-8 string in packet")]
    InvalidUtf8(#[from] std::string::FromUtf8Error),
    #[error("invalid identifier in packet: {0}")]
    InvalidIdentifier(#[from] IdentifierError),
    #[error("NBT codec error: {0}")]
    Nbt(#[from] NbtError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid intent id: {0}")]
    InvalidIntent(i32),
    #[error("unexpected packet id 0x{id:02x} in state {state}")]
    UnexpectedPacketId { state: &'static str, id: i32 },
    #[error("zlib decompression size mismatch (expected {expected}, got {actual})")]
    DecompressSizeMismatch { expected: usize, actual: usize },
    #[error("RSA cryptographic error: {0}")]
    Crypto(String),
    #[error("encryption verify token mismatch")]
    InvalidVerifyToken,
    #[error("invalid AES shared secret length: expected 16 bytes, got {0}")]
    InvalidSharedSecretLength(usize),
    #[error("Mojang session authentication failed: {0}")]
    AuthFailed(String),
    #[error("invalid protocol data: {0}")]
    InvalidData(String),
    #[error("connection closed cleanly")]
    ConnectionClosed,
}

pub type Result<T> = std::result::Result<T, ProtocolError>;
