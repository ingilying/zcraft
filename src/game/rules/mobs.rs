//! Data-driven vanilla Minecraft Java 26.3 (protocol 777) mob definitions,
//! dimensions, combat/movement stats, sounds, and death drops.
use super::{ItemStack, entity_drops_with_rng};
use rand::Rng;

/// Behavioral category of a mob entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MobCategory {
    Passive,
    Hostile,
}

/// Static vanilla 26.3 attributes for a mob archetype.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MobStats {
    pub max_health: f32,
    pub armor: f32,
    pub half_width: f64,
    pub height: f64,
    /// Horizontal walking speed in blocks/tick.
    pub move_speed: f64,
    /// Base melee attack damage (Normal difficulty).
    pub attack_damage: f32,
    /// Horizontal target acquisition range in blocks.
    pub follow_range: f64,
    /// Client tracking range in chunks (`EntityType.clientTrackingRange()`).
    pub tracking_range_chunks: i32,
    /// True if the mob ignites in unobstructed daylight (e.g. zombies).
    pub burns_in_daylight: bool,
    pub hurt_sound: &'static str,
    pub death_sound: &'static str,
    pub ambient_sound: &'static str,
}

/// Supported living mob archetypes in Phase 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MobKind {
    Pig,
    Cow,
    Sheep,
    Zombie,
}

impl MobKind {
    pub const ALL: [Self; 4] = [Self::Pig, Self::Cow, Self::Sheep, Self::Zombie];

    /// Parse a vanilla entity identifier with or without the `minecraft:` namespace.
    pub fn parse(name: &str) -> Option<Self> {
        let stripped = name.strip_prefix("minecraft:").unwrap_or(name);
        match stripped {
            "pig" => Some(Self::Pig),
            "cow" => Some(Self::Cow),
            "sheep" => Some(Self::Sheep),
            "zombie" => Some(Self::Zombie),
            _ => None,
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Pig => "minecraft:pig",
            Self::Cow => "minecraft:cow",
            Self::Sheep => "minecraft:sheep",
            Self::Zombie => "minecraft:zombie",
        }
    }

    pub const fn short_name(self) -> &'static str {
        match self {
            Self::Pig => "pig",
            Self::Cow => "cow",
            Self::Sheep => "sheep",
            Self::Zombie => "zombie",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Pig => "Pig",
            Self::Cow => "Cow",
            Self::Sheep => "Sheep",
            Self::Zombie => "Zombie",
        }
    }

    /// Official Minecraft Java 26.3 (protocol 777) `minecraft:entity_type` registry IDs
    /// (from `assets/protocol/777/static_registry_ids.json`).
    pub const fn protocol_type_id(self) -> i32 {
        match self {
            Self::Pig => 101,
            Self::Cow => 30,
            Self::Sheep => 114,
            Self::Zombie => 154,
        }
    }

    pub const fn category(self) -> MobCategory {
        match self {
            Self::Pig | Self::Cow | Self::Sheep => MobCategory::Passive,
            Self::Zombie => MobCategory::Hostile,
        }
    }

    pub const fn stats(self) -> MobStats {
        match self {
            Self::Pig => MobStats {
                max_health: 10.0,
                armor: 0.0,
                half_width: 0.45,
                height: 0.9,
                move_speed: 0.14,
                attack_damage: 0.0,
                follow_range: 0.0,
                tracking_range_chunks: 10,
                burns_in_daylight: false,
                hurt_sound: "minecraft:entity.pig.hurt",
                death_sound: "minecraft:entity.pig.death",
                ambient_sound: "minecraft:entity.pig.ambient",
            },
            Self::Cow => MobStats {
                max_health: 10.0,
                armor: 0.0,
                half_width: 0.45,
                height: 1.4,
                move_speed: 0.13,
                attack_damage: 0.0,
                follow_range: 0.0,
                tracking_range_chunks: 10,
                burns_in_daylight: false,
                hurt_sound: "minecraft:entity.cow.hurt",
                death_sound: "minecraft:entity.cow.death",
                ambient_sound: "minecraft:entity.cow.ambient",
            },
            Self::Sheep => MobStats {
                max_health: 8.0,
                armor: 0.0,
                half_width: 0.45,
                height: 1.3,
                move_speed: 0.14,
                attack_damage: 0.0,
                follow_range: 0.0,
                tracking_range_chunks: 10,
                burns_in_daylight: false,
                hurt_sound: "minecraft:entity.sheep.hurt",
                death_sound: "minecraft:entity.sheep.death",
                ambient_sound: "minecraft:entity.sheep.ambient",
            },
            Self::Zombie => MobStats {
                max_health: 20.0,
                armor: 2.0,
                half_width: 0.3,
                height: 1.95,
                move_speed: 0.15,
                attack_damage: 3.0,
                follow_range: 16.0,
                tracking_range_chunks: 8,
                burns_in_daylight: true,
                hurt_sound: "minecraft:entity.zombie.hurt",
                death_sound: "minecraft:entity.zombie.death",
                ambient_sound: "minecraft:entity.zombie.ambient",
            },
        }
    }

    /// Roll official Minecraft 26.3 entity loot table drops for this mob
    /// (cooked meat when killed while burning, plus rare player-kill drops).
    pub fn death_drops(
        self,
        on_fire: bool,
        killed_by_player: bool,
        rng: &mut impl Rng,
    ) -> Vec<ItemStack> {
        entity_drops_with_rng(self.id(), on_fire, killed_by_player, rng)
    }
}
