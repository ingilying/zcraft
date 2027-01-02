//! Core `hecs` ECS components for ZCraft entities.
//!
//! Organized into orthogonal layers matching `docs/HECS_MIGRATION_PLAN.md`:
//! - Layer 1: Mandatory identity/spatial/activation components present on every entity.
//! - Layer 2: Cross-cutting capability components shared across entity families.
//! - Layer 3: Non-living entity components.
//! - Layer 4: Species-specific mob state components.

use std::ops::{Deref, DerefMut};

use uuid::Uuid;

use crate::core::{Aabb, BlockPos, GameRegistries, Identifier, ProfileProperty, TagRegistry, Vec3};
use crate::world::noise::LegacyRandomSource;

use super::ai::{DoorVisit, GoalSelector, MobControls, TargetReachCache, TargetSelector};
use super::{
    EntityId, EntityKind, ExperienceOrbData, FallingBlockData, GameMode, Inventory, ItemEntityData,
    ItemStack, LivingStats, MobKind, PlayerData, PrimedTntData, ProjectileData, Transform,
    VehicleData,
};

/// Layer 1 mandatory identity component present on every entity in [`crate::entity::EntityStore`].
#[derive(Debug, Clone)]
pub struct EntityIdentity {
    pub id: EntityId,
    pub uuid: Uuid,
    pub entity_type_id: u32,
    pub kind: EntityKind,
    pub dimension: String,
}

/// Layer 1 linear velocity component.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Velocity(pub Vec3);

impl Velocity {
    pub const ZERO: Self = Self(Vec3::ZERO);
}

