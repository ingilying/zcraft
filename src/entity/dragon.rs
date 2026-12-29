//! Ender Dragon boss fight state machine (`net.minecraft.world.level.dimension.end.EndDragonFight`).

use std::collections::HashSet;

use uuid::Uuid;

use crate::core::Vec3;

use super::EntityId;

/// Vanilla Ender Dragon maximum health (`200.0`).
pub const ENDER_DRAGON_MAX_HEALTH: f32 = 200.0;

/// Ender Dragon AI flight/perch phases (`net.minecraft.world.entity.boss.enderdragon.phases.EnderDragonPhase`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum DragonPhase {
    HoldingPattern = 0,
    StrafePlayer = 1,
    LandingApproach = 2,
    Landing = 3,
    Takeoff = 4,
    SittingFlaming = 5,
    SittingScanning = 6,
    SittingAttacking = 7,
    ChargingPlayer = 8,
    Dying = 9,
    Hovering = 10,
}

impl DragonPhase {
    pub const fn is_sitting(self) -> bool {
        matches!(
            self,
            Self::SittingFlaming | Self::SittingScanning | Self::SittingAttacking
        )
    }

    pub const fn from_id(id: i32) -> Self {
        match id {
            0 => Self::HoldingPattern,
            1 => Self::StrafePlayer,
            2 => Self::LandingApproach,
            3 => Self::Landing,
            4 => Self::Takeoff,
            5 => Self::SittingFlaming,
            6 => Self::SittingScanning,
            7 => Self::SittingAttacking,
            8 => Self::ChargingPlayer,
            9 => Self::Dying,
            10 => Self::Hovering,
            _ => Self::HoldingPattern,
        }
    }
}

/// Persistent phase state attached to `minecraft:ender_dragon` entities in `EntityStore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DragonState {
    pub phase: DragonPhase,
}

impl Default for DragonState {
    fn default() -> Self {
        Self {
            phase: DragonPhase::Hovering,
        }
    }
}

/// An End Crystal perched atop one of the 10 obsidian pillars.
#[derive(Debug, Clone)]
pub struct EndCrystalState {
    pub entity_id: EntityId,
    pub pos: Vec3,
    pub alive: bool,
}

/// Persistent in-memory End Dragon boss fight state for `minecraft:the_end`.
#[derive(Debug, Clone)]
pub struct EnderDragonFight {
    pub boss_bar_id: Uuid,
    pub dragon_entity_id: Option<EntityId>,
    pub health: f32,
    pub phase: DragonPhase,
    pub phase_ticks: u32,
    pub orbit_angle: f64,
    pub pos: Vec3,
    pub crystals: Vec<EndCrystalState>,
    pub healing_crystal: Option<EntityId>,
    pub active: bool,
    pub viewers: HashSet<EntityId>,
}

impl Default for EnderDragonFight {
    fn default() -> Self {
        Self::new()
    }
}

impl EnderDragonFight {
    pub fn new() -> Self {
        Self {
            boss_bar_id: Uuid::new_v4(),
            dragon_entity_id: None,
            health: ENDER_DRAGON_MAX_HEALTH,
            phase: DragonPhase::HoldingPattern,
            phase_ticks: 0,
            orbit_angle: 0.0,
            pos: Vec3::new(0.0, 96.0, 42.0),
            crystals: Vec::new(),
            healing_crystal: None,
            active: false,
            viewers: HashSet::new(),
        }
    }

    pub fn progress(&self) -> f32 {
        (self.health / ENDER_DRAGON_MAX_HEALTH).clamp(0.0, 1.0)
    }

