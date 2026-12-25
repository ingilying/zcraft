//! Unified entity model (`net.minecraft.world.entity.{Entity, LivingEntity, Player, ItemEntity}`).
//!
//! Entities are owned directly by `ServerLevel` and ticked lock-free in the 20 TPS main loop.

pub mod ai;
pub mod combat;
pub mod dragon;
pub mod effect;
pub mod enchant;
pub mod hunger;
pub mod inventory;
pub mod item;
pub mod menu;
pub mod mining;
pub mod physics;
pub mod projectile;

use uuid::Uuid;

use crate::core::{Aabb, ChunkPos, GameRegistries, ProfileProperty, Vec3};
use crate::nbt::{NbtCompound, NbtTag};

pub use ai::{MobData, MobKind, find_path};
pub use dragon::{DragonPhase, ENDER_DRAGON_MAX_HEALTH, EndCrystalState, EnderDragonFight};
pub use effect::{ActiveEffect, effect_amplifier, has_effect};
pub use inventory::{HOTBAR_START, Inventory, OFFHAND_SLOT, PLAYER_INVENTORY_SLOTS, click_type};
pub use item::{DEFAULT_MAX_STACK, ItemComponents, ItemStack};
pub use menu::{OpenMenu, OpenMenuKind};
pub use mining::{MiningSession, calc_destroy_progress, can_harvest_block};
pub use physics::{
    CollisionResult, FALL_DAMAGE_THRESHOLD, HORIZONTAL_DRAG, ITEM_GRAVITY, LIVING_GRAVITY,
    VERTICAL_DRAG, calculate_fall_damage, knockback_velocity, resolve_aabb_movement,
};
pub use projectile::{ProjectileData, ProjectileKind, launch_velocity, segment_aabb_intersect};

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

/// Entity position, rotation, and groundedness.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub position: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
}

impl Transform {
    pub const fn new(position: Vec3, yaw: f32, pitch: f32, on_ground: bool) -> Self {
        Self {
            position,
            yaw,
            pitch,
            on_ground,
        }
    }
}

/// Shared living-entity stats (health, hunger, fall distance, invulnerability frames).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LivingStats {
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
    pub flying: bool,
    pub skin_parts: u8,
    pub main_hand: u8,
    pub next_container_id: u8,
    pub open_menu: Option<OpenMenu>,
    pub mining: Option<MiningSession>,
    pub ticks_since_last_attack: u32,
    pub using_item: Option<UsingItem>,
    pub effects: Vec<ActiveEffect>,
    pub xp_level: i32,
    pub xp_progress: f32,
    pub total_xp: i32,
    pub xp_seed: i32,
    pub regen_timer: u32,
    pub starve_timer: u32,
    pub shield_cooldown_ticks: u16,
    /// Personal respawn point `(dimension_id, block_pos, yaw_angle)`.
    pub respawn_point: Option<(String, crate::core::BlockPos, f32)>,
    /// Bed position while sleeping, `None` when awake.
    pub sleeping_pos: Option<crate::core::BlockPos>,
    /// Ticks spent continuously sleeping (night skips at `>= 100`).
    pub sleep_ticks: u16,
    /// True while gliding with an elytra (`FLAG_FALL_FLYING` / `POSE_FALL_FLYING`).
    pub fall_flying: bool,
    /// Cumulative ticks gliding with an elytra (damages elytra by 1 every 20 ticks).
    pub fall_flying_ticks: u32,
    /// Active fishing bobber entity ID if the player has cast a fishing rod.
    pub fishing_bobber_id: Option<EntityId>,
    /// Personal 27-slot Ender Chest inventory persisted in `playerdata/<uuid>.dat`.
    pub ender_items: [ItemStack; 27],
    /// Entity ID of the vehicle this player is currently riding (boat, minecart, horse).
    pub riding_vehicle_id: Option<EntityId>,
    /// Unconfirmed server-initiated teleport ID; incoming `PlayerMove` packets are ignored until confirmed.
    pub pending_teleport_id: Option<i32>,
}

/// Dropped-item state attached to `ItemEntity` instances.
#[derive(Debug, Clone)]
pub struct ItemEntityData {
    pub stack: ItemStack,
    pub pickup_delay_ticks: u16,
    pub age_ticks: u32,
}

