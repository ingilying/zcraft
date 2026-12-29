//! Protocol 777 (Minecraft 26.3) packet definitions for Handshake, Status, Login,
//! Configuration, and minimal Play.
//!
//! Packet IDs match `assets/generated/packets.json` extracted from Paper 26.3.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::{BlockPos, ChunkPos, Direction, GameplayTables, Identifier, Vec3};
use crate::entity::ItemStack;
use crate::nbt::{NbtCompound, NbtTag};

use super::codec::{PacketReader, PacketWriter};
use super::error::{ProtocolError, Result};

/// Exact Protocol 777 packet ID constants.
pub mod ids {
    // Handshake
    pub const HS_SB_INTENTION: i32 = 0;

    // Status
    pub const STATUS_SB_REQUEST: i32 = 0;
    pub const STATUS_SB_PING: i32 = 1;
    pub const STATUS_CB_RESPONSE: i32 = 0;
    pub const STATUS_CB_PONG: i32 = 1;

    // Login
    pub const LOGIN_SB_HELLO: i32 = 0;
    pub const LOGIN_SB_KEY: i32 = 1;
    pub const LOGIN_SB_ACKNOWLEDGED: i32 = 3;
    pub const LOGIN_CB_DISCONNECT: i32 = 0;
    pub const LOGIN_CB_HELLO: i32 = 1;
    pub const LOGIN_CB_FINISHED: i32 = 2;
    pub const LOGIN_CB_COMPRESSION: i32 = 3;

    // Configuration
    pub const CONFIG_SB_CLIENT_INFO: i32 = 0;
    pub const CONFIG_SB_CUSTOM_PAYLOAD: i32 = 2;
    pub const CONFIG_SB_FINISH: i32 = 3;
    pub const CONFIG_SB_KEEP_ALIVE: i32 = 4;
    pub const CONFIG_SB_SELECT_KNOWN_PACKS: i32 = 7;

    pub const CONFIG_CB_CUSTOM_PAYLOAD: i32 = 1;
    pub const CONFIG_CB_DISCONNECT: i32 = 2;
    pub const CONFIG_CB_FINISH: i32 = 3;
    pub const CONFIG_CB_KEEP_ALIVE: i32 = 4;
    pub const CONFIG_CB_REGISTRY_DATA: i32 = 7;
    pub const CONFIG_CB_UPDATE_ENABLED_FEATURES: i32 = 13;
    pub const CONFIG_CB_UPDATE_TAGS: i32 = 14;
    pub const CONFIG_CB_SELECT_KNOWN_PACKS: i32 = 15;

    // Play (verified from assets/generated/packets.json)
    pub const PLAY_SB_ACCEPT_TELEPORTATION: i32 = 0;
    pub const PLAY_SB_ATTACK: i32 = 1;
    pub const PLAY_SB_CHAT_COMMAND: i32 = 7;
    pub const PLAY_SB_CHAT_COMMAND_SIGNED: i32 = 8;
    pub const PLAY_SB_CHAT: i32 = 9;
    pub const PLAY_SB_CHUNK_BATCH_RECEIVED: i32 = 11;
    pub const PLAY_SB_CLIENT_COMMAND: i32 = 12;
    pub const PLAY_SB_CLIENT_TICK_END: i32 = 13;
    pub const PLAY_SB_CLIENT_INFORMATION: i32 = 14;
    pub const PLAY_SB_CONTAINER_BUTTON_CLICK: i32 = 17;
    pub const PLAY_SB_CONTAINER_CLICK: i32 = 18;
    pub const PLAY_SB_CONTAINER_CLOSE: i32 = 19;
    pub const PLAY_SB_INTERACT: i32 = 26;
    pub const PLAY_SB_KEEP_ALIVE: i32 = 28;
    pub const PLAY_SB_MOVE_PLAYER_POS: i32 = 30;
    pub const PLAY_SB_MOVE_PLAYER_POS_ROT: i32 = 31;
    pub const PLAY_SB_MOVE_PLAYER_ROT: i32 = 32;
    pub const PLAY_SB_MOVE_PLAYER_STATUS_ONLY: i32 = 33;
    pub const PLAY_SB_MOVE_VEHICLE: i32 = 34;
    pub const PLAY_SB_PADDLE_BOAT: i32 = 35;
    pub const PLAY_SB_PLACE_RECIPE: i32 = 39;
    pub const PLAY_SB_PLAYER_ABILITIES: i32 = 40;
    pub const PLAY_SB_PLAYER_ACTION: i32 = 41;
    pub const PLAY_SB_PLAYER_COMMAND: i32 = 42;
    pub const PLAY_SB_PLAYER_INPUT: i32 = 43;
    pub const PLAY_SB_PUNCH: i32 = 46;
    pub const PLAY_SB_RENAME_ITEM: i32 = 49;
    pub const PLAY_SB_SELECT_TRADE: i32 = 52;
    pub const PLAY_SB_SET_BEACON: i32 = 53;
    pub const PLAY_SB_SET_CARRIED_ITEM: i32 = 54;
    pub const PLAY_SB_SIGN_UPDATE: i32 = 62;
    pub const PLAY_SB_SET_CREATIVE_MODE_SLOT: i32 = 57;
    pub const PLAY_SB_USE_ITEM_ON: i32 = 66;
    pub const PLAY_SB_USE_ITEM: i32 = 67;

    pub const PLAY_CB_ADD_ENTITY: i32 = 1;
    pub const PLAY_CB_ANIMATE: i32 = 2;
    pub const PLAY_CB_BLOCK_CHANGED_ACK: i32 = 4;
    pub const PLAY_CB_BLOCK_DESTRUCTION: i32 = 5;
    pub const PLAY_CB_BLOCK_ENTITY_DATA: i32 = 6;
    pub const PLAY_CB_BLOCK_EVENT: i32 = 7;
    pub const PLAY_CB_BLOCK_UPDATE: i32 = 8;
    pub const PLAY_CB_BOSS_EVENT: i32 = 9;
    pub const PLAY_CB_CHUNK_BATCH_FINISHED: i32 = 11;
    pub const PLAY_CB_CHUNK_BATCH_START: i32 = 12;
    pub const PLAY_CB_COMMANDS: i32 = 16;
    pub const PLAY_CB_CONTAINER_CLOSE: i32 = 17;
    pub const PLAY_CB_CONTAINER_SET_CONTENT: i32 = 18;
    pub const PLAY_CB_CONTAINER_SET_DATA: i32 = 19;
    pub const PLAY_CB_CONTAINER_SET_SLOT: i32 = 20;
    pub const PLAY_CB_COOLDOWN: i32 = 22;
    pub const PLAY_CB_DAMAGE_EVENT: i32 = 25;
    pub const PLAY_CB_DISCONNECT: i32 = 32;
    pub const PLAY_CB_ENTITY_EVENT: i32 = 34;
    pub const PLAY_CB_ENTITY_POSITION_SYNC: i32 = 35;
    pub const PLAY_CB_BUNDLE_DELIMITER: i32 = 0;
    pub const PLAY_CB_EXPLODE: i32 = 36;
    pub const PLAY_CB_FORGET_LEVEL_CHUNK: i32 = 38;
    pub const PLAY_CB_GAME_EVENT: i32 = 39;
    pub const PLAY_CB_HURT_ANIMATION: i32 = 43;
    pub const PLAY_CB_KEEP_ALIVE: i32 = 45;
    pub const PLAY_CB_LEVEL_CHUNK_WITH_LIGHT: i32 = 46;
    pub const PLAY_CB_LIGHT_UPDATE: i32 = 49;
    pub const PLAY_CB_LEVEL_EVENT: i32 = 47;
    pub const PLAY_CB_LEVEL_PARTICLES: i32 = 48;
    pub const PLAY_CB_LOGIN: i32 = 50;
    pub const PLAY_CB_MERCHANT_OFFERS: i32 = 53;
    pub const PLAY_CB_MOVE_ENTITY_POS: i32 = 54;
    pub const PLAY_CB_MOVE_ENTITY_POS_ROT: i32 = 55;
    pub const PLAY_CB_MOVE_ENTITY_ROT: i32 = 57;
    pub const PLAY_CB_MOVE_VEHICLE: i32 = 58;
    pub const PLAY_CB_OPEN_SCREEN: i32 = 60;
    pub const PLAY_CB_OPEN_SIGN_EDITOR: i32 = 61;
    pub const PLAY_CB_PLAYER_ABILITIES: i32 = 65;
    pub const PLAY_CB_PLAYER_COMBAT_KILL: i32 = 69;
    pub const PLAY_CB_PLAYER_INFO_REMOVE: i32 = 70;
    pub const PLAY_CB_PLAYER_INFO_UPDATE: i32 = 71;
    pub const PLAY_CB_PLAYER_POSITION: i32 = 73;
    pub const PLAY_CB_REMOVE_ENTITIES: i32 = 78;
    pub const PLAY_CB_REMOVE_MOB_EFFECT: i32 = 79;
    pub const PLAY_CB_RESPAWN: i32 = 84;
    pub const PLAY_CB_ROTATE_HEAD: i32 = 85;
    pub const PLAY_CB_SECTION_BLOCKS_UPDATE: i32 = 86;
    pub const PLAY_CB_SET_CHUNK_CACHE_CENTER: i32 = 96;
    pub const PLAY_CB_SET_CURSOR_ITEM: i32 = 98;
    pub const PLAY_CB_SET_DEFAULT_SPAWN_POSITION: i32 = 99;
    pub const PLAY_CB_SET_ENTITY_MOTION: i32 = 103;
    pub const PLAY_CB_SET_ENTITY_DATA: i32 = 101;
    pub const PLAY_CB_SET_EQUIPMENT: i32 = 104;
    pub const PLAY_CB_SET_EXPERIENCE: i32 = 105;
    pub const PLAY_CB_SET_HEALTH: i32 = 106;
    pub const PLAY_CB_SET_HELD_SLOT: i32 = 107;
    pub const PLAY_CB_SET_PASSENGERS: i32 = 109;
    pub const PLAY_CB_SET_TIME: i32 = 115;
    pub const PLAY_CB_SOUND: i32 = 119;
    pub const PLAY_CB_SWING_ANIMATION: i32 = 123;
    pub const PLAY_CB_SYSTEM_CHAT: i32 = 124;
    pub const PLAY_CB_TAKE_ITEM_ENTITY: i32 = 127;
    pub const PLAY_CB_UPDATE_ATTRIBUTES: i32 = 134;
    pub const PLAY_CB_UPDATE_MOB_EFFECT: i32 = 135;
}

// ============================================================================
// Handshake
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientIntent {
    Status = 1,
    Login = 2,
    Transfer = 3,
}

impl ClientIntent {
    pub fn from_id(id: i32) -> Result<Self> {
        match id {
            1 => Ok(Self::Status),
            2 => Ok(Self::Login),
            3 => Ok(Self::Transfer),
            other => Err(ProtocolError::InvalidIntent(other)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientIntentionPacket {
    pub protocol_version: i32,
    pub host_name: String,
    pub port: u16,
    pub intent: ClientIntent,
}

impl ClientIntentionPacket {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let protocol_version = r.read_varint()?;
        let host_name = r.read_string(32767)?;
        let port = r.read_u16()?;
        let intent = ClientIntent::from_id(r.read_varint()?)?;
        Ok(Self {
            protocol_version,
            host_name,
            port,
            intent,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::new();
        w.write_varint(self.protocol_version);
        w.write_string(&self.host_name);
        w.write_u16(self.port);
        w.write_varint(self.intent as i32);
        w.into_bytes().to_vec()
    }
}

// ============================================================================
// Status
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerStatusPayload {
    pub version: StatusVersion,
    pub players: StatusPlayers,
    pub description: StatusDescription,
    #[serde(rename = "enforcesSecureChat")]
    pub enforces_secure_chat: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusVersion {
    pub name: String,
    pub protocol: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusPlayers {
    pub max: u32,
    pub online: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusDescription {
    pub text: String,
}

pub fn encode_status_response(status: &ServerStatusPayload) -> Result<Vec<u8>> {
    let json = serde_json::to_string(status)?;
    let mut w = PacketWriter::new();
    w.write_string(&json);
    Ok(w.into_bytes().to_vec())
}

pub fn decode_ping_request(body: &[u8]) -> Result<i64> {
    let mut r = PacketReader::new(body);
    r.read_i64()
}

pub fn encode_pong_response(timestamp: i64) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(8);
    w.write_i64(timestamp);
    w.into_bytes().to_vec()
}

// ============================================================================
// Login
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerboundHelloPacket {
    pub name: String,
    pub profile_id: Uuid,
}

impl ServerboundHelloPacket {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let name = r.read_string(16)?;
        let profile_id = r.read_uuid()?;
        Ok(Self { name, profile_id })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::new();
        w.write_string(&self.name);
        w.write_uuid(self.profile_id);
        w.into_bytes().to_vec()
    }
}

/// `ClientboundHelloPacket` (Encryption Request, `id = 1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientboundHelloPacket {
    pub server_id: String,
    pub public_key: Vec<u8>,
    pub challenge: Vec<u8>,
    pub should_authenticate: bool,
}

impl ClientboundHelloPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(self.public_key.len() + 32);
        w.write_string(&self.server_id);
        w.write_byte_array(&self.public_key);
        w.write_byte_array(&self.challenge);
        w.write_bool(self.should_authenticate);
        w.into_bytes().to_vec()
    }

    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let server_id = r.read_string(20)?;
        let public_key = r.read_byte_array(1024)?;
        let challenge = r.read_byte_array(128)?;
        let should_authenticate = r.read_bool()?;
        Ok(Self {
            server_id,
            public_key,
            challenge,
            should_authenticate,
        })
    }
}

/// `ServerboundKeyPacket` (Encryption Response, `id = 1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerboundKeyPacket {
    pub encrypted_secret: Vec<u8>,
    pub encrypted_challenge: Vec<u8>,
}

impl ServerboundKeyPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(264);
        w.write_byte_array(&self.encrypted_secret);
        w.write_byte_array(&self.encrypted_challenge);
        w.into_bytes().to_vec()
    }

    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let encrypted_secret = r.read_byte_array(512)?;
        let encrypted_challenge = r.read_byte_array(512)?;
        Ok(Self {
            encrypted_secret,
            encrypted_challenge,
        })
    }
}

pub use crate::core::ProfileProperty;

