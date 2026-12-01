//! Pure persistence / join / reconfiguration DTO for player state.
//!
//! Live authoritative player simulation runs strictly on granular ECS components
//! in [`crate::game::components`]; `Player` only carries snapshots across login,
//! Anvil `playerdata`, and Play ↔ Configuration handoffs.
use crate::{
    config::GameMode,
    game::components::position_in_bounds,
    protocol::packets::play_entities::EntityPose,
    world::{self, BlockPos},
};
use uuid::Uuid;

pub const PLAYER_EYE_HEIGHT: f64 = 1.62;
pub const PLAYER_HALF_WIDTH: f64 = 0.3;
pub const PLAYER_HEIGHT: f64 = 1.8;
/// Vanilla `Attributes.BLOCK_INTERACTION_RANGE` (4.5 Survival, 5.0 Creative)
/// plus `ServerPlayerGameMode`'s +1.0 server reach tolerance.
pub const SURVIVAL_BLOCK_REACH: f64 = 5.5;
pub const CREATIVE_BLOCK_REACH: f64 = 6.0;
/// Vanilla `LivingEntity.invulnerableDuration / 2` = 10 ticks (500 ms at 20 TPS).
pub const HURT_INVULNERABILITY_TICKS: u64 = 10;

/// Persistence and session-boundary DTO representing a player's serialized state.
#[derive(Debug, Clone)]
pub struct Player {
    pub entity_id: i32,
    pub uuid: Uuid,
    pub name: String,
    pub game_mode: GameMode,
    pub position: [f64; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
    pub sneaking: bool,
    pub sprinting: bool,
    pub health: f32,
    pub food: i32,
    pub saturation: f32,
    pub exhaustion: f32,
    pub food_tick_timer: u16,
    /// Active eating state: `(hand, item, start_tick, required_eat_ticks)`.
    pub eating: Option<(super::Hand, super::Item, u64, u16)>,
    pub fall_distance: f64,
    pub dead: bool,
    pub last_hurt_tick: Option<u64>,
    pub respawn_point: Option<BlockPos>,
    pub fire_ticks: i16,
    pub air_supply: i16,
    pub xp_level: i32,
    pub xp_progress: f32,
    pub xp_total: i32,
}

impl Player {
    pub fn at_spawn(entity_id: i32, uuid: Uuid, name: String, game_mode: GameMode) -> Self {
        Self {
            entity_id,
            uuid,
            name,
            game_mode,
            position: [world::SPAWN_X, world::SPAWN_Y, world::SPAWN_Z],
            yaw: 0.0,
            pitch: 0.0,
            on_ground: false,
            sneaking: false,
            sprinting: false,
            health: 20.0,
            food: 20,
            saturation: 5.0,
            exhaustion: 0.0,
            food_tick_timer: 0,
            eating: None,
            fall_distance: 0.0,
            dead: false,
            last_hurt_tick: None,
            respawn_point: None,
            fire_ticks: 0,
            air_supply: crate::game::components::MAX_AIR_SUPPLY,
            xp_level: 0,
            xp_progress: 0.0,
            xp_total: 0,
        }
    }

    pub fn position_in_bounds(pos: [f64; 3]) -> bool {
        position_in_bounds(pos)
    }

    pub fn pose(&self) -> EntityPose {
        EntityPose::new(self.position, self.yaw, self.pitch, self.on_ground)
    }
}
