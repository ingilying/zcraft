//! Play-state packets for Minecraft Java 26.3 (protocol 777).
//!
//! Field layouts and packet IDs match vanilla Java 26.3 (`net.minecraft.network.protocol.game`).
//! IDs are documented here for the registry owner; Encode/Decode handles fields only.
use std::{io, sync::Arc};
use uuid::Uuid;

use crate::{
    config::GameMode,
    identity::Profile,
    protocol::{
        Decode, Encode, Reader, invalid,
        packets::play_entities::read_lp_vec3,
        put_string, put_varint,
    },
    world::{BlockPos, SPAWN_X, SPAWN_Y, SPAWN_Z, TimeSnapshot, WORLD_LIMIT, WeatherEvent},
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

/// Clientbound 0x05: Set Block Destroy Stage (`0..=9`, or `0xff` to clear).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockDestruction {
    pub entity_id: i32,
    pub pos: BlockPos,
    pub stage: u8,
}

impl Encode for BlockDestruction {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.entity_id, out);
        out.extend_from_slice(&self.pos.pack_u64().to_be_bytes());
        out.push(self.stage);
        Ok(())
    }
}

/// Clientbound 0x41: game-mode abilities (including creative flight).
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

/// Clientbound 0x6a: Set Health (health, food, saturation).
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

    pub fn health(&self) -> f32 {
        f32::from_bits(self.health_bits)
    }

    pub fn food(&self) -> i32 {
        self.food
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

/// Clientbound 0x2b: Hurt Animation.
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

/// Clientbound 0x45: Player Combat Kill (`ClientboundPlayerCombatKillPacket`).
/// Displays the authoritative death reason on the client's death screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerCombatKill {
    pub player_id: i32,
    pub message: String,
}

impl Encode for PlayerCombatKill {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.player_id, out);
        super::common::put_nbt_text(&self.message, out)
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
        out.extend_from_slice(&self.0.pack_u64().to_be_bytes());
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

/// Clientbound 0x60.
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

/// Clientbound 0x61.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkViewDistance(pub i32);

impl Encode for ChunkViewDistance {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.0, out);
        Ok(())
    }
}

/// Clientbound 0x26 uses fixed-width Z before X (unlike ChunkData).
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

/// Clientbound 0x2e. Coordinates followed by shared encoded terrain/light.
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

/// Clientbound 0x0c.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkBatchStart;

impl Encode for ChunkBatchStart {
    fn encode(&self, _out: &mut Vec<u8>) -> io::Result<()> {
        Ok(())
    }
}

/// Clientbound 0x0b.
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

/// Clientbound 0x27 (`game_event`).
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

impl From<WeatherEvent> for GameEvent {
    fn from(event: WeatherEvent) -> Self {
        match event {
            WeatherEvent::StartRaining => Self::start_raining(),
            WeatherEvent::StopRaining => Self::stop_raining(),
            WeatherEvent::RainLevel(level) => Self::rain_level(level),
            WeatherEvent::ThunderLevel(level) => Self::thunder_level(level),
        }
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

impl From<TimeSnapshot> for TimeUpdate {
    fn from(time: TimeSnapshot) -> Self {
        Self {
            world_age: time.world_age,
            time_of_day: time.day_time,
        }
    }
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

/// Clientbound 0x2c. World-scale border centered at the origin.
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

/// Clientbound 0x2d.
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

/// Clientbound 0x20. Anonymous NBT TAG_String; deliberately ASCII-only reasons.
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

/// Clientbound 0x47. Add one trusted profile, set game mode, list player.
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

/// Serverbound 0x0b. An advisory client throughput estimate, not a server limit.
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

/// Serverbound 0x28. Clients can only report the flying bit, not grant abilities.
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

/// Serverbound 0x01: Attack Entity (`ServerboundAttackPacket`, protocol 777).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attack {
    pub entity_id: i32,
}

impl Decode for Attack {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        let entity_id = reader.varint()?;
        if entity_id < 0 {
            return Err(invalid("invalid attack entity id"));
        }
        Ok(Self { entity_id })
    }
}

/// Serverbound 0x1a: Interact Entity (`ServerboundInteractPacket`, protocol 777).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Interact {
    pub entity_id: i32,
    pub hand: i32,
    pub location: [f64; 3],
    pub sneaking: bool,
}