impl Deref for Velocity {
    type Target = Vec3;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Velocity {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Layer 1 axis-aligned bounding box dimensions (`half_width` in X/Z, full `height` in Y).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Collider {
    pub half_width: f64,
    pub height: f64,
}

impl Collider {
    pub(crate) fn goat_jump(self) -> Self {
        Self::new(self.half_width * 0.7, self.height * 0.7)
    }

    pub const fn new(half_width: f64, height: f64) -> Self {
        Self { half_width, height }
    }

    /// Builds the collider for `kind`, using species-specific baby dimensions.
    pub fn for_mob(kind: MobKind, is_baby: bool) -> Self {
        let (half_width, height) = kind.collider_dimensions(is_baby);
        Self { half_width, height }
    }

    /// Computes this entity's world-space AABB at `pos`.
    #[inline]
    pub fn bounding_box(self, pos: Vec3) -> Aabb {
        Aabb::new(
            pos.x - self.half_width,
            pos.y,
            pos.z - self.half_width,
            pos.x + self.half_width,
            pos.y + self.height,
            pos.z + self.half_width,
        )
    }
}

/// Layer 1 Paper Entity Activation Range (EAR) state.
///
/// Stored as fixed component fields (never Marker add/remove) to prevent archetype migrations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivationState {
    pub active: bool,
    pub active_until_tick: u64,
    pub dirty: bool,
}

impl Default for ActivationState {
    fn default() -> Self {
        Self {
            active: true,
            active_until_tick: 0,
            dirty: true,
        }
    }
}

/// Standard Layer 1 mandatory bundle attached to every spawned entity.
#[derive(hecs::Bundle, Debug, Clone)]
pub struct CoreBundle {
    pub identity: EntityIdentity,
    pub transform: Transform,
    pub velocity: Velocity,
    pub collider: Collider,
    pub activation: ActivationState,
}

/// Heap-boxed player state component so player archetypes hold only an 8-byte pointer
/// instead of inlining ~20 KB of inventory/menu/ender-chest data.
#[derive(Debug, Clone)]
pub struct PlayerState(pub Box<PlayerData>);

impl PlayerState {
    pub fn new(data: PlayerData) -> Self {
        Self(Box::new(data))
    }
}

impl Deref for PlayerState {
    type Target = PlayerData;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for PlayerState {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Native bundle for online player entities.
#[derive(hecs::Bundle, Debug, Clone)]
pub struct PlayerBundle {
    pub identity: EntityIdentity,
    pub transform: Transform,
    pub velocity: Velocity,
    pub collider: Collider,
    pub activation: ActivationState,
    pub living: LivingStats,
    pub player: PlayerState,
}

impl PlayerBundle {
    /// Creates a new player bundle with standard Minecraft bounding dimensions (`0.6 x 1.8 x 0.6`).
    pub fn new(
        id: EntityId,
        uuid: Uuid,
        name: String,
        properties: Vec<ProfileProperty>,
        dimension: String,
        spawn_pos: Vec3,
        view_distance: i32,
    ) -> Self {
        let regs = GameRegistries::global();
        Self {
            identity: EntityIdentity {
                id,
                uuid,
                entity_type_id: regs.player_entity_type_id(),
                kind: EntityKind::Player,
                dimension,
            },
            transform: Transform::new(spawn_pos, 0.0, 0.0, true),
            velocity: Velocity::ZERO,
            collider: Collider::new(0.3, 1.8),
            activation: ActivationState::default(),
            living: LivingStats::default(),
            player: PlayerState::new(PlayerData {
                name,
                properties,
                game_mode: GameMode::Creative,
                inventory: Inventory::with_default_hotbar(),
                current_chunk: spawn_pos.block_pos().chunk_pos(),
                view_distance,
                portal_cooldown: 0,
                sneaking: false,
                sprinting: false,
                swimming: false,
                restricted_pose: None,
                flying: false,
                ability_speeds: Default::default(),
                post_impulse_grace_ticks: 0,
                skin_parts: 0,
                main_hand: 1,
                next_container_id: 1,
                open_menu: None,
                ticks_since_last_attack: 0,
                effects: Vec::new(),
                xp_level: 0,
                xp_progress: 0.0,
                total_xp: 0,
                xp_seed: 0,
                regen_timer: 0,
                starve_timer: 0,
                move_delta: Vec3::ZERO,
                jump_exhaustion: 0.0,
                shield_cooldown_ticks: 0,
                item_cooldowns: Vec::new(),
                respawn_point: None,
                sleeping_pos: None,
                sleep_ticks: 0,
                shoulders: [None, None],
                shoulder_tick: 0,
                time_since_rest: 0,
                fall_flying: false,
                fall_flying_ticks: 0,
                glide_rockets: Vec::new(),
                glide_step: None,
                fishing_bobber_id: None,
                ender_items: std::array::from_fn(|_| ItemStack::empty()),
                riding_vehicle_id: None,
                movement_window: None,
                teleport_sequence: 1,
                pending_teleport_id: None,
            }),
        }
    }
}

/// Native Layer 3 bundle for dropped `ItemEntity` instances.
#[derive(hecs::Bundle, Debug, Clone)]
pub struct ItemBundle {
    pub identity: EntityIdentity,
    pub transform: Transform,
    pub velocity: Velocity,
    pub collider: Collider,
    pub activation: ActivationState,
    pub item: ItemEntityData,
}

impl ItemBundle {
    /// Creates a dropped `ItemEntity` bundle (`0.25 x 0.25 x 0.25`) with `pickup_delay_ticks`.
    pub fn new(
        id: EntityId,
        uuid: Uuid,
        dimension: String,
        stack: ItemStack,
        position: Vec3,
        pickup_delay_ticks: u16,
    ) -> Self {
        let regs = GameRegistries::global();
        Self {
            identity: EntityIdentity {
                id,
                uuid,
                entity_type_id: regs.item_entity_type_id(),
                kind: EntityKind::Item,
                dimension,
            },
            transform: Transform::new(position, 0.0, 0.0, true),
            velocity: Velocity::ZERO,
            collider: Collider::new(0.125, 0.25),
            activation: ActivationState::default(),
            item: ItemEntityData {
                stuck: Default::default(),
                stack,
                pickup_delay_ticks,
                age_ticks: 0,
            },
        }
    }
}

/// Native Layer 3 bundle for `ExperienceOrb` entities.
#[derive(hecs::Bundle, Debug, Clone)]
pub struct ExperienceOrbBundle {
    pub identity: EntityIdentity,
    pub transform: Transform,
    pub velocity: Velocity,
    pub collider: Collider,
    pub activation: ActivationState,
    pub xp_orb: ExperienceOrbData,
}

/// Native Layer 3 bundle for gravity-affected `FallingBlock` entities.
#[derive(hecs::Bundle, Debug, Clone)]
pub struct FallingBlockBundle {
    pub identity: EntityIdentity,
    pub transform: Transform,
    pub velocity: Velocity,
    pub collider: Collider,
    pub activation: ActivationState,
    pub falling_block: FallingBlockData,
}

/// Native Layer 3 bundle for `PrimedTnt` entities.
#[derive(hecs::Bundle, Debug, Clone)]
pub struct PrimedTntBundle {
    pub identity: EntityIdentity,
    pub transform: Transform,
    pub velocity: Velocity,
    pub collider: Collider,
    pub activation: ActivationState,
    pub primed_tnt: PrimedTntData,
}

/// Native Layer 3 bundle for arrows, fireballs, thrown items, ender eyes, and bobbers.
#[derive(hecs::Bundle, Debug, Clone)]
pub struct ProjectileBundle {
    pub identity: EntityIdentity,
    pub transform: Transform,
    pub velocity: Velocity,
    pub collider: Collider,
    pub activation: ActivationState,
    pub projectile: ProjectileData,
}

/// Native Layer 3 bundle for rideable vehicles (boat, minecart, horse).
#[derive(hecs::Bundle, Debug, Clone)]
pub struct VehicleBundle {
    pub identity: EntityIdentity,
    pub transform: Transform,
    pub velocity: Velocity,
    pub collider: Collider,
    pub activation: ActivationState,
    pub vehicle: VehicleData,
}

/// Whether an entity obstructs block placement (`Entity.blocksBuilding` in Paper/Vanilla).
#[inline]
pub fn entity_blocks_building(
    kind: EntityKind,
    living: Option<&LivingStats>,
    player: Option<&PlayerState>,
) -> bool {
    if living.is_some_and(|l| l.dead) {
        return false;
    }
    match kind {
        EntityKind::Player => player.is_none_or(|p| p.game_mode != GameMode::Spectator),
        EntityKind::Mob
        | EntityKind::Vehicle
        | EntityKind::FallingBlock
        | EntityKind::PrimedTnt => true,
        EntityKind::Item | EntityKind::ExperienceOrb | EntityKind::Projectile => false,
    }
}

#[derive(Default)]
pub(crate) struct CatState {
    pub flags: u8,
    pub lying: bool,
    pub relaxing: bool,
    pub bed_ticks: u16,
    pub rest_target: Option<BlockPos>,
    pub block_target: Option<BlockPos>,
    pub next_search: [u32; 2],
    pub travel_ticks: i32,
    pub max_stay: i32,
}

#[derive(Default)]
pub(crate) struct FelineState {
    pub trusting: bool,
    pub selected_player: Option<EntityId>,
    pub ticks: u32,
    pub crouching: bool,
    pub sprinting: bool,
    pub custom_name: Option<Box<crate::nbt::NbtTag>>,
    pub lure: Option<(EntityId, Transform)>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct BatState {
    pub flags: u8,
    pub silent: bool,
    pub target: Option<BlockPos>,
}

impl BatState {
    pub fn resting(&self) -> bool {
        self.flags & 1 != 0
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub(crate) struct EndermiteState {
    pub lifetime: i32,
    pub in_powder_snow: bool,
}

/// Bogged sheared state (`sheared` NBT byte and `DATA_BOGGED_SHEARED` metadata).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BoggedState {
    pub sheared: bool,
}

/// Runtime-only state for Silverfish goals (`SilverfishWakeUpFriendsGoal`,
/// `SilverfishMergeWithStoneGoal`, `ClimbOnTopOfPowderSnowGoal`).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SilverfishState {
    pub in_powder_snow: bool,
    pub wake_friends_ticks: u8,
    pub merge_pos: Option<BlockPos>,
    pub stroll: Option<BlockPos>,
    pub admitted: bool,
}

/// Runtime-only state for Drowned goals (`DrownedGoToWaterGoal`, `DrownedTridentAttackGoal`,
/// `DrownedGoToBeachGoal`, `DrownedSwimUpGoal`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct DrownedState {
    pub searching_for_land: bool,
    pub swim_up_stuck: bool,
    pub water_target: Option<BlockPos>,
    pub water_admitted: bool,
    pub beach_target: Option<BlockPos>,
    pub beach_try_ticks: u16,
    pub beach_cooldown: u16,
    pub trident_attack_time: i32,
    pub trident_see_time: i32,
}

impl Default for DrownedState {
    fn default() -> Self {
        Self {
            searching_for_land: false,
            swim_up_stuck: false,
            water_target: None,
            water_admitted: false,
            beach_target: None,
            beach_try_ticks: 0,
            beach_cooldown: 0,
            trident_attack_time: -1,
            trident_see_time: 0,
        }
    }
}

/// Phantom attack phase (`Phantom.AttackPhase`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PhantomAttackPhase {
    #[default]
    Circle,
    Swoop,
}

/// Runtime & persisted state for Phantom (size, anchor, move target, phase,
/// sweeps, circling parameters and Paper.shouldBurnInDay).
#[derive(Debug, Clone, Copy)]
pub struct PhantomState {
    pub size: u8,
    pub anchor: Option<BlockPos>,
    pub move_target: Vec3,
    pub attack_phase: PhantomAttackPhase,
    pub next_sweep_tick: i32,
    pub sweep_cat_search_tick: u64,
    pub sweep_scared: bool,
    pub circle_distance: f32,
    pub circle_height: f32,
    pub circle_clockwise: f32,
    pub circle_angle: f32,
    pub move_speed: f32,
    pub should_burn_in_day: bool,
}

impl Default for PhantomState {
    fn default() -> Self {
        Self {
            size: 0,
            anchor: None,
            move_target: Vec3::ZERO,
            attack_phase: PhantomAttackPhase::Circle,
            next_sweep_tick: 0,
            sweep_cat_search_tick: 0,
            sweep_scared: false,
            circle_distance: 0.0,
            circle_height: 0.0,
            circle_clockwise: 1.0,
            circle_angle: 0.0,
            move_speed: 0.1,
            should_burn_in_day: true,
        }
    }
}

/// Runtime state for Witch (potion drinking, heal-raider target cooldown and raid flag).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WitchState {
    pub using_item: bool,
    pub using_time: i32,
    pub potion: Option<String>,
    pub heal_raiders_cooldown: i32,
    pub raid_active: bool,
    pub last_fire_damage_tick: Option<u64>,
}

/// Runtime & persisted state for Enderman (`carriedBlockState`, stare aggro,
/// freeze/teleport timers, daylight runaway timer).
#[derive(Debug, Clone, Copy, Default)]
pub struct EndermanState {
    pub carried_block: Option<u32>,
    pub stared_at: bool,
    pub pending_target: Option<EntityId>,
    pub aggro_time: u8,
    pub teleport_time: u8,
    pub target_change_tick: u64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct GoatState {
    pub screaming: bool,
    pub horns: [bool; 2],
    pub ram: Option<RamCandidate>,
    pub pose: u8,
}
#[derive(Debug, Clone, Copy)]
pub(crate) struct RamCandidate {
    pub target: EntityId,
    pub start: BlockPos,
    pub end: BlockPos,
    pub ready: u8,
    pub elapsed: u16,
}

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
#[repr(i32)]
pub(crate) enum SnifferPhase {
    #[default]
    Idle,
    Happy,
    Scenting,
    Sniffing,
    Searching,
    Digging,
    Rising,
}
#[derive(Debug, Copy, Clone, Default)]
pub(crate) struct SnifferState {
    pub phase: SnifferPhase,
    pub elapsed: u16,
    pub duration: u16,
    pub drop_tick: i32,
}

#[derive(Debug, Clone)]
pub(crate) struct AllayState {
    pub cargo: ItemStack,
    pub jukebox: Option<(BlockPos, u64)>,
    pub cooldown: i64,
    pub give_ticks: u8,
}
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CopperState {
    pub weather: u8,
    pub next_weather: i64,
    pub phase: u8,
    pub target: Option<BlockPos>,
    pub interaction: u8,
    pub travelling: u16,
}
impl CopperState {
    pub const WEATHER: [&'static str; 4] = ["unaffected", "exposed", "weathered", "oxidized"];
}
/// Layer 4 camel / camel_husk state (`LastPoseTick`, dash cooldown, saddle, rider input).
#[derive(Debug, Clone, Default)]
pub(crate) struct CamelState {
    pub last_pose_tick: i64,
    pub initial_stand: bool,
    pub dash_cooldown: u8,
    pub dashing: bool,
    pub saddle: Option<ItemStack>,
    pub input: u8,
    pub jump: f32,
}
impl CamelState {
    pub fn is_sitting(&self) -> bool {
        self.last_pose_tick < 0
    }
    pub fn pose_time(&self, game_time: i64) -> i64 {
        let elapsed = game_time - self.last_pose_tick.abs();
        if self.initial_stand && elapsed < 53 {
            53
        } else {
            elapsed
        }
    }
    pub fn is_in_pose_transition(&self, game_time: i64) -> bool {
        self.pose_time(game_time) < if self.is_sitting() { 40 } else { 52 }
    }
    pub fn refuse_to_move(&self, game_time: i64) -> bool {
        self.is_sitting() || self.is_in_pose_transition(game_time)
    }
    pub fn sit_down(&mut self, game_time: i64) {
        self.initial_stand = false;
        self.last_pose_tick = -(game_time.max(1));
    }
    pub fn stand_up(&mut self, game_time: i64) {
        self.initial_stand = false;
        self.last_pose_tick = game_time.max(1);
    }
    pub fn stand_up_instantly(&mut self, game_time: i64) {
        self.last_pose_tick = (game_time - 53).max(0);
        self.initial_stand = game_time < 53;
    }
}
/// Layer 4 HappyGhast state (harness, still_timeout, home restriction, flight destination, input).
#[derive(Debug, Clone, Default)]
pub(crate) struct HappyGhastState {
    pub harness: Option<ItemStack>,
    pub still_timeout: i32,
    pub tick_count: u32,
    pub leash_holder_time: u8,
    pub home: Option<(BlockPos, i32)>,
    pub destination: Option<Vec3>,
    pub input: u8,
    pub was_baby: bool,
    pub synced_still: bool,
    pub synced_leash_holder: bool,
}
impl HappyGhastState {
    pub fn is_on_still_timeout(&self) -> bool {
        self.still_timeout > 0
    }
    pub fn has_harness(&self) -> bool {
        self.harness.as_ref().is_some_and(|s| !s.is_empty())
    }
}
/// Layer 4 Piglin / PiglinBrute state (zombification, crossbow charging, dancing, inventory).
#[derive(Debug, Clone, Default)]
pub(crate) struct PiglinState {
    pub immune_to_zombification: bool,
    pub time_in_overworld: i32,
    pub cannot_hunt: bool,
    pub charging_crossbow: bool,
    pub crossbow_charge_ticks: u8,
    pub crossbow_cooldown: u8,
    pub dancing: bool,
    pub attack_cooldown: u8,
    pub inventory: Vec<ItemStack>,
    pub synced_immune: bool,
    pub synced_charging: bool,
    pub synced_dancing: bool,
}
/// Layer 4 Hoglin state.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct HoglinState {
    pub immune_to_zombification: bool,
    pub time_in_overworld: i32,
    pub cannot_be_hunted: bool,
    pub attack_cooldown: u8,
    pub synced_immune: bool,
}
/// Layer 4 Zoglin state.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ZoglinState {
    pub attack_cooldown: u8,
}
/// Armadillo.state from Paper NBT. Only idle armadillos repel spiders.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ArmadilloState {
    #[default]
    Idle,
    Rolling,
    Scared,
    Unrolling,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ArmadilloTimers {
    pub state_ticks: u16,
    pub peek: u16,
    pub scute: i32,
}

/// Slimes and magma cubes store their actual size minus one on disk.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CubeSize(pub u8);

/// Runtime state mirrors Paper `AbstractCubeMob` controls and squash animation.
#[derive(Debug, Clone, Copy)]
pub struct CubeMobState {
    pub was_on_ground: bool,
    pub can_wander: bool,
    pub squish: f32,
    pub target_squish: f32,
    pub o_squish: f32,
    pub move_y_rot: f32,
    pub move_aggressive: bool,
    pub move_speed_modifier: f64,
    /// `CubeMobMoveControl` pending `Operation.MOVE_TO`.
    pub move_operation: bool,
    pub jump_delay: i32,
    pub grow_tired_timer: i32,
    pub chosen_degrees: f32,
    pub next_randomize_time: i32,
}

impl Default for CubeMobState {
    fn default() -> Self {
        Self {
            was_on_ground: false,
            can_wander: true,
            squish: 0.0,
            target_squish: 0.0,
            o_squish: 0.0,
            move_y_rot: 0.0,
            move_aggressive: false,
            move_speed_modifier: 1.0,
            move_operation: false,
            jump_delay: 0,
            grow_tired_timer: 0,
            chosen_degrees: 0.0,
            next_randomize_time: 0,
        }
    }
}

/// Runtime state for Paper `SulfurCube`: swallowed body item, fuse, pickup
/// timers, bucket origin and the active archetype-derived modifiers.
#[derive(Debug, Clone)]
pub struct SulfurCubeState {
    pub body_item: ItemStack,
    pub pickup_timer: i32,
    pub push_sound_cooldown: i32,
    pub from_bucket: bool,
    /// Current fuse (`-1` = unprimed).
    pub fuse: i32,
    pub max_fuse: i32,
    pub floats_in_liquids: bool,
    /// `(power, causes_fire, fuse)` from the active `explosive` archetype.
    pub explosion: Option<(u8, bool, i32)>,
    pub contact_hot: bool,
    pub knockback_horizontal: f32,
    pub knockback_vertical: f32,
    pub push_sound_threshold: f32,
    pub push_sound_cooldown_seconds: f32,
    pub target_item: Option<EntityId>,
    pub tempt_calm_down: i32,
}

impl Default for SulfurCubeState {
    fn default() -> Self {
        Self {
            body_item: ItemStack::empty(),
            pickup_timer: 0,
            push_sound_cooldown: 0,
            from_bucket: false,
            fuse: -1,
            max_fuse: -1,
            floats_in_liquids: false,
            explosion: None,
            contact_hot: false,
            knockback_horizontal: 0.33,
            knockback_vertical: 0.06,
            push_sound_threshold: 0.2,
            push_sound_cooldown_seconds: 0.5,
            target_item: None,
            tempt_calm_down: 0,
        }
    }
}

impl SulfurCubeState {
    pub fn has_body_item(&self) -> bool {
        !self.body_item.is_empty()
    }

