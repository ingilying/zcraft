//! Minimal flat-world Play packets for Minecraft Java 1.21.1 (767).
//!
//! Field layouts and packet IDs are taken from PrismarineJS/minecraft-data:
//! https://github.com/PrismarineJS/minecraft-data/blob/master/data/pc/1.21.1/protocol.json
//! IDs are documented here for the registry owner; Encode/Decode handles fields only.
use std::{io, sync::Arc};
use uuid::Uuid;

use crate::{
    config::GameMode,
    identity::Profile,
    protocol::{Decode, Encode, Reader, invalid, put_string, put_varint},
    world::{BlockPos, SPAWN_X, SPAWN_Y, SPAWN_Z, WORLD_LIMIT},
};

/// Clientbound 0x00: Bundle Delimiter (empty payload).
/// Delimits a sequence of Play packets that the client applies atomically on the same tick.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BundleDelimiter;

impl Encode for BundleDelimiter {
    fn encode(&self, _out: &mut Vec<u8>) -> io::Result<()> {
        Ok(())
    }
}

/// Clientbound 0x32 (`login`). A single overworld with dynamic dimension type 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinGame {
    pub entity_id: i32,
    pub max_players: i32,
    pub view_distance: i32,
    pub simulation_distance: i32,
    pub game_mode: GameMode,
    pub is_flat: bool,
}

impl Encode for JoinGame {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        out.extend_from_slice(&self.entity_id.to_be_bytes());
        out.push(0); // Not hardcore.
        put_varint(1, out);
        put_string("minecraft:overworld", out)?;
        put_varint(self.max_players.max(1), out);
        put_varint(self.view_distance, out);
        put_varint(self.simulation_distance, out);
        out.extend_from_slice(&[0, 1, 0]); // Reduced debug, respawn screen, limited crafting.
        // CommonPlayerSpawnInfo (protocol 777):
        put_varint(crate::registry_data::OVERWORLD_DIMENSION_ID, out);
        put_string("minecraft:overworld", out)?;
        out.extend_from_slice(&0i64.to_be_bytes()); // Hashed seed.
        put_varint(i32::from(self.game_mode.wire_id()), out);
        put_varint(0, out); // previousGameType: OPTIONAL_VAR_INT (0 = absent).
        out.extend_from_slice(&[
            0, // is_debug = false
            u8::from(self.is_flat),
            0, // has_death_location = false
        ]);
        put_varint(0, out); // Portal cooldown.
        put_varint(63, out); // Sea level (Overworld = 63).
        out.push(0); // onlineMode (false; safe for offline/mixed servers).
        out.push(0); // Enforces secure chat.
        Ok(())
    }
}

/// Clientbound 0x0a: Change Difficulty (`0=Peaceful, 1=Easy, 2=Normal, 3=Hard`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeDifficulty {
    pub difficulty: u8,
    pub locked: bool,
}

impl ChangeDifficulty {
    pub fn normal() -> Self {
        Self {
            difficulty: 2,
            locked: false,
        }
    }
}

impl Encode for ChangeDifficulty {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(i32::from(self.difficulty), out);
        out.push(u8::from(self.locked));
        Ok(())
    }
}

/// Clientbound 0x06: Set Block Destroy Stage (`0..=9`, or `0xff` to clear).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockDestruction {
    pub entity_id: i32,
    pub pos: BlockPos,
    pub stage: u8,
}

impl Encode for BlockDestruction {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.entity_id, out);
        let [x, y, z] = self.pos.0;
        let packed =
            ((x as u64 & 0x3ff_ffff) << 38) | ((z as u64 & 0x3ff_ffff) << 12) | (y as u64 & 0xfff);
        out.extend_from_slice(&packed.to_be_bytes());
        out.push(self.stage);
        Ok(())
    }
}

/// Clientbound 0x38: game-mode abilities (including creative flight).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerAbilities(pub GameMode);

impl Encode for PlayerAbilities {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        out.push(match self.0 {
            GameMode::Survival => 0x00,
            GameMode::Creative => 0x0d,
            GameMode::Spectator => 0x07,
        });
        out.extend_from_slice(&0.05f32.to_be_bytes());
        out.extend_from_slice(&0.1f32.to_be_bytes());
        Ok(())
    }
}

