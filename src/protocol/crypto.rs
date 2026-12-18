//! Cryptographic helpers for Minecraft online-mode encryption (AES-128-CFB8 & server hash)
//! and offline-mode player UUID generation.

use aes::Aes128;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use sha1::{Digest, Sha1};
use uuid::Uuid;

type Aes128Cfb8Enc = cfb8::Encryptor<Aes128>;
type Aes128Cfb8Dec = cfb8::Decryptor<Aes128>;

/// Stateful AES-128-CFB8 stream cipher pair (key == initial IV per Minecraft protocol).
pub struct Aes128Cfb8Cipher {
    enc: Aes128Cfb8Enc,
    dec: Aes128Cfb8Dec,
}

impl Aes128Cfb8Cipher {
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self {
            enc: Aes128Cfb8Enc::new(shared_secret.into(), shared_secret.into()),
            dec: Aes128Cfb8Dec::new(shared_secret.into(), shared_secret.into()),
        }
    }

    pub fn encrypt_in_place(&mut self, data: &mut [u8]) {
        for byte in data.chunks_mut(1) {
            self.enc.encrypt_block_mut(byte.into());
        }
    }

    pub fn decrypt_in_place(&mut self, data: &mut [u8]) {
        for byte in data.chunks_mut(1) {
            self.dec.decrypt_block_mut(byte.into());
        }
    }
}

/// Computes Minecraft's signed two's-complement SHA-1 hex digest used for Mojang session auth.
pub fn minecraft_server_hash(
    server_id: &str,
    shared_secret: &[u8],
    public_key_der: &[u8],
) -> String {
    let mut hasher = Sha1::new();
    hasher.update(server_id.as_bytes());
    hasher.update(shared_secret);
    hasher.update(public_key_der);
    let mut digest: [u8; 20] = hasher.finalize().into();

    let negative = (digest[0] & 0x80) != 0;
    if negative {
        let mut carry = true;
        for byte in digest.iter_mut().rev() {
            *byte = !*byte;
            if carry {
                let (next, overflow) = byte.overflowing_add(1);
                *byte = next;
                carry = overflow;
            }
        }
    }

    let mut hex = String::with_capacity(41);
    if negative {
        hex.push('-');
    }
    let mut leading_zero = true;
    for byte in digest {
        let hi = byte >> 4;
        let lo = byte & 0x0F;
        for nibble in [hi, lo] {
            if leading_zero && nibble == 0 {
                continue;
            }
            leading_zero = false;
            hex.push(char::from_digit(nibble as u32, 16).unwrap());
        }
    }
    if leading_zero {
        hex.push('0');
    }
    hex
}

/// Generates a deterministic offline-mode UUID v3 for a player name.
pub fn offline_player_uuid(name: &str) -> Uuid {
    Uuid::new_v3(
        &Uuid::NAMESPACE_DNS,
        format!("OfflinePlayer:{name}").as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_cfb8_stream_state_roundtrip() {
        let secret = [0x42u8; 16];
        let mut server = Aes128Cfb8Cipher::new(&secret);
        let mut client = Aes128Cfb8Cipher::new(&secret);

        // Encrypt & decrypt across multiple separate chunks to verify stateful CFB8 feedback.
        let mut p1 = b"first packet".to_vec();
        let mut p2 = b"second packet in same stream".to_vec();
        let o1 = p1.clone();
        let o2 = p2.clone();

        client.encrypt_in_place(&mut p1);
        client.encrypt_in_place(&mut p2);
        assert_ne!(p1, o1);
        assert_ne!(p2, o2);

        server.decrypt_in_place(&mut p1);
        server.decrypt_in_place(&mut p2);
        assert_eq!(p1, o1);
        assert_eq!(p2, o2);
    }

    #[test]
    fn known_minecraft_sha1_test_vectors() {
        assert_eq!(
            minecraft_server_hash("Notch", &[], &[]),
            "4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48"
        );
        assert_eq!(
            minecraft_server_hash("jeb_", &[], &[]),
            "-7c9d5b0044c130109a5d7b5fb5c317c02b4e28c1"
        );
        assert_eq!(
            minecraft_server_hash("simon", &[], &[]),
            "88e16a1019277b15d58faf0541e11910eb756f6"
        );
    }
}
