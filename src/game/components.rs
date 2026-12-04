//! Granular, pure-data ECS Components for authoritative gameplay entities.
//!
//! Entities are composed from fine-grained shared components (`Position`,
//! `Rotation`, `Velocity`, `NetworkEntityId`, `EntityUuid`) and specialized
//! player components (`Health`, `Hunger`, `PlayerActivity`) rather than
//! monolithic entity structs.
use super::io::OpenContainer;
use crate::{
    config::GameMode,
    game::{
        CREATIVE_BLOCK_REACH, FoodProperties, Hand, Inventory, Item, ItemStack, MobKind,
        PLAYER_EYE_HEIGHT, PLAYER_HALF_WIDTH, PLAYER_HEIGHT, SURVIVAL_BLOCK_REACH,
    },
    protocol::packets::play_entities::EntityPose,
    world::{self, Aabb, BlockPos},
};
use bevy_ecs::prelude::Component;
use std::collections::HashSet;
use uuid::Uuid;

// ============================================================================
// Entity Markers
// ============================================================================

/// Marker component for online player entities.
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct PlayerMarker;

/// Marker component for dropped item entities in the world.
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct ItemDropMarker;

/// Marker component for non-player living mob entities in the world.
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct MobMarker;

/// Archetype of a living mob entity.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct MobType(pub MobKind);

/// Authoritative per-mob AI, combat cooldown, fall distance, and death timer state.
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct MobAiState {
    /// Active wander destination `[x, z]`, if any.
    pub wander_target: Option<[f64; 2]>,
    /// Ticks remaining before picking a new wander target or pausing.
    pub wander_cooldown: u16,
    /// Remaining panic ticks (passive mobs flee after being hurt).
    pub panic_ticks: u16,
    /// Normalized horizontal flee direction `[dx, dz]` while panicking.
    pub panic_dir: [f64; 2],
    /// Currently targeted player UUID (hostile mobs).
    pub target_player: Option<Uuid>,
    /// Remaining melee attack cooldown ticks (vanilla 20 ticks = 1.0s).
    pub attack_cooldown: u16,
    /// Remaining ticks after death before despawn (vanilla 20 ticks = 1.0s).
    pub death_ticks: u16,
    /// Accumulated fall distance for living-entity fall damage.
    pub fall_distance: f64,
    /// Ticks until next ambient sound check.
    pub ambient_cooldown: u16,
}

/// Network synchronization throttling & diff state for a living mob entity.
#[derive(Component, Debug, Clone, Copy)]
pub struct MobSyncState {
    pub last_synced_pos: [f64; 3],
    pub last_synced_yaw: f32,
    pub last_synced_pitch: f32,
    pub last_on_ground: bool,
    pub last_on_fire: bool,
    pub last_health: f32,
    pub ticks_since_sync: u8,
}

// ============================================================================
// Shared Cross-Entity Identity & Spatial Components
// ============================================================================

/// Protocol-visible entity ID shared by players and world entities.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkEntityId(pub i32);

/// Stable UUID for entities.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityUuid(pub Uuid);

/// World-space 3D position shared by players, item drops, and future entities.
#[derive(Component, Debug, Default, Clone, Copy, PartialEq)]
pub struct Position(pub [f64; 3]);

/// Entity orientation in degrees (yaw, pitch).
#[derive(Component, Debug, Default, Clone, Copy, PartialEq)]
pub struct Rotation {
    pub yaw: f32,
    pub pitch: f32,
}

/// World-space 3D velocity in blocks/tick.
#[derive(Component, Debug, Default, Clone, Copy, PartialEq)]
pub struct Velocity(pub [f64; 3]);

/// Generic entity collision dimensions (horizontal half-width and total height)
/// anchored at the entity's feet `Position`.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct BoundingBox {
    pub half_width: f64,
    pub height: f64,
}

impl BoundingBox {
    pub const fn new(half_width: f64, height: f64) -> Self {
        Self { half_width, height }
    }

    pub const fn player() -> Self {
        Self::new(PLAYER_HALF_WIDTH, PLAYER_HEIGHT)
    }

    pub const fn item_drop() -> Self {
        Self::new(0.125, 0.25)
    }

    pub fn aabb_at(self, pos: Position) -> Aabb {
        Aabb::from_feet(pos.0, self.half_width, self.height)
    }
}

/// Generic rigid-body voxel physics parameters and contact flags shared by
/// dropped items, future mobs, and projectiles.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct PhysicsBody {
    pub gravity: f64,
    pub air_drag: f64,
    pub ground_friction: f64,
    pub step_height: f64,
    pub bounce: f64,
    pub on_ground: bool,
    pub in_water: bool,
    pub in_lava: bool,
    pub no_physics: bool,
}