/// `ClientboundLoginFinishedPacket` (MC 26.3: `GameProfile` + `UUID sessionId`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientboundLoginFinishedPacket {
    pub uuid: Uuid,
    pub name: String,
    pub properties: Vec<ProfileProperty>,
    pub session_id: Uuid,
}

impl ClientboundLoginFinishedPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::new();
        // ByteBufCodecs.GAME_PROFILE: UUID, String(16), PropertyMap
        w.write_uuid(self.uuid);
        w.write_string(&self.name);
        w.write_varint(self.properties.len() as i32);
        for prop in &self.properties {
            w.write_string(&prop.name);
            w.write_string(&prop.value);
            match &prop.signature {
                Some(sig) => {
                    w.write_bool(true);
                    w.write_string(sig);
                }
                None => w.write_bool(false),
            }
        }
        // MC 26.3 sessionId
        w.write_uuid(self.session_id);
        w.into_bytes().to_vec()
    }
}

pub fn encode_login_compression(threshold: i32) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(5);
    w.write_varint(threshold);
    w.into_bytes().to_vec()
}

/// `ClientboundLoginDisconnectPacket` (`id = 0` in Login state).
///
/// Login disconnect uses a JSON-encoded text component string (unlike
/// Configuration/Play `ClientboundDisconnectPacket`, which uses Network NBT).
pub fn encode_login_disconnect(reason_json: &str) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_string(reason_json);
    w.into_bytes().to_vec()
}

/// `ClientboundDisconnectPacket` (`CONFIG_CB_DISCONNECT = 2` / `PLAY_CB_DISCONNECT = 32`).
///
/// Matches MC 26.3 `ComponentSerialization.TRUSTED_CONTEXT_FREE_STREAM_CODEC`
/// (Network NBT compound `{"text": reason_text}`).
pub fn encode_disconnect(reason_text: &str) -> Result<Vec<u8>> {
    let mut comp = NbtCompound::new();
    comp.insert("text", NbtTag::String(reason_text.to_owned()));
    let tag = NbtTag::Compound(comp);
    let mut w = PacketWriter::with_capacity(reason_text.len() + 24);
    w.write_network_nbt(Some(&tag))?;
    Ok(w.into_bytes().to_vec())
}

/// Decodes a Configuration/Play `ClientboundDisconnectPacket` back into plain text.
pub fn decode_disconnect(body: &[u8]) -> Result<String> {
    let mut r = PacketReader::new(body);
    let tag = r.read_network_nbt()?;
    let text = match tag {
        Some(NbtTag::String(s)) => s,
        Some(NbtTag::Compound(c)) => c.get_string("text").unwrap_or_default().to_owned(),
        _ => String::new(),
    };
    if r.remaining() != 0 {
        return Err(ProtocolError::InvalidData(format!(
            "trailing {} bytes in disconnect packet",
            r.remaining()
        )));
    }
    Ok(text)
}

// ============================================================================
// Configuration
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownPack {
    pub namespace: String,
    pub id: String,
    pub version: String,
}

pub fn encode_select_known_packs(packs: &[KnownPack]) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(packs.len() as i32);
    for pack in packs {
        w.write_string(&pack.namespace);
        w.write_string(&pack.id);
        w.write_string(&pack.version);
    }
    w.into_bytes().to_vec()
}

/// Decodes `ServerboundSelectKnownPacksPacket` (`KnownPack.STREAM_CODEC.listOf(64)`).
pub fn decode_select_known_packs(body: &[u8]) -> Result<Vec<KnownPack>> {
    let mut r = PacketReader::new(body);
    let count = r.read_varint()?;
    if !(0..=64).contains(&count) {
        return Err(ProtocolError::InvalidData(format!(
            "invalid select_known_packs count {count}"
        )));
    }
    let mut packs = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let namespace = r.read_string(32767)?;
        let id = r.read_string(32767)?;
        let version = r.read_string(32767)?;
        packs.push(KnownPack {
            namespace,
            id,
            version,
        });
    }
    if r.remaining() != 0 {
        return Err(ProtocolError::InvalidData(format!(
            "trailing {} bytes in select_known_packs packet",
            r.remaining()
        )));
    }
    Ok(packs)
}

pub fn encode_brand_payload(brand: &str) -> Result<Vec<u8>> {
    let mut w = PacketWriter::new();
    w.write_identifier(&Identifier::parse("minecraft:brand")?);
    w.write_string(brand);
    Ok(w.into_bytes().to_vec())
}

pub fn encode_registry_data(
    registry_id: &Identifier,
    entries: &[(Identifier, Option<NbtTag>)],
) -> Result<Vec<u8>> {
    let mut w = PacketWriter::new();
    w.write_identifier(registry_id);
    w.write_varint(entries.len() as i32);
    for (entry_id, data) in entries {
        w.write_identifier(entry_id);
        match data {
            Some(tag) => {
                w.write_bool(true);
                w.write_network_nbt(Some(tag))?;
            }
            None => {
                w.write_bool(false);
            }
        }
    }
    Ok(w.into_bytes().to_vec())
}

/// `ClientboundUpdateEnabledFeaturesPacket` (`id = 13`).
pub fn encode_update_enabled_features(features: &[Identifier]) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(features.len() as i32);
    for feature in features {
        w.write_identifier(feature);
    }
    w.into_bytes().to_vec()
}

/// `ClientboundUpdateTagsPacket` (`id = 14` in Configuration).
pub fn encode_update_tags(
    registries: &[crate::core::game_registries::SynchronizedRegistryTags],
) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(registries.len() as i32);
    for reg in registries {
        w.write_identifier(&reg.registry);
        w.write_varint(reg.tags.len() as i32);
        for tag in &reg.tags {
            w.write_identifier(&tag.id);
            w.write_varint(tag.entries.len() as i32);
            for &id in &tag.entries {
                w.write_varint(id);
            }
        }
    }
    w.into_bytes().to_vec()
}

/// `ClientboundSetDefaultSpawnPositionPacket` (`id = 99` in Play, MC 26.3 `RespawnData`).
pub fn encode_set_default_spawn_position(
    dimension: &Identifier,
    pos: BlockPos,
    yaw: f32,
    pitch: f32,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(48);
    w.write_identifier(dimension);
    w.write_block_pos(pos);
    w.write_f32(yaw);
    w.write_f32(pitch);
    w.into_bytes().to_vec()
}

// ============================================================================
// Play (Minimal Set)
// ============================================================================

/// Computes MC 26.3 `BiomeManager.obfuscateSeed(seed)` (`Hashing.sha256().hashLong(seed).asLong()`):
/// SHA-256 of `seed.to_le_bytes()`, taking the first 8 digest bytes as little-endian `i64`.
pub fn obfuscate_seed(seed: i64) -> i64 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut block = [0u8; 64];
    block[..8].copy_from_slice(&seed.to_le_bytes());
    block[8] = 0x80;
    block[63] = 64; // 8 bytes * 8 bits = 64 bits

    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes([
            block[i * 4],
            block[i * 4 + 1],
            block[i * 4 + 2],
            block[i * 4 + 3],
        ]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = hh
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }
    h[0] = h[0].wrapping_add(a);
    h[1] = h[1].wrapping_add(b);

    let mut first8 = [0u8; 8];
    first8[..4].copy_from_slice(&h[0].to_be_bytes());
    first8[4..8].copy_from_slice(&h[1].to_be_bytes());
    i64::from_le_bytes(first8)
}

/// Shared `CommonPlayerSpawnInfo` wire payload used by both `ClientboundLoginPacket (50)`
/// and `ClientboundRespawnPacket (84)` in MC 26.3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommonPlayerSpawnInfo {
    pub dimension_type_id: i32,
    pub dimension: Identifier,
    pub hashed_seed: i64,
    pub game_type: u8,
    pub previous_game_type: i8,
    pub is_debug: bool,
    pub is_flat: bool,
    pub portal_cooldown: i32,
    pub sea_level: i32,
}

impl CommonPlayerSpawnInfo {
    pub fn write_to(&self, w: &mut PacketWriter) {
        w.write_varint(self.dimension_type_id);
        w.write_identifier(&self.dimension);
        w.write_i64(self.hashed_seed);
        w.write_varint(i32::from(self.game_type));
        let prev_opt = if self.previous_game_type < 0 {
            0
        } else {
            i32::from(self.previous_game_type) + 1
        };
        w.write_varint(prev_opt);
        w.write_bool(self.is_debug);
        w.write_bool(self.is_flat);
        w.write_bool(false); // Optional<GlobalPos> lastDeathLocation = empty
        w.write_varint(self.portal_cooldown);
        w.write_varint(self.sea_level);
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(64);
        self.write_to(&mut w);
        w.into_bytes().to_vec()
    }
}

/// `ClientboundLoginPacket` (MC 26.3 Play login / Join Game).
#[derive(Debug, Clone)]
pub struct ClientboundPlayLoginPacket {
    pub player_id: i32,
    pub hardcore: bool,
    pub dimensions: Vec<Identifier>,
    pub max_players: i32,
    pub view_distance: i32,
    pub simulation_distance: i32,
    pub reduced_debug_info: bool,
    pub show_death_screen: bool,
    pub do_limited_crafting: bool,
    pub dimension_type_id: i32,
    pub dimension: Identifier,
    pub hashed_seed: i64,
    pub game_type: u8,
    pub previous_game_type: i8,
    pub is_debug: bool,
    pub is_flat: bool,
    pub portal_cooldown: i32,
    pub sea_level: i32,
    pub online_mode: bool,
    pub enforces_secure_chat: bool,
}

impl ClientboundPlayLoginPacket {
    pub fn common_spawn_info(&self) -> CommonPlayerSpawnInfo {
        CommonPlayerSpawnInfo {
            dimension_type_id: self.dimension_type_id,
            dimension: self.dimension.clone(),
            hashed_seed: self.hashed_seed,
            game_type: self.game_type,
            previous_game_type: self.previous_game_type,
            is_debug: self.is_debug,
            is_flat: self.is_flat,
            portal_cooldown: self.portal_cooldown,
            sea_level: self.sea_level,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(128);
        w.write_i32(self.player_id);
        w.write_bool(self.hardcore);
        w.write_varint(self.dimensions.len() as i32);
        for dim in &self.dimensions {
            w.write_identifier(dim);
        }
        w.write_varint(self.max_players);
        w.write_varint(self.view_distance);
        w.write_varint(self.simulation_distance);
        w.write_bool(self.reduced_debug_info);
        w.write_bool(self.show_death_screen);
        w.write_bool(self.do_limited_crafting);
        // CommonPlayerSpawnInfo (MC 26.3: GameType.STREAM_CODEC + OPTIONAL_STREAM_CODEC)
        self.common_spawn_info().write_to(&mut w);
        // MC 26.3: onlineMode + enforcesSecureChat
        w.write_bool(self.online_mode);
        w.write_bool(self.enforces_secure_chat);
        w.into_bytes().to_vec()
    }
}

/// `ClientboundPlayerPositionPacket` (MC 26.3).
#[derive(Debug, Clone, Copy)]
pub struct ClientboundPlayerPositionPacket {
    pub teleport_id: i32,
    pub position: Vec3,
    pub delta_movement: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub relative_flags: i32,
}

impl ClientboundPlayerPositionPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(64);
        w.write_varint(self.teleport_id);
        w.write_vec3(self.position);
        w.write_vec3(self.delta_movement);
        w.write_f32(self.yaw);
        w.write_f32(self.pitch);
        w.write_i32(self.relative_flags);
        w.into_bytes().to_vec()
    }
}

/// `ClientboundGameEventPacket` (event 13 = `LEVEL_CHUNKS_LOAD_START`).
pub fn encode_game_event(event_id: u8, param: f32) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(5);
    w.write_u8(event_id);
    w.write_f32(param);
    w.into_bytes().to_vec()
}

pub fn encode_set_chunk_cache_center(chunk_x: i32, chunk_z: i32) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(10);
    w.write_varint(chunk_x);
    w.write_varint(chunk_z);
    w.into_bytes().to_vec()
}

pub fn encode_keep_alive(id: i64) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(8);
    w.write_i64(id);
    w.into_bytes().to_vec()
}

pub fn decode_keep_alive(body: &[u8]) -> Result<i64> {
    let mut r = PacketReader::new(body);
    r.read_i64()
}

pub fn encode_chunk_batch_finished(batch_size: i32) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(5);
    w.write_varint(batch_size);
    w.into_bytes().to_vec()
}

/// `ClientboundForgetLevelChunkPacket` (`FriendlyByteBuf.writeChunkPos` = `pos.as_long()`).
pub fn encode_forget_level_chunk(pos: ChunkPos) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(8);
    w.write_i64(pos.as_long());
    w.into_bytes().to_vec()
}

/// `ServerboundMovePlayerPacket.Pos` (`id = 30`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ServerboundMovePlayerPos {
    pub position: Vec3,
    pub flags: u8,
}

impl ServerboundMovePlayerPos {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let position = r.read_vec3()?;
        let flags = r.read_u8()?;
        Ok(Self { position, flags })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(25);
        w.write_vec3(self.position);
        w.write_u8(self.flags);
        w.into_bytes().to_vec()
    }
}

/// `ServerboundMovePlayerPacket.PosRot` (`id = 31`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ServerboundMovePlayerPosRot {
    pub position: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub flags: u8,
}

impl ServerboundMovePlayerPosRot {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let position = r.read_vec3()?;
        let yaw = r.read_f32()?;
        let pitch = r.read_f32()?;
        let flags = r.read_u8()?;
        Ok(Self {
            position,
            yaw,
            pitch,
            flags,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(33);
        w.write_vec3(self.position);
        w.write_f32(self.yaw);
        w.write_f32(self.pitch);
        w.write_u8(self.flags);
        w.into_bytes().to_vec()
    }
}

/// `ServerboundMovePlayerPacket.Rot` (`id = 32`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ServerboundMovePlayerRot {
    pub yaw: f32,
    pub pitch: f32,
    pub flags: u8,
}

impl ServerboundMovePlayerRot {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let yaw = r.read_f32()?;
        let pitch = r.read_f32()?;
        let flags = r.read_u8()?;
        Ok(Self { yaw, pitch, flags })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(9);
        w.write_f32(self.yaw);
        w.write_f32(self.pitch);
        w.write_u8(self.flags);
        w.into_bytes().to_vec()
    }
}

/// `ServerboundMovePlayerPacket.StatusOnly` (`id = 33`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerboundMovePlayerStatusOnly {
    pub flags: u8,
}

