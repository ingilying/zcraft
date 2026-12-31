//! Unified entity model (`net.minecraft.world.entity.{Entity, LivingEntity, Player, ItemEntity}`).
//!
//! Entities are owned directly by `ServerLevel` and ticked lock-free in the 20 TPS main loop.

pub mod ai;
pub mod aquatic;
pub mod brain;
pub mod combat;
pub mod components;
pub mod dragon;
pub mod effect;
pub mod enchant;
pub mod hunger;
pub mod inventory;
pub mod item;
pub mod menu;
pub mod mining;
pub mod nbt_codec;
pub mod physics;
pub mod projectile;
pub mod store;

use crate::core::{ChunkPos, ProfileProperty, Vec3};

pub use ai::{
    AvoidSpecies, BodyRotationControl, JumpControl, LookControl, MobControls, MobKind, MobSensing,
    MoveControl, MoveOperation, PaperNeighbor, PaperPath, PaperPathNode, PaperPathScratch,
    SmoothSwimParams, TargetReachCache, find_path, paper_find_path,
};
pub use brain::{
    Activity, BehaviorKind, BehaviorNode, BehaviorStatus, BrainExecutor, BrainPositionTarget,
    BrainSchedule, BrainWalkTarget, GlobalPos, MemoryCodecKind, MemoryModuleType, MemorySlot,
    MemoryStatus, MemoryValue, MobBrain, OrderPolicy, RunningPolicy, SensorInstance, SensorType,
    TonguePhase, WeightedBehavior, mob_uses_brain, shuffle_weighted_behaviors,
};
pub use components::{
    ActivationState, Ageable, Collider, CoreBundle, CreeperState, EntityIdentity,
    ExperienceOrbBundle, FallingBlockBundle, GuardianState, HandEquipment, ItemBundle, Leashable,
    MobCombatTarget, MobCore, MobMount, MobNavigation, MoveIntent, PlayerBundle, PlayerState,
    PrimedTntBundle, ProjectileBundle, SheepState, SkeletonRangedState, Tameable, VehicleBundle,
    Velocity, VillagerState, build_mob_entity, entity_blocks_building,
};
pub use dragon::{
    DragonPhase, DragonState, ENDER_DRAGON_MAX_HEALTH, EndCrystalState, EnderDragonFight,
};
pub use effect::{ActiveEffect, effect_amplifier, has_effect};
pub use inventory::{HOTBAR_START, Inventory, OFFHAND_SLOT, PLAYER_INVENTORY_SLOTS, click_type};
pub use item::{DEFAULT_MAX_STACK, ItemComponents, ItemStack};
pub use menu::{OpenMenu, OpenMenuKind};
pub use mining::{MiningSession, calc_destroy_progress, can_harvest_block};
pub use nbt_codec::{entity_from_nbt, entity_from_nbt_at, entity_to_nbt};
pub use physics::{
    CollisionResult, FALL_DAMAGE_THRESHOLD, HORIZONTAL_DRAG, ITEM_GRAVITY, LIVING_GRAVITY,
    VERTICAL_DRAG, calculate_fall_damage, knockback_motion, knockback_velocity,
    resolve_aabb_movement,
};
pub use projectile::{ProjectileData, ProjectileKind, launch_velocity, segment_aabb_intersect};
pub use store::{EntityStore, TransferredEntity};

/// Unique runtime entity identifier within a world.
pub type EntityId = i32;

/// Player game mode (`net.minecraft.world.level.GameType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum GameMode {
    Survival = 0,
    Creative = 1,
    Adventure = 2,
    Spectator = 3,
}

impl GameMode {
    pub fn as_f32(self) -> f32 {
        f32::from(self as u8)
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Survival => "Survival",
            Self::Creative => "Creative",
            Self::Adventure => "Adventure",
            Self::Spectator => "Spectator",
        }
    }
}

/// Entity position, rotation, groundedness, and tracker sync dirty flag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub position: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
    /// Marked `true` whenever transform mutates via `set_transform` and cleared at tick end.
    pub dirty: bool,
}