    pub fn is_primed(&self) -> bool {
        self.fuse >= 0
    }

    pub fn can_explode(&self) -> bool {
        self.explosion.is_some() && !self.is_primed()
    }

    pub fn is_swallowable(stack: &ItemStack) -> bool {
        stack_item_name(stack).is_some_and(|name| {
            TagRegistry::global().has_item_tag("minecraft:sulfur_cube_swallowable", name.as_str())
        })
    }

    pub fn is_food(stack: &ItemStack) -> bool {
        stack_item_name(stack).is_some_and(|name| {
            TagRegistry::global().has_item_tag("minecraft:sulfur_cube_food", name.as_str())
        })
    }

    /// Recomputes archetype-derived fields after the BODY slot changes.
    pub fn refresh_archetype(&mut self) {
        self.floats_in_liquids = false;
        self.explosion = None;
        self.contact_hot = false;
        self.knockback_horizontal = 0.33;
        self.knockback_vertical = 0.06;
        self.push_sound_threshold = 0.2;
        self.push_sound_cooldown_seconds = 0.5;
        let Some(name) = stack_item_name(&self.body_item) else {
            return;
        };
        let tags = TagRegistry::global();
        let mut matched = false;
        let mut apply = |tag: &str, f: &mut dyn FnMut(&mut Self)| {
            if tags.has_item_tag(tag, name.as_str()) {
                matched = true;
                f(self);
            }
        };
        apply("minecraft:sulfur_cube_archetype/bouncy", &mut |s| {
            s.floats_in_liquids = true;
            s.knockback_horizontal = 0.4125;
            s.knockback_vertical = 0.105;
            s.push_sound_threshold = 0.3;
            s.push_sound_cooldown_seconds = 0.7;
        });
        apply("minecraft:sulfur_cube_archetype/explosive", &mut |s| {
            s.floats_in_liquids = true;
            s.explosion = Some((3, false, 120));
            s.knockback_horizontal = 0.4125;
            s.knockback_vertical = 0.09;
            s.push_sound_threshold = 0.1;
            s.push_sound_cooldown_seconds = 0.7;
        });
        apply("minecraft:sulfur_cube_archetype/fast_flat", &mut |s| {
            s.knockback_horizontal = 0.9125;
            s.knockback_vertical = 0.09;
            s.push_sound_threshold = 0.03;
            s.push_sound_cooldown_seconds = 0.9;
        });
        apply("minecraft:sulfur_cube_archetype/fast_sliding", &mut |s| {
            s.knockback_horizontal = 0.6625;
            s.knockback_vertical = 0.09;
            s.push_sound_threshold = 0.05;
            s.push_sound_cooldown_seconds = 1.0;
        });
        apply(
            "minecraft:sulfur_cube_archetype/high_resistance",
            &mut |s| {
                s.knockback_horizontal = 0.4125;
                s.knockback_vertical = 0.09;
                s.push_sound_threshold = 0.03;
                s.push_sound_cooldown_seconds = 0.7;
            },
        );
        apply("minecraft:sulfur_cube_archetype/hot", &mut |s| {
            s.floats_in_liquids = true;
            s.contact_hot = true;
            s.knockback_horizontal = 0.4125;
            s.knockback_vertical = 0.09;
            s.push_sound_threshold = 0.2;
            s.push_sound_cooldown_seconds = 0.7;
        });
        apply("minecraft:sulfur_cube_archetype/light", &mut |s| {
            s.floats_in_liquids = true;
            s.knockback_horizontal = 0.4125;
            s.knockback_vertical = 0.18;
            s.push_sound_threshold = 0.2;
            s.push_sound_cooldown_seconds = 0.7;
        });
        apply("minecraft:sulfur_cube_archetype/regular", &mut |s| {
            s.floats_in_liquids = true;
            s.knockback_horizontal = 0.4125;
            s.knockback_vertical = 0.09;
            s.push_sound_threshold = 0.2;
            s.push_sound_cooldown_seconds = 0.5;
        });
        apply("minecraft:sulfur_cube_archetype/slow_bouncy", &mut |s| {
            s.knockback_horizontal = 0.4125;
            s.knockback_vertical = 0.24;
            s.push_sound_threshold = 0.05;
            s.push_sound_cooldown_seconds = 0.5;
        });
        apply("minecraft:sulfur_cube_archetype/slow_flat", &mut |s| {
            s.knockback_horizontal = 0.4125;
            s.knockback_vertical = 0.105;
            s.push_sound_threshold = 0.03;
            s.push_sound_cooldown_seconds = 0.9;
        });
        apply("minecraft:sulfur_cube_archetype/slow_sliding", &mut |s| {
            s.knockback_horizontal = 0.4125;
            s.knockback_vertical = 0.09;
            s.push_sound_threshold = 0.02;
            s.push_sound_cooldown_seconds = 1.0;
        });
        apply("minecraft:sulfur_cube_archetype/sticky", &mut |s| {
            s.knockback_horizontal = 0.4125;
            s.knockback_vertical = 0.09;
            s.push_sound_threshold = 0.05;
            s.push_sound_cooldown_seconds = 0.5;
        });
        if !matched {
            self.refresh_archetype_defaults();
        }
    }

    fn refresh_archetype_defaults(&mut self) {
        self.floats_in_liquids = false;
        self.explosion = None;
        self.contact_hot = false;
        self.knockback_horizontal = 0.33;
        self.knockback_vertical = 0.06;
        self.push_sound_threshold = 0.2;
        self.push_sound_cooldown_seconds = 0.5;
    }
}

fn stack_item_name(stack: &ItemStack) -> Option<String> {
    if stack.is_empty() {
        return None;
    }
    GameRegistries::global()
        .items
        .get_key_by_id(stack.item_id)
        .map(ToString::to_string)
}

/// Layer 2 core mob AI state present on every mob entity.
#[derive(Debug, Clone)]
pub struct MobCore {
    pub mob_kind: MobKind,
    /// Per-entity FOLLOW_RANGE attribute value, including spawn/conversion modifiers.
    pub follow_range: f64,
    /// Runtime goal ownership; rebuilt from current conditions after loading.
    pub goal_selector: GoalSelector,
    pub no_ai: bool,
    pub aware: bool,
    pub attack_cooldown: u16,
    /// Ticks since last player proximity / action (for 32..128 random despawn sphere).
    pub no_action_ticks: u32,
    /// Persistent mobs (bred, named, or tamed) never naturally despawn.
    pub persistence_required: bool,
    pub attack_goal_ticks: u8,
    pub aggressive: bool,
    /// Cooldown until next random stroll pick.
    pub stroll_cooldown: u8,
}

impl MobCore {
    pub const FOLLOW_RANGE_ATTRIBUTE_ID: &'static str = "minecraft:follow_range";
    pub const RANDOM_SPAWN_BONUS_ID: &'static str = "minecraft:random_spawn_bonus";
    pub const RANDOM_SPAWN_BONUS_SPREAD: f64 = 0.11485000000000001;