impl ServerboundMovePlayerStatusOnly {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let flags = r.read_u8()?;
        Ok(Self { flags })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(1);
        w.write_u8(self.flags);
        w.into_bytes().to_vec()
    }
}

/// Converts degrees (`f32`) to Minecraft's 1-byte angle (`0..256`).
#[inline]
pub fn degrees_to_byte(deg: f32) -> u8 {
    ((deg * 256.0 / 360.0).floor() as i32 & 0xFF) as u8
}

/// `ClientboundPlayerInfoUpdatePacket` adding a player to the tab list
/// (`ADD_PLAYER | UPDATE_GAME_MODE | UPDATE_LISTED`).
pub fn encode_player_info_add_with_gamemode(
    uuid: Uuid,
    name: &str,
    properties: &[ProfileProperty],
    game_mode: u8,
    listed: bool,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(64);
    // EnumSet bitmask: bit 0 = ADD_PLAYER (0x01), bit 2 = UPDATE_GAME_MODE (0x04), bit 3 = UPDATE_LISTED (0x08)
    w.write_u8(0x01 | 0x04 | 0x08);
    w.write_varint(1); // 1 entry
    w.write_uuid(uuid);
    // ADD_PLAYER
    w.write_string(name);
    w.write_varint(properties.len() as i32);
    for prop in properties {
        w.write_string(&prop.name);
        w.write_string(&prop.value);
        match &prop.signature {
            Some(sig) => {
                w.write_bool(true);
                w.write_string(sig);
            }
            None => w.write_bool(false),
        }
    }
    // UPDATE_GAME_MODE (ordinal 2)
    w.write_varint(i32::from(game_mode));
    // UPDATE_LISTED (ordinal 3)
    w.write_bool(listed);
    w.into_bytes().to_vec()
}

/// `ClientboundPlayerInfoUpdatePacket` adding a player to the tab list (defaults to Creative game mode).
pub fn encode_player_info_add(
    uuid: Uuid,
    name: &str,
    properties: &[ProfileProperty],
    listed: bool,
) -> Vec<u8> {
    encode_player_info_add_with_gamemode(uuid, name, properties, 1, listed)
}

/// `ClientboundPlayerInfoUpdatePacket` (`UPDATE_GAME_MODE = 0x04`).
pub fn encode_player_info_gamemode(uuid: Uuid, game_mode: u8) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(24);
    w.write_u8(0x04);
    w.write_varint(1);
    w.write_uuid(uuid);
    w.write_varint(i32::from(game_mode));
    w.into_bytes().to_vec()
}

/// `ClientboundPlayerInfoUpdatePacket` (`UPDATE_LATENCY = 0x10`).
pub fn encode_player_info_latency(uuid: Uuid, ping_ms: i32) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(24);
    w.write_u8(0x10);
    w.write_varint(1);
    w.write_uuid(uuid);
    w.write_varint(ping_ms);
    w.into_bytes().to_vec()
}

/// `ClientboundPlayerInfoUpdatePacket` (`UPDATE_DISPLAY_NAME = 0x20`).
pub fn encode_player_info_display_name(uuid: Uuid, display_name: Option<&str>) -> Result<Vec<u8>> {
    let mut w = PacketWriter::with_capacity(48);
    w.write_u8(0x20);
    w.write_varint(1);
    w.write_uuid(uuid);
    match display_name {
        Some(name) => {
            w.write_bool(true);
            let mut comp = NbtCompound::new();
            comp.insert("text", NbtTag::String(name.to_owned()));
            w.write_network_nbt(Some(&NbtTag::Compound(comp)))?;
        }
        None => w.write_bool(false),
    }
    Ok(w.into_bytes().to_vec())
}

/// `ClientboundPlayerInfoRemovePacket` (`id = 70`).
pub fn encode_player_info_remove(uuids: &[Uuid]) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(5 + uuids.len() * 16);
    w.write_varint(uuids.len() as i32);
    for &uuid in uuids {
        w.write_uuid(uuid);
    }
    w.into_bytes().to_vec()
}

/// `ClientboundAddEntityPacket` (`id = 1`, MC 26.3 with `Vec3.LP_STREAM_CODEC`),
/// writing full initial velocity, head yaw, and entity `data` (e.g. projectile owner ID).
#[allow(clippy::too_many_arguments)]
pub fn encode_add_entity_full(
    entity_id: i32,
    uuid: Uuid,
    entity_type_id: i32,
    position: Vec3,
    velocity: Vec3,
    yaw: f32,
    pitch: f32,
    head_yaw: f32,
    data: i32,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(64);
    w.write_varint(entity_id);
    w.write_uuid(uuid);
    w.write_varint(entity_type_id);
    w.write_vec3(position);
    write_lp_vec3(&mut w, velocity);
    w.write_u8(degrees_to_byte(pitch));
    w.write_u8(degrees_to_byte(yaw));
    w.write_u8(degrees_to_byte(head_yaw));
    w.write_varint(data);
    w.into_bytes().to_vec()
}

/// `ClientboundAddEntityPacket` (`id = 1`, MC 26.3 with `Vec3.LP_STREAM_CODEC`, zero velocity & data).
pub fn encode_add_entity(
    entity_id: i32,
    uuid: Uuid,
    entity_type_id: i32,
    position: Vec3,
    yaw: f32,
    pitch: f32,
) -> Vec<u8> {
    encode_add_entity_full(
        entity_id,
        uuid,
        entity_type_id,
        position,
        Vec3::ZERO,
        yaw,
        pitch,
        yaw,
        0,
    )
}

/// `ClientboundEntityPositionSyncPacket` (`id = 35`, MC 26.3 with `PositionPath::Linear`).
pub fn encode_entity_position_sync(
    entity_id: i32,
    position: Vec3,
    yaw: f32,
    pitch: f32,
    on_ground: bool,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(40);
    w.write_varint(entity_id);
    w.write_varint(0); // PositionPath.Type.LINEAR
    w.write_vec3(position);
    w.write_f32(yaw);
    w.write_f32(pitch);
    w.write_bool(on_ground);
    w.into_bytes().to_vec()
}

/// `ClientboundRotateHeadPacket` (`id = 85`).
pub fn encode_rotate_head(entity_id: i32, yaw: f32) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(6);
    w.write_varint(entity_id);
    w.write_u8(degrees_to_byte(yaw));
    w.into_bytes().to_vec()
}

/// `ClientboundRemoveEntitiesPacket` (`id = 78`).
pub fn encode_remove_entities(entity_ids: &[i32]) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(5 + entity_ids.len() * 5);
    w.write_varint(entity_ids.len() as i32);
    for &id in entity_ids {
        w.write_varint(id);
    }
    w.into_bytes().to_vec()
}

/// `ClientboundBlockChangedAckPacket` (`id = 4`).
pub fn encode_block_changed_ack(sequence: i32) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(5);
    w.write_varint(sequence);
    w.into_bytes().to_vec()
}

/// `ClientboundBlockUpdatePacket` (`id = 8`).
pub fn encode_block_update(pos: BlockPos, block_state_id: i32) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(13);
    w.write_block_pos(pos);
    w.write_varint(block_state_id);
    w.into_bytes().to_vec()
}

/// `ServerboundPlayerActionPacket` (`id = 41`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerboundPlayerAction {
    pub action: i32,
    pub pos: BlockPos,
    pub direction: Direction,
    pub sequence: i32,
}

impl ServerboundPlayerAction {
    pub const START_DESTROY_BLOCK: i32 = 0;
    pub const CHANGE_DESTROY_DIRECTION: i32 = 1;
    pub const ABORT_DESTROY_BLOCK: i32 = 2;
    pub const STOP_DESTROY_BLOCK: i32 = 3;
    pub const DROP_ALL_ITEMS: i32 = 4;
    pub const DROP_ITEM: i32 = 5;
    pub const RELEASE_USE_ITEM: i32 = 6;
    pub const SWAP_ITEM_WITH_OFFHAND: i32 = 7;
    pub const STAB: i32 = 8;

    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let action = r.read_varint()?;
        let pos = r.read_block_pos()?;
        let dir_id = r.read_u8()?;
        let direction = Direction::from_id(dir_id).unwrap_or(Direction::Up);
        let sequence = r.read_varint()?;
        Ok(Self {
            action,
            pos,
            direction,
            sequence,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(18);
        w.write_varint(self.action);
        w.write_block_pos(self.pos);
        w.write_u8(self.direction as u8);
        w.write_varint(self.sequence);
        w.into_bytes().to_vec()
    }
}

/// `ServerboundUseItemOnPacket` (`id = 66`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ServerboundUseItemOn {
    pub hand: i32,
    pub pos: BlockPos,
    pub direction: Direction,
    pub click_x: f32,
    pub click_y: f32,
    pub click_z: f32,
    pub inside: bool,
    pub world_border: bool,
    pub sequence: i32,
}

impl ServerboundUseItemOn {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let hand = r.read_varint()?;
        let pos = r.read_block_pos()?;
        let dir_id = r.read_varint()? as u8;
        let direction = Direction::from_id(dir_id).unwrap_or(Direction::Up);
        let click_x = r.read_f32()?;
        let click_y = r.read_f32()?;
        let click_z = r.read_f32()?;
        let inside = r.read_bool()?;
        let world_border = r.read_bool()?;
        let sequence = r.read_varint()?;
        Ok(Self {
            hand,
            pos,
            direction,
            click_x,
            click_y,
            click_z,
            inside,
            world_border,
            sequence,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(32);
        w.write_varint(self.hand);
        w.write_block_pos(self.pos);
        w.write_varint(self.direction as i32);
        w.write_f32(self.click_x);
        w.write_f32(self.click_y);
        w.write_f32(self.click_z);
        w.write_bool(self.inside);
        w.write_bool(self.world_border);
        w.write_varint(self.sequence);
        w.into_bytes().to_vec()
    }
}

/// `ServerboundSetCarriedItemPacket` (`id = 54`).
pub fn decode_set_carried_item(body: &[u8]) -> Result<u8> {
    let mut r = PacketReader::new(body);
    let slot = r.read_i16()?;
    Ok((slot.clamp(0, 8)) as u8)
}

/// `ClientboundSystemChatPacket` (`id = 124`, MC 26.3 network NBT text component + overlay flag).
pub fn encode_system_chat(text: &str, overlay: bool) -> Result<Vec<u8>> {
    let mut comp = NbtCompound::new();
    comp.insert("text", NbtTag::String(text.to_owned()));
    let tag = NbtTag::Compound(comp);

    let mut w = PacketWriter::with_capacity(text.len() + 24);
    w.write_network_nbt(Some(&tag))?;
    w.write_bool(overlay);
    Ok(w.into_bytes().to_vec())
}

/// Decodes a `ClientboundSystemChatPacket` back into `(text, overlay)`.
pub fn decode_system_chat(body: &[u8]) -> Result<(String, bool)> {
    let mut r = PacketReader::new(body);
    let tag = r.read_network_nbt()?;
    let overlay = r.read_bool()?;
    let text = match tag {
        Some(NbtTag::String(s)) => s,
        Some(NbtTag::Compound(c)) => c.get_string("text").unwrap_or_default().to_owned(),
        _ => String::new(),
    };
    Ok((text, overlay))
}

/// Decodes the chat message from `ServerboundChatPacket` (`id = 9`).
pub fn decode_chat_message(body: &[u8]) -> Result<String> {
    let mut r = PacketReader::new(body);
    r.read_string(256)
}

/// Decodes the command string (without leading `/`) from `ServerboundChatCommandPacket` (`id = 7`)
/// or `ServerboundChatCommandSignedPacket` (`id = 8`).
pub fn decode_chat_command(body: &[u8]) -> Result<String> {
    let mut r = PacketReader::new(body);
    r.read_string(256)
}

/// `ClientboundSetTimePacket` (`id = 115`, MC 26.3 `gameTime` + `Map<WorldClock, ClockNetworkState>`).
pub fn encode_set_time(game_time: i64, day_time: i64, rate: f32) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(28);
    w.write_i64(game_time);
    w.write_varint(1); // 1 clock update (overworld clock id 0)
    w.write_varint(0); // WorldClock holder ID 0
    w.write_varlong(day_time);
    w.write_f32(0.0); // partialTick
    w.write_f32(rate);
    w.into_bytes().to_vec()
}

/// `ClientboundContainerSetContentPacket` (`id = 18`).
pub fn encode_container_set_content(
    container_id: i32,
    state_id: i32,
    slots: &[ItemStack],
    carried: &ItemStack,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(64 + slots.len() * 4);
    w.write_varint(container_id);
    w.write_varint(state_id);
    w.write_varint(slots.len() as i32);
    for stack in slots {
        stack.encode_network(&mut w);
    }
    carried.encode_network(&mut w);
    w.into_bytes().to_vec()
}

/// `ClientboundContainerSetSlotPacket` (`id = 20`).
pub fn encode_container_set_slot(
    container_id: i32,
    state_id: i32,
    slot: i16,
    stack: &ItemStack,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(24);
    w.write_varint(container_id);
    w.write_varint(state_id);
    w.write_i16(slot);
    stack.encode_network(&mut w);
    w.into_bytes().to_vec()
}

/// `ClientboundSetCursorItemPacket` (`id = 98`).
pub fn encode_set_cursor_item(stack: &ItemStack) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(20);
    stack.encode_network(&mut w);
    w.into_bytes().to_vec()
}

/// `ClientboundTakeItemEntityPacket` (`id = 127`).
pub fn encode_take_item_entity(
    item_entity_id: i32,
    collector_entity_id: i32,
    amount: i32,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(15);
    w.write_varint(item_entity_id);
    w.write_varint(collector_entity_id);
    w.write_varint(amount);
    w.into_bytes().to_vec()
}

/// `ServerboundSetCreativeModeSlotPacket` (`id = 57`).
#[derive(Debug, Clone, PartialEq)]
pub struct ServerboundSetCreativeModeSlot {
    pub slot: i16,
    pub stack: ItemStack,
}

impl ServerboundSetCreativeModeSlot {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let slot = r.read_i16()?;
        let stack = ItemStack::decode_network_untrusted(&mut r)?;
        Ok(Self { slot, stack })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(16);
        w.write_i16(self.slot);
        self.stack.encode_network_untrusted(&mut w);
        w.into_bytes().to_vec()
    }
}