impl PhysicsBody {
    /// Vanilla `ItemEntity` physics constants (gravity 0.04, air drag 0.98,
    /// ground friction 0.6, vertical bounce 0.5).
    pub const fn item_drop() -> Self {
        Self {
            gravity: 0.04,
            air_drag: 0.98,
            ground_friction: 0.6,
            step_height: 0.0,
            bounce: 0.5,
            on_ground: false,
            in_water: false,
            in_lava: false,
            no_physics: false,
        }
    }

    /// Vanilla `LivingEntity` / mob defaults (gravity 0.08, step height 0.6).
    pub const fn living() -> Self {
        Self {
            gravity: 0.08,
            air_drag: 0.98,
            ground_friction: 0.6,
            step_height: 0.6,
            bounce: 0.0,
            on_ground: false,
            in_water: false,
            in_lava: false,
            no_physics: false,
        }
    }
}

// ============================================================================
// Granular Player Components
// ============================================================================

/// Low-frequency player identity, game mode, and respawn metadata.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct PlayerProfile {
    pub name: String,
    pub game_mode: GameMode,
    pub respawn_point: Option<BlockPos>,
}

impl PlayerProfile {
    pub fn is_creative(&self) -> bool {
        self.game_mode == GameMode::Creative
    }

    pub fn is_survival(&self) -> bool {
        self.game_mode == GameMode::Survival
    }

    pub fn can_interact(&self) -> bool {
        matches!(self.game_mode, GameMode::Creative | GameMode::Survival)
    }

    pub fn block_reach(&self) -> f64 {
        if self.is_creative() {
            CREATIVE_BLOCK_REACH
        } else {
            SURVIVAL_BLOCK_REACH
        }
    }
}

/// Movement posture flags and accumulated fall distance.
#[derive(Component, Debug, Default, Clone, Copy, PartialEq)]
pub struct MovementState {
    pub on_ground: bool,
    pub sneaking: bool,
    pub sprinting: bool,
    pub fall_distance: f64,
}

/// Living entity health, death state, and hurt invulnerability timestamp (in ticks).
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct Health {
    pub current: f32,
    pub last_hurt_tick: Option<u64>,
    pub last_hurt_amount: f32,
    pub dead: bool,
}

impl Default for Health {
    fn default() -> Self {
        Self {
            current: 20.0,
            last_hurt_tick: None,
            last_hurt_amount: 0.0,
            dead: false,
        }
    }
}

/// Vanilla `Entity.TOTAL_AIR_SUPPLY` = 300 ticks (15 seconds underwater).
pub const MAX_AIR_SUPPLY: i16 = 300;

/// Melee attack cooldown tracker (ticks since last attack).
#[derive(Component, Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CombatState {
    pub last_attack_tick: u64,
}

/// Environmental hazard timers: burning ticks remaining and underwater air supply.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvironmentState {
    pub fire_ticks: i16,
    pub air_supply: i16,
}

impl Default for EnvironmentState {
    fn default() -> Self {
        Self {
            fire_ticks: 0,
            air_supply: MAX_AIR_SUPPLY,
        }
    }
}

/// Vanilla player experience progress (`Player.experienceLevel/Progress/Total`).
#[derive(Component, Debug, Default, Clone, Copy, PartialEq)]
pub struct Experience {
    pub level: i32,
    pub progress: f32,
    pub total: i32,
}

impl Experience {
    pub fn xp_needed_for_next_level(&self) -> i32 {
        if self.level >= 30 {
            112 + (self.level - 30) * 9
        } else if self.level >= 15 {
            37 + (self.level - 15) * 5
        } else {
            7 + self.level * 2
        }
    }

    /// Add experience points matching `Player.giveExperiencePoints`.
    /// Returns `true` if the player gained at least one level.
    pub fn add_points(&mut self, points: i32) -> bool {
        if points == 0 {
            return false;
        }
        let prev_level = self.level;
        self.progress += points as f32 / self.xp_needed_for_next_level() as f32;
        self.total = self.total.saturating_add(points).max(0);

        while self.progress < 0.0 {
            let remaining = self.progress * self.xp_needed_for_next_level() as f32;
            if self.level > 0 {
                self.level -= 1;
                self.progress = 1.0 + remaining / self.xp_needed_for_next_level() as f32;
            } else {
                self.level = 0;
                self.progress = 0.0;
                self.total = 0;
            }
        }
        while self.progress >= 1.0 {
            self.progress = (self.progress - 1.0) * self.xp_needed_for_next_level() as f32;
            self.level = self.level.saturating_add(1);
            self.progress /= self.xp_needed_for_next_level() as f32;
        }
        self.level > prev_level
    }
}