    pub(crate) fn synced_flags(&self) -> u8 {
        u8::from(self.no_ai) | (u8::from(self.aggressive) << 2)
    }

    pub fn new(mob_kind: MobKind) -> Self {
        Self {
            mob_kind,
            follow_range: mob_kind.follow_range(),
            goal_selector: GoalSelector::default(),
            no_ai: false,
            aware: true,
            attack_cooldown: 0,
            no_action_ticks: 0,
            persistence_required: matches!(
                mob_kind,
                super::ai::ELDER | MobKind::Villager | MobKind::IronGolem
            ) || mob_kind.entity_type_name() == "minecraft:ender_dragon",
            attack_goal_ticks: 0,
            aggressive: false,
            stroll_cooldown: 40,
        }
    }

    /// Applies Paper `Mob.finalizeSpawn`'s permanent random-spawn follow-range bonus once.
    ///
    /// `random.triangle(0.0, 0.11485000000000001)` becomes `spread * (u1 - u2)`, using
    /// deterministic uniforms derived from the entity UUID instead of a shared random stream.
    pub fn apply_random_spawn_bonus(&mut self, uuid: Uuid) {
        let base = self.mob_kind.follow_range();
        if self.follow_range != base {
            return;
        }
        let (u1, u2) = uuid_spawn_bonus_uniforms(uuid);
        let bonus = Self::RANDOM_SPAWN_BONUS_SPREAD * (u1 - u2);
        self.follow_range = base * (1.0 + bonus);
    }
}

fn uuid_spawn_bonus_uniforms(uuid: Uuid) -> (f64, f64) {
    let (hi, lo) = uuid.as_u64_pair();
    let mut state = hi ^ lo.rotate_left(17) ^ 0x9e37_79b9_7f4a_7c15;
    let u1 = splitmix_uniform(&mut state);
    let u2 = splitmix_uniform(&mut state);
    (u1, u2)
}

fn splitmix_uniform(state: &mut u64) -> f64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    (z >> 11) as f64 / (1u64 << 53) as f64
}

/// Desired movement produced by AI goals for this tick's physics integration.
#[derive(Debug, Clone, Copy, Default)]
pub struct MoveIntent {
    /// Desired velocity in blocks/tick.
    pub velocity: Vec3,
    /// Whether the AI requests a jump on this tick.
    pub jump: bool,
    /// Overrides `LivingEntity.getJumpPower` for this jump (MagmaCube size boost).
    pub jump_velocity: Option<f64>,
    /// Direct lava `jumpInLiquid` vertical velocity (MagmaCube override).
    pub lava_jump_velocity: Option<f64>,
}

/// Layer 2 pathfinding & stuck-detection state present on every mob entity.
#[derive(Debug, Clone, Default)]
pub struct MobNavigation {
    pub path: Vec<BlockPos>,
    /// Paper `PathType` parallel to `path` (drives `canCutCorner` and hazard checks).
    pub path_types: Vec<u8>,
    pub path_index: usize,
    pub(crate) path_speed_modifier: Option<f32>,
    pub repath_cooldown: u16,
    /// Target block this path was planned for (`PathNavigation.targetPos`).
    pub target_pos: Option<BlockPos>,
    /// Whether the active path reached its target (`Path.isReached`) vs partial fallback.
    pub path_reached: bool,
    /// `WallClimberNavigation.pathToPosition`: direct climb target when no ground path exists.
    pub climb_target: Option<BlockPos>,
    /// `PathNavigation.hasDelayedRecomputation` / `timeLastRecompute` (20-tick cooldown).
    pub delayed_recompute: bool,
    pub last_recompute_tick: u64,
    /// Paper `PathNavigation` consecutive failure backoff (`>10` failures -> 40-tick pause).
    pub pathfind_failures: u16,
    pub last_failure_tick: u64,
    /// Runtime progress check for Paper's 100-tick stuck detection (`PathNavigation.isStuck`).
    pub is_stuck: bool,
    pub stuck_check_pos: Option<Vec3>,
    pub stuck_check_ticks: u16,
    pub timeout_node: Option<BlockPos>,
    pub timeout_ticks: u16,
    /// Doors opened while following a path; closed after the mob passes through.
    pub opened_doors: Vec<DoorVisit>,
    /// Bitmask of registration slots dynamically removed on this mob (`removeGoal` / `removeFreeWill`).
    pub(crate) removed_goal_slots: u32,
    /// Paper `Mob.inactiveTickDisableCounter` for `inactiveMobGoalSelectorThrottleRate`.
    pub(crate) inactive_goal_throttle_counter: u32,
    /// Active single-target steering request `(wanted_pos, speed_multiplier)` driven by `navigation.tick()`.
    pub(crate) direct_move: Option<(Vec3, f64)>,
    /// Paper `Entity.horizontalCollision` from the last physics step.
    pub(crate) horizontal_collision: bool,
}

impl MobNavigation {
    pub(crate) fn stop(&mut self) {
        self.path.clear();
        self.path_types.clear();
        self.path_index = 0;
        self.repath_cooldown = 0;
        self.path_speed_modifier = None;
        self.target_pos = None;
        self.path_reached = false;
        self.climb_target = None;
        self.delayed_recompute = false;
        self.direct_move = None;
        self.reset_navigation_progress();
    }

    pub(crate) fn is_done(&self) -> bool {
        self.path_index >= self.path.len()
            && self.direct_move.is_none()
            && self.climb_target.is_none()
    }

    /// Paper `PathNavigation.shouldRecomputePath(BlockPos)`: checks whether a block edit sits
    /// within the midpoint sphere covering the remaining nodes of the active path.
    pub fn should_recompute_path(&self, mob_pos: Vec3, changed: BlockPos) -> bool {
        if self.delayed_recompute || self.path.is_empty() || self.path_index >= self.path.len() {
            return false;
        }
        let Some(&end) = self.path.last() else {
            return false;
        };
        let remaining = (self.path.len() - self.path_index) as f64;
        let mid = Vec3::new(
            (f64::from(end.x) + mob_pos.x) * 0.5,
            (f64::from(end.y) + mob_pos.y) * 0.5,
            (f64::from(end.z) + mob_pos.z) * 0.5,
        );
        Vec3::new(
            f64::from(changed.x) + 0.5,
            f64::from(changed.y) + 0.5,
            f64::from(changed.z) + 0.5,
        )
        .distance_squared(mid)
            < remaining * remaining
    }

    pub fn navigation_stuck(&mut self, pos: Vec3, speed: f64, waypoint: BlockPos) -> bool {
        let anchor = *self.stuck_check_pos.get_or_insert(pos);
        self.stuck_check_ticks = self.stuck_check_ticks.saturating_add(1);
        if self.timeout_node == Some(waypoint) {
            self.timeout_ticks = self.timeout_ticks.saturating_add(1);
        } else {
            self.timeout_node = Some(waypoint);
            self.timeout_ticks = 0;
        }
        let distance = pos.distance_squared(Vec3::new(
            f64::from(waypoint.x) + 0.5,
            f64::from(waypoint.y),
            f64::from(waypoint.z) + 0.5,
        ));
        let timeout_limit = if speed > 0.0 {
            distance.sqrt() / speed * 20.0 * 3.0
        } else {
            f64::INFINITY
        };
        let timed_out = f64::from(self.timeout_ticks) > timeout_limit;
        // Paper PathNavigation.doStuckDetection: effectiveSpeed = speed >= 1 ? speed : speed*speed.
        let effective_speed = if speed >= 1.0 { speed } else { speed * speed };
        let threshold = effective_speed * 25.0;
        let stalled =
            self.stuck_check_ticks > 100 && pos.distance_squared(anchor) < threshold * threshold;
        if self.stuck_check_ticks > 100 {
            self.stuck_check_ticks = 0;
            self.stuck_check_pos = Some(pos);
            self.is_stuck = stalled;
        }
        if stalled || timed_out {
            self.path.clear();
            self.path_types.clear();
            self.path_index = 0;
            self.repath_cooldown = 0;
            self.timeout_node = None;
            self.timeout_ticks = 0;
            return true;
        }
        false
    }

    pub fn reset_navigation_progress(&mut self) {
        self.is_stuck = false;
        self.stuck_check_pos = None;
        self.stuck_check_ticks = 0;
        self.timeout_node = None;
        self.timeout_ticks = 0;
    }
}

/// A received alert cannot trigger another wave of alerts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Retaliation {
    Direct,
    Alert,
}

/// Paper `MeleeAttackGoal` / `ZombieAttackGoal` per-instance runtime state.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct MeleeGoalState {
    pub pathed_target: Option<Vec3>,
    pub repath_ticks: u16,
    pub last_can_use_check: Option<u64>,
    pub path_initialized: bool,
}