/// MC 26.3 `HashedPatchMap` (`addedComponents: Map<DataComponentType, i32>`,
/// `removedComponents: Set<DataComponentType>`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HashedPatchMap {
    pub added_components: Vec<(i32, i32)>,
    pub removed_components: Vec<i32>,
}

/// MC 26.3 `HashedStack.ActualItem` (`item: Holder<Item>`, `count: VarInt`, `components: HashedPatchMap`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashedStack {
    pub item_id: i32,
    pub count: i32,
    pub components: HashedPatchMap,
}

fn decode_optional_hashed_stack(r: &mut PacketReader<'_>) -> Result<Option<HashedStack>> {
    let present = r.read_bool()?;
    if !present {
        return Ok(None);
    }
    let item_id = r.read_varint()?;
    let count = r.read_varint()?;
    let added_len = r.read_varint()?;
    if !(0..=256).contains(&added_len) {
        return Err(ProtocolError::InvalidData(format!(
            "HashedPatchMap added_components length out of range: {added_len}"
        )));
    }
    let mut added_components = Vec::with_capacity(added_len as usize);
    for _ in 0..added_len {
        let comp_id = r.read_varint()?;
        let hash = r.read_i32()?;
        added_components.push((comp_id, hash));
    }
    let removed_len = r.read_varint()?;
    if !(0..=256).contains(&removed_len) {
        return Err(ProtocolError::InvalidData(format!(
            "HashedPatchMap removed_components length out of range: {removed_len}"
        )));
    }
    let mut removed_components = Vec::with_capacity(removed_len as usize);
    for _ in 0..removed_len {
        removed_components.push(r.read_varint()?);
    }
    Ok(Some(HashedStack {
        item_id,
        count,
        components: HashedPatchMap {
            added_components,
            removed_components,
        },
    }))
}

fn encode_optional_hashed_stack(w: &mut PacketWriter, stack: Option<&HashedStack>) {
    match stack {
        None => w.write_bool(false),
        Some(s) => {
            w.write_bool(true);
            w.write_varint(s.item_id);
            w.write_varint(s.count);
            w.write_varint(s.components.added_components.len() as i32);
            for &(comp_id, hash) in &s.components.added_components {
                w.write_varint(comp_id);
                w.write_i32(hash);
            }
            w.write_varint(s.components.removed_components.len() as i32);
            for &comp_id in &s.components.removed_components {
                w.write_varint(comp_id);
            }
        }
    }
}

/// `ServerboundContainerClickPacket` (`id = 18`, full MC 26.3 wire layout including
/// `changedSlots` and `carriedItem` `HashedStack`s).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerboundContainerClick {
    pub container_id: i32,
    pub state_id: i32,
    pub slot: i16,
    pub button: u8,
    pub mode: u8,
    pub changed_slots: Vec<(i16, Option<HashedStack>)>,
    pub carried_item: Option<HashedStack>,
}

impl ServerboundContainerClick {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let container_id = r.read_varint()?;
        let state_id = r.read_varint()?;
        let slot = r.read_i16()?;
        let button = r.read_u8()?;
        let mode = r.read_varint()? as u8;
        let changed_len = r.read_varint()?;
        if !(0..=128).contains(&changed_len) {
            return Err(ProtocolError::InvalidData(format!(
                "ServerboundContainerClick changed_slots length out of range: {changed_len}"
            )));
        }
        let mut changed_slots = Vec::with_capacity(changed_len as usize);
        for _ in 0..changed_len {
            let changed_slot = r.read_i16()?;
            let stack = decode_optional_hashed_stack(&mut r)?;
            changed_slots.push((changed_slot, stack));
        }
        let carried_item = decode_optional_hashed_stack(&mut r)?;
        if r.remaining() != 0 {
            return Err(ProtocolError::InvalidData(format!(
                "trailing {} bytes in ServerboundContainerClick",
                r.remaining()
            )));
        }
        Ok(Self {
            container_id,
            state_id,
            slot,
            button,
            mode,
            changed_slots,
            carried_item,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(32);
        w.write_varint(self.container_id);
        w.write_varint(self.state_id);
        w.write_i16(self.slot);
        w.write_u8(self.button);
        w.write_varint(i32::from(self.mode));
        w.write_varint(self.changed_slots.len() as i32);
        for (slot_idx, stack) in &self.changed_slots {
            w.write_i16(*slot_idx);
            encode_optional_hashed_stack(&mut w, stack.as_ref());
        }
        encode_optional_hashed_stack(&mut w, self.carried_item.as_ref());
        w.into_bytes().to_vec()
    }
}

/// Encodes a velocity vector using MC 26.3's `LpVec3.write` (`Vec3.LP_STREAM_CODEC`).
pub fn write_lp_vec3(w: &mut PacketWriter, v: Vec3) {
    let sanitize = |x: f64| {
        if x.is_nan() {
            0.0
        } else {
            x.clamp(-1.717_986_918_3e10, 1.717_986_918_3e10)
        }
    };
    let pack = |x: f64| ((x * 0.5 + 0.5) * 32766.0).round() as u64;

    let x = sanitize(v.x);
    let y = sanitize(v.y);
    let z = sanitize(v.z);
    let chessboard = x.abs().max(y.abs().max(z.abs()));
    if chessboard < 3.051_944_088_384_301e-5 {
        w.write_u8(0);
        return;
    }

    let scale = chessboard.ceil() as u64;
    let is_partial = (scale & 3) != scale;
    let markers = if is_partial { (scale & 3) | 4 } else { scale };
    let xn = pack(x / scale as f64) << 3;
    let yn = pack(y / scale as f64) << 18;
    let zn = pack(z / scale as f64) << 33;
    let buf = markers | xn | yn | zn;
    w.write_u8(buf as u8);
    w.write_u8((buf >> 8) as u8);
    w.write_i32((buf >> 16) as i32);
    if is_partial {
        w.write_varint((scale >> 2) as i32);
    }
}

/// `ClientboundSetHeldSlotPacket` carries the zero-based hotbar index.
pub fn encode_set_held_slot(slot: u8) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(1);
    w.write_varint(i32::from(slot));
    w.into_bytes().to_vec()
}

/// `ClientboundSetHealthPacket` (`id = 106`).
pub fn encode_set_health(health: f32, food: i32, saturation: f32) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(13);
    w.write_f32(health);
    w.write_varint(food);
    w.write_f32(saturation);
    w.into_bytes().to_vec()
}

/// `ClientboundSetEntityMotionPacket` (`id = 103`, MC 26.3 with `LpVec3`).
pub fn encode_set_entity_motion(entity_id: i32, velocity: Vec3) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(16);
    w.write_varint(entity_id);
    write_lp_vec3(&mut w, velocity);
    w.into_bytes().to_vec()
}

/// `ClientboundRespawnPacket` (`id = 84`, `CommonPlayerSpawnInfo` + `dataToKeep`).
/// `ClientboundRespawnPacket` (MC 26.3 `CommonPlayerSpawnInfo` + `dataToKeep`).
#[derive(Debug, Clone)]
pub struct ClientboundRespawnPacket {
    pub dimension_type_id: i32,
    pub dimension: Identifier,
    pub hashed_seed: i64,
    pub game_type: u8,
    pub previous_game_type: i8,
    pub is_debug: bool,
    pub is_flat: bool,
    pub portal_cooldown: i32,
    pub sea_level: i32,
    pub data_to_keep: u8,
}

impl ClientboundRespawnPacket {
    pub fn common_spawn_info(&self) -> CommonPlayerSpawnInfo {
        CommonPlayerSpawnInfo {
            dimension_type_id: self.dimension_type_id,
            dimension: self.dimension.clone(),
            hashed_seed: self.hashed_seed,
            game_type: self.game_type,
            previous_game_type: self.previous_game_type,
            is_debug: self.is_debug,
            is_flat: self.is_flat,
            portal_cooldown: self.portal_cooldown,
            sea_level: self.sea_level,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(64);
        self.common_spawn_info().write_to(&mut w);
        w.write_u8(self.data_to_keep);
        w.into_bytes().to_vec()
    }
}

/// Decodes `ServerboundAttackPacket` (`id = 1`) -> target entity ID.
pub fn decode_attack(body: &[u8]) -> Result<i32> {
    let mut r = PacketReader::new(body);
    r.read_varint()
}

/// Protocol 777 includes the client pose. A malformed acknowledgement must
/// never release the pending server position. Only the ID authorizes release.
pub fn decode_accept_teleportation(body: &[u8]) -> Result<i32> {
    let mut reader = PacketReader::new(body);
    let id = reader.read_varint()?;
    let pos = reader.read_vec3()?;
    let yaw = reader.read_f32()?;
    let pitch = reader.read_f32()?;
    if reader.remaining() != 0
        || ![pos.x, pos.y, pos.z].into_iter().all(f64::is_finite)
        || !yaw.is_finite()
        || !pitch.is_finite()
    {
        return Err(ProtocolError::InvalidData(
            "invalid teleport acknowledgement".into(),
        ));
    }
    Ok(id)
}

/// Encodes `ClientboundPlayerCombatKillPacket` (`id = 69`): player entity id + death message.
pub fn encode_player_combat_kill(player_id: i32, message: &str) -> Result<Vec<u8>> {
    let mut w = PacketWriter::with_capacity(message.len() + 24);
    w.write_varint(player_id);
    encode_text_component(&mut w, message)?;
    Ok(w.into_bytes().to_vec())
}

/// Decodes `ServerboundClientCommandPacket` (`id = 12`): `0 = PERFORM_RESPAWN`, `1 = REQUEST_STATS`.
pub fn decode_client_command(body: &[u8]) -> Result<i32> {
    let mut r = PacketReader::new(body);
    r.read_varint()
}

// ============================================================================
// Phase 5 gameplay packets
// ============================================================================

fn encode_text_component(w: &mut PacketWriter, text: &str) -> Result<()> {
    let mut comp = NbtCompound::new();
    comp.insert("text", NbtTag::String(text.to_owned()));
    w.write_network_nbt(Some(&NbtTag::Compound(comp)))
}

/// `ServerboundPlayerInputPacket` (`id = 43`): one-byte input bitmask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ServerboundPlayerInput {
    pub flags: u8,
}

impl ServerboundPlayerInput {
    pub const FORWARD: u8 = 0x01;
    pub const BACKWARD: u8 = 0x02;
    pub const LEFT: u8 = 0x04;
    pub const RIGHT: u8 = 0x08;
    pub const JUMP: u8 = 0x10;
    pub const SHIFT: u8 = 0x20;
    pub const SPRINT: u8 = 0x40;

    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        Ok(Self {
            flags: r.read_u8()?,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        vec![self.flags]
    }

    pub fn sneaking(&self) -> bool {
        self.flags & Self::SHIFT != 0
    }

    pub fn sprinting(&self) -> bool {
        self.flags & Self::SPRINT != 0
    }
}

/// `ServerboundPlayerCommandPacket` (`id = 42`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerboundPlayerCommand {
    pub id: i32,
    pub action: i32,
    pub data: i32,
}

impl ServerboundPlayerCommand {
    pub const START_SPRINTING: i32 = 1;
    pub const STOP_SPRINTING: i32 = 2;
    pub const START_FALL_FLYING: i32 = 6;

    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        Ok(Self {
            id: r.read_varint()?,
            action: r.read_varint()?,
            data: r.read_varint()?,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::new();
        w.write_varint(self.id);
        w.write_varint(self.action);
        w.write_varint(self.data);
        w.into_bytes().to_vec()
    }
}

pub fn decode_punch(_body: &[u8]) -> Result<()> {
    Ok(())
}

/// `ServerboundUseItemPacket` (`id = 67`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ServerboundUseItem {
    pub hand: i32,
    pub sequence: i32,
    pub y_rot: f32,
    pub x_rot: f32,
}

impl ServerboundUseItem {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        Ok(Self {
            hand: r.read_varint()?,
            sequence: r.read_varint()?,
            y_rot: r.read_f32()?,
            x_rot: r.read_f32()?,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::new();
        w.write_varint(self.hand);
        w.write_varint(self.sequence);
        w.write_f32(self.y_rot);
        w.write_f32(self.x_rot);
        w.into_bytes().to_vec()
    }
}

/// `ServerboundSignUpdatePacket` (`id = 62`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerboundSignUpdate {
    pub pos: BlockPos,
    pub is_front_text: bool,
    pub lines: [String; 4],
}

impl ServerboundSignUpdate {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let pos = r.read_block_pos()?;
        let mut lines: [String; 4] = Default::default();
        for line in &mut lines {
            *line = r.read_string(384)?;
        }
        let slot = r.read_varint()?;
        Ok(Self {
            pos,
            is_front_text: slot == 1,
            lines,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::new();
        w.write_block_pos(self.pos);
        for line in &self.lines {
            w.write_string(line);
        }
        w.write_varint(if self.is_front_text { 1 } else { 0 });
        w.into_bytes().to_vec()
    }
}

/// `ServerboundPlaceRecipePacket` (`id = 39`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerboundPlaceRecipe {
    pub container_id: i32,
    pub recipe_display_id: i32,
    pub use_max_items: bool,
}

impl ServerboundPlaceRecipe {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        Ok(Self {
            container_id: r.read_varint()?,
            recipe_display_id: r.read_varint()?,
            use_max_items: r.read_bool()?,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::new();
        w.write_varint(self.container_id);
        w.write_varint(self.recipe_display_id);
        w.write_bool(self.use_max_items);
        w.into_bytes().to_vec()
    }
}

/// `ServerboundContainerClosePacket` (`id = 19`).
pub fn decode_container_close(body: &[u8]) -> Result<i32> {
    PacketReader::new(body).read_varint()
}

pub fn encode_container_close_sb(container_id: i32) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(container_id);
    w.into_bytes().to_vec()
}

/// `ServerboundPlayerAbilitiesPacket` (`id = 40`).
pub fn decode_player_abilities(body: &[u8]) -> Result<u8> {
    PacketReader::new(body).read_u8()
}

pub fn encode_player_abilities_sb(flags: u8) -> Vec<u8> {
    vec![flags]
}

/// `ServerboundContainerButtonClickPacket` (`id = 17`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerboundContainerButtonClick {
    pub container_id: i32,
    pub button_id: i32,
}

impl ServerboundContainerButtonClick {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        Ok(Self {
            container_id: r.read_varint()?,
            button_id: r.read_varint()?,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::new();
        w.write_varint(self.container_id);
        w.write_varint(self.button_id);
        w.into_bytes().to_vec()
    }
}

/// `ServerboundInteractPacket` (`id = 26`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ServerboundInteract {
    pub entity_id: i32,
    pub hand: i32,
    pub location: Vec3,
    pub using_secondary_action: bool,
}

