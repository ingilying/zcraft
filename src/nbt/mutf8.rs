//! Java Modified UTF-8 (CESU-8 with `0xC0 0x80` for NUL) encoder/decoder
//! matching `java.io.DataInput.readUTF` / `java.io.DataOutput.writeUTF`.

use super::error::{NbtError, Result};

/// Encodes a Rust UTF-8 string into Java Modified UTF-8 bytes.
pub fn encode_mutf8(s: &str) -> Result<Vec<u8>> {
    // Fast path: pure non-NUL ASCII / 1-3 byte UTF-8 (no U+0000 and no 4-byte sequences).
    if !s.as_bytes().contains(&0) && !s.chars().any(|c| (c as u32) > 0xFFFF) {
        if s.len() > u16::MAX as usize {
            return Err(NbtError::StringTooLong(s.len()));
        }
        return Ok(s.as_bytes().to_vec());
    }

    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        let cp = ch as u32;
        if cp == 0 {
            out.push(0xC0);
            out.push(0x80);
        } else if cp <= 0x7F {
            out.push(cp as u8);
        } else if cp <= 0x7FF {
            out.push(0xC0 | ((cp >> 6) as u8));
            out.push(0x80 | ((cp & 0x3F) as u8));
        } else if cp <= 0xFFFF {
            out.push(0xE0 | ((cp >> 12) as u8));
            out.push(0x80 | (((cp >> 6) & 0x3F) as u8));
            out.push(0x80 | ((cp & 0x3F) as u8));
        } else {
            // Encode as UTF-16 surrogate pair, then 3-byte MUTF-8 for each surrogate.
            let adj = cp - 0x1_0000;
            let high = 0xD800 + (adj >> 10);
            let low = 0xDC00 + (adj & 0x3FF);
            for unit in [high, low] {
                out.push(0xE0 | ((unit >> 12) as u8));
                out.push(0x80 | (((unit >> 6) & 0x3F) as u8));
                out.push(0x80 | ((unit & 0x3F) as u8));
            }
        }
    }

    if out.len() > u16::MAX as usize {
        return Err(NbtError::StringTooLong(out.len()));
    }
    Ok(out)
}

/// Decodes Java Modified UTF-8 bytes into a Rust `String`.
pub fn decode_mutf8(bytes: &[u8]) -> Result<String> {
    // Fast path: valid standard UTF-8 with no overlong NUL or surrogates.
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Ok(s.to_owned());
    }

    let mut utf16 = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        if b0 & 0x80 == 0 {
            utf16.push(b0 as u16);
            i += 1;
        } else if b0 & 0xE0 == 0xC0 {
            if i + 1 >= bytes.len() {
                return Err(NbtError::InvalidMutf8);
            }
            let b1 = bytes[i + 1];
            if b1 & 0xC0 != 0x80 {
                return Err(NbtError::InvalidMutf8);
            }
            let unit = (((b0 & 0x1F) as u16) << 6) | ((b1 & 0x3F) as u16);
            utf16.push(unit);
            i += 2;
        } else if b0 & 0xF0 == 0xE0 {
            if i + 2 >= bytes.len() {
                return Err(NbtError::InvalidMutf8);
            }
            let b1 = bytes[i + 1];
            let b2 = bytes[i + 2];
            if (b1 & 0xC0 != 0x80) || (b2 & 0xC0 != 0x80) {
                return Err(NbtError::InvalidMutf8);
            }
            let unit = (((b0 & 0x0F) as u16) << 12)
                | (((b1 & 0x3F) as u16) << 6)
                | ((b2 & 0x3F) as u16);
            utf16.push(unit);
            i += 3;
        } else {
            return Err(NbtError::InvalidMutf8);
        }
    }

    String::from_utf16(&utf16).map_err(|_| NbtError::InvalidMutf8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_ascii_unicode_nul_and_emoji() {
        for sample in [
            "",
            "minecraft:stone",
            "你好，世界",
            "null\0inside",
            "pickaxe ⛏️ and dragon 🐉",
        ] {
            let encoded = encode_mutf8(sample).unwrap();
            let decoded = decode_mutf8(&encoded).unwrap();
            assert_eq!(decoded, sample);
        }
    }
}