impl Decode for Interact {
    fn decode(reader: &mut Reader<'_>) -> io::Result<Self> {
        let entity_id = reader.varint()?;
        let hand = reader.varint()?;
        let location = read_lp_vec3(reader)?;
        let sneaking = match reader.u8()? {
            0 => false,
            1 => true,
            _ => return Err(invalid("invalid interact sneaking boolean")),
        };
        if entity_id < 0 || !(0..=1).contains(&hand) {
            return Err(invalid("invalid interact packet"));
        }
        Ok(Self {
            entity_id,
            hand,
            location,
            sneaking,
        })
    }
}

/// Vanilla `SoundSource` category ordinals (protocol 777).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SoundSource {
    Master = 0,
    Music = 1,
    Records = 2,
    Weather = 3,
    Blocks = 4,
    Hostile = 5,
    Neutral = 6,
    Players = 7,
    Ambient = 8,
    Voice = 9,
    Ui = 10,
}

/// Clientbound 0x77: Sound Effect (`ClientboundSoundPacket`, inline `Holder<SoundEvent>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundEffect {
    pub sound_id: &'static str,
    pub source: SoundSource,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    volume_bits: u32,
    pitch_bits: u32,
    pub seed: i64,
}

impl SoundEffect {
    pub fn new(
        sound_id: &'static str,
        source: SoundSource,
        pos: [f64; 3],
        volume: f32,
        pitch: f32,
        seed: i64,
    ) -> Self {
        Self {
            sound_id,
            source,
            x: (pos[0] * 8.0) as i32,
            y: (pos[1] * 8.0) as i32,
            z: (pos[2] * 8.0) as i32,
            volume_bits: volume.to_bits(),
            pitch_bits: pitch.to_bits(),
            seed,
        }
    }
}

impl Encode for SoundEffect {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        // Inline `Holder<SoundEvent>`: 0 = direct value (Identifier + Optional<Float> fixedRange).
        put_varint(0, out);
        put_string(self.sound_id, out)?;
        out.push(0); // fixedRange = Optional.empty()
        put_varint(i32::from(self.source as u8), out);
        out.extend_from_slice(&self.x.to_be_bytes());
        out.extend_from_slice(&self.y.to_be_bytes());
        out.extend_from_slice(&self.z.to_be_bytes());
        out.extend_from_slice(&self.volume_bits.to_be_bytes());
        out.extend_from_slice(&self.pitch_bits.to_be_bytes());
        out.extend_from_slice(&self.seed.to_be_bytes());
        Ok(())
    }
}

/// Clientbound 0x2f: Level Event (`ClientboundLevelEventPacket`, e.g. `2001` = block break particles/sound).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LevelEvent {
    pub event_id: i32,
    pub pos: BlockPos,
    pub data: i32,
    pub global: bool,
}

impl Encode for LevelEvent {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        out.extend_from_slice(&self.event_id.to_be_bytes());
        out.extend_from_slice(&self.pos.pack_u64().to_be_bytes());
        out.extend_from_slice(&self.data.to_be_bytes());
        out.push(u8::from(self.global));
        Ok(())
    }
}

/// Clientbound 0x69: Set Experience (`ClientboundSetExperiencePacket`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetExperience {
    progress_bits: u32,
    pub level: i32,
    pub total: i32,
}

impl SetExperience {
    pub fn new(progress: f32, level: i32, total: i32) -> Self {
        Self {
            progress_bits: progress.clamp(0.0, 1.0).to_bits(),
            level: level.max(0),
            total: total.max(0),
        }
    }
}

impl Encode for SetExperience {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        out.extend_from_slice(&self.progress_bits.to_be_bytes());
        put_varint(self.level, out);
        put_varint(self.total, out);
        Ok(())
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

/// Serverbound 0x0a. Parsed only; this does not authenticate or enable chat.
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
        // Serverbound profile keys/signatures are bounded to 512/4096 bytes.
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
mod combat_packet_tests {
    use super::*;
    use crate::protocol::{Clientbound, Serverbound, State, decode};