/// Clientbound 0x5d: Set Health (health, food, saturation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateHealth {
    health_bits: u32,
    food: i32,
    saturation_bits: u32,
}

impl UpdateHealth {
    pub fn new(health: f32, food: i32, saturation: f32) -> Self {
        Self {
            health_bits: health.to_bits(),
            food,
            saturation_bits: saturation.to_bits(),
        }
    }
}

impl Encode for UpdateHealth {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        out.extend_from_slice(&self.health_bits.to_be_bytes());
        put_varint(self.food, out);
        out.extend_from_slice(&self.saturation_bits.to_be_bytes());
        Ok(())
    }
}

/// Clientbound 0x24: Hurt Animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HurtAnimation {
    id: i32,
    yaw_bits: u32,
}

impl HurtAnimation {
    pub fn new(id: i32, yaw: f32) -> Self {
        Self {
            id,
            yaw_bits: yaw.to_bits(),
        }
    }
}

impl Encode for HurtAnimation {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.id, out);
        out.extend_from_slice(&self.yaw_bits.to_be_bytes());
        Ok(())
    }
}

/// Clientbound 0x54: Respawn (Java 26.3 / protocol 777).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Respawn {
    pub game_mode: GameMode,
    pub is_flat: bool,
}

impl Encode for Respawn {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(crate::registry_data::OVERWORLD_DIMENSION_ID, out);
        put_string("minecraft:overworld", out)?;
        out.extend_from_slice(&0i64.to_be_bytes()); // Hashed seed.
        put_varint(i32::from(self.game_mode.wire_id()), out);
        put_varint(0, out); // previousGameType: OPTIONAL_VAR_INT (0 = absent).
        out.push(0); // is_debug = false.
        out.push(u8::from(self.is_flat));
        out.push(0); // has_death_location = false.
        put_varint(0, out); // Portal cooldown.
        put_varint(63, out); // Sea level (Overworld = 63).
        out.push(0x00); // data_kept = 0 (fresh respawn after death).
        Ok(())
    }
}

/// Serverbound 0x0c: Client Command (`0` = Perform Respawn, `1` = Request Stats, `2` = Request Gamerules).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientCommand {
    pub action: i32,
}

impl Decode for ClientCommand {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        let action = reader.varint()?;
        if !(0..=2).contains(&action) {
            return Err(invalid("invalid client command action"));
        }
        Ok(Self { action })
    }
}

/// Clientbound 0x63: Set Default Spawn Position (`RespawnData`: dimension, block pos, yaw, pitch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefaultSpawnPosition(pub BlockPos);

impl Default for DefaultSpawnPosition {
    fn default() -> Self {
        Self(BlockPos([8, 64, 8]))
    }
}

impl DefaultSpawnPosition {
    pub fn from_spawn(spawn: [f64; 3]) -> Self {
        Self(BlockPos([
            spawn[0].floor() as i32,
            spawn[1].floor() as i32,
            spawn[2].floor() as i32,
        ]))
    }
}

impl Encode for DefaultSpawnPosition {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_string("minecraft:overworld", out)?;
        let [x, y, z] = self.0.0;
        let position =
            ((x as u64 & 0x3ff_ffff) << 38) | ((z as u64 & 0x3ff_ffff) << 12) | (y as u64 & 0xfff);
        out.extend_from_slice(&position.to_be_bytes());
        out.extend_from_slice(&0f32.to_be_bytes()); // yaw
        out.extend_from_slice(&0f32.to_be_bytes()); // pitch
        Ok(())
    }
}

/// Clientbound 0x49: Player Position (protocol 777: teleport_id, pos, delta, yaw, pitch, i32 relatives).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerPosition {
    pub teleport_id: i32,
    position_bits: [u64; 3],
    yaw_bits: u32,
    pitch_bits: u32,
}

