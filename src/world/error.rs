//! World and Anvil storage error types.

use std::io;

use thiserror::Error;

use crate::nbt::NbtError;
use crate::protocol::ProtocolError;

#[derive(Debug, Error)]
pub enum WorldError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("NBT error: {0}")]
    Nbt(#[from] NbtError),
    #[error("protocol/bit-storage error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("unsupported region compression scheme: {0}")]
    UnsupportedCompression(u8),
    #[error("LZ4 block error: {0}")]
    Lz4(String),
    #[error("corrupted region chunk header at ({x}, {z}): {reason}")]
    CorruptedRegion { x: u8, z: u8, reason: String },
    #[error("chunk payload too large for Anvil region file ({sectors} sectors, max 255)")]
    ChunkTooLarge { sectors: usize },
    #[error("invalid Anvil chunk NBT: {0}")]
    InvalidAnvilNbt(String),
}

pub type Result<T> = std::result::Result<T, WorldError>;