/// Layer 2 combat target, retaliation memory, and anger timer present on every mob entity.
#[derive(Debug, Clone, Default)]
pub struct MobCombatTarget {
    pub(crate) target_selector: TargetSelector,
    /// Local active AI age; neither the world clock nor the despawn counter.
    pub(crate) ai_ticks: u32,
    /// Consecutive failed sight checks on full target-selector passes.
    pub(crate) unseen_checks: u8,
    /// Paper `TargetGoal` reachability cache for `mustReach` target registrations.
    pub(crate) reach_cache: TargetReachCache,
    pub(crate) retaliation_must_reach: bool,
    /// PhantomAttackPlayerTargetGoal.nextScanTick, initialized on first canUse.
    pub(crate) phantom_scan_delay: Option<u8>,
    pub(crate) melee: MeleeGoalState,
    pub target_entity: Option<EntityId>,
    /// Paper `TargetGoal.targetMob`, latched only by `HurtByTargetGoal.start()` and cleared on `stop()`.
    pub(crate) hurt_target_mob: Option<EntityId>,
    /// HurtByTargetGoal's attacker memory, ahead of nearest-target goals.
    pub hurt_by_target: Option<EntityId>,
    pub hurt_by_ticks: u16,
    pub(crate) pending_retaliation: Option<Retaliation>,
    /// UUID of the persisted target, resolved to a live `target_entity` after loading.
    pub target_uuid: Option<Uuid>,
    /// NeutralMob uses world game time, including time spent unloaded.
    pub anger_end_time: u64,
    pub angry_at: Option<Uuid>,
}

impl MobCombatTarget {
    /// LivingEntity forgets the source after 100 ticks. The running goal
    /// independently retains its locked target until canContinueToUse fails.
    pub(crate) fn age_attacker_memory(&mut self) {
        if self.hurt_by_ticks == 0 {
            self.hurt_by_target = None;
            self.pending_retaliation = None;
        } else {
            self.hurt_by_ticks -= 1;
        }
    }

    /// Paper Mob.serverAiStep runs both selectors on the first tick, then
    /// staggers full updates by entity ID. Navigation still runs every tick.
    pub(crate) fn advance_ai_tick(&mut self, id: EntityId) -> bool {
        self.ai_ticks = self.ai_ticks.wrapping_add(1);
        self.ai_ticks <= 1 || (self.ai_ticks ^ id as u32) & 1 == 0
    }
}

/// Optional mob head slot, including non-damageable sun blockers.
#[derive(Clone, Debug)]
pub(crate) struct HeadEquipment(pub ItemStack);

/// Layer 2 hand equipment component mounted on equipment-bearing mobs (Skeleton, WitherSkeleton, etc.).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HandEquipment {
    pub main_hand: ItemStack,
    pub off_hand: ItemStack,
}

impl HandEquipment {
    pub fn holds_bow(&self) -> bool {
        let Some(bow_id) = GameRegistries::global().item_id("minecraft:bow") else {
            return false;
        };
        (!self.main_hand.is_empty() && self.main_hand.item_id == bow_id)
            || (!self.off_hand.is_empty() && self.off_hand.item_id == bow_id)
    }

    pub fn holds_trident(&self) -> bool {
        let Some(trident_id) = GameRegistries::global().item_id("minecraft:trident") else {
            return false;
        };
        !self.main_hand.is_empty() && self.main_hand.item_id == trident_id
    }
}

/// Layer 2 breeding, baby, and panic state mounted on ageable/passive mobs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ageable {
    pub is_baby: bool,
    /// Signed vanilla Age: negative for juveniles, positive during breeding cooldown.
    pub age_ticks: i32,
    pub age_locked: bool,
    pub love_ticks: u16,
    /// Transient FollowParentGoal target and full selector passes until the next path request.
    pub(crate) follow_parent: Option<(EntityId, u8)>,
    pub(crate) breed_partner: Option<EntityId>,
    pub(crate) breed_checks: u8,
    /// Independent TemptGoal.calmDown counters, decremented only by canUse.
    pub(crate) tempt_cooldowns: [u8; 2],
    /// Explicit panic override, independent of natural damage memory.
    pub panic_ticks: u16,
    pub(crate) panic_damage_tick: Option<u64>,
}

/// Layer 2 taming state mounted on tameable mobs (`Wolf`, `Cat`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tameable {
    pub owner_uuid: Option<Uuid>,
    pub sitting: bool,
    /// Last owner events consumed by the two independent wolf target goals.
    pub(crate) defended_at: Option<u64>,
    pub(crate) assisted_at: Option<u64>,
    pub(crate) wolf_pose: (u8, bool),
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct BeeState {
    pub hive: Option<BlockPos>,
    pub flower: Option<BlockPos>,
    pub nectar: bool,
    pub stung: bool,
    pub ticks: i32,
    pub stay_out: i32,
    pub crops: i32,
    pub sting_time: u32,
    pub submerged: u16,
    pub pollination: u16,
    pub locate_delay: u16,
    pub flower_delay: u16,
    pub travel: u16,
    pub last_flags: u8,
    pub wander: Option<BlockPos>,
    pub rolling: bool,
}
impl BeeState {
    pub fn flags(self) -> u8 {
        (u8::from(self.nectar) << 3) | (u8::from(self.stung) << 2) | (u8::from(self.rolling) << 1)
    }
}

#[derive(Debug, Default, Clone)]
pub(crate) struct EquineState {
    pub chest: bool,
    pub despawn_delay: Option<i32>,
    pub caravan: Option<EntityId>,
    pub caravan_ticks: u16,
    pub spit_ticks: u8,
    pub defended_at: Option<u64>,
    pub tamed: bool,
    pub owner: Option<Uuid>,
    pub bred: bool,
    pub temper: i32,
    pub saddle: Option<ItemStack>,
    pub trap: bool,
    pub trap_time: i32,
    pub standing: u8,
    pub next_stand: i32,
    pub last_flags: u8,
    pub input: u8,
    pub jump: f32,
}
impl EquineState {
    pub fn flags(&self) -> u8 {
        (u8::from(self.tamed) << 1)
            | (u8::from(self.bred) << 3)
            | (u8::from(self.standing > 0) << 5)
    }
}
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct FoxState {
    pub defended_at: Option<u64>,
    pub crouch: u8,
    pub faceplant: u8,
    pub perch: u16,
    pub food_ticks: u16,
    pub search_delay: u16,
    pub wait: u8,
    pub berries: Option<BlockPos>,
    pub item: Option<EntityId>,
    pub village: Option<BlockPos>,
    pub snow: bool,
    pub trusted: [Option<Uuid>; 2],
    pub love_cause: Option<Uuid>,
    pub sleep_delay: Option<u32>,
    pub last_flags: u8,
    pub flags: u8,
    pub in_powder_snow: bool,
}

impl FoxState {
    pub fn trust(&mut self, id: Uuid) {
        // Fox.addTrustedEntity keeps slot zero and replaces slot one.
        self.trusted[usize::from(self.trusted[0].is_some())] = Some(id);
    }
    pub fn metadata(&self) -> [(u8, crate::protocol::entity_data::EntityDataValue); 4] {
        use crate::protocol::entity_data::EntityDataValue as V;
        [
            (18, V::VarInt(i32::from(self.snow))),
            (19, V::Byte(self.flags)),
            (20, V::OptionalLivingEntity(self.trusted[0])),
            (21, V::OptionalLivingEntity(self.trusted[1])),
        ]
    }
}

#[derive(Debug, Default, Clone)]
pub(crate) struct StriderState {
    pub cold: bool,
    pub saddle: Option<ItemStack>,
    pub target: Option<BlockPos>,
    pub search_delay: u32,
    pub travel_ticks: u32,
    pub boost_time: u32,
    pub boost_total: u32,
}

/// Runtime & persisted state for `Rabbit` (`RabbitType`, `MoreCarrotTicks`,
/// powder-snow contact and `RaidGardenGoal`).
#[derive(Debug, Clone, Copy, Default)]
pub struct RabbitState {
    pub variant: i32,
    pub more_carrot_ticks: i32,
    pub(crate) in_powder_snow: bool,
    pub(crate) raid_block: Option<BlockPos>,
    pub(crate) raid_next_start_tick: u16,
    pub(crate) raid_try_ticks: i32,
    pub(crate) raid_max_stay_ticks: i32,
    pub(crate) raid_reached: bool,
    pub(crate) can_raid: bool,
    pub(crate) wants_to_raid: bool,
}

/// Runtime state for `PolarBear` (`DATA_STANDING_ID` and warning cooldown).
#[derive(Debug, Clone, Copy, Default)]
pub struct PolarBearState {
    pub standing: bool,
    pub(crate) warning_sound_ticks: i32,
}

pub(crate) const PANDA_FLAG_SNEEZE: u8 = 2;
pub(crate) const PANDA_FLAG_ROLL: u8 = 4;
pub(crate) const PANDA_FLAG_SIT: u8 = 8;
pub(crate) const PANDA_FLAG_ON_BACK: u8 = 16;

/// Runtime and persisted state for `Panda` (`MainGene`/`HiddenGene`, action flags,
/// eating/sneezing/unhappy/roll counters).
#[derive(Debug, Clone, Copy, Default)]
pub struct PandaState {
    pub main_gene: u8,
    pub hidden_gene: u8,
    pub flags: u8,
    pub sneeze_counter: i32,
    pub unhappy_counter: i32,
    pub eat_counter: i32,
    pub roll_counter: u8,
    pub(crate) roll_dx: f64,
    pub(crate) roll_dz: f64,
    pub(crate) unhappy_cooldown: u64,
    pub(crate) ambient_timer: i32,
}

pub(crate) fn panda_gene_id(name: &str) -> Option<u8> {
    match name {
        "normal" => Some(0),
        "lazy" => Some(1),
        "worried" => Some(2),
        "playful" => Some(3),
        "brown" => Some(4),
        "weak" => Some(5),
        "aggressive" => Some(6),
        _ => None,
    }
}

pub(crate) fn panda_gene_name(id: u8) -> &'static str {
    match id {
        1 => "lazy",
        2 => "worried",
        3 => "playful",
        4 => "brown",
        5 => "weak",
        6 => "aggressive",
        _ => "normal",
    }
}