    #[test]
    fn protocol_777_combat_audio_and_experience_packets() {
        // Serverbound Attack (0x01)
        let mut raw_attack = Vec::new();
        put_varint(0x01, &mut raw_attack);
        put_varint(42, &mut raw_attack);
        assert_eq!(
            decode(State::Play, &raw_attack).unwrap(),
            Serverbound::Attack(Attack { entity_id: 42 })
        );

        // Serverbound Interact (0x1a) with zero LpVec3 and sneaking=true
        let mut raw_interact = Vec::new();
        put_varint(0x1a, &mut raw_interact);
        put_varint(42, &mut raw_interact);
        put_varint(0, &mut raw_interact); // main hand
        raw_interact.push(0); // LpVec3::ZERO
        raw_interact.push(1); // sneaking = true
        assert_eq!(
            decode(State::Play, &raw_interact).unwrap(),
            Serverbound::Interact(Interact {
                entity_id: 42,
                hand: 0,
                location: [0.0, 0.0, 0.0],
                sneaking: true,
            })
        );

        // Clientbound LevelEvent (0x2f)
        let le = Clientbound::from(LevelEvent {
            event_id: 2001,
            pos: BlockPos([1, 64, 2]),
            data: 10,
            global: false,
        })
        .encode()
        .unwrap();
        assert_eq!(le[0], 0x2f);
        assert_eq!(&le[1..5], &2001i32.to_be_bytes());
        assert_eq!(&le[13..17], &10i32.to_be_bytes());
        assert_eq!(le[17], 0);

        // Clientbound SetExperience (0x69)
        let xp = Clientbound::from(SetExperience::new(0.5, 7, 100))
            .encode()
            .unwrap();
        assert_eq!(xp[0], 0x69);
        assert_eq!(&xp[1..5], &0.5f32.to_be_bytes());
        assert_eq!(&xp[5..], &[7, 100]);

        // Clientbound SoundEffect (0x77) inline SoundEvent holder (VarInt(0) + identifier + 0x00)
        let snd = Clientbound::from(SoundEffect::new(
            "minecraft:entity.player.burp",
            SoundSource::Players,
            [1.0, 64.0, 2.0],
            0.5,
            1.0,
            99,
        ))
        .encode()
        .unwrap();
        assert_eq!(snd[0], 0x77);
        assert_eq!(snd[1], 0x00); // inline SoundEvent holder
        let id_len = "minecraft:entity.player.burp".len();
        assert_eq!(snd[2] as usize, id_len);
        assert_eq!(&snd[3..3 + id_len], b"minecraft:entity.player.burp");
        let after_id = 3 + id_len;
        assert_eq!(snd[after_id], 0x00); // has_fixed_range = false
        assert_eq!(snd[after_id + 1], SoundSource::Players as u8);
        assert_eq!(&snd[after_id + 2..after_id + 6], &8i32.to_be_bytes()); // 1.0 * 8
        assert_eq!(&snd[after_id + 6..after_id + 10], &512i32.to_be_bytes()); // 64.0 * 8
        assert_eq!(&snd[after_id + 10..after_id + 14], &16i32.to_be_bytes()); // 2.0 * 8

        // Clientbound PlayerCombatKill (0x45): VarInt player_id + anonymous NBT text component.
        let kill = Clientbound::from(PlayerCombatKill {
            player_id: 7,
            message: "Steve fell from a high place".into(),
        })
        .encode()
        .unwrap();
        assert_eq!(kill[0], 0x45);
        assert_eq!(kill[1], 7);
        assert_eq!(kill[2], 8); // TAG_String
        let msg = b"Steve fell from a high place";
        assert_eq!(&kill[3..5], &(msg.len() as u16).to_be_bytes());
        assert_eq!(&kill[5..], msg);
    }
}

#[cfg(test)]
#[path = "play_tests.rs"]
mod tests;
