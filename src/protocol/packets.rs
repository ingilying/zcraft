//! Protocol 777 (Minecraft 26.3) packet definitions for Handshake, Status, Login,
//! Configuration, and minimal Play.
//!
//! Packet IDs match `data/generated/packets.json` extracted from Paper 26.3.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::{BitSet, Identifier, Vec3};
use crate::nbt::NbtTag;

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
    pub const CONFIG_CB_SELECT_KNOWN_PACKS: i32 = 14;

    // Play (minimal Phase 1 set — verified from data/generated/packets.json)
    pub const PLAY_SB_ACCEPT_TELEPORTATION: i32 = 0;
    pub const PLAY_SB_CHUNK_BATCH_RECEIVED: i32 = 11;
    pub const PLAY_SB_KEEP_ALIVE: i32 = 28;
    pub const PLAY_SB_MOVE_PLAYER_POS: i32 = 30;
    pub const PLAY_SB_MOVE_PLAYER_POS_ROT: i32 = 31;
    pub const PLAY_SB_MOVE_PLAYER_ROT: i32 = 32;

    pub const PLAY_CB_CHUNK_BATCH_FINISHED: i32 = 11;
    pub const PLAY_CB_CHUNK_BATCH_START: i32 = 12;
    pub const PLAY_CB_DISCONNECT: i32 = 32;
    pub const PLAY_CB_GAME_EVENT: i32 = 39;
    pub const PLAY_CB_KEEP_ALIVE: i32 = 45;
    pub const PLAY_CB_LEVEL_CHUNK_WITH_LIGHT: i32 = 46;
    pub const PLAY_CB_LOGIN: i32 = 50;
    pub const PLAY_CB_PLAYER_POSITION: i32 = 73;
    pub const PLAY_CB_SET_CHUNK_CACHE_CENTER: i32 = 96;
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

/// Signed player profile property (e.g., `"textures"` skin/cape payload).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileProperty {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub signature: Option<String>,
}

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

pub fn encode_login_disconnect(reason_json: &str) -> Vec<u8> {
    let mut w = PacketWriter::new();
    w.write_string(reason_json);
    w.into_bytes().to_vec()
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

// ============================================================================
// Play (Minimal Set)
// ============================================================================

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
        // CommonPlayerSpawnInfo
        w.write_varint(self.dimension_type_id);
        w.write_identifier(&self.dimension);
        w.write_i64(self.hashed_seed);
        w.write_u8(self.game_type);
        w.write_u8(self.previous_game_type as u8);
        w.write_bool(self.is_debug);
        w.write_bool(self.is_flat);
        w.write_bool(false); // Optional<GlobalPos> lastDeathLocation = empty
        w.write_varint(self.portal_cooldown);
        w.write_varint(self.sea_level);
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

/// Builds a minimal empty/superflat `ClientboundLevelChunkWithLightPacket` payload
/// with `section_count` chunk sections (24 for Overworld: Y=-64..320) using single-valued palettes.
pub fn encode_flat_chunk_with_light(
    chunk_x: i32,
    chunk_z: i32,
    section_count: usize,
    floor_block_state_id: i32,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(2048);
    w.write_i32(chunk_x);
    w.write_i32(chunk_z);

    // ClientboundLevelChunkPacketData (MC 26.3):
    // 1. heightmaps: Map<Heightmap.Types, long[]> (empty map = 0 entries)
    w.write_varint(0);

    // 2. chunk sections byte array
    let mut sections = PacketWriter::with_capacity(section_count * 16);
    for section_idx in 0..section_count {
        let is_floor = section_idx == 0;
        let non_empty_blocks: i16 = if is_floor { 4096 } else { 0 };
        let block_state = if is_floor { floor_block_state_id } else { 0 };

        sections.write_i16(non_empty_blocks);
        // Block states PalettedContainer (bits_per_entry = 0 -> SingleValuePalette)
        sections.write_u8(0);
        sections.write_varint(block_state);
        // Biomes PalettedContainer (bits_per_entry = 0 -> SingleValuePalette, biome 0 = plains/default)
        sections.write_u8(0);
        sections.write_varint(0);
    }
    w.write_byte_array(sections.as_slice());

    // 3. block entities list (empty)
    w.write_varint(0);

    // ClientboundLightUpdatePacketData:
    // Empty BitSets for skyYMask, blockYMask, emptySkyYMask, emptyBlockYMask + empty update lists
    let empty_bits = BitSet::new();
    w.write_bitset(&empty_bits);
    w.write_bitset(&empty_bits);
    w.write_bitset(&empty_bits);
    w.write_bitset(&empty_bits);
    w.write_varint(0); // skyUpdates
    w.write_varint(0); // blockUpdates

    w.into_bytes().to_vec()
}
