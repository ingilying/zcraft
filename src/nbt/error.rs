//! NBT error types.

use std::io;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum NbtError {
    #[error("I/O error while reading/writing NBT: {0}")]
    Io(#[from] io::Error),
    #[error("invalid NBT tag id: {0}")]
    InvalidTagId(u8),
    #[error("unexpected TAG_End where a value tag was expected")]
    UnexpectedEndTag,
    #[error("NBT nesting depth exceeded limit ({0})")]
    MaxDepthExceeded(usize),
    #[error("NBT byte quota exceeded (limit: {limit} bytes)")]
    QuotaExceeded { limit: usize },
    #[error("negative collection length in NBT: {0}")]
    NegativeLength(i32),
    #[error("NBT list contains mixed tag types: expected {expected:?}, got {actual:?}")]
    HeterogeneousList { expected: u8, actual: u8 },
    #[error("string too long for NBT Modified UTF-8 (max 65535 bytes, got {0})")]
    StringTooLong(usize),
    #[error("invalid Modified UTF-8 string in NBT")]
    InvalidMutf8,
    #[error("expected root TAG_Compound, got tag id {0}")]
    ExpectedCompoundRoot(u8),
}

pub type Result<T> = std::result::Result<T, NbtError>;