/// Falling gravity-affected block entity (`sand`, `gravel`, `anvil`, etc.).
#[derive(Debug, Clone)]
pub struct FallingBlockData {
    pub block_state_id: u32,
    pub age_ticks: u32,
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

/// Vehicle state attached to rideable entities.
#[derive(Debug, Clone)]
pub struct VehicleData {
    pub kind: VehicleKind,
    pub passenger_id: Option<EntityId>,
    pub left_paddle: bool,
    pub right_paddle: bool,
}

/// Unified entity stored inside `ServerLevel`.
#[derive(Debug, Clone)]
pub struct Entity {
    pub id: EntityId,
    pub uuid: Uuid,
    pub entity_type_id: u32,
    pub kind: EntityKind,
    pub dimension: String,
    pub transform: Transform,
    pub velocity: Vec3,
    pub half_width: f64,
    pub height: f64,
    pub living: Option<LivingStats>,
    pub player: Option<PlayerData>,
    pub item: Option<ItemEntityData>,
    pub mob: Option<MobData>,
    pub projectile: Option<ProjectileData>,
    pub falling_block: Option<FallingBlockData>,
    pub primed_tnt: Option<PrimedTntData>,
    pub xp_orb: Option<ExperienceOrbData>,
    pub vehicle: Option<VehicleData>,
    /// Marked `true` whenever `transform` changes and cleared during tick-end diff sync.
    pub dirty_transform: bool,
    /// Entity Activation Range state: `false` while no player is within this entity's
    /// activation range, in which case its AI / item timers are skipped.
    pub active: bool,
    /// Tick until which the entity stays active after leaving its activation range
    /// (wake-up immunity against flapping at the range boundary).
    pub active_until_tick: u64,
    /// Set on spawn; cleared once the Entity Activation Range state has been evaluated.
    pub activation_dirty: bool,
}

impl Entity {
    /// Creates a new player entity with standard Minecraft bounding dimensions (`0.6 x 1.8 x 0.6`).
    pub fn new_player(
        id: EntityId,
        uuid: Uuid,
        name: String,
        properties: Vec<ProfileProperty>,
        spawn_pos: Vec3,
        view_distance: i32,
    ) -> Self {
        let regs = GameRegistries::global();
        Self {
            id,
            uuid,
            entity_type_id: regs.player_entity_type_id(),
            kind: EntityKind::Player,
            dimension: "minecraft:overworld".to_owned(),
            transform: Transform::new(spawn_pos, 0.0, 0.0, true),
            velocity: Vec3::ZERO,
            half_width: 0.3,
            height: 1.8,
            living: Some(LivingStats::default()),
            player: Some(PlayerData {
                name,
                properties,
                game_mode: GameMode::Creative,
                inventory: Inventory::with_default_hotbar(),
                current_chunk: spawn_pos.block_pos().chunk_pos(),
                view_distance,
                portal_cooldown: 0,
                sneaking: false,
                sprinting: false,
                flying: false,
                skin_parts: 0,
                main_hand: 1,
                next_container_id: 1,
                open_menu: None,
                mining: None,
                ticks_since_last_attack: 0,
                using_item: None,
                effects: Vec::new(),
                xp_level: 0,
                xp_progress: 0.0,
                total_xp: 0,
                xp_seed: 0,
                regen_timer: 0,
                starve_timer: 0,
                shield_cooldown_ticks: 0,
                respawn_point: None,
                sleeping_pos: None,
                sleep_ticks: 0,
                fall_flying: false,
                fall_flying_ticks: 0,
                fishing_bobber_id: None,
                ender_items: std::array::from_fn(|_| ItemStack::empty()),
                riding_vehicle_id: None,
                pending_teleport_id: None,
            }),
            item: None,
            mob: None,
            projectile: None,
            falling_block: None,
            primed_tnt: None,
            xp_orb: None,
            vehicle: None,
            dirty_transform: false,
            active: true,
            active_until_tick: 0,
            activation_dirty: true,
        }
    }