    /// Advances the dragon state machine by one tick. Returns `(new_pos, yaw, healed)`.
    pub fn tick_step(&mut self, nearest_player: Option<Vec3>) -> (Vec3, f32, bool) {
        self.phase_ticks = self.phase_ticks.saturating_add(1);
        let mut healed = false;

        // Link to nearest alive crystal within 32 blocks while airborne
        self.healing_crystal = if !self.phase.is_sitting() {
            self.crystals
                .iter()
                .filter(|c| c.alive && c.pos.distance_squared(self.pos) <= 32.0 * 32.0)
                .min_by(|a, b| {
                    a.pos
                        .distance_squared(self.pos)
                        .total_cmp(&b.pos.distance_squared(self.pos))
                })
                .map(|c| c.entity_id)
        } else {
            None
        };

        if self.healing_crystal.is_some() && self.health < ENDER_DRAGON_MAX_HEALTH {
            self.health = (self.health + 0.2).min(ENDER_DRAGON_MAX_HEALTH);
            healed = true;
        }

        let prev = self.pos;
        match self.phase {
            DragonPhase::HoldingPattern => {
                self.orbit_angle = (self.orbit_angle + 0.03) % std::f64::consts::TAU;
                self.pos = Vec3::new(
                    self.orbit_angle.cos() * 42.0,
                    84.0 + (self.orbit_angle * 2.0).sin() * 4.0,
                    self.orbit_angle.sin() * 42.0,
                );
                if self.phase_ticks >= 160 {
                    self.phase = if nearest_player.is_some() {
                        DragonPhase::StrafePlayer
                    } else {
                        DragonPhase::LandingApproach
                    };
                    self.phase_ticks = 0;
                }
            }
            DragonPhase::StrafePlayer | DragonPhase::ChargingPlayer => {
                if let Some(target) = nearest_player {
                    let dx = target.x - self.pos.x;
                    let dy = (target.y + 4.0) - self.pos.y;
                    let dz = target.z - self.pos.z;
                    let len = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-6);
                    let speed = 1.1;
                    self.pos = Vec3::new(
                        self.pos.x + dx / len * speed,
                        self.pos.y + dy / len * speed,
                        self.pos.z + dz / len * speed,
                    );
                }
                if self.phase_ticks >= 80 {
                    self.phase = DragonPhase::LandingApproach;
                    self.phase_ticks = 0;
                }
            }
            DragonPhase::LandingApproach | DragonPhase::Landing => {
                let perch = Vec3::new(0.5, 67.0, 0.5);
                let dx = perch.x - self.pos.x;
                let dy = perch.y - self.pos.y;
                let dz = perch.z - self.pos.z;
                let len = (dx * dx + dy * dy + dz * dz).sqrt();
                if len <= 1.5 {
                    self.pos = perch;
                    self.phase = DragonPhase::SittingFlaming;
                    self.phase_ticks = 0;
                } else {
                    let speed = 1.2;
                    self.pos = Vec3::new(
                        self.pos.x + dx / len * speed,
                        self.pos.y + dy / len * speed,
                        self.pos.z + dz / len * speed,
                    );
                }
            }
            DragonPhase::SittingFlaming => {
                self.pos = Vec3::new(0.5, 67.0, 0.5);
                if self.phase_ticks >= 60 {
                    self.phase = DragonPhase::SittingScanning;
                    self.phase_ticks = 0;
                }
            }
            DragonPhase::SittingScanning | DragonPhase::SittingAttacking => {
                self.pos = Vec3::new(0.5, 67.0, 0.5);
                if self.phase_ticks >= 40 {
                    self.phase = DragonPhase::Takeoff;
                    self.phase_ticks = 0;
                }
            }
            DragonPhase::Takeoff => {
                self.pos.y += 0.9;
                if self.pos.y >= 84.0 || self.phase_ticks >= 30 {
                    self.phase = DragonPhase::HoldingPattern;
                    self.phase_ticks = 0;
                }
            }
            DragonPhase::Dying | DragonPhase::Hovering => {}
        }

        let dx = self.pos.x - prev.x;
        let dz = self.pos.z - prev.z;
        let yaw = if dx * dx + dz * dz > 1e-6 {
            (-dx).atan2(dz).to_degrees() as f32
        } else {
            0.0
        };
        (self.pos, yaw, healed)
    }

    /// Destroys an End Crystal by entity ID. Returns `(found_alive, crystal_pos, was_healing)`.
    pub fn destroy_crystal(&mut self, crystal_id: EntityId) -> Option<(Vec3, bool)> {
        let crystal = self
            .crystals
            .iter_mut()
            .find(|c| c.entity_id == crystal_id && c.alive)?;
        crystal.alive = false;
        let pos = crystal.pos;
        let was_healing = self.healing_crystal == Some(crystal_id);
        if was_healing {
            self.healing_crystal = None;
        }
        Some((pos, was_healing))
    }
}
