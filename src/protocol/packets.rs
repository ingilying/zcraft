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
    pub const PLAY_SB_CONTAINER_BUTTON_CLICK: i32 = 17;
    pub const PLAY_SB_CONTAINER_CLICK: i32 = 18;
    pub const PLAY_SB_CONTAINER_CLOSE: i32 = 19;
    pub const PLAY_SB_INTERACT: i32 = 26;
    pub const PLAY_SB_KEEP_ALIVE: i32 = 28;
    pub const PLAY_SB_MOVE_PLAYER_POS: i32 = 30;
    pub const PLAY_SB_MOVE_PLAYER_POS_ROT: i32 = 31;
    pub const PLAY_SB_MOVE_PLAYER_ROT: i32 = 32;
    pub const PLAY_SB_PLACE_RECIPE: i32 = 39;
    pub const PLAY_SB_PLAYER_ABILITIES: i32 = 40;
    pub const PLAY_SB_PLAYER_ACTION: i32 = 41;
    pub const PLAY_SB_PLAYER_COMMAND: i32 = 42;
    pub const PLAY_SB_PLAYER_INPUT: i32 = 43;
    pub const PLAY_SB_PUNCH: i32 = 46;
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
    pub const PLAY_CB_MOVE_ENTITY_POS: i32 = 54;
    pub const PLAY_CB_MOVE_ENTITY_POS_ROT: i32 = 55;
    pub const PLAY_CB_MOVE_ENTITY_ROT: i32 = 57;
    pub const PLAY_CB_OPEN_SCREEN: i32 = 60;
    pub const PLAY_CB_OPEN_SIGN_EDITOR: i32 = 61;
    pub const PLAY_CB_PLAYER_ABILITIES: i32 = 65;
    pub const PLAY_CB_PLAYER_INFO_REMOVE: i32 = 70;
    pub const PLAY_CB_PLAYER_INFO_UPDATE: i32 = 71;
    pub const PLAY_CB_PLAYER_POSITION: i32 = 73;
    pub const PLAY_CB_REMOVE_ENTITIES: i32 = 78;
    pub const PLAY_CB_REMOVE_MOB_EFFECT: i32 = 79;
    pub const PLAY_CB_RESPAWN: i32 = 84;
    pub const PLAY_CB_ROTATE_HEAD: i32 = 85;
    pub const PLAY_CB_SECTION_BLOCKS_UPDATE: i32 = 86;
    pub const PLAY_CB_SET_CHUNK_CACHE_CENTER: i32 = 96;
    pub const PLAY_CB_SET_DEFAULT_SPAWN_POSITION: i32 = 99;
    pub const PLAY_CB_SET_ENTITY_MOTION: i32 = 103;
    pub const PLAY_CB_SET_ENTITY_DATA: i32 = 101;
    pub const PLAY_CB_SET_EQUIPMENT: i32 = 104;
    pub const PLAY_CB_SET_EXPERIENCE: i32 = 105;
    pub const PLAY_CB_SET_HEALTH: i32 = 106;
    pub const PLAY_CB_SET_TIME: i32 = 115;
    pub const PLAY_CB_SOUND: i32 = 119;
    pub const PLAY_CB_SWING_ANIMATION: i32 = 123;
    pub const PLAY_CB_SYSTEM_CHAT: i32 = 124;
    pub const PLAY_CB_TAKE_ITEM_ENTITY: i32 = 127;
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
        // CommonPlayerSpawnInfo (MC 26.3: GameType.STREAM_CODEC + OPTIONAL_STREAM_CODEC)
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

/// Converts degrees (`f32`) to Minecraft's 1-byte angle (`0..256`).
#[inline]
pub fn degrees_to_byte(deg: f32) -> u8 {
    ((deg * 256.0 / 360.0).floor() as i32 & 0xFF) as u8
}

/// `ClientboundPlayerInfoUpdatePacket` adding a player to the tab list (`ADD_PLAYER | UPDATE_LISTED`).
pub fn encode_player_info_add(
    uuid: Uuid,
    name: &str,
    properties: &[ProfileProperty],
    listed: bool,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(64);
    // EnumSet bitmask: bit 0 = ADD_PLAYER (0x01), bit 3 = UPDATE_LISTED (0x08)
    w.write_u8(0x01 | 0x08);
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
    // UPDATE_LISTED
    w.write_bool(listed);
    w.into_bytes().to_vec()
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

/// `ClientboundAddEntityPacket` (`id = 1`, MC 26.3 with `Vec3.LP_STREAM_CODEC`).
pub fn encode_add_entity(
    entity_id: i32,
    uuid: Uuid,
    entity_type_id: i32,
    position: Vec3,
    yaw: f32,
    pitch: f32,
) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(64);
    w.write_varint(entity_id);
    w.write_uuid(uuid);
    w.write_varint(entity_type_id);
    w.write_vec3(position);
    w.write_u8(0); // Vec3.LP_STREAM_CODEC zero velocity
    w.write_u8(degrees_to_byte(pitch));
    w.write_u8(degrees_to_byte(yaw));
    w.write_u8(degrees_to_byte(yaw)); // head yaw
    w.write_varint(0); // entity data
    w.into_bytes().to_vec()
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
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// `ServerboundContainerClickPacket` (`id = 18`, header fields sufficient for server-authoritative inventory).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerboundContainerClick {
    pub container_id: i32,
    pub state_id: i32,
    pub slot: i16,
    pub button: u8,
    pub mode: u8,
}

impl ServerboundContainerClick {
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = PacketReader::new(body);
        let container_id = r.read_varint()?;
        let state_id = r.read_varint()?;
        let slot = r.read_i16()?;
        let button = r.read_u8()?;
        let mode = r.read_varint()? as u8;
        Ok(Self {
            container_id,
            state_id,
            slot,
            button,
            mode,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(16);
        w.write_varint(self.container_id);
        w.write_varint(self.state_id);
        w.write_i16(self.slot);
        w.write_u8(self.button);
        w.write_varint(i32::from(self.mode));
        w.write_varint(0); // 0 changedSlots
        w.write_bool(false); // empty HashedStack carriedItem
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
    pub fn encode(&self) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(64);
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
        w.write_u8(self.data_to_keep);
        w.into_bytes().to_vec()
    }
}

pub fn encode_respawn(dimension: &Identifier, game_type: u8, data_to_keep: u8) -> Vec<u8> {
    ClientboundRespawnPacket {
        dimension_type_id: 0,
        dimension: dimension.clone(),
        hashed_seed: 0,
        game_type,
        previous_game_type: -1,
        is_debug: false,
        is_flat: true,
        portal_cooldown: 0,
        sea_level: 63,
        data_to_keep,
    }
    .encode()
}

/// Decodes `ServerboundAttackPacket` (`id = 1`) -> target entity ID.
pub fn decode_attack(body: &[u8]) -> Result<i32> {
    let mut r = PacketReader::new(body);
    r.read_varint()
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

/// Decodes `ServerboundClientInformationPacket` (configuration/common): returns (skin parts, main hand id).
pub fn decode_client_information(body: &[u8]) -> Result<(u8, u8)> {
    let mut r = PacketReader::new(body);
    let _language = r.read_string(16)?;
    let _view_distance = r.read_u8()?;
    let _chat_visibility = r.read_varint()?;
    let _chat_colors = r.read_bool()?;
    let skin_parts = r.read_u8()?;
    let main_hand = r.read_varint()?.clamp(0, 1) as u8;
    Ok((skin_parts, main_hand))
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
    w.write_varint(0); // RandomizationType::DEFAULT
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

#[cfg(test)]
mod move_entity_tests {
    use super::*;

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
}
