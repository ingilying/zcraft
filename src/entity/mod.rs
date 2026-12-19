//! Unified entity model (`net.minecraft.world.entity.{Entity, LivingEntity, Player, ItemEntity}`).
//!
//! Entities are owned directly by `ServerLevel` and ticked lock-free in the 20 TPS main loop.

pub mod ai;
pub mod inventory;
pub mod item;
pub mod physics;

use uuid::Uuid;

use crate::core::{Aabb, ChunkPos, GameRegistries, Vec3};
use crate::protocol::packets::ProfileProperty;

pub use ai::{MobData, MobKind, find_path};
pub use inventory::{HOTBAR_START, Inventory, PLAYER_INVENTORY_SLOTS, click_type};
pub use item::{DEFAULT_MAX_STACK, ItemComponents, ItemStack};
pub use physics::{
    CollisionResult, FALL_DAMAGE_THRESHOLD, HORIZONTAL_DRAG, ITEM_GRAVITY, LIVING_GRAVITY,
    VERTICAL_DRAG, calculate_fall_damage, knockback_velocity, resolve_aabb_movement,
};

/// Unique runtime entity identifier within a world.
pub type EntityId = i32;

/// Player game mode (`net.minecraft.world.level.GameType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
        }
    }
}

/// High-level entity classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityKind {
    Player,
    Item,
    Mob,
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
}

/// Dropped-item state attached to `ItemEntity` instances.
#[derive(Debug, Clone)]
pub struct ItemEntityData {
    pub stack: ItemStack,
    pub pickup_delay_ticks: u16,
    pub age_ticks: u32,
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
            }),
            item: None,
            mob: None,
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
            dirty_transform: false,
            active: true,
            active_until_tick: 0,
            activation_dirty: true,
        }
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

#[cfg(test)]
mod tests {
    use super::*;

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