    /// Creates a dropped `ItemEntity` (`0.25 x 0.25 x 0.25`) with `pickup_delay_ticks`.
    pub fn new_item(
        id: EntityId,
        stack: ItemStack,
        position: Vec3,
        pickup_delay_ticks: u16,
    ) -> Self {
        let regs = GameRegistries::global();
        Self {
            id,
            uuid: Uuid::new_v4(),
            entity_type_id: regs.item_entity_type_id(),
            kind: EntityKind::Item,
            dimension: "minecraft:overworld".to_owned(),
            transform: Transform::new(position, 0.0, 0.0, true),
            velocity: Vec3::ZERO,
            half_width: 0.125,
            height: 0.25,
            living: None,
            player: None,
            item: Some(ItemEntityData {
                stack,
                pickup_delay_ticks,
                age_ticks: 0,
            }),
            mob: None,
            projectile: None,
            falling_block: None,
            primed_tnt: None,
            xp_orb: None,
            vehicle: None,
            dirty_transform: false,
            active: true,
            active_until_tick: 0,
            activation_dirty: true,
        }
    }

    /// Creates a passive or hostile mob entity using its exact MC 26.3 `EntityType` ID.
    pub fn new_mob(id: EntityId, mob_kind: MobKind, position: Vec3) -> Self {
        let regs = GameRegistries::global();
        let entity_type_id = regs
            .entity_types
            .id_of(&crate::core::Identifier::parse(mob_kind.entity_type_name()).unwrap())
            .unwrap_or(0);
        let (half_width, height) = mob_kind.dimensions();
        let max_health = mob_kind.max_health();
        Self {
            id,
            uuid: Uuid::new_v4(),
            entity_type_id,
            kind: EntityKind::Mob,
            dimension: "minecraft:overworld".to_owned(),
            transform: Transform::new(position, 0.0, 0.0, true),
            velocity: Vec3::ZERO,
            half_width,
            height,
            living: Some(LivingStats {
                health: max_health,
                max_health,
                ..Default::default()
            }),
            player: None,
            item: None,
            mob: Some(MobData::new(mob_kind)),
            projectile: None,
            falling_block: None,
            primed_tnt: None,
            xp_orb: None,
            vehicle: None,
            dirty_transform: false,
            active: true,
            active_until_tick: 0,
            activation_dirty: true,
        }
    }

    /// Creates a projectile entity (`Arrow`, snowball, egg, ender pearl, splash potion).
    pub fn new_projectile(
        id: EntityId,
        kind: ProjectileKind,
        shooter_id: Option<EntityId>,
        position: Vec3,
        velocity: Vec3,
        damage: f32,
        potion_name: Option<String>,
    ) -> Self {
        let regs = GameRegistries::global();
        let entity_type_id = regs
            .entity_types
            .id_of(&crate::core::Identifier::parse(kind.entity_type_name()).unwrap())
            .unwrap_or(0);
        Self {
            id,
            uuid: Uuid::new_v4(),
            entity_type_id,
            kind: EntityKind::Projectile,
            dimension: "minecraft:overworld".to_owned(),
            transform: Transform::new(position, 0.0, 0.0, false),
            velocity,
            half_width: 0.25,
            height: 0.5,
            living: None,
            player: None,
            item: None,
            mob: None,
            projectile: Some(ProjectileData {
                kind,
                shooter_id,
                damage,
                age: 0,
                potion_name,
                ender_eye: None,
            }),
            falling_block: None,
            primed_tnt: None,
            xp_orb: None,
            vehicle: None,
            dirty_transform: false,
            active: true,
            active_until_tick: 0,
            activation_dirty: true,
        }
    }

    /// Entity type identifier used in saved NBT (`id` tag).
    pub fn type_name(&self) -> Option<&'static str> {
        match self.kind {
            EntityKind::Mob => self.mob.as_ref().map(|m| m.mob_kind.entity_type_name()),
            EntityKind::Item => Some("minecraft:item"),
            EntityKind::Player
            | EntityKind::Projectile
            | EntityKind::FallingBlock
            | EntityKind::PrimedTnt
            | EntityKind::ExperienceOrb
            | EntityKind::Vehicle => None,
        }
    }