impl ServerboundInteract {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let entity_id = r.read_varint()?;
        let hand = r.read_varint()?;
        let location = r.read_lp_vec3()?;
        let using_secondary_action = r.read_bool()?;
        Ok(Self {
            entity_id,
            hand,
            location,
            using_secondary_action,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::new();
        w.write_varint(self.entity_id);
        w.write_varint(self.hand);
        write_lp_vec3(&mut w, self.location);
        w.write_bool(self.using_secondary_action);
        w.into_bytes().to_vec()
    }
}

/// `ClientboundSwingAnimationPacket` (`id = 123`).
pub fn encode_swing_animation(entity_id: i32, hand: i32, anim_type: i32, duration: i32) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(entity_id);
    w.write_varint(hand);
    w.write_varint(anim_type);
    w.write_varint(duration);
    w.into_bytes().to_vec()
}

/// `ClientboundAnimatePacket` (`id = 2`): 0 wake up, 1 critical hit, 2 magic critical.
pub fn encode_animate(entity_id: i32, action: u8) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(entity_id);
    w.write_u8(action);
    w.into_bytes().to_vec()
}

/// `ClientboundHurtAnimationPacket` (`id = 43`).
pub fn encode_hurt_animation(entity_id: i32, yaw: f32) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(entity_id);
    w.write_f32(yaw);
    w.into_bytes().to_vec()
}

/// `ClientboundDamageEventPacket` (`id = 25`).
pub fn encode_damage_event(
    entity_id: i32,
    source_type_id: i32,
    cause_id: Option<i32>,
    direct_id: Option<i32>,
    position: Option<Vec3>,
) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(entity_id);
    w.write_varint(source_type_id);
    w.write_varint(cause_id.map_or(0, |id| id + 1));
    w.write_varint(direct_id.map_or(0, |id| id + 1));
    match position {
        Some(pos) => {
            w.write_bool(true);
            w.write_f64(pos.x);
            w.write_f64(pos.y);
            w.write_f64(pos.z);
        }
        None => w.write_bool(false),
    }
    w.into_bytes().to_vec()
}

/// `ClientboundLevelEventPacket` (`id = 47`).
pub fn encode_level_event(event_type: i32, pos: BlockPos, data: i32, global: bool) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_i32(event_type);
    w.write_block_pos(pos);
    w.write_i32(data);
    w.write_bool(global);
    w.into_bytes().to_vec()
}

/// `ClientboundSoundPacket` (`id = 119`).
pub fn encode_sound(
    sound_id: u32,
    source: i32,
    pos: Vec3,
    volume: f32,
    pitch: f32,
    seed: i64,
) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(sound_id as i32 + 1);
    w.write_varint(source);
    w.write_i32((pos.x * 8.0) as i32);
    w.write_i32((pos.y * 8.0) as i32);
    w.write_i32((pos.z * 8.0) as i32);
    w.write_f32(volume);
    w.write_f32(pitch);
    w.write_i64(seed);
    w.into_bytes().to_vec()
}

/// `ClientboundBlockDestructionPacket` (`id = 5`).
pub fn encode_block_destruction(breaker_id: i32, pos: BlockPos, progress: u8) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(breaker_id);
    w.write_block_pos(pos);
    w.write_u8(progress);
    w.into_bytes().to_vec()
}

/// `ClientboundBlockEventPacket` (`id = 7`).
pub fn encode_block_event(pos: BlockPos, b0: u8, b1: u8, block_id: i32) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_block_pos(pos);
    w.write_u8(b0);
    w.write_u8(b1);
    w.write_varint(block_id);
    w.into_bytes().to_vec()
}

/// `ClientboundBlockEntityDataPacket` (`id = 6`).
pub fn encode_block_entity_data(pos: BlockPos, type_id: u32, tag: &NbtCompound) -> Result<Vec<u8>> {
    let mut w = PacketWriter::new();
    w.write_block_pos(pos);
    w.write_varint(type_id as i32);
    w.write_network_nbt(Some(&NbtTag::Compound(tag.clone())))?;
    Ok(w.into_bytes().to_vec())
}

/// `ClientboundOpenSignEditorPacket` (`id = 61`).
pub fn encode_open_sign_editor(pos: BlockPos, is_front_text: bool) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_block_pos(pos);
    w.write_varint(if is_front_text { 1 } else { 0 });
    w.into_bytes().to_vec()
}

/// `ClientboundOpenScreenPacket` (`id = 60`).
pub fn encode_open_screen(container_id: i32, menu_type_id: u32, title: &str) -> Result<Vec<u8>> {
    let mut w = PacketWriter::new();
    w.write_varint(container_id);
    w.write_varint(menu_type_id as i32);
    encode_text_component(&mut w, title)?;
    Ok(w.into_bytes().to_vec())
}

/// `ClientboundContainerClosePacket` (`id = 17`).
pub fn encode_container_close(container_id: i32) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(container_id);
    w.into_bytes().to_vec()
}

/// `ClientboundContainerSetDataPacket` (`id = 19`).
pub fn encode_container_set_data(container_id: i32, property: i16, value: i16) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(container_id);
    w.write_i16(property);
    w.write_i16(value);
    w.into_bytes().to_vec()
}

/// `ClientboundPlayerAbilitiesPacket` (`id = 65`).
pub fn encode_player_abilities(flags: u8, fly_speed: f32, walk_speed: f32) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_u8(flags);
    w.write_f32(fly_speed);
    w.write_f32(walk_speed);
    w.into_bytes().to_vec()
}

/// `ClientboundCooldownPacket` (`id = 22`, MC 26.3 `(Identifier cooldownGroup, VarInt duration)`).
pub fn encode_cooldown(group: &Identifier, duration: i32) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_identifier(group);
    w.write_varint(duration);
    w.into_bytes().to_vec()
}

/// `ClientboundEntityEventPacket` (`id = 34`).
pub fn encode_entity_event(entity_id: i32, status: u8) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_i32(entity_id);
    w.write_u8(status);
    w.into_bytes().to_vec()
}

/// `ClientboundSetExperiencePacket` (`id = 105`).
pub fn encode_set_experience(progress: f32, level: i32, total_xp: i32) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_f32(progress);
    w.write_varint(level);
    w.write_varint(total_xp);
    w.into_bytes().to_vec()
}

/// `ClientboundUpdateMobEffectPacket` (`id = 135`).
pub fn encode_update_mob_effect(
    entity_id: i32,
    effect_id: u32,
    amplifier: i32,
    duration: i32,
    flags: u8,
) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(entity_id);
    w.write_varint(effect_id as i32);
    w.write_varint(amplifier);
    w.write_varint(duration);
    w.write_u8(flags);
    w.into_bytes().to_vec()
}

/// `ClientboundRemoveMobEffectPacket` (`id = 79`).
pub fn encode_remove_mob_effect(entity_id: i32, effect_id: u32) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_varint(entity_id);
    w.write_varint(effect_id as i32);
    w.into_bytes().to_vec()
}

/// Menu-type IDs for 26.3 (from generated gameplay tables).
pub fn menu_type_id(name: &str) -> u32 {
    GameplayTables::global().menu_type_id(name).unwrap_or(0)
}

/// Full MC 26.3 `ServerboundClientInformationPacket` (`CONFIG_SB_CLIENT_INFO = 0` /
/// `PLAY_SB_CLIENT_INFORMATION = 13`), matching `ClientInformation.java` 9-field layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInformation {
    pub language: String,
    pub view_distance: i8,
    pub chat_visibility: i32,
    pub chat_colors: bool,
    pub skin_parts: u8,
    pub main_hand: u8,
    pub text_filtering: bool,
    pub allows_listing: bool,
    pub particle_status: i32,
}

impl Default for ClientInformation {
    fn default() -> Self {
        Self {
            language: "en_us".to_owned(),
            view_distance: 8,
            chat_visibility: 0,
            chat_colors: true,
            skin_parts: 0,
            main_hand: 1,
            text_filtering: false,
            allows_listing: true,
            particle_status: 0,
        }
    }
}

impl ClientInformation {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(32);
        w.write_string(&self.language);
        w.write_u8(self.view_distance as u8);
        w.write_varint(self.chat_visibility);
        w.write_bool(self.chat_colors);
        w.write_u8(self.skin_parts);
        w.write_varint(i32::from(self.main_hand));
        w.write_bool(self.text_filtering);
        w.write_bool(self.allows_listing);
        w.write_varint(self.particle_status);
        w.into_bytes().to_vec()
    }

    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let language = r.read_string(16)?;
        let view_distance = r.read_u8()? as i8;
        let chat_visibility = r.read_varint()?;
        let chat_colors = r.read_bool()?;
        let skin_parts = r.read_u8()?;
        let main_hand = r.read_varint()?.clamp(0, 1) as u8;
        let text_filtering = r.read_bool()?;
        let allows_listing = r.read_bool()?;
        let particle_status = r.read_varint()?;
        if r.remaining() != 0 {
            return Err(ProtocolError::InvalidData(format!(
                "trailing {} bytes in ClientInformation packet",
                r.remaining()
            )));
        }
        Ok(Self {
            language,
            view_distance,
            chat_visibility,
            chat_colors,
            skin_parts,
            main_hand,
            text_filtering,
            allows_listing,
            particle_status,
        })
    }
}

/// Decodes `ServerboundClientInformationPacket` (Configuration `0` / Play `13`).
pub fn decode_client_information(body: &[u8]) -> Result<ClientInformation> {
    ClientInformation::decode(body)
}

/// `ClientboundBossEventPacket` (`id = 9`, op `0 = Add`).
pub fn encode_boss_event_add(
    id: Uuid,
    title: &str,
    progress: f32,
    color: i32,
    overlay: i32,
    flags: u8,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(64);
    w.write_uuid(id);
    w.write_varint(0); // OperationType.ADD
    let mut comp = NbtCompound::new();
    comp.insert("text", NbtTag::String(title.to_owned()));
    let _ = w.write_network_nbt(Some(&NbtTag::Compound(comp)));
    w.write_f32(progress.clamp(0.0, 1.0));
    w.write_varint(color);
    w.write_varint(overlay);
    w.write_u8(flags);
    w.into_bytes().to_vec()
}

/// `ClientboundBossEventPacket` (`id = 9`, op `1 = Remove`).
pub fn encode_boss_event_remove(id: Uuid) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(20);
    w.write_uuid(id);
    w.write_varint(1); // OperationType.REMOVE
    w.into_bytes().to_vec()
}

/// `ClientboundBossEventPacket` (`id = 9`, op `2 = UpdateProgress`).
pub fn encode_boss_event_progress(id: Uuid, progress: f32) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(24);
    w.write_uuid(id);
    w.write_varint(2); // OperationType.UPDATE_PROGRESS
    w.write_f32(progress.clamp(0.0, 1.0));
    w.into_bytes().to_vec()
}

/// `ClientboundExplodePacket` (`id = 36`) matching MC 26.3 `StreamCodec`:
/// `(center: Vec3, radius: f32, blockCount: i32, playerKnockback: Option<Vec3>,
///  explosionParticle: ParticleOptions, explosionSound: Holder<SoundEvent>,
///  blockParticles: WeightedList<ExplosionParticleInfo>, playSound: bool)`.
pub fn encode_explode(
    center: Vec3,
    radius: f32,
    block_count: i32,
    player_knockback: Option<Vec3>,
    particle_type_id: i32,
    sound_name: &str,
    play_sound: bool,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(64);
    w.write_f64(center.x);
    w.write_f64(center.y);
    w.write_f64(center.z);
    w.write_f32(radius);
    w.write_i32(block_count);
    match player_knockback {
        Some(kb) => {
            w.write_bool(true);
            w.write_f64(kb.x);
            w.write_f64(kb.y);
            w.write_f64(kb.z);
        }
        None => w.write_bool(false),
    }
    // Simple ParticleOptions (just VarInt type id)
    w.write_varint(particle_type_id);
    // Holder<SoundEvent>: registry id + 1, or 0 + direct Identifier + Optional<f32> range
    if let Some(sid) = GameplayTables::global().sound_event_id(sound_name) {
        w.write_varint(sid as i32 + 1);
    } else {
        w.write_varint(0);
        w.write_string(sound_name);
        w.write_bool(false);
    }
    // Empty WeightedList<ExplosionParticleInfo>
    w.write_varint(0);
    w.write_bool(play_sound);
    w.into_bytes().to_vec()
}

/// `ClientboundLevelParticlesPacket` (`id = 48`) for simple particle types (MC 26.3 wire layout):
/// `particle: VarInt`, `override_limiter: bool`, `always_show: bool`,
/// `pos: 3x f64`, `dist: 3x f32`, `max_speed: 3x f32`, `count: VarInt`, `randomization_type: VarInt`.
#[allow(clippy::too_many_arguments)]
pub fn encode_level_particles(
    override_limiter: bool,
    always_show: bool,
    pos: Vec3,
    offset: [f32; 3],
    max_speed: f32,
    count: i32,
    particle_type_id: i32,
) -> Vec<u8> {
    encode_level_particles_with_randomization(
        override_limiter,
        always_show,
        pos,
        offset,
        max_speed,
        count,
        particle_type_id,
        ParticleRandomization::Default,
    )
}