impl PandaState {
    pub fn effective_gene(&self) -> u8 {
        if matches!(self.main_gene, 4 | 5) && self.main_gene != self.hidden_gene {
            0
        } else {
            self.main_gene
        }
    }
    pub fn is_lazy(&self) -> bool {
        self.effective_gene() == 1
    }
    pub fn is_worried(&self) -> bool {
        self.effective_gene() == 2
    }
    pub fn is_playful(&self) -> bool {
        self.effective_gene() == 3
    }
    pub fn is_weak(&self) -> bool {
        self.effective_gene() == 5
    }
    pub fn is_aggressive(&self) -> bool {
        self.effective_gene() == 6
    }
    pub fn is_sneezing(&self) -> bool {
        self.flags & PANDA_FLAG_SNEEZE != 0
    }
    pub fn is_rolling(&self) -> bool {
        self.flags & PANDA_FLAG_ROLL != 0
    }
    pub fn is_sitting(&self) -> bool {
        self.flags & PANDA_FLAG_SIT != 0
    }
    pub fn is_on_back(&self) -> bool {
        self.flags & PANDA_FLAG_ON_BACK != 0
    }
    pub fn is_eating(&self) -> bool {
        self.eat_counter > 0
    }
    pub fn can_perform_action(&self) -> bool {
        !self.is_on_back() && !self.is_eating() && !self.is_rolling() && !self.is_sitting()
    }
    pub fn set_flag(&mut self, flag: u8, value: bool) {
        if value {
            self.flags |= flag;
        } else {
            self.flags &= !flag;
        }
    }
}

#[derive(Default)]
pub(crate) struct ParrotState {
    pub variant: i32,
    pub ticks: u16,
    pub silent: bool,
    pub flags: u8,
    pub following: Option<EntityId>,
}

pub(crate) struct LlamaStrength(pub u8);

/// Layer 2 lead attachment state mounted on leashable mobs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Leashable {
    pub holder_uuid: Option<Uuid>,
    pub leashed_to: Option<EntityId>,
}

/// Layer 3 optional mount/passenger link for mob-on-mob, mob-in-vehicle, and player-on-mob riding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MobMount {
    pub vehicle_id: Option<EntityId>,
    pub passenger_id: Option<EntityId>,
    pub extra_passengers: [Option<EntityId>; 3],
}

impl MobMount {
    pub fn passengers(&self) -> impl Iterator<Item = EntityId> + '_ {
        self.passenger_id
            .into_iter()
            .chain(self.extra_passengers.into_iter().flatten())
    }

    pub fn passenger_list(&self) -> Vec<EntityId> {
        self.passengers().collect()
    }

    pub fn passenger_count(&self) -> usize {
        self.passengers().count()
    }

    pub fn has_passenger(&self, id: EntityId) -> bool {
        self.passengers().any(|p| p == id)
    }

    pub fn push_passenger(&mut self, id: EntityId, max: usize) -> bool {
        if self.has_passenger(id) || self.passenger_count() >= max.min(4) {
            return false;
        }
        if self.passenger_id.is_none() {
            self.passenger_id = Some(id);
            return true;
        }
        for slot in &mut self.extra_passengers {
            if slot.is_none() {
                *slot = Some(id);
                return true;
            }
        }
        false
    }

    pub fn remove_passenger(&mut self, id: EntityId) -> bool {
        let mut all: Vec<EntityId> = self.passengers().collect();
        let Some(pos) = all.iter().position(|&p| p == id) else {
            return false;
        };
        all.remove(pos);
        self.passenger_id = all.first().copied();
        self.extra_passengers = [
            all.get(1).copied(),
            all.get(2).copied(),
            all.get(3).copied(),
        ];
        true
    }
}

/// Layer 4 species-specific state mounted only on `Creeper`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreeperState {
    pub fuse: u16,
    pub max_fuse: u16,
    pub explosion_radius: u8,
    pub ignited: bool,
    pub swell_dir: i32,
    /// Captured at SwellGoal.start. Never persisted with the fuse.
    pub swell_target: Option<EntityId>,
    pub powered: bool,
}

impl Default for CreeperState {
    fn default() -> Self {
        Self {
            fuse: 0,
            max_fuse: 30,
            explosion_radius: 3,
            ignited: false,
            swell_dir: -1,
            swell_target: None,
            powered: false,
        }
    }
}

/// Layer 4 species-specific state mounted only on `Sheep`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SheepState {
    pub sheared: bool,
    pub(crate) eat_ticks: u8,
}

/// Layer 4 ranged attack state mounted on ranged mobs (`Skeleton`, `Blaze`, `Ghast`, `Witch`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkeletonRangedState {
    pub ranged_cooldown: u16,
    pub bow_attack_time: i16,
    pub bow_see_ticks: i16,
    pub bow_draw_ticks: u8,
    pub bow_using: bool,
    pub bow_strafe_ticks: i16,
    pub bow_strafe_clockwise: bool,
    pub bow_strafe_backwards: bool,
}

impl Default for SkeletonRangedState {
    fn default() -> Self {
        Self {
            ranged_cooldown: 0,
            bow_attack_time: -1,
            bow_see_ticks: 0,
            bow_draw_ticks: 0,
            bow_using: false,
            bow_strafe_ticks: -1,
            bow_strafe_clockwise: false,
            bow_strafe_backwards: false,
        }
    }
}

impl SkeletonRangedState {
    pub fn reset_bow(&mut self) {
        self.ranged_cooldown = 0;
        self.bow_attack_time = -1;
        self.bow_see_ticks = 0;
        self.bow_draw_ticks = 0;
        self.bow_using = false;
        self.bow_strafe_ticks = -1;
    }
}

/// Layer 4 laser beam charge state mounted only on `Guardian`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GuardianState {
    pub(crate) speed: f64,
    pub(crate) beam_target: Option<EntityId>,
    pub beam_ticks: u16,
    pub(crate) warmup: u8,
    pub(crate) home: Option<crate::core::BlockPos>,
    pub(crate) age: u32,
    pub(crate) moving: bool,
    pub(crate) force_stroll: bool,
}

/// Layer 4 trade profession/level/XP/uses state mounted on `Villager` and `ZombieVillager`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VillagerState {
    pub villager_type: i32,
    pub profession: i32,
    pub level: i32,
    pub xp: i32,
    pub trade_uses: Vec<i32>,
}

impl Default for VillagerState {
    fn default() -> Self {
        Self {
            villager_type: 2, // plains
            profession: 0,
            level: 1,
            xp: 0,
            trade_uses: Vec::new(),
        }
    }
}

/// Paper `ZombieVillager` curing countdown & starter player UUID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZombieVillagerCuring {
    pub conversion_time: i32,
    pub conversion_starter: Option<Uuid>,
}

impl Default for ZombieVillagerCuring {
    fn default() -> Self {
        Self {
            conversion_time: -1,
            conversion_starter: None,
        }
    }
}

impl ZombieVillagerCuring {
    #[inline]
    pub const fn is_converting(&self) -> bool {
        self.conversion_time >= 0
    }
}

/// Whether `kind` mounts [`Ageable`].
#[inline]
pub fn mob_has_ageable(kind: MobKind) -> bool {
    matches!(
        kind,
        MobKind::Pig
            | MobKind::Cow
            | super::ai::SNIFFER
            | super::ai::GOAT
            | super::ai::ARMADILLO
            | super::ai::MOOSHROOM
            | MobKind::Sheep
            | MobKind::Chicken
            | MobKind::Villager
            | MobKind::ZombieVillager
            | MobKind::Wolf
            | MobKind::Cat
            | super::ai::PARROT
            | super::ai::OCELOT
            | super::ai::STRIDER
            | super::ai::FOX
            | super::ai::HORSE
            | super::ai::DONKEY
            | super::ai::MULE
            | super::ai::ZOMBIE_HORSE
            | super::ai::SKELETON_HORSE
            | super::ai::LLAMA
            | super::ai::TRADER_LLAMA
            | super::ai::CAMEL
            | super::ai::CAMEL_HUSK
            | super::ai::HAPPY_GHAST
            | super::ai::SQUID
            | MobKind::GlowSquid
            | super::ai::DOLPHIN
            | super::ai::BEE
            | super::ai::RABBIT
            | super::ai::POLAR_BEAR
            | super::ai::PANDADATA
            | MobKind::Zombie
            | super::ai::HUSK
            | MobKind::Drowned
            | MobKind::ZombifiedPiglin
            | MobKind::Piglin
            | super::ai::HOGLIN
            | super::ai::ZOGLIN
    ) || matches!(
        kind.entity_type_name(),
        "minecraft:nautilus"
            | "minecraft:zombie_nautilus"
            | "minecraft:frog"
            | "minecraft:axolotl"
            | "minecraft:turtle"
            | "minecraft:sulfur_cube"
    )
}

/// Whether `kind` mounts [`Tameable`].
#[inline]
pub const fn mob_has_tameable(kind: MobKind) -> bool {
    matches!(kind, MobKind::Wolf | MobKind::Cat | super::ai::PARROT) || kind.is_nautilus()
}

/// Whether `kind` mounts [`Leashable`].
#[inline]
pub const fn mob_has_leashable(kind: MobKind) -> bool {
    matches!(
        kind,
        super::ai::COPPER_GOLEM
            | super::ai::ALLAY
            | MobKind::Pig
            | MobKind::Cow
            | super::ai::SNIFFER
            | super::ai::GOAT
            | super::ai::ARMADILLO
            | super::ai::MOOSHROOM
            | MobKind::Sheep
            | MobKind::Chicken
            | MobKind::Wolf
            | MobKind::Cat
            | super::ai::PARROT
            | super::ai::OCELOT
            | super::ai::STRIDER
            | super::ai::FOX
            | super::ai::HORSE
            | super::ai::DONKEY
            | super::ai::MULE
            | super::ai::ZOMBIE_HORSE
            | super::ai::SKELETON_HORSE
            | super::ai::LLAMA
            | super::ai::TRADER_LLAMA
            | super::ai::CAMEL
            | super::ai::CAMEL_HUSK
            | super::ai::HAPPY_GHAST
            | super::ai::HOGLIN
            | super::ai::ZOGLIN
            | super::ai::BEE
            | MobKind::IronGolem
    )
}