/// Vanilla `FoodData` state (hunger, saturation, exhaustion, regen/starvation timer).
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct Hunger {
    pub food: i32,
    pub saturation: f32,
    pub exhaustion: f32,
    pub tick_timer: u16,
}

impl Default for Hunger {
    fn default() -> Self {
        Self {
            food: 20,
            saturation: 5.0,
            exhaustion: 0.0,
            tick_timer: 0,
        }
    }
}

/// Authoritative 46-slot player inventory.
#[derive(Component, Debug, Clone)]
pub struct PlayerInventory(pub Inventory);

impl std::ops::Deref for PlayerInventory {
    type Target = Inventory;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for PlayerInventory {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Active open container screen state for a player.
#[derive(Component, Debug, Clone)]
pub struct PlayerContainer {
    pub open: Option<OpenContainer>,
    pub next_window_id: u8,
}

impl Default for PlayerContainer {
    fn default() -> Self {
        Self {
            open: None,
            next_window_id: 1,
        }
    }
}

impl PlayerContainer {
    pub fn allocate_window_id(&mut self) -> u8 {
        let id = self.next_window_id;
        self.next_window_id = if id >= 100 { 1 } else { id + 1 };
        id
    }
}

/// Gameplay-relevant view/teleport gating state synced from the transport layer.
#[derive(Component, Debug, Default, Clone)]
pub struct PlayerViewState {
    pub tracked_chunks: HashSet<[i32; 2]>,
    pub pending_teleport: bool,
}

/// Last network-synced snapshot per player (mirrors vanilla
/// `ServerPlayer.lastSentHealth/Food/Exp` + `ServerEntity` dirty metadata/equipment).
/// Diffed automatically in `GamePhase::SyncOutputs` so gameplay systems only mutate components.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct PlayerSyncTracker {
    pub last_health_bits: u32,
    pub last_food: i32,
    pub last_saturation_bits: u32,
    pub last_xp_level: i32,
    pub last_xp_progress_bits: u32,
    pub last_xp_total: i32,
    pub last_on_fire: bool,
    pub last_sneaking: bool,
    pub last_sprinting: bool,
    pub last_air_supply: i16,
    pub last_main_hand: Option<ItemStack>,
    pub last_off_hand: Option<ItemStack>,
    pub last_armor: [Option<ItemStack>; 4],
}

impl PlayerSyncTracker {
    pub fn from_initial(player: &super::Player, inv: &Inventory) -> Self {
        Self {
            last_health_bits: player.health.to_bits(),
            last_food: player.food,
            last_saturation_bits: player.saturation.to_bits(),
            last_xp_level: player.xp_level,
            last_xp_progress_bits: player.xp_progress.to_bits(),
            last_xp_total: player.xp_total,
            last_on_fire: player.fire_ticks > 0,
            last_sneaking: player.sneaking,
            last_sprinting: player.sprinting,
            last_air_supply: player.air_supply,
            last_main_hand: inv.hand(Hand::Main),
            last_off_hand: inv.hand(Hand::Off),
            last_armor: inv.armor_equipment(),
        }
    }

    pub fn record_vitals(&mut self, health: f32, food: i32, saturation: f32) {
        self.last_health_bits = health.to_bits();
        self.last_food = food;
        self.last_saturation_bits = saturation.to_bits();
    }

    pub fn record_experience(&mut self, xp: Experience) {
        self.last_xp_level = xp.level;
        self.last_xp_progress_bits = xp.progress.to_bits();
        self.last_xp_total = xp.total;
    }
}

// ============================================================================
// High-Frequency Transient Player Activity (mutated in-place, zero archetype churn)
// ============================================================================

/// State tracked while a player is actively eating a food item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EatingState {
    pub hand: Hand,
    pub item: Item,
    pub start_tick: u64,
    pub required_ticks: u16,
}

/// State tracked while a Survival-mode player is actively mining a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MiningState {
    pub target: BlockPos,
    pub start_tick: u64,
}

/// High-frequency transient player activities stored directly as mutable fields
/// so same-tick start/cancel/finish transitions are immediately visible without
/// deferred `Commands` latency or ECS archetype moves.
#[derive(Component, Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PlayerActivity {
    pub eating: Option<EatingState>,
    pub mining: Option<MiningState>,
}