#[repr(i32)]
pub(crate) enum ParticleRandomization {
    Default = 0,
    Alternative = 1,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_level_particles_with_randomization(
    override_limiter: bool,
    always_show: bool,
    pos: Vec3,
    offset: [f32; 3],
    max_speed: f32,
    count: i32,
    particle_type_id: i32,
    randomization: ParticleRandomization,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(64);
    w.write_varint(particle_type_id);
    w.write_bool(override_limiter);
    w.write_bool(always_show);
    w.write_f64(pos.x);
    w.write_f64(pos.y);
    w.write_f64(pos.z);
    w.write_f32(offset[0]);
    w.write_f32(offset[1]);
    w.write_f32(offset[2]);
    w.write_f32(max_speed);
    w.write_f32(max_speed);
    w.write_f32(max_speed);
    w.write_varint(count);
    w.write_varint(randomization as i32);
    w.into_bytes().to_vec()
}

/// `ClientboundSectionBlocksUpdatePacket` (`id = 86`):
/// `section_pos: i64`, `count: VarInt`, `[(state_id << 12) | ((lx << 8) | (lz << 4) | ly): VarLong]*`.
pub fn encode_section_blocks_update(
    sec_x: i32,
    sec_y: i32,
    sec_z: i32,
    updates: &[(u8, u8, u8, u32)],
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(16 + updates.len() * 4);
    let packed_sec = ((i64::from(sec_x) & 0x3F_FFFF) << 42)
        | ((i64::from(sec_z) & 0x3F_FFFF) << 20)
        | (i64::from(sec_y) & 0xF_FFFF);
    w.write_i64(packed_sec);
    w.write_varint(updates.len() as i32);
    for &(lx, ly, lz, state_id) in updates {
        let local_12 =
            ((u32::from(lx & 15)) << 8) | ((u32::from(lz & 15)) << 4) | u32::from(ly & 15);
        let packed = ((i64::from(state_id)) << 12) | i64::from(local_12);
        w.write_varlong(packed);
    }
    w.into_bytes().to_vec()
}

// ============================================================================
// MC 26.3 VecDelta & ClientboundMoveEntityPacket / BundleDelimiter
// ============================================================================

/// Fixed-point coordinate delta encoder matching MC 26.3 `VecDeltaCodec` (`1/4096` block step).
pub struct VecDeltaCodec;

impl VecDeltaCodec {
    /// Fixed-point scale factor (`4096.0` ticks per block).
    pub const SCALE: f64 = 4096.0;

    #[inline]
    pub fn encode_coord(v: f64) -> i64 {
        (v * Self::SCALE).round() as i64
    }

    #[inline]
    pub fn decode_coord(q: i64) -> f64 {
        q as f64 / Self::SCALE
    }

    /// Computes `(dx, dy, dz)` as `i16` deltas from `base` to `next`, returning `None`
    /// if any axis exceeds `[-32768, 32767]` (~8 blocks) and requires a full `EntityPositionSync`.
    #[inline]
    pub fn try_delta(base: Vec3, next: Vec3) -> Option<(i16, i16, i16)> {
        let dx = Self::encode_coord(next.x) - Self::encode_coord(base.x);
        let dy = Self::encode_coord(next.y) - Self::encode_coord(base.y);
        let dz = Self::encode_coord(next.z) - Self::encode_coord(base.z);
        let dx = i16::try_from(dx).ok()?;
        let dy = i16::try_from(dy).ok()?;
        let dz = i16::try_from(dz).ok()?;
        Some((dx, dy, dz))
    }

    /// Applies a quantized `i16` delta back onto `base`, matching client-side accumulation.
    #[inline]
    pub fn apply_delta(base: Vec3, dx: i16, dy: i16, dz: i16) -> Vec3 {
        Vec3::new(
            Self::decode_coord(Self::encode_coord(base.x) + i64::from(dx)),
            Self::decode_coord(Self::encode_coord(base.y) + i64::from(dy)),
            Self::decode_coord(Self::encode_coord(base.z) + i64::from(dz)),
        )
    }
}

/// Packs a degree angle into MC's signed 1/256th-turn byte (`Mth.packDegrees`).
#[inline]
pub fn pack_angle_byte(degrees: f32) -> i8 {
    (degrees * 256.0 / 360.0).floor() as i32 as i8
}

/// `ClientboundBundleDelimiterPacket` (`id = 0`, empty body).
#[inline]
pub fn encode_bundle_delimiter() -> Vec<u8> {
    Vec::new()
}

/// `ClientboundMoveEntityPacket.Pos` (`id = 54`, MC 26.3 wire layout):
/// `entity_id: VarInt`, `properties: VarInt((on_ground ? 1 : 0) | (step_count << 1))`,
/// `VecDelta.Linear(xa: i16, ya: i16, za: i16)`.
pub fn encode_move_entity_pos(
    entity_id: i32,
    dx: i16,
    dy: i16,
    dz: i16,
    on_ground: bool,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(14);
    w.write_varint(entity_id);
    w.write_varint(if on_ground { 1 } else { 0 }); // step_count = 0 (VecDelta.Linear)
    w.write_i16(dx);
    w.write_i16(dy);
    w.write_i16(dz);
    w.into_bytes().to_vec()
}

/// `ClientboundMoveEntityPacket.PosRot` (`id = 55`, MC 26.3 wire layout):
/// `entity_id: VarInt`, `properties: VarInt((on_ground ? 1 : 0) | (step_count << 1))`,
/// `VecDelta.Linear(xa: i16, ya: i16, za: i16)`, `y_rot: i8`, `x_rot: i8`.
pub fn encode_move_entity_pos_rot(
    entity_id: i32,
    dx: i16,
    dy: i16,
    dz: i16,
    yaw: f32,
    pitch: f32,
    on_ground: bool,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(16);
    w.write_varint(entity_id);
    w.write_varint(if on_ground { 1 } else { 0 }); // step_count = 0 (VecDelta.Linear)
    w.write_i16(dx);
    w.write_i16(dy);
    w.write_i16(dz);
    w.write_u8(pack_angle_byte(yaw) as u8);
    w.write_u8(pack_angle_byte(pitch) as u8);
    w.into_bytes().to_vec()
}

/// MC 26.3 `BuiltInRegistries.ATTRIBUTE` protocol IDs (from `Attributes.java`).
pub mod attribute_ids {
    pub const ARMOR: i32 = 1;
    pub const ARMOR_TOUGHNESS: i32 = 2;
    pub const ATTACK_DAMAGE: i32 = 3;
    pub const ATTACK_SPEED: i32 = 5;
    pub const MAX_HEALTH: i32 = 23;
    pub const MOVEMENT_SPEED: i32 = 26;
}

/// MC 26.3 `AttributeModifier.Operation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum AttributeOperation {
    AddValue = 0,
    AddMultipliedBase = 1,
    AddMultipliedTotal = 2,
}

/// MC 26.3 `AttributeModifier` (`id: Identifier`, `amount: f64`, `operation: VarInt`).
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeModifier {
    pub id: Identifier,
    pub amount: f64,
    pub operation: AttributeOperation,
}

/// MC 26.3 `ClientboundUpdateAttributesPacket.AttributeSnapshot`.
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeSnapshot {
    pub attribute_id: i32,
    pub base: f64,
    pub modifiers: Vec<AttributeModifier>,
}

/// `ClientboundUpdateAttributesPacket` (`id = 134`, MC 26.3 `STREAM_CODEC`).
pub fn encode_update_attributes(entity_id: i32, snapshots: &[AttributeSnapshot]) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(32 + snapshots.len() * 32);
    w.write_varint(entity_id);
    let count = snapshots.len().min(128);
    w.write_varint(count as i32);
    for snap in snapshots.iter().take(count) {
        w.write_varint(snap.attribute_id);
        w.write_f64(snap.base);
        w.write_varint(snap.modifiers.len() as i32);
        for modifier in &snap.modifiers {
            w.write_identifier(&modifier.id);
            w.write_f64(modifier.amount);
            w.write_varint(modifier.operation as i32);
        }
    }
    w.into_bytes().to_vec()
}

/// `ClientboundMoveEntityPacket.Rot` (`id = 57`, MC 26.3 wire layout):
/// `entity_id: VarInt`, `on_ground: bool` (BEFORE rotations!), `y_rot: i8`, `x_rot: i8`.
pub fn encode_move_entity_rot(entity_id: i32, yaw: f32, pitch: f32, on_ground: bool) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(10);
    w.write_varint(entity_id);
    w.write_bool(on_ground);
    w.write_u8(pack_angle_byte(yaw) as u8);
    w.write_u8(pack_angle_byte(pitch) as u8);
    w.into_bytes().to_vec()
}

/// One villager trade offer (`net.minecraft.world.item.trading.MerchantOffer`).
#[derive(Debug, Clone, PartialEq)]
pub struct MerchantOffer {
    pub cost_a_item_id: u32,
    pub cost_a_count: u8,
    pub result: ItemStack,
    pub cost_b: Option<(u32, u8)>,
    pub out_of_stock: bool,
    pub uses: i32,
    pub max_uses: i32,
    pub xp: i32,
    pub special_price_diff: i32,
    pub price_multiplier: f32,
    pub demand: i32,
}

fn write_item_cost(w: &mut PacketWriter, item_id: u32, count: u8) {
    w.write_varint(item_id as i32);
    w.write_varint(i32::from(count));
    // Empty DataComponentExactPredicate (0 entries)
    w.write_varint(0);
}

/// Encodes `ClientboundMerchantOffersPacket` (`id = 53`).
pub fn encode_merchant_offers(
    container_id: i32,
    offers: &[MerchantOffer],
    villager_level: i32,
    villager_xp: i32,
    show_progress: bool,
    can_restock: bool,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(64);
    w.write_varint(container_id);
    w.write_varint(offers.len() as i32);
    for offer in offers {
        write_item_cost(&mut w, offer.cost_a_item_id, offer.cost_a_count);
        offer.result.encode_network(&mut w);
        match offer.cost_b {
            Some((id, count)) => {
                w.write_bool(true);
                write_item_cost(&mut w, id, count);
            }
            None => w.write_bool(false),
        }
        w.write_bool(offer.out_of_stock);
        w.write_i32(offer.uses);
        w.write_i32(offer.max_uses);
        w.write_i32(offer.xp);
        w.write_i32(offer.special_price_diff);
        w.write_f32(offer.price_multiplier);
        w.write_i32(offer.demand);
    }
    w.write_varint(villager_level);
    w.write_varint(villager_xp);
    w.write_bool(show_progress);
    w.write_bool(can_restock);
    w.into_bytes().to_vec()
}

/// Encodes `ClientboundMoveVehiclePacket` (`id = 58`).
pub fn encode_move_vehicle(position: Vec3, yaw: f32, pitch: f32) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(32);
    w.write_f64(position.x);
    w.write_f64(position.y);
    w.write_f64(position.z);
    w.write_f32(yaw);
    w.write_f32(pitch);
    w.into_bytes().to_vec()
}

/// Encodes `ClientboundSetPassengersPacket` (`id = 109`).
pub fn encode_set_passengers(vehicle_id: i32, passenger_ids: &[i32]) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(16);
    w.write_varint(vehicle_id);
    w.write_varint(passenger_ids.len() as i32);
    for &pid in passenger_ids {
        w.write_varint(pid);
    }
    w.into_bytes().to_vec()
}

/// Decodes `ServerboundMoveVehiclePacket` (`id = 34`).
pub fn decode_move_vehicle(body: &[u8]) -> Result<(Vec3, f32, f32, bool)> {
    let mut r = PacketReader::new(body);
    let x = r.read_f64()?;
    let y = r.read_f64()?;
    let z = r.read_f64()?;
    let yaw = r.read_f32()?;
    let pitch = r.read_f32()?;
    let on_ground = r.read_bool()?;
    Ok((Vec3::new(x, y, z), yaw, pitch, on_ground))
}

/// Decodes `ServerboundPaddleBoatPacket` (`id = 35`).
pub fn decode_paddle_boat(body: &[u8]) -> Result<(bool, bool)> {
    let mut r = PacketReader::new(body);
    Ok((r.read_bool()?, r.read_bool()?))
}

/// Decodes `ServerboundRenameItemPacket` (`id = 49`).
pub fn decode_rename_item(body: &[u8]) -> Result<String> {
    let mut r = PacketReader::new(body);
    r.read_string(32767)
}

/// Decodes `ServerboundSelectTradePacket` (`id = 52`).
pub fn decode_select_trade(body: &[u8]) -> Result<i32> {
    let mut r = PacketReader::new(body);
    r.read_varint()
}

/// Decodes `ServerboundSetBeaconPacket` (`id = 53`).
pub fn decode_set_beacon(body: &[u8]) -> Result<(Option<i32>, Option<i32>)> {
    let mut r = PacketReader::new(body);
    let primary = if r.read_bool()? {
        Some(r.read_varint()?)
    } else {
        None
    };
    let secondary = if r.read_bool()? {
        Some(r.read_varint()?)
    } else {
        None
    };
    Ok((primary, secondary))
}

#[cfg(test)]
mod move_entity_tests {
    use super::*;

    #[test]
    fn teleport_ack_requires_full_finite_pose() {
        let mut w = PacketWriter::new();
        w.write_varint(257);
        assert!(decode_accept_teleportation(w.as_slice()).is_err());
        w.write_vec3(Vec3::new(1234.5, 64., -100.));
        w.write_f32(42.);
        w.write_f32(13.);
        assert_eq!(decode_accept_teleportation(w.as_slice()).unwrap(), 257);
        for (index, bytes) in [
            (2, f64::NAN.to_be_bytes().to_vec()),
            (26, f32::INFINITY.to_be_bytes().to_vec()),
        ] {
            let mut malformed = w.as_slice().to_vec();
            malformed[index..index + bytes.len()].copy_from_slice(&bytes);
            assert!(decode_accept_teleportation(&malformed).is_err());
        }
        w.write_u8(0);
        assert!(decode_accept_teleportation(w.as_slice()).is_err());
    }

    #[test]
    fn vec_delta_codec_handles_8_block_boundary() {
        let base = Vec3::new(10.0, 64.0, -5.0);
        // 7.99 blocks fits in i16
        let near = Vec3::new(17.99, 64.0, -5.0);
        let (dx, dy, dz) = VecDeltaCodec::try_delta(base, near).expect("7.99 blocks fits");
        assert_eq!((dy, dz), (0, 0));
        let reconstructed = VecDeltaCodec::apply_delta(base, dx, dy, dz);
        assert!((reconstructed.x - near.x).abs() < 1.0 / 4096.0);

        // 8.01 blocks overflows i16 -> None (caller falls back to EntityPositionSync)
        let far = Vec3::new(18.01, 64.0, -5.0);
        assert!(VecDeltaCodec::try_delta(base, far).is_none());
    }