    /// Serializes this entity to vanilla-style entity NBT (`id`, `Pos`, `Motion`, `Rotation`,
    /// plus `Health` / `Item` / `PickupDelay` / `Age` where applicable). Players are not
    /// persisted. Runtime-only state (AI path, activation) is reset on load.
    pub fn to_nbt(&self) -> NbtCompound {
        let mut tag = NbtCompound::new();
        let Some(type_name) = self.type_name() else {
            return tag;
        };
        tag.insert("id", NbtTag::String(type_name.to_owned()));
        let p = self.transform.position;
        let v = self.velocity;
        tag.insert(
            "Pos",
            NbtTag::List(vec![
                NbtTag::Double(p.x),
                NbtTag::Double(p.y),
                NbtTag::Double(p.z),
            ]),
        );
        tag.insert(
            "Motion",
            NbtTag::List(vec![
                NbtTag::Double(v.x),
                NbtTag::Double(v.y),
                NbtTag::Double(v.z),
            ]),
        );
        tag.insert(
            "Rotation",
            NbtTag::List(vec![
                NbtTag::Float(self.transform.yaw),
                NbtTag::Float(self.transform.pitch),
            ]),
        );
        tag.insert("UUID", NbtTag::IntArray(uuid_to_int_array(self.uuid)));
        if let Some(living) = &self.living {
            tag.insert("Health", NbtTag::Float(living.health));
        }
        if let Some(item) = &self.item {
            tag.insert("Item", NbtTag::Compound(item.stack.to_nbt()));
            tag.insert(
                "PickupDelay",
                NbtTag::Short(item.pickup_delay_ticks.min(i16::MAX as u16) as i16),
            );
            tag.insert(
                "Age",
                NbtTag::Short(item.age_ticks.min(i16::MAX as u32) as i16),
            );
        }
        if let Some(mob) = &self.mob {
            if mob.mob_kind == MobKind::Creeper {
                tag.insert("powered", NbtTag::Byte(i8::from(mob.creeper_powered)));
            }
            if matches!(mob.mob_kind, MobKind::Skeleton | MobKind::WitherSkeleton) {
                tag.insert(
                    "HandItems",
                    NbtTag::List(vec![
                        NbtTag::Compound(mob.main_hand.to_nbt()),
                        NbtTag::Compound(ItemStack::empty().to_nbt()),
                    ]),
                );
            }
            // ZCraft-specific AI state (vanilla re-derives paths on load)
            if !mob.path.is_empty() {
                let path: Vec<NbtTag> = mob
                    .path
                    .iter()
                    .map(|p| NbtTag::IntArray(vec![p.x, p.y, p.z]))
                    .collect();
                tag.insert("ZCraftPath", NbtTag::List(path));
                tag.insert("ZCraftPathIndex", NbtTag::Int(mob.path_index as i32));
            }
            tag.insert(
                "ZCraftRepathCooldown",
                NbtTag::Short(mob.repath_cooldown.min(i16::MAX as u16) as i16),
            );
            tag.insert(
                "ZCraftAttackCooldown",
                NbtTag::Short(mob.attack_cooldown.min(i16::MAX as u16) as i16),
            );
            // Set by `ServerLevel` from `target_entity` right before saving
            if let Some(uuid) = mob.target_uuid {
                tag.insert("ZCraftTarget", NbtTag::IntArray(uuid_to_int_array(uuid)));
            }
        }
        tag
    }