/// Whether `kind` mounts [`HandEquipment`] by default.
#[inline]
pub const fn mob_has_default_hand_equipment(kind: MobKind) -> bool {
    kind.is_abstract_skeleton()
        || matches!(
            kind,
            super::ai::COPPER_GOLEM
                | super::ai::ALLAY
                | super::ai::FOX
                | super::ai::DOLPHIN
                | MobKind::Illusioner
                | MobKind::Witch
                | MobKind::Piglin
                | super::ai::PIGLIN_BRUTE
        )
}

/// Whether `kind` mounts [`SkeletonRangedState`].
#[inline]
pub const fn mob_has_ranged(kind: MobKind) -> bool {
    kind.is_abstract_skeleton()
        || matches!(
            kind,
            MobKind::Blaze | MobKind::Ghast | MobKind::Witch | MobKind::Illusioner
        )
}

/// Whether `kind` mounts [`VillagerState`].
#[inline]
pub const fn mob_has_villager_state(kind: MobKind) -> bool {
    matches!(kind, MobKind::Villager | MobKind::ZombieVillager)
}

/// Composes a native ECS mob entity into `builder` with only the orthogonal capability
/// and species-specific components required by `mob_kind`.
///
/// Returns the MC 26.3 registry `entity_type_id` resolved for `mob_kind`.
pub fn build_mob_entity(
    builder: &mut hecs::EntityBuilder,
    id: EntityId,
    uuid: Uuid,
    dimension: String,
    mob_kind: MobKind,
    pos: Vec3,
) -> u32 {
    let regs = GameRegistries::global();
    let entity_type_id = Identifier::parse(mob_kind.entity_type_name())
        .ok()
        .and_then(|ident| regs.entity_types.id_of(&ident))
        .unwrap_or(0);
    let (half_width, height) = mob_kind.collider_dimensions(false);
    let max_health = mob_kind.max_health();

    let home_dim = dimension.clone();
    builder.add_bundle(CoreBundle {
        identity: EntityIdentity {
            id,
            uuid,
            entity_type_id,
            kind: EntityKind::Mob,
            dimension,
        },
        transform: Transform::new(pos, 0.0, 0.0, true),
        velocity: Velocity::ZERO,
        collider: Collider::new(half_width, height),
        activation: ActivationState::default(),
    });
    builder.add(LivingStats {
        air_supply: mob_kind.aquatic_air().unwrap_or(300),
        health: max_health,
        max_health,
        ..Default::default()
    });
    if matches!(
        mob_kind.entity_type_name(),
        "minecraft:slime" | "minecraft:magma_cube" | "minecraft:sulfur_cube"
    ) {
        builder.add(CubeSize(1));
        builder.add(CubeMobState::default());
    }
    if mob_kind.entity_type_name() == "minecraft:sulfur_cube" {
        builder.add(SulfurCubeState::default());
        builder.add(Leashable::default());
    }
    let mut core = MobCore::new(mob_kind);
    if mob_kind == super::ai::COPPER_GOLEM {
        core.persistence_required = true;
    }
    builder.add(core);
    if mob_kind.is_zombie_family() {
        builder.add(ZombieGoals::default());
    }
    if mob_kind == MobKind::Drowned {
        builder.add(DrownedState::default());
    }
    if mob_kind == MobKind::Enderman {
        builder.add(EndermanState::default());
    }
    if matches!(
        mob_kind.entity_type_name(),
        "minecraft:llama" | "minecraft:trader_llama"
    ) {
        builder.add(LlamaStrength(1));
    }
    if mob_kind == super::ai::BEE {
        builder.add(BeeState::default());
    }
    if mob_kind.is_equine() {
        builder.add(EquineState {
            next_stand: -120,
            despawn_delay: (mob_kind == super::ai::TRADER_LLAMA).then_some(47999),
            ..Default::default()
        });
    }
    if mob_kind == super::ai::FOX {
        builder.add(FoxState::default());
    }
    if mob_kind.is_nautilus() {
        builder.add(NautilusState::default());
    }
    if mob_kind == super::ai::STRIDER {
        builder.add(StriderState::default());
    }
    if mob_kind == super::ai::RABBIT {
        builder.add(RabbitState {
            variant: (uuid.as_u128() % 6) as i32,
            ..Default::default()
        });
    }
    if mob_kind == super::ai::POLAR_BEAR {
        builder.add(PolarBearState::default());
    }
    if mob_kind == super::ai::PANDADATA {
        let bits = uuid.as_u128();
        let pick = |seed: u128| -> u8 {
            match seed % 16 {
                0 => 1,
                1 => 2,
                2 => 3,
                4 => 6,
                8..=10 => 5,
                11 | 12 => 4,
                _ => 0,
            }
        };
        builder.add(PandaState {
            main_gene: pick(bits),
            hidden_gene: pick(bits >> 64),
            ambient_timer: 120,
            ..Default::default()
        });
    }
    if mob_kind == super::ai::PARROT {
        builder.add(ParrotState {
            variant: (uuid.as_u128() % 5) as i32,
            ..Default::default()
        });
    }
    if mob_kind == MobKind::Cat {
        builder.add(CatState::default());
    }
    if mob_kind.is_feline() {
        builder.add(FelineState::default());
    }
    if mob_kind == MobKind::Bat {
        builder.add(BatState {
            flags: 1,
            silent: false,
            target: None,
        });
    }
    if mob_kind == MobKind::Phantom {
        builder.add(PhantomState::default());
    }
    if mob_kind == MobKind::Witch {
        builder.add(WitchState::default());
    }
    if mob_kind == MobKind::ZombieVillager {
        builder.add(ZombieVillagerCuring::default());
    }
    if matches!(mob_kind, super::ai::SQUID | MobKind::GlowSquid) {
        builder.add(super::aquatic::SquidState::default());
    }
    if mob_kind == super::ai::TURTLE {
        builder.add(super::aquatic::TurtleState::new(pos.block_pos()));
    }
    if mob_kind == super::ai::DOLPHIN {
        builder.add(super::aquatic::DolphinState {
            moisture: 2400,
            ..Default::default()
        });
    }
    if mob_kind.max_school_size().is_some() {
        builder.add(super::aquatic::FishSchool::default());
    }
    if mob_kind.is_abstract_fish()
        || super::ai::goals_for_mob(mob_kind).contains(&super::ai::MobGoal::LookAtPlayer)
    {
        builder.add(IdleLook::default());
    }
    builder.add(MoveIntent::default());
    builder.add(MobControls::default());
    builder.add(MobNavigation::default());
    builder.add(MobCombatTarget::default());

    if mob_kind.entity_type_name() == "minecraft:ender_dragon" {
        builder.add(super::DragonState::default());
    }
    if mob_has_default_hand_equipment(mob_kind) {
        let main_hand = match mob_kind {
            MobKind::WitherSkeleton => ItemStack::from_name("minecraft:stone_sword", 1),
            super::ai::PIGLIN_BRUTE => ItemStack::from_name("minecraft:golden_axe", 1),
            MobKind::Skeleton
            | super::ai::BOGGED
            | super::ai::STRAY
            | super::ai::PARCHED
            | MobKind::Illusioner => ItemStack::from_name("minecraft:bow", 1),
            _ => None,
        }
        .unwrap_or_default();
        builder.add(HandEquipment {
            main_hand,
            off_hand: ItemStack::empty(),
        });
    }
    if super::aquatic::AquaticMob::supports(mob_kind) {
        let fish = super::aquatic::AquaticMob::new(mob_kind);
        builder.add(fish.collider(mob_kind, false));
        builder.add(fish);
    }
    if mob_has_ageable(mob_kind) {
        builder.add(Ageable::default());
    }
    if mob_has_tameable(mob_kind) {
        builder.add(Tameable::default());
    }
    if mob_has_leashable(mob_kind) {
        builder.add(Leashable::default());
    }
    match mob_kind {
        MobKind::Creeper => {
            builder.add(CreeperState::default());
        }
        super::ai::BOGGED => {
            builder.add(BoggedState::default());
        }
        super::ai::SILVERFISH => {
            builder.add(SilverfishState::default());
        }
        super::ai::COPPER_GOLEM => {
            builder.add(CopperState {
                next_weather: -1,
                ..Default::default()
            });
        }
        super::ai::CAMEL | super::ai::CAMEL_HUSK => {
            builder.add(CamelState {
                initial_stand: true,
                ..Default::default()
            });
        }
        super::ai::HAPPY_GHAST => {
            builder.add(HappyGhastState::default());
        }
        MobKind::Piglin | super::ai::PIGLIN_BRUTE => {
            builder.add(PiglinState::default());
        }
        super::ai::HOGLIN => {
            builder.add(HoglinState::default());
        }
        super::ai::ZOGLIN => {
            builder.add(ZoglinState::default());
        }
        super::ai::ALLAY => {
            builder.add(AllayState {
                cargo: ItemStack::empty(),
                jukebox: None,
                cooldown: 0,
                give_ticks: 0,
            });
        }
        super::ai::SNIFFER => {
            builder.add(SnifferState::default());
        }
        super::ai::GOAT => {
            builder.add(GoatState {
                screaming: uuid.as_u128().is_multiple_of(50),
                horns: [true; 2],
                ram: None,
                pose: 0,
            });
        }
        super::ai::ARMADILLO => {
            builder.add(ArmadilloState::Idle);
            builder.add(ArmadilloTimers {
                scute: 6000 + (uuid.as_u128() % 6000) as i32,
                ..Default::default()
            });
        }
        MobKind::Endermite => {
            builder.add(EndermiteState::default());
        }
        MobKind::Sheep => {
            builder.add(SheepState::default());
        }
        MobKind::Guardian | super::ai::ELDER => {
            builder.add(GuardianState::default());
        }
        _ => {}
    }
    if matches!(mob_kind, MobKind::Blaze | MobKind::Ghast) {
        builder.add(FireballState::default());
    }
    if mob_has_ranged(mob_kind) {
        builder.add(SkeletonRangedState::default());
    }
    if mob_has_villager_state(mob_kind) {
        builder.add(VillagerState::default());
    }
    if let Some(brain) = {
        let mut rng = LegacyRandomSource::new(uuid.as_u128() as i64);
        super::brain::MobBrain::for_species(mob_kind, false, Some(&mut rng)).map(|mut brain| {
            if mob_kind == super::ai::COPPER_GOLEM {
                brain.set_memory(
                    super::MemoryModuleType::TransportItemsCooldownTicks,
                    super::MemoryValue::Int(60 + rng.next_u32_bounded(40) as i32),
                );
            }
            if mob_kind.is_nautilus() {
                brain.set_memory(
                    super::MemoryModuleType::AttackTargetCooldown,
                    super::MemoryValue::Int(2400 + rng.next_u32_bounded(1201) as i32),
                );
            }
            if mob_kind == super::ai::GOAT {
                for (memory, span) in [
                    (super::MemoryModuleType::RamCooldownTicks, 5401),
                    (super::MemoryModuleType::LongJumpCooldownTicks, 601),
                ] {
                    brain.set_memory(
                        memory,
                        super::MemoryValue::Int(600 + rng.next_u32_bounded(span) as i32),
                    );
                }
            }
            if mob_kind == super::ai::PIGLIN_BRUTE {
                brain.set_memory(
                    super::MemoryModuleType::Home,
                    super::MemoryValue::GlobalPos(super::brain::GlobalPos::new(
                        &home_dim,
                        pos.block_pos(),
                    )),
                );
            }
            if mob_kind == super::ai::FROG {
                brain.set_memory(
                    super::MemoryModuleType::LongJumpCooldownTicks,
                    super::MemoryValue::Int(100 + rng.next_u32_bounded(41) as i32),
                );
            }
            brain
        })
    } {
        builder.add(brain);
    }

    entity_type_id
}