impl PlayerPosition {
    pub fn spawn(teleport_id: i32) -> Self {
        Self::at([SPAWN_X, SPAWN_Y, SPAWN_Z], 0.0, 0.0, teleport_id)
    }

    pub fn at(position: [f64; 3], yaw: f32, pitch: f32, teleport_id: i32) -> Self {
        Self {
            teleport_id,
            position_bits: position.map(f64::to_bits),
            yaw_bits: yaw.to_bits(),
            pitch_bits: pitch.to_bits(),
        }
    }
}

impl Encode for PlayerPosition {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        if self.teleport_id < 0 {
            return Err(invalid("negative teleport ID"));
        }
        put_varint(self.teleport_id, out);
        for coordinate in self.position_bits {
            out.extend_from_slice(&coordinate.to_be_bytes());
        }
        // PositionMoveRotation.deltaMovement (x, y, z) = (0.0, 0.0, 0.0)
        for _ in 0..3 {
            out.extend_from_slice(&0.0f64.to_be_bytes());
        }
        out.extend_from_slice(&self.yaw_bits.to_be_bytes());
        out.extend_from_slice(&self.pitch_bits.to_be_bytes());
        out.extend_from_slice(&0i32.to_be_bytes()); // Relative flags (4-byte BE int, 0 = absolute).
        Ok(())
    }
}

/// Clientbound 0x54.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CenterChunk(pub [i32; 2]);

impl Encode for CenterChunk {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        for value in self.0 {
            put_varint(value, out);
        }
        Ok(())
    }
}

/// Clientbound 0x55.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkViewDistance(pub i32);

impl Encode for ChunkViewDistance {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.0, out);
        Ok(())
    }
}

/// Clientbound 0x21 uses fixed-width Z before X (unlike ChunkData).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetChunk(pub [i32; 2]);

impl Encode for ForgetChunk {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        let [x, z] = self.0;
        out.extend_from_slice(&z.to_be_bytes());
        out.extend_from_slice(&x.to_be_bytes());
        Ok(())
    }
}

/// Clientbound 0x27. Coordinates followed by shared encoded terrain/light.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkData(pub [i32; 2], pub Arc<[u8]>);

impl Encode for ChunkData {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        for value in self.0 {
            out.extend_from_slice(&value.to_be_bytes());
        }
        out.extend_from_slice(&self.1);
        Ok(())
    }
}

/// Clientbound 0x0d.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkBatchStart;

impl Encode for ChunkBatchStart {
    fn encode(&self, _out: &mut Vec<u8>) -> io::Result<()> {
        Ok(())
    }
}

/// Clientbound 0x0c.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkBatchFinished {
    pub count: i32,
}

impl Encode for ChunkBatchFinished {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        if self.count < 0 {
            return Err(invalid("negative chunk batch count"));
        }
        put_varint(self.count, out);
        Ok(())
    }
}

/// Clientbound 0x22 (`game_event`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameEvent {
    pub event: u8,
    value_bits: u32,
}

impl GameEvent {
    pub const NO_RESPAWN_BLOCK_AVAILABLE: u8 = 0;
    pub const START_RAINING: u8 = 1;
    pub const STOP_RAINING: u8 = 2;
    pub const CHANGE_GAME_MODE: u8 = 3;
    pub const RAIN_LEVEL_CHANGE: u8 = 7;
    pub const THUNDER_LEVEL_CHANGE: u8 = 8;
    pub const LEVEL_CHUNKS_LOAD_START: u8 = 13;

    pub fn new(event: u8, value: f32) -> Self {
        Self {
            event,
            value_bits: value.to_bits(),
        }
    }

    pub fn value(self) -> f32 {
        f32::from_bits(self.value_bits)
    }

    pub fn no_respawn_block_available() -> Self {
        Self::new(Self::NO_RESPAWN_BLOCK_AVAILABLE, 0.0)
    }

    pub fn level_chunks_load_start() -> Self {
        Self::new(Self::LEVEL_CHUNKS_LOAD_START, 0.0)
    }

    pub fn change_game_mode(mode: GameMode) -> Self {
        Self::new(Self::CHANGE_GAME_MODE, f32::from(mode.wire_id()))
    }