    /// Restores an entity saved by [`Entity::to_nbt`]; `None` for unknown or player types.
    pub fn from_nbt(id: EntityId, tag: &NbtCompound) -> Option<Self> {
        let type_name = tag.get_string("id")?;
        let pos = tag
            .get_list("Pos")
            .filter(|l| l.len() == 3)
            .map(|l| Vec3::new(nbt_double(&l[0]), nbt_double(&l[1]), nbt_double(&l[2])))?;
        let (yaw, pitch) = tag
            .get_list("Rotation")
            .filter(|l| l.len() == 2)
            .map(|l| (nbt_float(&l[0]), nbt_float(&l[1])))
            .unwrap_or((0.0, 0.0));

        let mut entity = if type_name == "minecraft:item" {
            let stack = ItemStack::from_nbt(tag.get_compound("Item")?)?;
            let pickup_delay = tag.get_short("PickupDelay").unwrap_or(0).max(0) as u16;
            let mut entity = Entity::new_item(id, stack, pos, pickup_delay);
            if let Some(item) = entity.item.as_mut() {
                item.age_ticks = u32::from(tag.get_short("Age").unwrap_or(0).max(0) as u16);
            }
            entity
        } else {
            let mob_kind = MobKind::from_name(type_name)?;
            Entity::new_mob(id, mob_kind, pos)
        };

        if let Some(NbtTag::IntArray(values)) = tag.get("UUID")
            && let Some(uuid) = uuid_from_int_array(values)
        {
            entity.uuid = uuid;
        }
        if let Some(mob) = entity.mob.as_mut() {
            if mob.mob_kind == MobKind::Creeper {
                mob.creeper_powered = tag.get_byte("powered").unwrap_or(0) != 0;
            }
            if let Some(NbtTag::List(hands)) = tag.get("HandItems")
                && let Some(NbtTag::Compound(main_hand)) = hands.first()
            {
                mob.main_hand = ItemStack::from_nbt(main_hand).unwrap_or_default();
            }
            if let Some(NbtTag::List(path)) = tag.get("ZCraftPath") {
                mob.path = path
                    .iter()
                    .filter_map(|entry| match entry {
                        NbtTag::IntArray(v) if v.len() == 3 => {
                            Some(crate::core::BlockPos::new(v[0], v[1], v[2]))
                        }
                        _ => None,
                    })
                    .collect();
                mob.path_index = tag.get_int("ZCraftPathIndex").unwrap_or(0).max(0) as usize;
            }
            mob.repath_cooldown = tag.get_short("ZCraftRepathCooldown").unwrap_or(0).max(0) as u16;
            mob.attack_cooldown = tag.get_short("ZCraftAttackCooldown").unwrap_or(0).max(0) as u16;
            if let Some(NbtTag::IntArray(values)) = tag.get("ZCraftTarget") {
                mob.target_uuid = uuid_from_int_array(values);
            }
        }

        entity.transform.yaw = yaw;
        entity.transform.pitch = pitch;
        entity.transform.on_ground = true;
        if let Some(motion) = tag.get_list("Motion").filter(|l| l.len() == 3) {
            entity.velocity = Vec3::new(
                nbt_double(&motion[0]),
                nbt_double(&motion[1]),
                nbt_double(&motion[2]),
            );
        }
        if let (Some(living), Some(NbtTag::Float(h))) = (entity.living.as_mut(), tag.get("Health"))
        {
            living.health = h.max(0.0).min(living.max_health);
        }
        Some(entity)
    }

    /// Computes this entity's current world-space axis-aligned bounding box.
    pub fn bounding_box(&self) -> Aabb {
        let p = self.transform.position;
        Aabb::new(
            p.x - self.half_width,
            p.y,
            p.z - self.half_width,
            p.x + self.half_width,
            p.y + self.height,
            p.z + self.half_width,
        )
    }

    /// Whether this entity obstructs block placement (`Entity.blocksBuilding` in Paper/Vanilla).
    ///
    /// Spectators, dead entities, dropped items, XP orbs, and projectiles do not block building.
    pub fn blocks_building(&self) -> bool {
        if self.living.as_ref().is_some_and(|l| l.dead) {
            return false;
        }
        match self.kind {
            EntityKind::Player => self
                .player
                .as_ref()
                .is_none_or(|p| p.game_mode != GameMode::Spectator),
            EntityKind::Mob
            | EntityKind::Vehicle
            | EntityKind::FallingBlock
            | EntityKind::PrimedTnt => true,
            EntityKind::Item | EntityKind::ExperienceOrb | EntityKind::Projectile => false,
        }
    }

    pub fn set_transform(
        &mut self,
        position: Vec3,
        yaw: Option<f32>,
        pitch: Option<f32>,
        on_ground: bool,
    ) {
        self.transform.position = position;
        if let Some(y) = yaw {
            self.transform.yaw = y;
        }
        if let Some(p) = pitch {
            self.transform.pitch = p;
        }
        self.transform.on_ground = on_ground;
        self.dirty_transform = true;
    }
}

/// Vanilla `UUIDUtil.uuidToIntArray` layout.
fn uuid_to_int_array(uuid: Uuid) -> Vec<i32> {
    let (hi, lo) = uuid.as_u64_pair();
    vec![(hi >> 32) as i32, hi as i32, (lo >> 32) as i32, lo as i32]
}

fn uuid_from_int_array(values: &[i32]) -> Option<Uuid> {
    if values.len() != 4 {
        return None;
    }
    let hi = ((values[0] as u32 as u64) << 32) | (values[1] as u32 as u64);
    let lo = ((values[2] as u32 as u64) << 32) | (values[3] as u32 as u64);
    Some(Uuid::from_u64_pair(hi, lo))
}

fn nbt_double(tag: &NbtTag) -> f64 {
    match tag {
        NbtTag::Double(v) => *v,
        NbtTag::Float(v) => f64::from(*v),
        _ => 0.0,
    }
}

