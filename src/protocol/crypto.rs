//! Cryptographic helpers for Minecraft online-mode encryption (RSA-1024, AES-128-CFB8,
//! signed SHA-1 server hash) and offline-mode player UUID generation.

use aes::Aes128;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use rand::RngCore;
use rsa::pkcs8::EncodePublicKey;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey};
use sha1::{Digest, Sha1};
use uuid::Uuid;

use super::error::{ProtocolError, Result};

type Aes128Cfb8Enc = cfb8::Encryptor<Aes128>;
type Aes128Cfb8Dec = cfb8::Decryptor<Aes128>;

/// Server RSA-1024 keypair generated at startup (`net.minecraft.util.Crypt.generateKeyPair`).
pub struct ServerKeypair {
    private_key: RsaPrivateKey,
    public_key_der: Vec<u8>,
}

impl ServerKeypair {
    /// Generates a new 1024-bit RSA keypair and encodes its X.509 SubjectPublicKeyInfo DER bytes.
    pub fn generate() -> Result<Self> {
        let mut rng = rand::thread_rng();
        let private_key =
            RsaPrivateKey::new(&mut rng, 1024).map_err(|e| ProtocolError::Crypto(e.to_string()))?;
        let public_key = RsaPublicKey::from(&private_key);
        let public_key_der = public_key
            .to_public_key_der()
            .map_err(|e| ProtocolError::Crypto(e.to_string()))?
            .as_bytes()
            .to_vec();
        Ok(Self {
            private_key,
            public_key_der,
        })
    }

    /// X.509 DER-encoded public key bytes sent in `ClientboundHelloPacket`.
    pub fn public_key_der(&self) -> &[u8] {
        &self.public_key_der
    }

    /// Decrypts RSA PKCS#1 v1.5 ciphertext received in `ServerboundKeyPacket`.
    pub fn decrypt_pkcs1v15(&self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        self.private_key
            .decrypt(Pkcs1v15Encrypt, ciphertext)
            .map_err(|e| ProtocolError::Crypto(e.to_string()))
    }
}

/// Generates a random 4-byte challenge token (`ServerLoginPacketListenerImpl.challenge`).
pub fn generate_verify_token() -> [u8; 4] {
    let mut token = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut token);
    token
}

/// Independent AES-128-CFB8 stream encryptor half (used by `PacketWriterHalf`).
pub struct Aes128Cfb8Encryptor {
    enc: Aes128Cfb8Enc,
}

impl Aes128Cfb8Encryptor {
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self {
            enc: Aes128Cfb8Enc::new(shared_secret.into(), shared_secret.into()),
        }
    }

    pub fn encrypt_in_place(&mut self, data: &mut [u8]) {
        for byte in data.chunks_mut(1) {
            self.enc.encrypt_block_mut(byte.into());
        }
    }
}

/// Independent AES-128-CFB8 stream decryptor half (used by `PacketReaderHalf`).
pub struct Aes128Cfb8Decryptor {
    dec: Aes128Cfb8Dec,
}

impl Aes128Cfb8Decryptor {
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self {
            dec: Aes128Cfb8Dec::new(shared_secret.into(), shared_secret.into()),
        }
    }

    pub fn decrypt_in_place(&mut self, data: &mut [u8]) {
        for byte in data.chunks_mut(1) {
            self.dec.decrypt_block_mut(byte.into());
        }
    }
}

/// Stateful AES-128-CFB8 stream cipher pair (key == initial IV per Minecraft protocol).
pub struct Aes128Cfb8Cipher {
    enc: Aes128Cfb8Encryptor,
    dec: Aes128Cfb8Decryptor,
}

impl Aes128Cfb8Cipher {
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self {
            enc: Aes128Cfb8Encryptor::new(shared_secret),
            dec: Aes128Cfb8Decryptor::new(shared_secret),
        }
    }

    /// Splits this cipher into independent decryptor and encryptor halves, preserving stream state.
    pub fn into_split(self) -> (Aes128Cfb8Decryptor, Aes128Cfb8Encryptor) {
        (self.dec, self.enc)
    }

    pub fn encrypt_in_place(&mut self, data: &mut [u8]) {
        self.enc.encrypt_in_place(data);
    }

    pub fn decrypt_in_place(&mut self, data: &mut [u8]) {
        self.dec.decrypt_in_place(data);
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
    // Vanilla uses `UUID.nameUUIDFromBytes("OfflinePlayer:" + name)`: a plain MD5 of the UTF-8 bytes
    // (no namespace prefix) with RFC 4122 version-3/variant bits. It must match Java's implementation
    // so playerdata/advancements saved by Paper/vanilla are found for offline-mode players.
    let digest = md5::Md5::digest(format!("OfflinePlayer:{name}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest);
    bytes[6] = (bytes[6] & 0x0f) | 0x30;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use rsa::pkcs8::DecodePublicKey;

    use super::*;

    #[test]
    fn offline_player_uuid_matches_java_name_uuid_from_bytes() {
        // Java: UUID.nameUUIDFromBytes(("OfflinePlayer:" + name).getBytes(UTF_8)).
        assert_eq!(
            offline_player_uuid("VanillaBot").to_string(),
            "8c51424b-86c5-3346-96a2-9762ccc19832"
        );
    }

    #[test]
    fn rsa_keypair_encrypt_decrypt_roundtrip() {
        let kp = ServerKeypair::generate().unwrap();
        let pub_key = RsaPublicKey::from_public_key_der(kp.public_key_der()).unwrap();
        let secret = [0x11u8; 16];
        let mut rng = rand::thread_rng();
        let enc = pub_key.encrypt(&mut rng, Pkcs1v15Encrypt, &secret).unwrap();
        let dec = kp.decrypt_pkcs1v15(&enc).unwrap();
        assert_eq!(dec, secret);
    }

    #[test]
    fn aes_cfb8_stream_state_roundtrip() {
        let secret = [0x42u8; 16];
        let mut server = Aes128Cfb8Cipher::new(&secret);
        let mut client = Aes128Cfb8Cipher::new(&secret);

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