impl Transform {
    pub const fn new(position: Vec3, yaw: f32, pitch: f32, on_ground: bool) -> Self {
        Self {
            position,
            yaw,
            pitch,
            on_ground,
            dirty: false,
        }
    }

    pub fn set_transform(
        &mut self,
        position: Vec3,
        yaw: Option<f32>,
        pitch: Option<f32>,
        on_ground: bool,
    ) {
        self.position = position;
        if let Some(y) = yaw {
            self.yaw = y;
        }
        if let Some(p) = pitch {
            self.pitch = p;
        }
        self.on_ground = on_ground;
        self.dirty = true;
    }
}

/// Shared living-entity stats (health, hunger, fall distance, invulnerability frames).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LivingStats {
    pub stuck: physics::Stuck,
    pub health: f32,
    pub max_health: f32,
    pub food: i32,
    pub saturation: f32,
    pub fall_distance: f64,
    pub invulnerable_ticks: u16,
    pub dead: bool,
    pub exhaustion: f32,
    pub air_supply: i32,
    pub fire_ticks: i32,
    pub ticks_frozen: i32,
    pub drown_timer: u8,
    pub void_timer: u8,
    pub suffocate_timer: u8,
    pub freeze_timer: u8,
}

impl Default for LivingStats {
    fn default() -> Self {
        Self {
            stuck: Default::default(),
            health: 20.0,
            max_health: 20.0,
            food: 20,
            saturation: 5.0,
            fall_distance: 0.0,
            invulnerable_ticks: 0,
            dead: false,
            exhaustion: 0.0,
            air_supply: 300,
            fire_ticks: 0,
            ticks_frozen: 0,
            drown_timer: 0,
            void_timer: 0,
            suffocate_timer: 0,
            freeze_timer: 0,
        }
    }
}

/// Active item use state (eating, blocking with a shield, drawing a bow).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsingItem {
    pub hand: i32,
    pub slot: usize,
    pub item_id: u32,
    pub ticks: u32,
}

impl UsingItem {
    /// Bit 0 marks active use, bit 1 selects the off hand.
    pub(crate) fn living_flags(&self) -> u8 {
        if self.hand == 1 { 3 } else { 1 }
    }

    pub(crate) fn matches(&self, player: &PlayerData) -> bool {
        let slot = if self.hand == 1 {
            OFFHAND_SLOT
        } else {
            player.inventory.selected_slot_index()
        };
        let stack = player.inventory.get(slot);
        self.slot == slot && !stack.is_empty() && stack.item_id == self.item_id
    }
}

/// High-level entity classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityKind {
    Player,
    Item,
    Mob,
    Projectile,
    FallingBlock,
    PrimedTnt,
    ExperienceOrb,
    Vehicle,
}

/// Vanilla ability values, distinct from the movement speed attribute.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AbilitySpeeds {
    pub walk: f32,
    pub fly: f32,
}

impl Default for AbilitySpeeds {
    fn default() -> Self {
        Self {
            walk: 0.1,
            fly: 0.05,
        }
    }
}

/// Packet accounting shared by a player and their controlled vehicle.
#[derive(Debug, Clone)]
pub(crate) struct MovementWindow {
    pub tick: u64,
    pub subject: EntityId,
    pub origin: Vec3,
    pub packets: u32,
    pub allowance: u32,
    pub clock: std::time::Instant,
}