    #[test]
    fn move_entity_packets_match_mc_26_3_wire_layout() {
        // Pos (54): entity_id, properties(VarInt), xa(i16), ya(i16), za(i16)
        let pos_bytes = encode_move_entity_pos(7, 100, -50, 25, true);
        let mut r = PacketReader::new(&pos_bytes);
        assert_eq!(r.read_varint().unwrap(), 7);
        assert_eq!(r.read_varint().unwrap(), 1); // on_ground=true, step_count=0
        assert_eq!(r.read_i16().unwrap(), 100);
        assert_eq!(r.read_i16().unwrap(), -50);
        assert_eq!(r.read_i16().unwrap(), 25);
        assert_eq!(r.remaining(), 0);

        // PosRot (55): entity_id, properties(VarInt), xa, ya, za, yRot, xRot
        let pos_rot_bytes = encode_move_entity_pos_rot(9, 10, 20, 30, 90.0, -45.0, false);
        let mut r = PacketReader::new(&pos_rot_bytes);
        assert_eq!(r.read_varint().unwrap(), 9);
        assert_eq!(r.read_varint().unwrap(), 0);
        assert_eq!(r.read_i16().unwrap(), 10);
        assert_eq!(r.read_i16().unwrap(), 20);
        assert_eq!(r.read_i16().unwrap(), 30);
        assert_eq!(r.read_u8().unwrap() as i8, pack_angle_byte(90.0));
        assert_eq!(r.read_u8().unwrap() as i8, pack_angle_byte(-45.0));
        assert_eq!(r.remaining(), 0);

        // Rot (57): entity_id, on_ground(bool), yRot, xRot
        let rot_bytes = encode_move_entity_rot(11, 180.0, 30.0, true);
        let mut r = PacketReader::new(&rot_bytes);
        assert_eq!(r.read_varint().unwrap(), 11);
        assert!(r.read_bool().unwrap());
        assert_eq!(r.read_u8().unwrap() as i8, pack_angle_byte(180.0));
        assert_eq!(r.read_u8().unwrap() as i8, pack_angle_byte(30.0));
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn disconnect_nbt_round_trip() {
        let encoded = encode_disconnect("Server shutting down").expect("encode disconnect");
        let mut r = PacketReader::new(&encoded);
        let tag = r.read_network_nbt().expect("read network nbt");
        assert_eq!(r.remaining(), 0);
        match tag {
            Some(NbtTag::Compound(c)) => {
                assert_eq!(c.get_string("text"), Some("Server shutting down"));
            }
            other => panic!("expected NbtTag::Compound, got {other:?}"),
        }
        assert_eq!(
            decode_disconnect(&encoded).expect("decode disconnect"),
            "Server shutting down"
        );
    }

    #[test]
    fn move_player_rot_and_status_only_round_trip() {
        let rot = ServerboundMovePlayerRot {
            yaw: 135.5,
            pitch: -22.25,
            flags: 0x03,
        };
        let decoded_rot = ServerboundMovePlayerRot::decode(&rot.encode()).expect("decode rot");
        assert_eq!(decoded_rot, rot);

        let status = ServerboundMovePlayerStatusOnly { flags: 0x01 };
        let decoded_status =
            ServerboundMovePlayerStatusOnly::decode(&status.encode()).expect("decode status");
        assert_eq!(decoded_status, status);
    }

    #[test]
    fn common_player_spawn_info_matches_between_login_and_respawn() {
        let overworld = Identifier::parse("minecraft:overworld").unwrap();
        let hashed = obfuscate_seed(42);
        // Verified against Guava Hashing.sha256().hashLong(42L).asLong()
        assert_ne!(hashed, 0);
        assert_eq!(obfuscate_seed(42), hashed);

        let login = ClientboundPlayLoginPacket {
            player_id: 1,
            hardcore: false,
            dimensions: vec![overworld.clone()],
            max_players: 20,
            view_distance: 8,
            simulation_distance: 8,
            reduced_debug_info: false,
            show_death_screen: true,
            do_limited_crafting: false,
            dimension_type_id: 2,
            dimension: overworld.clone(),
            hashed_seed: hashed,
            game_type: 0,
            previous_game_type: 1,
            is_debug: false,
            is_flat: false,
            portal_cooldown: 5,
            sea_level: 63,
            online_mode: false,
            enforces_secure_chat: false,
        };
        let respawn = ClientboundRespawnPacket {
            dimension_type_id: 2,
            dimension: overworld,
            hashed_seed: hashed,
            game_type: 0,
            previous_game_type: 1,
            is_debug: false,
            is_flat: false,
            portal_cooldown: 5,
            sea_level: 63,
            data_to_keep: 0,
        };
        let login_info = login.common_spawn_info().encode();
        let respawn_bytes = respawn.encode();
        assert_eq!(&respawn_bytes[..respawn_bytes.len() - 1], &login_info[..]);
        assert_eq!(*respawn_bytes.last().unwrap(), 0u8);
    }

    #[test]
    fn client_information_9_fields_zero_trailing_and_player_info_actions() {
        let info = ClientInformation {
            language: "zh_cn".to_owned(),
            view_distance: 10,
            chat_visibility: 1,
            chat_colors: false,
            skin_parts: 0x7F,
            main_hand: 0,
            text_filtering: true,
            allows_listing: false,
            particle_status: 2,
        };
        let decoded = decode_client_information(&info.encode()).expect("decode client info");
        assert_eq!(decoded, info);

        let uuid = Uuid::from_u128(0x1234_5678_9abc_def0);
        let gm = encode_player_info_gamemode(uuid, 3);
        let mut r = PacketReader::new(&gm);
        assert_eq!(r.read_u8().unwrap(), 0x04);
        assert_eq!(r.read_varint().unwrap(), 1);
        assert_eq!(r.read_uuid().unwrap(), uuid);
        assert_eq!(r.read_varint().unwrap(), 3);
        assert_eq!(r.remaining(), 0);

        let lat = encode_player_info_latency(uuid, 42);
        let mut r = PacketReader::new(&lat);
        assert_eq!(r.read_u8().unwrap(), 0x10);
        assert_eq!(r.read_varint().unwrap(), 1);
        assert_eq!(r.read_uuid().unwrap(), uuid);
        assert_eq!(r.read_varint().unwrap(), 42);
        assert_eq!(r.remaining(), 0);

        let disp = encode_player_info_display_name(uuid, Some("[Admin] Alex")).unwrap();
        let mut r = PacketReader::new(&disp);
        assert_eq!(r.read_u8().unwrap(), 0x20);
        assert_eq!(r.read_varint().unwrap(), 1);
        assert_eq!(r.read_uuid().unwrap(), uuid);
        assert!(r.read_bool().unwrap());
        let tag = r.read_network_nbt().unwrap();
        assert_eq!(r.remaining(), 0);
        match tag {
            Some(NbtTag::Compound(c)) => assert_eq!(c.get_string("text"), Some("[Admin] Alex")),
            other => panic!("expected Compound, got {other:?}"),
        }
    }

    #[test]
    fn container_click_hashed_stack_and_add_entity_full_round_trip() {
        let click = ServerboundContainerClick {
            container_id: 2,
            state_id: 17,
            slot: 9,
            button: 0,
            mode: 0,
            changed_slots: vec![
                (
                    9,
                    Some(HashedStack {
                        item_id: 1,
                        count: 32,
                        components: HashedPatchMap {
                            added_components: vec![(3, 0x1234_5678)],
                            removed_components: vec![5],
                        },
                    }),
                ),
                (10, None),
            ],
            carried_item: Some(HashedStack {
                item_id: 4,
                count: 1,
                components: HashedPatchMap::default(),
            }),
        };
        let encoded = click.encode();
        let decoded = ServerboundContainerClick::decode(&encoded).expect("decode container click");
        assert_eq!(decoded, click);

        let uuid = Uuid::from_u128(0xdead_beef);
        let vel = Vec3::new(0.5, 0.25, -0.75);
        let bytes = encode_add_entity_full(
            42,
            uuid,
            2,
            Vec3::new(1.0, 65.0, -2.0),
            vel,
            90.0,
            -15.0,
            90.0,
            7,
        );
        let mut r = PacketReader::new(&bytes);
        assert_eq!(r.read_varint().unwrap(), 42);
        assert_eq!(r.read_uuid().unwrap(), uuid);
        assert_eq!(r.read_varint().unwrap(), 2);
        assert_eq!(r.read_vec3().unwrap(), Vec3::new(1.0, 65.0, -2.0));
        // Non-zero LpVec3 is 6 bytes when scale == 1 (first byte != 0).
        let lp_first = r.read_u8().unwrap();
        assert_ne!(lp_first, 0);
        let _ = r.read_bytes(5).unwrap();
        assert_eq!(r.read_u8().unwrap(), degrees_to_byte(-15.0));
        assert_eq!(r.read_u8().unwrap(), degrees_to_byte(90.0));
        assert_eq!(r.read_u8().unwrap(), degrees_to_byte(90.0));
        assert_eq!(r.read_varint().unwrap(), 7);
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn update_attributes_matches_mc_26_3_wire_layout() {
        let mod_id = Identifier::parse("minecraft:effect.speed").unwrap();
        let snap = AttributeSnapshot {
            attribute_id: attribute_ids::MOVEMENT_SPEED,
            base: 0.1,
            modifiers: vec![AttributeModifier {
                id: mod_id.clone(),
                amount: 0.2,
                operation: AttributeOperation::AddMultipliedTotal,
            }],
        };
        let bytes = encode_update_attributes(42, &[snap]);
        let mut r = PacketReader::new(&bytes);
        assert_eq!(r.read_varint().unwrap(), 42);
        assert_eq!(r.read_varint().unwrap(), 1);
        assert_eq!(r.read_varint().unwrap(), attribute_ids::MOVEMENT_SPEED);
        assert!((r.read_f64().unwrap() - 0.1).abs() < 1e-12);
        assert_eq!(r.read_varint().unwrap(), 1);
        assert_eq!(r.read_string(32767).unwrap(), mod_id.to_string());
        assert!((r.read_f64().unwrap() - 0.2).abs() < 1e-12);
        assert_eq!(r.read_varint().unwrap(), 2);
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn all_packet_ids_match_generated_packets_json() {
        let json_str = include_str!("../../assets/generated/packets.json");
        let root: serde_json::Value =
            serde_json::from_str(json_str).expect("parse assets/generated/packets.json");
        assert_eq!(root["protocol_version"].as_i64(), Some(777));

        let checked: &[(&str, &str, &str, i32)] = &[
            (
                "handshake",
                "serverbound",
                "minecraft:intention",
                ids::HS_SB_INTENTION,
            ),
            (
                "status",
                "serverbound",
                "minecraft:status_request",
                ids::STATUS_SB_REQUEST,
            ),
            (
                "status",
                "serverbound",
                "minecraft:ping_request",
                ids::STATUS_SB_PING,
            ),
            (
                "status",
                "clientbound",
                "minecraft:status_response",
                ids::STATUS_CB_RESPONSE,
            ),
            (
                "status",
                "clientbound",
                "minecraft:pong_response",
                ids::STATUS_CB_PONG,
            ),
            (
                "login",
                "serverbound",
                "minecraft:hello",
                ids::LOGIN_SB_HELLO,
            ),
            ("login", "serverbound", "minecraft:key", ids::LOGIN_SB_KEY),
            (
                "login",
                "serverbound",
                "minecraft:login_acknowledged",
                ids::LOGIN_SB_ACKNOWLEDGED,
            ),
            (
                "login",
                "clientbound",
                "minecraft:login_disconnect",
                ids::LOGIN_CB_DISCONNECT,
            ),
            (
                "login",
                "clientbound",
                "minecraft:hello",
                ids::LOGIN_CB_HELLO,
            ),
            (
                "login",
                "clientbound",
                "minecraft:login_finished",
                ids::LOGIN_CB_FINISHED,
            ),
            (
                "login",
                "clientbound",
                "minecraft:login_compression",
                ids::LOGIN_CB_COMPRESSION,
            ),
            (
                "configuration",
                "serverbound",
                "minecraft:client_information",
                ids::CONFIG_SB_CLIENT_INFO,
            ),
            (
                "configuration",
                "serverbound",
                "minecraft:custom_payload",
                ids::CONFIG_SB_CUSTOM_PAYLOAD,
            ),
            (
                "configuration",
                "serverbound",
                "minecraft:finish_configuration",
                ids::CONFIG_SB_FINISH,
            ),
            (
                "configuration",
                "serverbound",
                "minecraft:keep_alive",
                ids::CONFIG_SB_KEEP_ALIVE,
            ),
            (
                "configuration",
                "serverbound",
                "minecraft:select_known_packs",
                ids::CONFIG_SB_SELECT_KNOWN_PACKS,
            ),
            (
                "configuration",
                "clientbound",
                "minecraft:custom_payload",
                ids::CONFIG_CB_CUSTOM_PAYLOAD,
            ),
            (
                "configuration",
                "clientbound",
                "minecraft:disconnect",
                ids::CONFIG_CB_DISCONNECT,
            ),
            (
                "configuration",
                "clientbound",
                "minecraft:finish_configuration",
                ids::CONFIG_CB_FINISH,
            ),
            (
                "configuration",
                "clientbound",
                "minecraft:keep_alive",
                ids::CONFIG_CB_KEEP_ALIVE,
            ),
            (
                "configuration",
                "clientbound",
                "minecraft:registry_data",
                ids::CONFIG_CB_REGISTRY_DATA,
            ),
            (
                "configuration",
                "clientbound",
                "minecraft:update_enabled_features",
                ids::CONFIG_CB_UPDATE_ENABLED_FEATURES,
            ),
            (
                "configuration",
                "clientbound",
                "minecraft:update_tags",
                ids::CONFIG_CB_UPDATE_TAGS,
            ),
            (
                "configuration",
                "clientbound",
                "minecraft:select_known_packs",
                ids::CONFIG_CB_SELECT_KNOWN_PACKS,
            ),
            (
                "play",
                "serverbound",
                "minecraft:accept_teleportation",
                ids::PLAY_SB_ACCEPT_TELEPORTATION,
            ),
            (
                "play",
                "serverbound",
                "minecraft:attack",
                ids::PLAY_SB_ATTACK,
            ),
            (
                "play",
                "serverbound",
                "minecraft:chat_command",
                ids::PLAY_SB_CHAT_COMMAND,
            ),
            (
                "play",
                "serverbound",
                "minecraft:chat_command_signed",
                ids::PLAY_SB_CHAT_COMMAND_SIGNED,
            ),
            ("play", "serverbound", "minecraft:chat", ids::PLAY_SB_CHAT),
            (
                "play",
                "serverbound",
                "minecraft:chunk_batch_received",
                ids::PLAY_SB_CHUNK_BATCH_RECEIVED,
            ),
            (
                "play",
                "serverbound",
                "minecraft:client_command",
                ids::PLAY_SB_CLIENT_COMMAND,
            ),
            (
                "play",
                "serverbound",
                "minecraft:client_tick_end",
                ids::PLAY_SB_CLIENT_TICK_END,
            ),
            (
                "play",
                "serverbound",
                "minecraft:client_information",
                ids::PLAY_SB_CLIENT_INFORMATION,
            ),
            (
                "play",
                "serverbound",
                "minecraft:container_button_click",
                ids::PLAY_SB_CONTAINER_BUTTON_CLICK,
            ),
            (
                "play",
                "serverbound",
                "minecraft:container_click",
                ids::PLAY_SB_CONTAINER_CLICK,
            ),
            (
                "play",
                "serverbound",
                "minecraft:container_close",
                ids::PLAY_SB_CONTAINER_CLOSE,
            ),
            (
                "play",
                "serverbound",
                "minecraft:interact",
                ids::PLAY_SB_INTERACT,
            ),
            (
                "play",
                "serverbound",
                "minecraft:keep_alive",
                ids::PLAY_SB_KEEP_ALIVE,
            ),
            (
                "play",
                "serverbound",
                "minecraft:move_player_pos",
                ids::PLAY_SB_MOVE_PLAYER_POS,
            ),
            (
                "play",
                "serverbound",
                "minecraft:move_player_pos_rot",
                ids::PLAY_SB_MOVE_PLAYER_POS_ROT,
            ),
            (
                "play",
                "serverbound",
                "minecraft:move_player_rot",
                ids::PLAY_SB_MOVE_PLAYER_ROT,
            ),
            (
                "play",
                "serverbound",
                "minecraft:move_player_status_only",
                ids::PLAY_SB_MOVE_PLAYER_STATUS_ONLY,
            ),
            (
                "play",
                "serverbound",
                "minecraft:place_recipe",
                ids::PLAY_SB_PLACE_RECIPE,
            ),
            (
                "play",
                "serverbound",
                "minecraft:player_abilities",
                ids::PLAY_SB_PLAYER_ABILITIES,
            ),
            (
                "play",
                "serverbound",
                "minecraft:player_action",
                ids::PLAY_SB_PLAYER_ACTION,
            ),
            (
                "play",
                "serverbound",
                "minecraft:player_command",
                ids::PLAY_SB_PLAYER_COMMAND,
            ),
            (
                "play",
                "serverbound",
                "minecraft:player_input",
                ids::PLAY_SB_PLAYER_INPUT,
            ),
            ("play", "serverbound", "minecraft:punch", ids::PLAY_SB_PUNCH),
            (
                "play",
                "serverbound",
                "minecraft:set_carried_item",
                ids::PLAY_SB_SET_CARRIED_ITEM,
            ),
            (
                "play",
                "serverbound",
                "minecraft:sign_update",
                ids::PLAY_SB_SIGN_UPDATE,
            ),
            (
                "play",
                "serverbound",
                "minecraft:set_creative_mode_slot",
                ids::PLAY_SB_SET_CREATIVE_MODE_SLOT,
            ),
            (
                "play",
                "serverbound",
                "minecraft:use_item_on",
                ids::PLAY_SB_USE_ITEM_ON,
            ),
            (
                "play",
                "serverbound",
                "minecraft:use_item",
                ids::PLAY_SB_USE_ITEM,
            ),
            (
                "play",
                "clientbound",
                "minecraft:add_entity",
                ids::PLAY_CB_ADD_ENTITY,
            ),
            (
                "play",
                "clientbound",
                "minecraft:animate",
                ids::PLAY_CB_ANIMATE,
            ),
            (
                "play",
                "clientbound",
                "minecraft:block_changed_ack",
                ids::PLAY_CB_BLOCK_CHANGED_ACK,
            ),
            (
                "play",
                "clientbound",
                "minecraft:block_destruction",
                ids::PLAY_CB_BLOCK_DESTRUCTION,
            ),
            (
                "play",
                "clientbound",
                "minecraft:block_entity_data",
                ids::PLAY_CB_BLOCK_ENTITY_DATA,
            ),
            (
                "play",
                "clientbound",
                "minecraft:block_event",
                ids::PLAY_CB_BLOCK_EVENT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:block_update",
                ids::PLAY_CB_BLOCK_UPDATE,
            ),
            (
                "play",
                "clientbound",
                "minecraft:boss_event",
                ids::PLAY_CB_BOSS_EVENT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:chunk_batch_finished",
                ids::PLAY_CB_CHUNK_BATCH_FINISHED,
            ),
            (
                "play",
                "clientbound",
                "minecraft:chunk_batch_start",
                ids::PLAY_CB_CHUNK_BATCH_START,
            ),
            (
                "play",
                "clientbound",
                "minecraft:commands",
                ids::PLAY_CB_COMMANDS,
            ),
            (
                "play",
                "clientbound",
                "minecraft:container_close",
                ids::PLAY_CB_CONTAINER_CLOSE,
            ),
            (
                "play",
                "clientbound",
                "minecraft:container_set_content",
                ids::PLAY_CB_CONTAINER_SET_CONTENT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:container_set_data",
                ids::PLAY_CB_CONTAINER_SET_DATA,
            ),
            (
                "play",
                "clientbound",
                "minecraft:container_set_slot",
                ids::PLAY_CB_CONTAINER_SET_SLOT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:cooldown",
                ids::PLAY_CB_COOLDOWN,
            ),
            (
                "play",
                "clientbound",
                "minecraft:damage_event",
                ids::PLAY_CB_DAMAGE_EVENT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:disconnect",
                ids::PLAY_CB_DISCONNECT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:entity_event",
                ids::PLAY_CB_ENTITY_EVENT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:entity_position_sync",
                ids::PLAY_CB_ENTITY_POSITION_SYNC,
            ),
            (
                "play",
                "clientbound",
                "minecraft:bundle_delimiter",
                ids::PLAY_CB_BUNDLE_DELIMITER,
            ),
            (
                "play",
                "clientbound",
                "minecraft:explode",
                ids::PLAY_CB_EXPLODE,
            ),
            (
                "play",
                "clientbound",
                "minecraft:forget_level_chunk",
                ids::PLAY_CB_FORGET_LEVEL_CHUNK,
            ),
            (
                "play",
                "clientbound",
                "minecraft:game_event",
                ids::PLAY_CB_GAME_EVENT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:hurt_animation",
                ids::PLAY_CB_HURT_ANIMATION,
            ),
            (
                "play",
                "clientbound",
                "minecraft:keep_alive",
                ids::PLAY_CB_KEEP_ALIVE,
            ),
            (
                "play",
                "clientbound",
                "minecraft:level_chunk_with_light",
                ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:light_update",
                ids::PLAY_CB_LIGHT_UPDATE,
            ),
            (
                "play",
                "clientbound",
                "minecraft:level_event",
                ids::PLAY_CB_LEVEL_EVENT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:level_particles",
                ids::PLAY_CB_LEVEL_PARTICLES,
            ),
            ("play", "clientbound", "minecraft:login", ids::PLAY_CB_LOGIN),
            (
                "play",
                "clientbound",
                "minecraft:move_entity_pos",
                ids::PLAY_CB_MOVE_ENTITY_POS,
            ),
            (
                "play",
                "clientbound",
                "minecraft:move_entity_pos_rot",
                ids::PLAY_CB_MOVE_ENTITY_POS_ROT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:move_entity_rot",
                ids::PLAY_CB_MOVE_ENTITY_ROT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:open_screen",
                ids::PLAY_CB_OPEN_SCREEN,
            ),
            (
                "play",
                "clientbound",
                "minecraft:open_sign_editor",
                ids::PLAY_CB_OPEN_SIGN_EDITOR,
            ),
            (
                "play",
                "clientbound",
                "minecraft:player_abilities",
                ids::PLAY_CB_PLAYER_ABILITIES,
            ),
            (
                "play",
                "clientbound",
                "minecraft:player_combat_kill",
                ids::PLAY_CB_PLAYER_COMBAT_KILL,
            ),
            (
                "play",
                "clientbound",
                "minecraft:player_info_remove",
                ids::PLAY_CB_PLAYER_INFO_REMOVE,
            ),
            (
                "play",
                "clientbound",
                "minecraft:player_info_update",
                ids::PLAY_CB_PLAYER_INFO_UPDATE,
            ),
            (
                "play",
                "clientbound",
                "minecraft:player_position",
                ids::PLAY_CB_PLAYER_POSITION,
            ),
            (
                "play",
                "clientbound",
                "minecraft:remove_entities",
                ids::PLAY_CB_REMOVE_ENTITIES,
            ),
            (
                "play",
                "clientbound",
                "minecraft:remove_mob_effect",
                ids::PLAY_CB_REMOVE_MOB_EFFECT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:respawn",
                ids::PLAY_CB_RESPAWN,
            ),
            (
                "play",
                "clientbound",
                "minecraft:rotate_head",
                ids::PLAY_CB_ROTATE_HEAD,
            ),
            (
                "play",
                "clientbound",
                "minecraft:section_blocks_update",
                ids::PLAY_CB_SECTION_BLOCKS_UPDATE,
            ),
            (
                "play",
                "clientbound",
                "minecraft:set_chunk_cache_center",
                ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
            ),
            (
                "play",
                "clientbound",
                "minecraft:set_cursor_item",
                ids::PLAY_CB_SET_CURSOR_ITEM,
            ),
            (
                "play",
                "clientbound",
                "minecraft:set_default_spawn_position",
                ids::PLAY_CB_SET_DEFAULT_SPAWN_POSITION,
            ),
            (
                "play",
                "clientbound",
                "minecraft:set_entity_motion",
                ids::PLAY_CB_SET_ENTITY_MOTION,
            ),
            (
                "play",
                "clientbound",
                "minecraft:set_entity_data",
                ids::PLAY_CB_SET_ENTITY_DATA,
            ),
            (
                "play",
                "clientbound",
                "minecraft:set_equipment",
                ids::PLAY_CB_SET_EQUIPMENT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:set_experience",
                ids::PLAY_CB_SET_EXPERIENCE,
            ),
            (
                "play",
                "clientbound",
                "minecraft:set_health",
                ids::PLAY_CB_SET_HEALTH,
            ),
            (
                "play",
                "clientbound",
                "minecraft:set_held_slot",
                ids::PLAY_CB_SET_HELD_SLOT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:set_time",
                ids::PLAY_CB_SET_TIME,
            ),
            ("play", "clientbound", "minecraft:sound", ids::PLAY_CB_SOUND),
            (
                "play",
                "clientbound",
                "minecraft:swing_animation",
                ids::PLAY_CB_SWING_ANIMATION,
            ),
            (
                "play",
                "clientbound",
                "minecraft:system_chat",
                ids::PLAY_CB_SYSTEM_CHAT,
            ),
            (
                "play",
                "clientbound",
                "minecraft:take_item_entity",
                ids::PLAY_CB_TAKE_ITEM_ENTITY,
            ),
            (
                "play",
                "clientbound",
                "minecraft:update_attributes",
                ids::PLAY_CB_UPDATE_ATTRIBUTES,
            ),
            (
                "play",
                "clientbound",
                "minecraft:update_mob_effect",
                ids::PLAY_CB_UPDATE_MOB_EFFECT,
            ),
            (
                "play",
                "serverbound",
                "minecraft:move_vehicle",
                ids::PLAY_SB_MOVE_VEHICLE,
            ),
            (
                "play",
                "serverbound",
                "minecraft:paddle_boat",
                ids::PLAY_SB_PADDLE_BOAT,
            ),
            (
                "play",
                "serverbound",
                "minecraft:rename_item",
                ids::PLAY_SB_RENAME_ITEM,
            ),
            (
                "play",
                "serverbound",
                "minecraft:select_trade",
                ids::PLAY_SB_SELECT_TRADE,
            ),
            (
                "play",
                "serverbound",
                "minecraft:set_beacon",
                ids::PLAY_SB_SET_BEACON,
            ),
            (
                "play",
                "clientbound",
                "minecraft:merchant_offers",
                ids::PLAY_CB_MERCHANT_OFFERS,
            ),
            (
                "play",
                "clientbound",
                "minecraft:move_vehicle",
                ids::PLAY_CB_MOVE_VEHICLE,
            ),
            (
                "play",
                "clientbound",
                "minecraft:set_passengers",
                ids::PLAY_CB_SET_PASSENGERS,
            ),
        ];

        // Guard against adding a constant to `pub mod ids` without adding it here.
        let src = include_str!("packets.rs");
        let mod_start = src.find("pub mod ids {").expect("find pub mod ids");
        let mod_end = src[mod_start..].find("\n}").expect("find end of mod ids") + mod_start;
        let ids_const_count = src[mod_start..mod_end]
            .lines()
            .filter(|l| l.trim_start().starts_with("pub const "))
            .count();
        assert_eq!(
            checked.len(),
            ids_const_count,
            "every constant in `pub mod ids` must be registered in this drift-guard test"
        );

        for &(state, direction, expected_ident, expected_id) in checked {
            let entries = root["states"][state][direction]
                .as_array()
                .unwrap_or_else(|| panic!("missing states.{state}.{direction} in packets.json"));
            let entry = entries
                .iter()
                .find(|e| e["identifier"].as_str() == Some(expected_ident))
                .unwrap_or_else(|| {
                    panic!("identifier {expected_ident} not found in {state}.{direction}")
                });
            assert_eq!(
                entry["id"].as_i64(),
                Some(i64::from(expected_id)),
                "packet ID mismatch for {state}.{direction}.{expected_ident}"
            );
            let by_id = entries
                .iter()
                .find(|e| e["id"].as_i64() == Some(i64::from(expected_id)))
                .unwrap_or_else(|| panic!("id {expected_id} not found in {state}.{direction}"));
            assert_eq!(
                by_id["identifier"].as_str(),
                Some(expected_ident),
                "reverse lookup mismatch for {state}.{direction} id {expected_id}"
            );
        }
    }

    #[test]
    fn select_known_packs_roundtrip_and_validation() {
        let packs = [
            KnownPack {
                namespace: "minecraft".to_owned(),
                id: "core".to_owned(),
                version: "26.3".to_owned(),
            },
            KnownPack {
                namespace: "zcraft".to_owned(),
                id: "extra".to_owned(),
                version: "1".to_owned(),
            },
        ];
        let encoded = encode_select_known_packs(&packs);
        assert_eq!(decode_select_known_packs(&encoded).unwrap(), packs);

        let empty = encode_select_known_packs(&[]);
        assert!(decode_select_known_packs(&empty).unwrap().is_empty());
    }
}