    pub fn start_raining() -> Self {
        Self::new(Self::START_RAINING, 0.0)
    }

    pub fn stop_raining() -> Self {
        Self::new(Self::STOP_RAINING, 0.0)
    }

    pub fn rain_level(level: f32) -> Self {
        Self::new(Self::RAIN_LEVEL_CHANGE, level.clamp(0.0, 1.0))
    }

    pub fn thunder_level(level: f32) -> Self {
        Self::new(Self::THUNDER_LEVEL_CHANGE, level.clamp(0.0, 1.0))
    }
}

impl Encode for GameEvent {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        out.push(self.event);
        out.extend_from_slice(&self.value_bits.to_be_bytes());
        Ok(())
    }
}

/// Clientbound 0x73 (`set_time`). Non-negative `time_of_day` advances the Overworld
/// `WorldClock` at rate `1.0`; negative `time_of_day` freezes it (`rate = 0.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeUpdate {
    pub world_age: i64,
    pub time_of_day: i64,
}

impl Default for TimeUpdate {
    fn default() -> Self {
        Self {
            world_age: 0,
            time_of_day: crate::world::INITIAL_DAY_TIME,
        }
    }
}

impl Encode for TimeUpdate {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        let advancing = self.time_of_day >= 0;
        let total_ticks = self.time_of_day.unsigned_abs() as i64;
        out.extend_from_slice(&self.world_age.to_be_bytes());
        put_varint(1, out); // Map<Holder<WorldClock>, ClockNetworkState> count = 1
        put_varint(crate::registry_data::OVERWORLD_CLOCK_ID, out);
        put_varlong(total_ticks, out);
        out.extend_from_slice(&0.0f32.to_be_bytes()); // partialTick
        out.extend_from_slice(&(if advancing { 1.0f32 } else { 0.0f32 }).to_be_bytes()); // rate
        Ok(())
    }
}

/// Clientbound 0x25. World-scale border centered at the origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldBorder;

impl Encode for WorldBorder {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        for value in [0.0, 0.0, 2.0 * WORLD_LIMIT, 2.0 * WORLD_LIMIT] {
            out.extend_from_slice(&value.to_be_bytes());
        }
        // Zero is identical in the protocol's VarLong and VarInt encodings.
        out.push(0); // Resize duration.
        put_varint(WORLD_LIMIT as i32, out);
        put_varint(5, out);
        put_varint(15, out);
        Ok(())
    }
}

/// Clientbound 0x26.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeepAlive {
    pub id: i64,
}

impl Encode for KeepAlive {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        out.extend_from_slice(&self.id.to_be_bytes());
        Ok(())
    }
}

/// Clientbound 0x1d. Anonymous NBT TAG_String; deliberately ASCII-only reasons.
/// NUL is rejected because Java's Modified UTF-8 requires a special encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayDisconnect {
    pub reason: String,
}

impl Encode for PlayDisconnect {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        if !self.reason.is_ascii()
            || self.reason.contains('\0')
            || self.reason.len() > u16::MAX as usize
        {
            return Err(invalid(
                "disconnect reason must be non-NUL ASCII and fit NBT string",
            ));
        }
        out.push(8);
        out.extend_from_slice(&(self.reason.len() as u16).to_be_bytes());
        out.extend_from_slice(self.reason.as_bytes());
        Ok(())
    }
}

/// Clientbound 0x3e. Add one trusted profile, set spectator game mode, list player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerInfo {
    pub profile: Profile,
    pub game_mode: GameMode,
}

impl Encode for PlayerInfo {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        if self.profile.name.is_empty()
            || self.profile.name.encode_utf16().count() > 16
            || self.profile.properties.len() > 16
        {
            return Err(invalid("invalid player info profile"));
        }
        out.push(0x0d); // add_player | update_game_mode | update_listed
        put_varint(1, out);
        out.extend_from_slice(self.profile.uuid.as_bytes());
        put_string(&self.profile.name, out)?;
        put_varint(self.profile.properties.len() as i32, out);
        for property in &self.profile.properties {
            put_string(&property.name, out)?;
            put_string(&property.value, out)?;
            out.push(u8::from(property.signature.is_some()));
            if let Some(signature) = &property.signature {
                put_string(signature, out)?;
            }
        }
        put_varint(i32::from(self.game_mode.wire_id()), out);
        out.push(1); // Listed boolean (also canonical VarInt 1).
        Ok(())
    }
}