// ============================================================================
// Granular Item Drop Components
// ============================================================================

/// Item stack carried by a dropped item entity.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemStackComp(pub ItemStack);

/// Age and pickup cooldown (in ticks) of a dropped item entity.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropLifecycle {
    pub age: u16,
    pub pickup_delay: u16,
}

/// Throttled network position sync state for a dropped item entity.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct DropSyncState {
    pub last_synced_pos: [f64; 3],
    pub ticks_since_sync: u16,
}

// ============================================================================
// Pure Stateless Gameplay Helpers over Granular Components
// ============================================================================

pub fn entity_pose(pos: Position, rot: Rotation, movement: MovementState) -> EntityPose {
    EntityPose::new(pos.0, rot.yaw, rot.pitch, movement.on_ground)
}

pub fn player_eye_position(pos: Position) -> [f64; 3] {
    [pos.0[0], pos.0[1] + PLAYER_EYE_HEIGHT, pos.0[2]]
}

pub fn position_in_reach(pos: Position, reach: f64, target: BlockPos) -> bool {
    player_eye_position(pos)
        .into_iter()
        .zip(target.0)
        .map(|(p, b)| {
            let b = f64::from(b);
            (p - p.clamp(b, b + 1.0)).powi(2)
        })
        .sum::<f64>()
        <= reach * reach
}

pub fn player_in_reach(pos: Position, profile: &PlayerProfile, target: BlockPos) -> bool {
    position_in_reach(pos, profile.block_reach(), target)
}

pub fn player_intersects_block(pos: Position, target: BlockPos) -> bool {
    BoundingBox::player()
        .aabb_at(pos)
        .intersects(Aabb::unit_block(target))
}

pub fn position_in_bounds([x, y, z]: [f64; 3]) -> bool {
    (-world::WORLD_LIMIT..=world::WORLD_LIMIT).contains(&x)
        && (-world::WORLD_LIMIT..=world::WORLD_LIMIT).contains(&z)
        && y.is_finite()
        && y.abs() <= 20_000_000.0
}

/// Apply consumed food nutrition and saturation (vanilla `FoodData.eat`).
pub fn eat_food(hunger: &mut Hunger, props: FoodProperties) {
    hunger.food = (hunger.food + props.nutrition).min(20);
    hunger.saturation = (hunger.saturation + props.saturation).min(hunger.food as f32);
}

/// Accumulate vanilla `FoodData` exhaustion (clamped at 40.0).
pub fn add_exhaustion(hunger: &mut Hunger, is_survival: bool, is_dead: bool, amount: f32) {
    if is_survival && !is_dead && amount > 0.0 && amount.is_finite() {
        hunger.exhaustion = (hunger.exhaustion + amount).min(40.0);
    }
}

/// Advance vanilla `FoodData.tick()` by 1 tick for a living Survival player.
/// Returns `(vitals_changed, starved_hurt)`.
pub fn tick_hunger_and_regen(health: &mut Health, hunger: &mut Hunger) -> (bool, bool) {
    let prev = (health.current, hunger.food, hunger.saturation);
    let mut starved_hurt = false;

    if hunger.exhaustion > 4.0 {
        hunger.exhaustion -= 4.0;
        if hunger.saturation > 0.0 {
            hunger.saturation = (hunger.saturation - 1.0).max(0.0);
        } else {
            hunger.food = (hunger.food - 1).max(0);
        }
    }

    if hunger.saturation > 0.0 && health.current < 20.0 && hunger.food >= 20 {
        hunger.tick_timer += 1;
        if hunger.tick_timer >= 10 {
            let boost = hunger.saturation.min(6.0);
            health.current = (health.current + boost / 6.0).min(20.0);
            hunger.exhaustion = (hunger.exhaustion + boost).min(40.0);
            hunger.tick_timer = 0;
        }
    } else if hunger.food >= 18 && health.current < 20.0 {
        hunger.tick_timer += 1;
        if hunger.tick_timer >= 80 {
            health.current = (health.current + 1.0).min(20.0);
            hunger.exhaustion = (hunger.exhaustion + 6.0).min(40.0);
            hunger.tick_timer = 0;
        }
    } else if hunger.food <= 0 {
        hunger.tick_timer += 1;
        if hunger.tick_timer >= 80 {
            if health.current > 1.0 {
                health.current = (health.current - 1.0).max(1.0);
                starved_hurt = true;
            }
            hunger.tick_timer = 0;
        }
    } else {
        hunger.tick_timer = 0;
    }

    let changed = (health.current, hunger.food, hunger.saturation) != prev;
    (changed, starved_hurt)
}