/// Player-specific state attached to player entities.
#[derive(Debug, Clone)]
pub struct PlayerData {
    pub name: String,
    pub properties: Vec<ProfileProperty>,
    pub game_mode: GameMode,
    pub inventory: Inventory,
    pub current_chunk: ChunkPos,
    pub view_distance: i32,
    pub portal_cooldown: u32,
    pub sneaking: bool,
    pub sprinting: bool,
    pub swimming: bool,
    /// Forced crouch or crawl when there is no clearance to stand.
    pub(crate) restricted_pose: Option<u8>,
    pub flying: bool,
    pub ability_speeds: AbilitySpeeds,
    /// Remaining ticks exempt from Paper's moved-wrongly check after special impulses.
    pub post_impulse_grace_ticks: u32,
    pub skin_parts: u8,
    pub main_hand: u8,
    pub next_container_id: u8,
    pub open_menu: Option<OpenMenu>,
    pub ticks_since_last_attack: u32,
    pub effects: Vec<ActiveEffect>,
    pub xp_level: i32,
    pub xp_progress: f32,
    pub total_xp: i32,
    pub xp_seed: i32,
    /// `FoodData.tickTimer` split into its mutually exclusive regen and starvation uses.
    pub regen_timer: u32,
    pub starve_timer: u32,
    /// Movement accepted since the last survival tick (`ServerPlayer.checkMovementStatistics`).
    pub move_delta: Vec3,
    /// Exhaustion from ground jumps started since the last survival tick (`Player.jumpFromGround`).
    pub jump_exhaustion: f32,
    pub shield_cooldown_ticks: u16,
    /// Per-cooldown-group remaining ticks (`ServerItemCooldowns`). Group names are
    /// identifiers such as `"minecraft:ender_pearl"`.
    pub item_cooldowns: Vec<(String, u32)>,
    /// Personal respawn point `(dimension_id, block_pos, yaw_angle)`.
    pub respawn_point: Option<(String, crate::core::BlockPos, f32)>,
    /// Bed position while sleeping, `None` when awake.
    pub sleeping_pos: Option<crate::core::BlockPos>,
    /// Ticks spent continuously sleeping (night skips at `>= 100`).
    pub sleep_ticks: u16,
    pub shoulders: [Option<Box<crate::nbt::NbtCompound>>; 2],
    pub(crate) shoulder_tick: u64,
    /// Paper custom stat `minecraft:time_since_rest`.
    pub time_since_rest: u32,
    /// True while gliding with an elytra (`FLAG_FALL_FLYING` / `POSE_FALL_FLYING`).
    pub fall_flying: bool,
    /// Cumulative ticks gliding with an elytra (damages elytra by 1 every 20 ticks).
    pub fall_flying_ticks: u32,
    /// Remaining attached firework lifetimes in ticks.
    pub(crate) glide_rockets: Vec<u16>,
    /// Previous accepted glide displacement, valid for one tick only.
    pub(crate) glide_step: Option<(u64, Vec3)>,
    /// Active fishing bobber entity ID if the player has cast a fishing rod.
    pub fishing_bobber_id: Option<EntityId>,
    /// Personal 27-slot Ender Chest inventory persisted in `playerdata/<uuid>.dat`.
    pub ender_items: [ItemStack; 27],
    /// Entity ID of the vehicle this player is currently riding (boat, minecart, horse).
    pub riding_vehicle_id: Option<EntityId>,
    pub(crate) movement_window: Option<MovementWindow>,
    /// Travels with the player across dimension actors. Login uses ID 1.
    pub(crate) teleport_sequence: i32,
    /// Unconfirmed server-initiated teleport ID; incoming `PlayerMove` packets are ignored until confirmed.
    pub pending_teleport_id: Option<i32>,
}

impl PlayerData {
    pub(crate) fn has_usable_elytra(&self) -> bool {
        let chest = self.inventory.get(6);
        if chest.is_empty()
            || !crate::core::GameRegistries::global()
                .items
                .get_key_by_id(chest.item_id)
                .is_some_and(|key| key.namespace() == "minecraft" && key.path() == "elytra")
        {
            return false;
        }
        let max_damage = chest
            .components()
            .max_damage
            .or_else(|| chest.max_damage())
            .unwrap_or(432);
        chest.components().damage.unwrap_or(0) < max_damage.saturating_sub(1)
    }

    pub(crate) fn can_glide(&self, on_ground: bool) -> bool {
        !on_ground
            && !self.flying
            && self.riding_vehicle_id.is_none()
            && !has_effect(&self.effects, "minecraft:levitation")
            && self.has_usable_elytra()
    }

    pub fn pose(&self) -> u8 {
        use crate::protocol::entity_data::*;
        if self.sleeping_pos.is_some() {
            POSE_SLEEPING
        } else if self.swimming {
            POSE_SWIMMING
        } else if self.fall_flying {
            POSE_FALL_FLYING
        } else {
            self.restricted_pose
                .unwrap_or_else(|| player_pose(self.sneaking && !self.flying))
        }
    }