/// Serverbound 0x00: Accept Teleportation (protocol 777 echoes position & rotation).
#[derive(Debug, PartialEq)]
pub struct TeleportConfirm {
    pub id: i32,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
}

impl TeleportConfirm {
    pub fn for_id(id: i32) -> Self {
        Self {
            id,
            x: 0.0,
            y: 0.0,
            z: 0.0,
            yaw: 0.0,
            pitch: 0.0,
        }
    }
}

impl Decode for TeleportConfirm {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        let id = reader.varint()?;
        if id < 0 {
            return Err(invalid("negative teleport ID"));
        }
        Ok(Self {
            id,
            x: coordinate(reader, 30_000_000.0)?,
            y: coordinate(reader, 20_000_000.0)?,
            z: coordinate(reader, 30_000_000.0)?,
            yaw: finite_float(reader)?,
            pitch: finite_float(reader)?,
        })
    }
}

/// Serverbound 0x1c.
#[derive(Debug, PartialEq, Eq)]
pub struct KeepAliveResponse {
    pub id: i64,
}

impl Decode for KeepAliveResponse {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        Ok(Self { id: reader.i64()? })
    }
}

/// Serverbound 0x1e.
#[derive(Debug, PartialEq)]
pub struct Position {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub on_ground: bool,
}

impl Decode for Position {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        Ok(Self {
            x: coordinate(reader, 30_000_000.0)?,
            y: coordinate(reader, 20_000_000.0)?,
            z: coordinate(reader, 30_000_000.0)?,
            on_ground: move_flags_on_ground(reader)?,
        })
    }
}

/// Serverbound 0x1f.
#[derive(Debug, PartialEq)]
pub struct PositionLook {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
}

impl Decode for PositionLook {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        Ok(Self {
            x: coordinate(reader, 30_000_000.0)?,
            y: coordinate(reader, 20_000_000.0)?,
            z: coordinate(reader, 30_000_000.0)?,
            yaw: finite_float(reader)?,
            pitch: finite_float(reader)?,
            on_ground: move_flags_on_ground(reader)?,
        })
    }
}

/// Serverbound 0x20.
#[derive(Debug, PartialEq)]
pub struct Look {
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
}

impl Decode for Look {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        Ok(Self {
            yaw: finite_float(reader)?,
            pitch: finite_float(reader)?,
            on_ground: move_flags_on_ground(reader)?,
        })
    }
}

/// Serverbound 0x21.
#[derive(Debug, PartialEq, Eq)]
pub struct Flying {
    pub on_ground: bool,
}

impl Decode for Flying {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        Ok(Self {
            on_ground: move_flags_on_ground(reader)?,
        })
    }
}

/// Serverbound 0x08. An advisory client throughput estimate, not a server limit.
#[derive(Debug, PartialEq)]
pub struct ChunkBatchReceived {
    pub chunks_per_tick: f32,
}

impl Decode for ChunkBatchReceived {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        let chunks_per_tick = finite_float(reader)?;
        if chunks_per_tick <= 0.0 {
            return Err(invalid("chunk throughput must be positive"));
        }
        Ok(Self { chunks_per_tick })
    }
}

/// Serverbound 0x23. Clients can only report the flying bit, not grant abilities.
#[derive(Debug, PartialEq, Eq)]
pub struct Abilities {
    pub flags: u8,
}

impl Decode for Abilities {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        let flags = reader.take(1)?[0];
        if flags & !0x02 != 0 {
            return Err(invalid("invalid client ability flags"));
        }
        Ok(Self { flags })
    }
}