/// Applies `SulfurCube.loadFromBucketTag` + `SulfurCubeContent` to a newly spawned entity builder.
pub(crate) fn release_sulfur_cube_from_bucket(
    builder: &mut hecs::EntityBuilder,
    kind: MobKind,
    stack: &ItemStack,
) {
    let data = stack.components().bucket_entity_data.as_deref().cloned();
    let age = data.as_ref().and_then(|d| d.get_int("age")).unwrap_or(0);
    let age_locked = data
        .as_ref()
        .and_then(|d| d.get_byte("age_locked"))
        .unwrap_or(0)
        != 0;
    let is_baby = age < 0;
    let size = data
        .as_ref()
        .and_then(|d| d.get_int("Size"))
        .map(|v| (v.clamp(0, 126) + 1) as u8)
        .unwrap_or(if is_baby { 1 } else { 2 });
    let scale = f64::from(size);
    let base = Collider::for_mob(kind, false);
    if let Some(cube) = builder.get_mut::<&mut CubeSize>() {
        cube.0 = size;
    }
    if let Some(col) = builder.get_mut::<&mut Collider>() {
        col.half_width = base.half_width * scale;
        col.height = base.height * scale;
    }
    let max_health = kind.cube_max_health(size);
    if let Some(living) = builder.get_mut::<&mut LivingStats>() {
        living.max_health = max_health;
        living.health = data
            .as_ref()
            .and_then(|d| d.get_float("Health"))
            .unwrap_or(max_health)
            .clamp(0.0, max_health);
    }
    if let Some(ageable) = builder.get_mut::<&mut Ageable>() {
        ageable.is_baby = is_baby;
        ageable.age_ticks = age;
        ageable.age_locked = age_locked;
    }
    if let Some(core) = builder.get_mut::<&mut MobCore>() {
        core.persistence_required = true;
    }
    if let Some(sulfur) = builder.get_mut::<&mut SulfurCubeState>() {
        sulfur.from_bucket = true;
        sulfur.pickup_timer = data
            .as_ref()
            .and_then(|d| d.get_int("pickup_timer"))
            .unwrap_or(0);
        let fuse = data.as_ref().and_then(|d| d.get_int("fuse")).unwrap_or(-1);
        sulfur.fuse = fuse;
        sulfur.max_fuse = fuse;
        if let Some(body) = stack.components().sulfur_cube_content.as_deref() {
            sulfur.body_item = body.clone();
            sulfur.body_item.count = 1;
        }
        sulfur.refresh_archetype();
    }
    if let Some(nav) = builder.get_mut::<&mut MobNavigation>() {
        let has_body = stack.components().sulfur_cube_content.is_some();
        let count = super::ai::goals_for_mob(kind).len().min(32);
        nav.removed_goal_slots = if has_body && count > 0 {
            if count == 32 {
                u32::MAX
            } else {
                (1u32 << count) - 1
            }
        } else {
            0
        };
    }
}

#[cfg(test)]
mod spawn_bonus_tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn random_spawn_bonus_matches_paper_triangle_distribution() {
        let kind = MobKind::Zombie;
        let base = kind.follow_range();
        let spread = MobCore::RANDOM_SPAWN_BONUS_SPREAD;
        let mut sum = 0.0;
        let mut distinct = HashSet::new();
        for i in 1..=10_000u128 {
            let mut core = MobCore::new(kind);
            core.apply_random_spawn_bonus(Uuid::from_u128(i));
            let bonus = core.follow_range / base - 1.0;
            assert!(bonus > -spread && bonus < spread, "bonus {bonus}");
            sum += bonus;
            distinct.insert(core.follow_range.to_bits());
            let again = core.follow_range;
            core.apply_random_spawn_bonus(Uuid::from_u128(i));
            assert_eq!(core.follow_range.to_bits(), again.to_bits());
        }
        let mean = sum / 10_000.0;
        assert!(mean.abs() < 0.005, "mean {mean}");
        assert!(distinct.len() > 9_900, "distinct {}", distinct.len());
    }
}

#[derive(Default)]
pub(crate) struct IdleLook {
    pub(crate) look_player: Option<EntityId>,
    pub(crate) look_ticks: i8,
    pub(crate) look_angle: f64,
    pub(crate) escape: Option<(EntityId, BlockPos, bool)>,
    pub(crate) shelter: Option<BlockPos>,
    pub(crate) stroll: Option<BlockPos>,
    pub(crate) admitted: bool,
}

/// Only door capability persists. A loaded zombie must verify its surroundings again.
#[derive(Default, Clone, Copy)]
pub(crate) struct ZombieGoals {
    pub first_anger_sound: u8,
    pub next_alert: u8,
    pub can_break_doors: bool,
    pub in_water_time: i32,
    pub conversion: Option<i32>,
    pub door: Option<BlockPos>,
    pub door_has_door: bool,
    pub door_ticks: u16,
    pub door_last_progress: Option<u8>,
    pub door_swing_ticks: u8,
    pub egg: Option<BlockPos>,
    pub egg_try_ticks: i32,
    pub egg_max_stay_ticks: i32,
    pub egg_reached: bool,
    pub egg_ticks: u8,
    pub scan_delay: u16,
    pub home: Option<BlockPos>,
    pub visited: [Option<BlockPos>; 16],
    pub visited_len: u8,
    pub spear: SpearEngagement,
}

impl ZombieGoals {
    /// Paper `MoveThroughVillageGoal.updateVisited`: trims FIFO list when `size > 15`.
    pub fn update_visited(&mut self) {
        if self.visited_len > 15 {
            for i in 0..15 {
                self.visited[i] = self.visited[i + 1];
            }
            self.visited[15] = None;
            self.visited_len -= 1;
        }
    }

    pub fn push_visited(&mut self, pos: BlockPos) {
        let len = usize::from(self.visited_len);
        if len < self.visited.len() {
            self.visited[len] = Some(pos);
            self.visited_len += 1;
        }
    }

    pub fn has_not_visited(&self, pos: BlockPos) -> bool {
        !self.visited[..usize::from(self.visited_len)].contains(&Some(pos))
    }
}

#[derive(Default, Clone, Copy)]
pub(crate) struct SpearEngagement {
    pub passes: u16,
    pub use_ticks: u16,
    pub fleeing: u8,
    pub retreat: Option<BlockPos>,
    pub done: bool,
    pub stabbed: [Option<(EntityId, u64)>; 8],
}

#[derive(Default)]
pub(crate) struct NautilusState {
    pub saddle: Option<ItemStack>,
    pub input: u8,
    pub jump: f32,
    pub dash: u8,
    pub charge: Option<(Vec3, Vec3)>,
}

/// Transient BlazeAttackGoal, GhastShootFireballGoal and flight control state.
#[derive(Default, Clone, Copy)]
pub(crate) struct FireballState {
    pub charged: bool,
    pub timer: i16,
    pub burst: u8,
    pub unseen: u8,
    pub height_offset: f64,
    pub height_ticks: u8,
    pub destination: Option<Vec3>,
    pub float_ticks: u8,
    pub home: Option<(BlockPos, i32)>,
}
impl FireballState {
    pub fn metadata(&self, kind: MobKind) -> (u8, crate::protocol::entity_data::EntityDataValue) {
        use crate::protocol::entity_data::{DATA_BLAZE_FLAGS, EntityDataValue};
        if kind == MobKind::Blaze {
            (
                DATA_BLAZE_FLAGS,
                EntityDataValue::Byte(u8::from(self.charged)),
            )
        } else {
            (16, EntityDataValue::Boolean(self.charged))
        }
    }
}