    pub fn eye_height(&self) -> f64 {
        use crate::protocol::entity_data::*;
        match self.pose() {
            POSE_FALL_FLYING | POSE_SWIMMING => 0.4,
            POSE_CROUCHING => 1.27,
            POSE_SLEEPING => 0.2,
            _ => 1.62,
        }
    }

    pub fn body_height(&self) -> f64 {
        use crate::protocol::entity_data::*;
        match self.pose() {
            POSE_FALL_FLYING | POSE_SWIMMING => 0.6,
            POSE_CROUCHING => 1.5,
            POSE_SLEEPING => 0.2,
            _ => 1.8,
        }
    }

    pub(crate) fn shared_flags(&self, fire: bool) -> u8 {
        crate::protocol::entity_data::shared_flags_full(
            fire,
            self.sneaking,
            self.sprinting,
            self.swimming,
            self.fall_flying,
        )
    }
}

/// Dropped-item state attached to `ItemEntity` instances.
#[derive(Debug, Clone)]
pub struct ItemEntityData {
    pub stuck: physics::Stuck,
    pub stack: ItemStack,
    pub pickup_delay_ticks: u16,
    pub age_ticks: u32,
}

/// Falling gravity-affected block entity (`sand`, `gravel`, `anvil`, etc.).
#[derive(Debug, Clone)]
pub struct FallingBlockData {
    pub block_state_id: u32,
    pub age_ticks: u32,
    pub fall_distance: f64,
}

/// Primed TNT entity with fuse countdown.
#[derive(Debug, Clone)]
pub struct PrimedTntData {
    pub fuse_ticks: u16,
    pub source_id: Option<EntityId>,
}

/// Experience orb entity with XP value and pickup cooldown.
#[derive(Debug, Clone)]
pub struct ExperienceOrbData {
    pub value: i32,
    pub age_ticks: u32,
    pub pickup_delay: u16,
}

/// Rideable vehicle kind (boat, minecart, horse).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VehicleKind {
    Boat,
    Minecart,
    Horse,
}

impl VehicleKind {
    /// Paper `EntityType` eye height for this vehicle.
    pub fn eye_height(self) -> f64 {
        match self {
            Self::Boat => 0.5625,
            Self::Minecart => 0.595,
            Self::Horse => 1.52,
        }
    }
}

/// Vehicle state attached to rideable entities.
#[derive(Debug, Clone)]
pub struct VehicleData {
    /// The rider has started supplying validated MoveVehicle positions.
    pub client_driven: bool,
    pub kind: VehicleKind,
    pub passenger_id: Option<EntityId>,
    pub left_paddle: bool,
    pub right_paddle: bool,
    pub input_forward: bool,
    pub input_backward: bool,
    pub input_left: bool,
    pub input_right: bool,
    pub input_jump: bool,
    /// Boat turn velocity in degrees/tick (`AbstractBoat.deltaRotation`).
    pub delta_rotation: f32,
    /// Consecutive ticks with water above the boat rim.
    pub submerged_ticks: u8,
    pub was_airborne: bool,
    /// Boat bubble-column countdown and direction.
    pub bubble_ticks: u8,
    pub bubble_down: bool,
    /// AbstractHorse.playerJumpPendingScale.
    pub horse_jump_pending: f32,
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn player_bundle_bounding_box_and_dirty_flag() {
        let mut p = PlayerBundle::new(
            1,
            Uuid::new_v4(),
            "Steve".to_owned(),
            vec![],
            "minecraft:overworld".to_owned(),
            Vec3::new(0.5, 64.0, 0.5),
            4,
        );
        assert_eq!(p.identity.entity_type_id, 159);
        assert!(!p.transform.dirty);

        let aabb = p.collider.bounding_box(p.transform.position);
        assert!((aabb.min_x - 0.2).abs() < 1e-9);
        assert!((aabb.max_x - 0.8).abs() < 1e-9);
        assert!((aabb.max_y - 65.8).abs() < 1e-9);

        p.transform
            .set_transform(Vec3::new(1.5, 64.0, 0.5), Some(90.0), None, true);
        assert!(p.transform.dirty);
        assert_eq!(p.transform.yaw, 90.0);
    }
}