fn nbt_float(tag: &NbtTag) -> f32 {
    match tag {
        NbtTag::Float(v) => *v,
        NbtTag::Double(v) => *v as f32,
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeleton_main_hand_roundtrips_and_controls_bow_goal() {
        let mut skeleton = Entity::new_mob(7, MobKind::Skeleton, Vec3::new(1.5, -48.0, 2.5));
        assert!(skeleton.mob.as_ref().unwrap().holds_bow());
        skeleton.mob.as_mut().unwrap().main_hand =
            ItemStack::from_name("minecraft:stone_sword", 1).unwrap();
        let restored = Entity::from_nbt(8, &skeleton.to_nbt()).unwrap();
        assert_eq!(
            restored.mob.as_ref().unwrap().main_hand,
            skeleton.mob.as_ref().unwrap().main_hand
        );
        assert!(!restored.mob.as_ref().unwrap().holds_bow());
    }

    #[test]
    fn entity_nbt_roundtrips_position_ai_and_item_components() {
        let mut pig = Entity::new_mob(1, MobKind::Pig, Vec3::new(1.5, -48.0, 2.5));
        pig.transform.yaw = 90.0;
        pig.velocity = Vec3::new(0.1, 0.0, -0.2);
        if let Some(mob) = pig.mob.as_mut() {
            mob.path = vec![
                crate::core::BlockPos::new(1, -48, 3),
                crate::core::BlockPos::new(1, -48, 4),
            ];
            mob.path_index = 1;
            mob.repath_cooldown = 7;
            mob.attack_cooldown = 3;
            mob.target_uuid = Some(Uuid::new_v4());
        }
        if let Some(living) = pig.living.as_mut() {
            living.health = 6.0;
        }
        let target_uuid = pig.mob.as_ref().unwrap().target_uuid;

        let restored = Entity::from_nbt(1, &pig.to_nbt()).expect("pig must restore");
        assert_eq!(restored.uuid, pig.uuid);
        assert_eq!(restored.transform.position, pig.transform.position);
        assert_eq!(restored.transform.yaw, 90.0);
        assert_eq!(restored.velocity, pig.velocity);
        assert_eq!(restored.living.as_ref().unwrap().health, 6.0);
        let mob = restored.mob.as_ref().unwrap();
        assert_eq!(mob.mob_kind, MobKind::Pig);
        assert_eq!(mob.path, pig.mob.as_ref().unwrap().path);
        assert_eq!(mob.path_index, 1);
        assert_eq!(mob.repath_cooldown, 7);
        assert_eq!(mob.attack_cooldown, 3);
        assert_eq!(mob.target_uuid, target_uuid);
        // Runtime target id is resolved by the level after loading
        assert_eq!(mob.target_entity, None);

        let mut sword = ItemStack::from_name("minecraft:diamond_sword", 1).unwrap();
        sword.components.damage = Some(7);
        sword.components.custom_name = Some("Excalibur".to_owned());
        let item = Entity::new_item(2, sword, Vec3::new(3.5, -48.0, 4.5), 10);
        let restored = Entity::from_nbt(2, &item.to_nbt()).expect("item entity must restore");
        let data = restored.item.as_ref().unwrap();
        assert_eq!(data.stack.count, 1);
        assert_eq!(data.stack.components.damage, Some(7));
        assert_eq!(
            data.stack.components.custom_name.as_deref(),
            Some("Excalibur")
        );
        assert_eq!(data.pickup_delay_ticks, 10);
    }

    #[test]
    fn player_entity_bounding_box_and_dirty_flag() {
        let mut p = Entity::new_player(
            1,
            Uuid::new_v4(),
            "Steve".to_owned(),
            vec![],
            Vec3::new(0.5, 64.0, 0.5),
            4,
        );
        assert_eq!(p.entity_type_id, 159);
        assert!(!p.dirty_transform);

        let aabb = p.bounding_box();
        assert!((aabb.min_x - 0.2).abs() < 1e-9);
        assert!((aabb.max_x - 0.8).abs() < 1e-9);
        assert!((aabb.max_y - 65.8).abs() < 1e-9);

        p.set_transform(Vec3::new(1.5, 64.0, 0.5), Some(90.0), None, true);
        assert!(p.dirty_transform);
        assert_eq!(p.transform.yaw, 90.0);
    }
}