/// Serverbound 0x2a: Player Command (`0=STOP_SLEEPING, 1=START_SPRINTING, 2=STOP_SPRINTING, ...`).
#[derive(Debug, PartialEq, Eq)]
pub struct EntityAction {
    pub entity_id: i32,
    pub action: i32,
    pub jump_boost: i32,
}

impl Decode for EntityAction {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        let packet = Self {
            entity_id: reader.varint()?,
            action: reader.varint()?,
            jump_boost: reader.varint()?,
        };
        if packet.entity_id < 0
            || !(0..=6).contains(&packet.action)
            || !(0..=100).contains(&packet.jump_boost)
        {
            return Err(invalid("invalid entity action"));
        }
        Ok(packet)
    }
}

/// Serverbound 0x2b: Player Input bitmask (`0x01=fwd..0x20=shift, 0x40=sprint`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerInput {
    pub flags: u8,
}

impl PlayerInput {
    pub const SHIFT: u8 = 0x20;
    pub const SPRINT: u8 = 0x40;

    pub fn sneaking(self) -> bool {
        self.flags & Self::SHIFT != 0
    }
}

impl Decode for PlayerInput {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        let flags = reader.take(1)?[0];
        if flags & !0x7f != 0 {
            return Err(invalid("invalid player input flags"));
        }
        Ok(Self { flags })
    }
}

/// Serverbound 0x36.
#[derive(Debug, PartialEq, Eq)]
pub struct HeldItemSlot {
    pub slot: i16,
}

impl Decode for HeldItemSlot {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        let slot = i16::from_be_bytes(reader.take(2)?.try_into().unwrap());
        if !(0..=8).contains(&slot) {
            return Err(invalid("invalid hotbar slot"));
        }
        Ok(Self { slot })
    }
}

/// Serverbound 0x2e: Punch / arm swing (replaces removed `swing` packet in protocol 777).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Punch;

impl Decode for Punch {
    fn decode(_reader: &mut Reader<'_>) -> io::Result<Self> {
        Ok(Self)
    }
}

/// Serverbound 0x07. Parsed only; this does not authenticate or enable chat.
#[derive(Debug, PartialEq, Eq)]
pub struct ChatSessionUpdate {
    pub session_uuid: Uuid,
    pub expires_at: i64,
    pub public_key: Vec<u8>,
    pub signature: Vec<u8>,
}

impl Decode for ChatSessionUpdate {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        let session_uuid = Uuid::from_bytes(reader.take(16)?.try_into().unwrap());
        let expires_at = reader.i64()?;
        // 1.21.1 serverbound profile keys/signatures are bounded to 512/4096 bytes.
        let public_key = reader.byte_array(512)?;
        let signature = reader.byte_array(4096)?;
        if public_key.is_empty() || signature.is_empty() {
            return Err(invalid("empty chat session key or signature"));
        }
        Ok(Self {
            session_uuid,
            expires_at,
            public_key,
            signature,
        })
    }
}

fn put_varlong(value: i64, out: &mut Vec<u8>) {
    let mut v = value as u64;
    loop {
        let low = (v & 0x7f) as u8;
        v >>= 7;
        out.push(low | if v == 0 { 0 } else { 0x80 });
        if v == 0 {
            break;
        }
    }
}

fn move_flags_on_ground(reader: &mut Reader<'_>) -> io::Result<bool> {
    let flags = reader.take(1)?[0];
    if flags & !0x03 != 0 {
        return Err(invalid("invalid movement flags"));
    }
    Ok(flags & 0x01 != 0)
}

fn finite_float(reader: &mut Reader<'_>) -> io::Result<f32> {
    let value = f32::from_be_bytes(reader.take(4)?.try_into().unwrap());
    if !value.is_finite() {
        return Err(invalid("non-finite float"));
    }
    Ok(value)
}

fn coordinate(reader: &mut Reader<'_>, limit: f64) -> io::Result<f64> {
    let value = f64::from_be_bytes(reader.take(8)?.try_into().unwrap());
    if !value.is_finite() || value.abs() > limit {
        return Err(invalid("invalid player coordinate"));
    }
    Ok(value)
}

#[cfg(test)]
#[path = "play_tests.rs"]
mod tests;
