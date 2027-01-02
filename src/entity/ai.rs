//! Grid A* pathfinder and basic passive/hostile mob AI (`net.minecraft.world.level.pathfinder`
//! & `net.minecraft.world.entity.ai`).

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use crate::core::{BlockPos, Direction, MobCategory, Vec3};

struct EggSpec {
    item: &'static str,
    entity: &'static str,
    category: MobCategory,
    width: f64,
    height: f64,
    health: f32,
    damage: f32,
}

macro_rules! egg {
    ($item:literal, $entity:literal, $category:ident, $width:literal, $height:literal, $health:literal, $damage:literal) => {
        EggSpec {
            item: $item,
            entity: $entity,
            category: MobCategory::$category,
            width: $width,
            height: $height,
            health: $health,
            damage: $damage,
        }
    };
}
static SPAWN_EGGS: &[EggSpec] = include!("spawn_eggs.in");

/// Index into the generated table for species without specialized AI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EggSpecies(u8);
const _: () = assert!(SPAWN_EGGS.len() <= 256);

const fn const_str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut index = 0;
    while index < a.len() {
        if a[index] != b[index] {
            return false;
        }
        index += 1;
    }
    true
}

/// `MobKind::Generic` for a generated species, resolved at compile time so that
/// per-species tables can be `const`.
const fn generic_kind(entity: &str) -> MobKind {
    let mut index = 0;
    while index < SPAWN_EGGS.len() {
        if const_str_eq(SPAWN_EGGS[index].entity, entity) {
            return MobKind::Generic(EggSpecies(index as u8));
        }
        index += 1;
    }
    panic!("unknown generated species")
}

impl EggSpecies {
    fn spec(self) -> &'static EggSpec {
        &SPAWN_EGGS[usize::from(self.0)]
    }
}

/// Supported multi-dimension passive, neutral, tameable, and hostile mob species.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MobKind {
    Pig,
    Cow,
    Sheep,
    Chicken,
    Bat,
    GlowSquid,
    Villager,
    Wolf,
    Cat,
    IronGolem,
    Zombie,
    ZombieVillager,
    Skeleton,
    Creeper,
    Spider,
    Enderman,
    ZombifiedPiglin,
    Piglin,
    Blaze,
    Endermite,
    Ghast,
    WitherSkeleton,
    MagmaCube,
    Drowned,
    Guardian,
    Phantom,
    Witch,
    Giant,
    Illusioner,
    Generic(EggSpecies),
}

const WATER_BUCKET_MOBS: &[(&str, &str)] = &[
    ("minecraft:cod", "minecraft:cod_bucket"),
    ("minecraft:salmon", "minecraft:salmon_bucket"),
    ("minecraft:tropical_fish", "minecraft:tropical_fish_bucket"),
    ("minecraft:pufferfish", "minecraft:pufferfish_bucket"),
    ("minecraft:axolotl", "minecraft:axolotl_bucket"),
    ("minecraft:tadpole", "minecraft:tadpole_bucket"),
];

impl MobKind {
    pub(crate) fn from_water_bucket(item: &str) -> Option<Self> {
        let (entity, _) = WATER_BUCKET_MOBS
            .iter()
            .find(|(_, bucket)| *bucket == item)?;
        Self::from_saved_name(entity)
    }

    pub(crate) fn water_bucket_item(self) -> Option<&'static str> {
        let name = self.entity_type_name();
        WATER_BUCKET_MOBS
            .iter()
            .find(|(entity, _)| *entity == name)
            .map(|(_, item)| *item)
    }

    pub fn from_spawn_egg(item: &str) -> Option<Self> {
        if !item.ends_with("_spawn_egg") {
            return None;
        }
        let index = SPAWN_EGGS.iter().position(|spec| spec.item == item)?;
        Some(
            Self::from_name(SPAWN_EGGS[index].entity)
                .unwrap_or(Self::Generic(EggSpecies(index as u8))),
        )
    }

    pub fn by_name(name: &str) -> Option<Self> {
        let normalized = name.to_ascii_lowercase();
        let bare = normalized.trim_start_matches("minecraft:");
        Self::from_name(bare).or_else(|| {
            SPAWN_EGGS
                .iter()
                .position(|spec| spec.entity.trim_start_matches("minecraft:") == bare)
                .map(|i| Self::Generic(EggSpecies(i as u8)))
        })
    }

    pub(super) fn from_saved_name(name: &str) -> Option<Self> {
        Self::by_name(name)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().trim_start_matches("minecraft:") {
            "pig" => Some(Self::Pig),
            "cow" => Some(Self::Cow),
            "sheep" => Some(Self::Sheep),
            "chicken" => Some(Self::Chicken),
            "bat" => Some(Self::Bat),
            "glow_squid" => Some(Self::GlowSquid),
            "villager" => Some(Self::Villager),
            "wolf" => Some(Self::Wolf),
            "cat" => Some(Self::Cat),
            "iron_golem" => Some(Self::IronGolem),
            "zombie" => Some(Self::Zombie),
            "zombie_villager" => Some(Self::ZombieVillager),
            "skeleton" => Some(Self::Skeleton),
            "creeper" => Some(Self::Creeper),
            "spider" => Some(Self::Spider),
            "enderman" => Some(Self::Enderman),
            "zombified_piglin" => Some(Self::ZombifiedPiglin),
            "piglin" => Some(Self::Piglin),
            "blaze" => Some(Self::Blaze),
            "endermite" => Some(Self::Endermite),
            "ghast" => Some(Self::Ghast),
            "wither_skeleton" => Some(Self::WitherSkeleton),
            "magma_cube" => Some(Self::MagmaCube),
            "drowned" => Some(Self::Drowned),
            "guardian" => Some(Self::Guardian),
            "phantom" => Some(Self::Phantom),
            "witch" => Some(Self::Witch),
            "giant" => Some(Self::Giant),
            "illusioner" => Some(Self::Illusioner),
            _ => None,
        }
    }

    /// Vanilla `Attributes.KNOCKBACK_RESISTANCE` base value for this species.
    pub fn knockback_resistance(self) -> f32 {
        match self.entity_type_name() {
            "minecraft:iron_golem" | "minecraft:warden" => 1.0,
            "minecraft:ravager" => 0.75,
            "minecraft:hoglin" | "minecraft:zoglin" => 0.6,
            "minecraft:nautilus" | "minecraft:zombie_nautilus" => 0.3,
            _ => 0.0,
        }
    }

    pub fn entity_type_name(self) -> &'static str {
        match self {
            Self::Generic(species) => species.spec().entity,
            Self::Pig => "minecraft:pig",
            Self::Cow => "minecraft:cow",
            Self::Sheep => "minecraft:sheep",
            Self::Chicken => "minecraft:chicken",
            Self::Bat => "minecraft:bat",
            Self::GlowSquid => "minecraft:glow_squid",
            Self::Villager => "minecraft:villager",
            Self::Wolf => "minecraft:wolf",
            Self::Cat => "minecraft:cat",
            Self::IronGolem => "minecraft:iron_golem",
            Self::Zombie => "minecraft:zombie",
            Self::ZombieVillager => "minecraft:zombie_villager",
            Self::Skeleton => "minecraft:skeleton",
            Self::Creeper => "minecraft:creeper",
            Self::Spider => "minecraft:spider",
            Self::Enderman => "minecraft:enderman",
            Self::ZombifiedPiglin => "minecraft:zombified_piglin",
            Self::Piglin => "minecraft:piglin",
            Self::Blaze => "minecraft:blaze",
            Self::Endermite => "minecraft:endermite",
            Self::Ghast => "minecraft:ghast",
            Self::WitherSkeleton => "minecraft:wither_skeleton",
            Self::MagmaCube => "minecraft:magma_cube",
            Self::Drowned => "minecraft:drowned",
            Self::Guardian => "minecraft:guardian",
            Self::Phantom => "minecraft:phantom",
            Self::Witch => "minecraft:witch",
            Self::Giant => "minecraft:giant",
            Self::Illusioner => "minecraft:illusioner",
        }
    }

    pub fn category(self) -> MobCategory {
        match self {
            Self::Generic(species) => species.spec().category,
            Self::Pig
            | Self::Cow
            | Self::Sheep
            | Self::Chicken
            | Self::Villager
            | Self::Wolf
            | Self::Cat
            | Self::IronGolem => MobCategory::Creature,
            Self::Bat => MobCategory::Ambient,
            Self::GlowSquid => MobCategory::UndergroundWaterCreature,
            Self::Zombie
            | Self::ZombieVillager
            | Self::Skeleton
            | Self::Creeper
            | Self::Spider
            | Self::Enderman
            | Self::ZombifiedPiglin
            | Self::Piglin
            | Self::Blaze
            | Self::Endermite
            | Self::Ghast
            | Self::WitherSkeleton
            | Self::MagmaCube
            | Self::Drowned
            | Self::Guardian
            | Self::Phantom
            | Self::Witch
            | Self::Giant
            | Self::Illusioner => MobCategory::Monster,
        }
    }

    /// Maximum air supply for aquatic species. Dolphins breathe at the surface.
    pub(crate) fn aquatic_air(self) -> Option<i32> {
        match self.entity_type_name() {
            "minecraft:dolphin" => Some(4800),
            "minecraft:axolotl" => Some(6000),
            "minecraft:cod"
            | "minecraft:salmon"
            | "minecraft:tropical_fish"
            | "minecraft:pufferfish"
            | "minecraft:tadpole"
            | "minecraft:squid"
            | "minecraft:glow_squid"
            | "minecraft:nautilus" => Some(300),
            _ => None,
        }
    }

    pub fn max_health(self) -> f32 {
        match self {
            Self::Generic(species) => species.spec().health,
            Self::Pig | Self::Cow | Self::GlowSquid | Self::Cat | Self::Ghast => 10.0,
            Self::MagmaCube => 1.0,
            Self::Sheep | Self::Endermite | Self::Wolf => 8.0,
            Self::Chicken => 4.0,
            Self::Bat => 6.0,
            Self::Spider | Self::Piglin => 16.0,
            Self::Witch => 26.0,
            Self::Guardian => 30.0,
            Self::Illusioner => 32.0,
            Self::Enderman => 40.0,
            Self::IronGolem | Self::Giant => 100.0,
            Self::Villager
            | Self::Zombie
            | Self::ZombieVillager
            | Self::Skeleton
            | Self::Creeper
            | Self::ZombifiedPiglin
            | Self::Blaze
            | Self::WitherSkeleton
            | Self::Drowned
            | Self::Phantom => 20.0,
        }
    }

    pub fn max_school_size(self) -> Option<usize> {
        match self.entity_type_name() {
            "minecraft:salmon" => Some(5),
            "minecraft:cod" | "minecraft:tropical_fish" => Some(8),
            _ => None,
        }
    }

    pub(crate) fn is_abstract_fish(self) -> bool {
        self == TADPOLE || self.is_pufferfish() || self.max_school_size().is_some()
    }

    pub(crate) fn is_pufferfish(self) -> bool {
        self.entity_type_name() == "minecraft:pufferfish"
    }

    pub(crate) fn is_equine(self) -> bool {
        matches!(self, HORSE | DONKEY | MULE | SKELETON_HORSE | ZOMBIE_HORSE) || self.is_llama()
    }
    pub(crate) fn is_llama(self) -> bool {
        matches!(self, LLAMA | TRADER_LLAMA)
    }
    pub(crate) fn is_feline(self) -> bool {
        matches!(self, Self::Cat | OCELOT)
    }

    pub(crate) fn is_rabbit(self) -> bool {
        matches!(self, Self::Generic(_)) && self.entity_type_name() == "minecraft:rabbit"
    }

    pub const fn is_nautilus(self) -> bool {
        matches!(self, NAUTILUS | ZOMBIE_NAUTILUS)
    }

    pub const fn is_camel(self) -> bool {
        matches!(self, CAMEL | CAMEL_HUSK)
    }

    pub const fn is_abstract_piglin(self) -> bool {
        matches!(self, Self::Piglin | PIGLIN_BRUTE)
    }

    pub(crate) fn max_passengers(self) -> usize {
        if self.is_camel() {
            2
        } else if self == HAPPY_GHAST {
            4
        } else {
            1
        }
    }

    pub fn is_hostile(self) -> bool {
        self.category() == MobCategory::Monster
    }

    /// SulfurCube extends AbstractCubeMob but overrides health, damage and goals.
    pub fn is_sulfur_cube(self) -> bool {
        self.entity_type_name() == "minecraft:sulfur_cube"
    }

    /// Slimes, magma cubes and sulfur cubes share AbstractCubeMob mechanics.
    pub fn is_cube_mob(self) -> bool {
        matches!(
            self.entity_type_name(),
            "minecraft:slime" | "minecraft:magma_cube" | "minecraft:sulfur_cube"
        )
    }

    /// Paper `AbstractCubeMob.setSize` / `SulfurCube.setCubeMobHealth`.
    pub fn cube_max_health(self, size: u8) -> f32 {
        if self.is_sulfur_cube() {
            4.0 * f32::from(size)
        } else {
            let size = f32::from(size);
            size * size
        }
    }

    /// Paper `AbstractCubeMob.setSize`: movement speed `0.2 + 0.1 * actualSize`.
    pub fn cube_movement_speed(size: u8) -> f64 {
        0.2 + 0.1 * f64::from(size)
    }

    /// Paper `Slime`/`MagmaCube.setSize` attack damage before `getAttackDamage`.
    pub fn cube_attack_damage(self, size: u8) -> f32 {
        f32::from(size)
    }

    /// Paper `MagmaCube.getAttackDamage`: base attack damage plus 2.
    pub fn cube_effective_attack_damage(self, size: u8) -> f32 {
        self.cube_attack_damage(size)
            + if self.entity_type_name() == "minecraft:magma_cube" {
                2.0
            } else {
                0.0
            }
    }

    /// Paper `MagmaCube.setSize`: armor attribute `actualSize * 3`.
    pub fn cube_armor(self, size: u8) -> f32 {
        if self.entity_type_name() == "minecraft:magma_cube" {
            f32::from(size) * 3.0
        } else {
            0.0
        }
    }

    /// Base FOLLOW_RANGE from DefaultAttributes and the species' attribute builder.
    pub fn follow_range(self) -> f64 {
        Self::base_follow_range(self.entity_type_name())
    }

    /// Paper `NeutralMob` implementors: persistent anger NBT, `forgive_dead_players`,
    /// and `universal_anger` / `ResetUniversalAngerTargetGoal`.
    pub(crate) fn uses_persistent_anger(self) -> bool {
        matches!(
            self,
            Self::Enderman | Self::ZombifiedPiglin | Self::Wolf | Self::IronGolem
        ) || matches!(
            self.entity_type_name(),
            "minecraft:bee" | "minecraft:polar_bear"
        )
    }

    /// Paper `ResetUniversalAngerTargetGoal(mob, alertOthersOfSameType)` flag.
    pub(crate) fn universal_anger_alerts_same_type(self) -> bool {
        matches!(self, Self::ZombifiedPiglin | Self::Wolf)
            || self.entity_type_name() == "minecraft:bee"
    }

    /// Whether this species registers a Paper `FloatGoal` subclass (sets `Mob.goalFloat`
    /// when `spawnerNerfedMobsShouldJump` is enabled).
    pub(crate) fn has_float_goal(self) -> bool {
        matches!(
            self.entity_type_name(),
            "minecraft:bee"
                | "minecraft:camel"
                | "minecraft:camel_husk"
                | "minecraft:cat"
                | "minecraft:cave_spider"
                | "minecraft:chicken"
                | "minecraft:cow"
                | "minecraft:creeper"
                | "minecraft:donkey"
                | "minecraft:enderman"
                | "minecraft:endermite"
                | "minecraft:evoker"
                | "minecraft:fox"
                | "minecraft:happy_ghast"
                | "minecraft:horse"
                | "minecraft:illusioner"
                | "minecraft:llama"
                | "minecraft:mooshroom"
                | "minecraft:mule"
                | "minecraft:ocelot"
                | "minecraft:panda"
                | "minecraft:parrot"
                | "minecraft:pig"
                | "minecraft:pillager"
                | "minecraft:polar_bear"
                | "minecraft:rabbit"
                | "minecraft:ravager"
                | "minecraft:sheep"
                | "minecraft:silverfish"
                | "minecraft:spider"
                | "minecraft:trader_llama"
                | "minecraft:vex"
                | "minecraft:vindicator"
                | "minecraft:wandering_trader"
                | "minecraft:witch"
                | "minecraft:wolf"
                | "minecraft:zombie_horse"
        )
    }

    fn base_follow_range(name: &str) -> f64 {
        match name {
            "minecraft:evoker" | "minecraft:vindicator" | "minecraft:piglin_brute" => 12.0,
            "minecraft:illusioner" => 18.0,
            "minecraft:polar_bear" => 20.0,
            "minecraft:breeze" | "minecraft:warden" => 24.0,
            "minecraft:creaking" | "minecraft:fox" | "minecraft:pillager" | "minecraft:ravager" => {
                32.0
            }
            "minecraft:zombie"
            | "minecraft:drowned"
            | "minecraft:husk"
            | "minecraft:zombie_villager"
            | "minecraft:zombified_piglin" => 35.0,
            "minecraft:wither" => 40.0,
            "minecraft:blaze" => 48.0,
            "minecraft:enderman" => 64.0,
            "minecraft:ghast" => 100.0,
            _ => 16.0,
        }
    }

    pub fn burns_in_daylight(self) -> bool {
        matches!(
            self,
            Self::Zombie
                | Self::ZombieVillager
                | Self::Skeleton
                | Self::WitherSkeleton
                | Self::Drowned
                | Self::Phantom
                | BOGGED
                | STRAY
        )
    }

    /// Matches Paper 26.3 `EntityType.fireImmune()` (`mob_registry.txt` column 9).
    pub fn is_fire_immune(self) -> bool {
        matches!(
            self.entity_type_name(),
            "minecraft:blaze"
                | "minecraft:ender_dragon"
                | "minecraft:ghast"
                | "minecraft:magma_cube"
                | "minecraft:shulker"
                | "minecraft:strider"
                | "minecraft:vex"
                | "minecraft:warden"
                | "minecraft:wither"
                | "minecraft:wither_skeleton"
                | "minecraft:zoglin"
                | "minecraft:zombified_piglin"
        )
    }

    pub(crate) const fn is_abstract_skeleton(self) -> bool {
        matches!(
            self,
            Self::Skeleton | Self::WitherSkeleton | BOGGED | STRAY | PARCHED
        )
    }

    pub(crate) fn is_spider(self) -> bool {
        matches!(self, Self::Spider | CAVE_SPIDER)
    }

    pub(crate) const fn is_zombie_family(self) -> bool {
        matches!(
            self,
            Self::Zombie | Self::ZombieVillager | Self::Drowned | HUSK | Self::ZombifiedPiglin
        )
    }

    pub fn move_speed(self) -> f64 {
        match self {
            Self::Wolf | Self::Cat | OCELOT => 0.3,
            Self::Generic(species) if species.spec().entity == "minecraft:rabbit" => 0.3,
            Self::Generic(species) if species.spec().entity == "minecraft:polar_bear" => 0.25,
            Self::Generic(species) if species.spec().entity == "minecraft:panda" => 0.15,
            CAVE_SPIDER => 0.16,
            BOGGED | STRAY | PARCHED | HUSK => 0.14,
            SILVERFISH => 0.13,
            PARROT => 0.2,
            HORSE => 0.225,
            DONKEY | MULE | LLAMA | TRADER_LLAMA => 0.175,
            COPPER_GOLEM | GOAT | SKELETON_HORSE | ZOMBIE_HORSE => 0.2,
            CAMEL | CAMEL_HUSK => 0.09,
            HAPPY_GHAST => 0.05,
            PIGLIN_BRUTE => 0.35,
            HOGLIN | ZOGLIN => 0.3,
            BEE | FOX => 0.3,
            STRIDER => 0.175,
            TADPOLE => 1.,
            TURTLE => 0.25,
            DOLPHIN => 1.2,
            Self::Guardian => 0.5,
            ELDER => 0.3,
            k if k.is_abstract_fish() => 0.7,
            NAUTILUS | AXOLOTL => 1.0,
            ZOMBIE_NAUTILUS => 1.1,
            Self::Generic(_) => 0.10,
            Self::Enderman | Self::Spider => 0.16,
            Self::Piglin => 0.35,
            Self::Blaze | Self::ZombifiedPiglin => 0.23,
            Self::Witch => 0.25,
            Self::Zombie
            | Self::ZombieVillager
            | Self::Skeleton
            | Self::Creeper
            | Self::WitherSkeleton
            | Self::Drowned
            | Self::Phantom
            | Self::Giant
            | Self::Illusioner => 0.14,
            Self::Endermite | Self::MagmaCube | Self::IronGolem => 0.13,
            Self::Pig
            | Self::Cow
            | Self::Sheep
            | Self::Chicken
            | Self::Villager
            | Self::Bat
            | Self::GlowSquid
            | Self::Ghast => 0.10,
        }
    }

    /// Paper `Raider` hierarchy (includes Witch and the four illager types).
    pub fn is_raider(self) -> bool {
        matches!(self, Self::Witch | Self::Illusioner)
            || matches!(
                self.entity_type_name(),
                "minecraft:evoker"
                    | "minecraft:vindicator"
                    | "minecraft:pillager"
                    | "minecraft:ravager"
            )
    }

    pub fn attack_damage(self) -> f32 {
        match self {
            Self::Cat => 3.,
            Self::Generic(species) => species.spec().damage,
            Self::Giant => 50.0,
            Self::IronGolem => 15.0,
            Self::WitherSkeleton => 4.0,
            Self::Skeleton | Self::Illusioner => 2.0,
            Self::Enderman => 7.0,
            Self::Guardian => 6.0,
            Self::Piglin | Self::ZombifiedPiglin => 5.0,
            Self::Blaze => 6.0,
            Self::Wolf => 4.0,
            Self::Zombie
            | Self::ZombieVillager
            | Self::Drowned
            | Self::Phantom
            | Self::MagmaCube => 3.0,
            Self::Spider | Self::Endermite => 2.0,
            _ => 0.0,
        }
    }

    pub fn dimensions(self) -> (f64, f64) {
        match self {
            Self::Generic(species) => (species.spec().width * 0.5, species.spec().height),
            Self::Pig => (0.45, 0.9),
            Self::Cow => (0.45, 1.4),
            Self::Sheep => (0.45, 1.3),
            Self::Chicken => (0.2, 0.7),
            Self::Bat => (0.25, 0.9),
            Self::GlowSquid => (0.4, 0.8),
            Self::Wolf => (0.3, 0.85),
            Self::Cat => (0.3, 0.7),
            Self::IronGolem => (0.7, 2.7),
            Self::Giant => (1.8, 12.0),
            Self::Ghast => (2.0, 4.0),
            Self::WitherSkeleton => (0.35, 2.4),
            Self::MagmaCube => (0.26, 0.52),
            Self::Guardian => (0.425, 0.85),
            Self::Phantom => (0.45, 0.5),
            Self::Villager | Self::Witch | Self::Illusioner => (0.3, 1.95),
            Self::Skeleton => (0.3, 1.99),
            Self::Zombie
            | Self::ZombieVillager
            | Self::ZombifiedPiglin
            | Self::Piglin
            | Self::Drowned => (0.3, 1.95),
            Self::Creeper => (0.3, 1.7),
            Self::Spider => (0.7, 0.9),
            Self::Enderman => (0.3, 2.9),
            Self::Blaze => (0.3, 1.8),
            Self::Endermite => (0.2, 0.3),
        }
    }

    /// Paper `EntityType` eye height for this species (feet-relative).
    pub fn eye_height(self) -> f64 {
        match self.entity_type_name() {
            "minecraft:allay" => 0.36,
            "minecraft:armadillo" => 0.26,
            "minecraft:axolotl" => 0.2751,
            "minecraft:bat" => 0.45,
            "minecraft:bee" => 0.3,
            "minecraft:blaze" => 1.53,
            "minecraft:bogged" => 1.74,
            "minecraft:breeze" => 1.3452,
            "minecraft:camel" | "minecraft:camel_husk" => 2.275,
            "minecraft:cat" => 0.35,
            "minecraft:cave_spider" => 0.45,
            "minecraft:chicken" => 0.644,
            "minecraft:cod" => 0.195,
            "minecraft:copper_golem" => 0.8125,
            "minecraft:cow" | "minecraft:mooshroom" => 1.3,
            "minecraft:creaking" => 2.3,
            "minecraft:creeper" => 1.445,
            "minecraft:dolphin" => 0.3,
            "minecraft:donkey" => 1.425,
            "minecraft:drowned" => 1.74,
            "minecraft:elder_guardian" => 0.99875,
            "minecraft:ender_dragon" => 6.8,
            "minecraft:enderman" => 2.55,
            "minecraft:endermite" => 0.13,
            "minecraft:evoker"
            | "minecraft:illusioner"
            | "minecraft:pillager"
            | "minecraft:vindicator" => 1.6575,
            "minecraft:fox" => 0.4,
            "minecraft:frog" => 0.425,
            "minecraft:ghast" | "minecraft:happy_ghast" => 2.6,
            "minecraft:giant" => 10.44,
            "minecraft:glow_squid" => 0.4,
            "minecraft:goat" => 1.105,
            "minecraft:guardian" => 0.425,
            "minecraft:hoglin" | "minecraft:zoglin" => 1.19,
            "minecraft:horse"
            | "minecraft:mule"
            | "minecraft:skeleton_horse"
            | "minecraft:zombie_horse" => 1.52,
            "minecraft:husk"
            | "minecraft:parched"
            | "minecraft:stray"
            | "minecraft:zombie"
            | "minecraft:zombie_villager" => 1.74,
            "minecraft:iron_golem" => 2.295,
            "minecraft:llama" | "minecraft:trader_llama" => 1.7765,
            "minecraft:magma_cube" | "minecraft:slime" => 0.325,
            "minecraft:nautilus" | "minecraft:zombie_nautilus" => 0.2751,
            "minecraft:ocelot" => 0.595,
            "minecraft:panda" => 1.0625,
            "minecraft:parrot" => 0.54,
            "minecraft:phantom" => 0.175,
            "minecraft:pig" => 0.765,
            "minecraft:piglin" | "minecraft:piglin_brute" | "minecraft:zombified_piglin" => 1.79,
            "minecraft:polar_bear" => 1.19,
            "minecraft:pufferfish" => 0.455,
            "minecraft:rabbit" => 0.59,
            "minecraft:ravager" => 1.87,
            "minecraft:salmon" => 0.26,
            "minecraft:sheep" => 1.235,
            "minecraft:shulker" => 0.5,
            "minecraft:silverfish" => 0.13,
            "minecraft:skeleton" => 1.74,
            "minecraft:sniffer" => 1.05,
            "minecraft:snow_golem" => 1.7,
            "minecraft:spider" => 0.65,
            "minecraft:squid" => 0.4,
            "minecraft:strider" => 1.445,
            "minecraft:sulfur_cube" => 0.175,
            "minecraft:tadpole" => 0.19500001,
            "minecraft:tropical_fish" => 0.26,
            "minecraft:turtle" => 0.34,
            "minecraft:vex" => 0.51875,
            "minecraft:villager" | "minecraft:wandering_trader" | "minecraft:witch" => 1.62,
            "minecraft:warden" => 2.465,
            "minecraft:wither" => 2.975,
            "minecraft:wither_skeleton" => 2.1,
            "minecraft:wolf" => 0.68,
            _ => self.dimensions().1 * 0.85,
        }
    }

    /// Returns `(half_width, height)` for this species, matching Paper 26.3's
    /// species-specific `BABY_DIMENSIONS` overrides and `AgeableMob#getAgeScale` (0.5).
    pub fn collider_dimensions(self, is_baby: bool) -> (f64, f64) {
        if !is_baby {
            return self.dimensions();
        }
        match self {
            Self::GlowSquid => (0.25, 0.5),
            TURTLE => (0.18, 0.12),
            DOLPHIN => (0.45 * 0.65, 0.6 * 0.65),
            Self::Chicken => (0.15, 0.4),
            Self::Villager
            | Self::Zombie
            | Self::ZombieVillager
            | Self::Drowned
            | Self::ZombifiedPiglin
            | Self::Piglin => (0.245, 0.98),
            Self::Generic(species) => match species.spec().entity {
                "minecraft:husk" => (0.245, 0.98),
                "minecraft:hoglin" | "minecraft:zoglin" => (0.375, 0.85),
                "minecraft:rabbit" => (0.12, 0.4),
                "minecraft:polar_bear" => (0.35, 0.7),
                "minecraft:strider" => (0.225, 0.85),
                "minecraft:squid" => (0.25, 0.5),
                "minecraft:fox" | "minecraft:armadillo" => {
                    let (hw, h) = self.dimensions();
                    (hw * 0.6, h * 0.6)
                }
                "minecraft:camel" => (0.475, 1.4),
                "minecraft:happy_ghast" => {
                    let (hw, h) = self.dimensions();
                    (hw * 0.2375, h * 0.2375)
                }
                _ => {
                    let (hw, h) = self.dimensions();
                    (hw * 0.5, h * 0.5)
                }
            },
            _ => {
                let (half_width, height) = self.dimensions();
                (half_width * 0.5, height * 0.5)
            }
        }
    }

    /// Returns `(half_width, height)` used by `NaturalSpawner` (`EntityType#getSpawnAABB`),
    /// applying Paper 26.3's `spawnDimensionsScale` for cube mobs.
    pub fn spawn_dimensions(self) -> (f64, f64) {
        let (half_width, height) = self.dimensions();
        let scale = match self {
            Self::MagmaCube => 4.0,
            Self::Generic(species) => match species.spec().entity {
                "minecraft:magma_cube" | "minecraft:slime" => 4.0,
                "minecraft:sulfur_cube" => 2.0,
                _ => 1.0,
            },
            _ => 1.0,
        };
        (half_width * scale, height * scale)
    }

    /// Whether this species is in Paper 26.3's `#minecraft:fall_damage_immune` entity-type tag.
    pub fn is_fall_damage_immune(self) -> bool {
        match self {
            Self::IronGolem
            | Self::Bat
            | Self::Blaze
            | Self::Cat
            | Self::Chicken
            | Self::Ghast
            | Self::Phantom
            | Self::MagmaCube => true,
            Self::Generic(species) => matches!(
                species.spec().entity,
                "minecraft:allay"
                    | "minecraft:bat"
                    | "minecraft:bee"
                    | "minecraft:blaze"
                    | "minecraft:breeze"
                    | "minecraft:cat"
                    | "minecraft:chicken"
                    | "minecraft:copper_golem"
                    | "minecraft:ender_dragon"
                    | "minecraft:ghast"
                    | "minecraft:happy_ghast"
                    | "minecraft:iron_golem"
                    | "minecraft:magma_cube"
                    | "minecraft:ocelot"
                    | "minecraft:parrot"
                    | "minecraft:phantom"
                    | "minecraft:shulker"
                    | "minecraft:snow_golem"
                    | "minecraft:wither"
            ),
            _ => false,
        }
    }

    /// Whether baby state is persisted via `IsBaby: 1b` (`Zombie`/`Piglin` families) rather
    /// than `AgeableMob`'s `Age: Int < 0`.
    pub fn uses_zombie_baby_nbt(self) -> bool {
        match self {
            Self::Zombie
            | Self::ZombieVillager
            | Self::Drowned
            | Self::ZombifiedPiglin
            | Self::Piglin => true,
            Self::Generic(species) => matches!(
                species.spec().entity,
                "minecraft:zombie"
                    | "minecraft:zombie_villager"
                    | "minecraft:drowned"
                    | "minecraft:zombified_piglin"
                    | "minecraft:piglin"
                    | "minecraft:husk"
                    | "minecraft:zoglin"
            ),
            _ => false,
        }
    }

    /// Returns the food item IDs that tempt & breed this passive mob.
    pub fn tempt_item_names(self) -> &'static [&'static str] {
        match self {
            HORSE | DONKEY | MULE => &[
                "minecraft:golden_carrot",
                "minecraft:golden_apple",
                "minecraft:enchanted_golden_apple",
            ],
            LLAMA | TRADER_LLAMA => &["minecraft:hay_block"],
            ZOMBIE_HORSE => &["minecraft:red_mushroom"],
            CAMEL => &["minecraft:cactus"],
            CAMEL_HUSK => &["minecraft:rabbit_foot"],
            HAPPY_GHAST => &["minecraft:snowball"],
            HOGLIN => &["minecraft:crimson_fungus"],
            SNIFFER => &["minecraft:torchflower_seeds"],
            ARMADILLO => &["minecraft:spider_eye"],
            FROG => &["minecraft:slime_ball"],
            TURTLE => &["minecraft:seagrass"],
            FOX => &["minecraft:sweet_berries", "minecraft:glow_berries"],
            STRIDER => &["minecraft:warped_fungus"],
            GOAT | Self::Cow | MOOSHROOM | Self::Sheep => &["minecraft:wheat"],
            Self::Pig => &["minecraft:carrot", "minecraft:potato", "minecraft:beetroot"],
            Self::Chicken => &[
                "minecraft:wheat_seeds",
                "minecraft:melon_seeds",
                "minecraft:pumpkin_seeds",
                "minecraft:beetroot_seeds",
                "minecraft:torchflower_seeds",
                "minecraft:pitcher_pod",
            ],
            Self::Wolf => &[
                "minecraft:beef",
                "minecraft:chicken",
                "minecraft:cooked_beef",
                "minecraft:cooked_chicken",
                "minecraft:cooked_mutton",
                "minecraft:cooked_porkchop",
                "minecraft:cooked_rabbit",
                "minecraft:mutton",
                "minecraft:porkchop",
                "minecraft:rabbit",
                "minecraft:rotten_flesh",
                "minecraft:cod",
                "minecraft:cooked_cod",
                "minecraft:salmon",
                "minecraft:cooked_salmon",
                "minecraft:tropical_fish",
                "minecraft:pufferfish",
                "minecraft:rabbit_stew",
            ],
            Self::Cat | OCELOT => &["minecraft:cod", "minecraft:salmon"],
            Self::Generic(_) if self.is_rabbit() => &[
                "minecraft:carrot",
                "minecraft:dandelion",
                "minecraft:golden_carrot",
            ],
            PANDADATA => &["minecraft:bamboo"],
            _ => &[],
        }
    }
}

/// Candidate species for independent AvoidEntityGoal registrations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvoidSpecies {
    Llama,
    Player,
    Armadillo,
    Wolf,
    PolarBear,
    Ocelot,
    Cat,
    Monster,
}

/// Modular AI goal types evaluated by `GoalSelector`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MobGoal {
    Beg,
    LandOnShoulder,
    FollowMob,
    SitWhenOrdered,
    CatRelaxOnOwner,
    CatLieOnBlock,
    CatSitOnBlock,
    BreakDoor,
    SpearUse,
    AttackTurtleEgg,
    MoveThroughVillage,

    RestrictSun,
    FleeSun,

    LookAtPlayer,
    RandomLookAround,
    EatBlock,

    #[default]
    RandomStroll,
    Float,
    CubeMobAttack,
    CubeMobFloat,
    CubeMobRandomDirection,
    CubeMobKeepOnJumping,
    SulfurCubeTempt,
    SulfurCubeSearchForItems,
    ClimbPowderSnow,
    RunWild,
    RandomStand,
    SkeletonTrap,
    Caravan,
    LlamaSpit,
    TraderPanic,
    Faceplant,
    StalkPrey,
    FoxPounce,
    FoxVillage,
    FoxBerries,
    FoxItems,
    Perch,
    EnterHive,
    ValidateHive,
    ValidateFlower,
    Pollinate,
    LocateHive,
    GoToHive,
    GoToFlower,
    GrowCrop,
    SquidRandom,
    SquidFlee,
    BreathAir,
    FindWater,
    DolphinTreasure,
    SwimWithPlayer,
    DolphinJump,
    DolphinItem,
    DolphinPlay,
    FollowBoat,
    FollowNautilus,
    AvoidGuardian,
    FollowFlockLeader,
    FishSwim,
    PufferfishPuff,
    BeeWander,
    FoxSleep,
    GoToLava,
    TurtleLayEgg,
    TurtleWater,
    TurtleHome,
    TurtleTravel,
    BlazeAttack,
    GhastLook,
    GhastFloat,
    GhastShoot,
    GuardianBeam,
    GuardianHome,
    LookAtGuardian,
    LookAtStrider,
    RaidGarden,
    PandaSit,
    PandaLieOnBack,
    PandaSneeze,
    PandaRoll,
    SilverfishWakeUpFriends,
    SilverfishMergeWithStone,
    DrownedGoToWater,
    DrownedTridentAttack,
    DrownedGoToBeach,
    DrownedSwimUp,
    EndermanFreezeWhenLookedAt,
    EndermanLeaveBlock,
    EndermanTakeBlock,
    PhantomAttackStrategy,
    PhantomSweepAttack,
    PhantomCircleAroundAnchor,
    LeapAtTarget,
    FollowParent,
    Panic,
    Breed,
    TemptStick,
    TemptFood,
    FollowOwner,
    AvoidEntity(AvoidSpecies),
    MeleeChase,
    RangedBow,
    CreeperSwell,
    EndermanAnger,
    NetherMob,
}

impl MobGoal {
    pub(crate) fn tempt_slot(self) -> Option<usize> {
        match self {
            Self::TemptStick => Some(0),
            Self::TemptFood | Self::SulfurCubeTempt => Some(1),
            _ => None,
        }
    }

    /// Paper `Goal.requiresUpdateEveryTick`: floating, combat and swell goals tick on odd AI passes too.
    pub const fn requires_update_every_tick(self) -> bool {
        matches!(
            self,
            Self::TurtleLayEgg
                | Self::TurtleWater
                | Self::GuardianBeam
                | Self::SquidFlee
                | Self::RandomStand
                | Self::CatLieOnBlock
                | Self::CatSitOnBlock
                | Self::BreakDoor
                | Self::AttackTurtleEgg
                | Self::RandomLookAround
                | Self::Float
                | Self::CubeMobAttack
                | Self::CubeMobFloat
                | Self::ClimbPowderSnow
                | Self::GoToLava
                | Self::RaidGarden
                | Self::MeleeChase
                | Self::GhastLook
                | Self::BlazeAttack
                | Self::GhastShoot
                | Self::RangedBow
                | Self::DrownedTridentAttack
                | Self::CreeperSwell
        )
    }
}

/// One registered goal instance. `slot` uniquely identifies this registration so
/// multiple instances of the same goal class with different parameters can coexist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoalDefinition<G = MobGoal> {
    pub slot: u8,
    pub goal: G,
    pub priority: u8,
    pub flags: u8,
    pub interruptible: bool,
}

impl<G> GoalDefinition<G> {
    pub const fn new(slot: u8, goal: G, priority: u8, flags: u8, interruptible: bool) -> Self {
        Self {
            slot,
            goal,
            priority,
            flags,
            interruptible,
        }
    }
}

pub const GOAL_MOVE: u8 = 1;
pub const GOAL_LOOK: u8 = 2;
pub const GOAL_JUMP: u8 = 4;
pub const GOAL_TARGET: u8 = 8;

/// Default control flags claimed by a goal (`Goal.Flag` set in Paper).
pub fn default_mob_goal_flags(goal: MobGoal) -> u8 {
    match goal {
        MobGoal::BreakDoor => 0,
        MobGoal::SpearUse => GOAL_MOVE | GOAL_LOOK,
        MobGoal::AttackTurtleEgg => GOAL_MOVE | GOAL_JUMP,
        MobGoal::MoveThroughVillage => GOAL_MOVE,
        MobGoal::RestrictSun => 0,
        MobGoal::FleeSun => GOAL_MOVE,
        MobGoal::TurtleTravel | MobGoal::TurtleHome => 0,
        MobGoal::TurtleWater | MobGoal::TurtleLayEgg => GOAL_MOVE | GOAL_JUMP,
        MobGoal::GhastLook => GOAL_LOOK,
        MobGoal::GhastFloat => GOAL_MOVE,
        MobGoal::GhastShoot => 0,
        MobGoal::BlazeAttack | MobGoal::GuardianBeam | MobGoal::GuardianHome => {
            GOAL_MOVE | GOAL_LOOK
        }
        MobGoal::LookAtGuardian | MobGoal::LookAtStrider | MobGoal::Beg | MobGoal::LookAtPlayer => {
            GOAL_LOOK
        }
        MobGoal::RandomLookAround => GOAL_MOVE | GOAL_LOOK,
        MobGoal::EatBlock => GOAL_MOVE | GOAL_LOOK | GOAL_JUMP,
        MobGoal::RunWild => GOAL_MOVE,
        MobGoal::RandomStand => 0,
        MobGoal::SkeletonTrap => 0,
        MobGoal::Caravan => GOAL_MOVE,
        MobGoal::LlamaSpit => GOAL_MOVE | GOAL_LOOK,
        MobGoal::TraderPanic => GOAL_MOVE,
        MobGoal::Faceplant => GOAL_MOVE | GOAL_LOOK | GOAL_JUMP,
        MobGoal::StalkPrey => GOAL_MOVE | GOAL_LOOK,
        MobGoal::FoxPounce => GOAL_MOVE | GOAL_JUMP,
        MobGoal::FoxVillage => GOAL_MOVE,
        MobGoal::FoxBerries => GOAL_MOVE | GOAL_JUMP,
        MobGoal::FoxItems => GOAL_MOVE,
        MobGoal::Perch => GOAL_MOVE | GOAL_LOOK,
        MobGoal::EnterHive => 0,
        MobGoal::ValidateHive => 0,
        MobGoal::ValidateFlower => 0,
        MobGoal::Pollinate => GOAL_MOVE,
        MobGoal::LocateHive => 0,
        MobGoal::GoToHive => GOAL_MOVE,
        MobGoal::GoToFlower => GOAL_MOVE,
        MobGoal::GrowCrop => 0,
        MobGoal::SquidRandom => 0,
        MobGoal::SquidFlee => 0,
        MobGoal::BreathAir => GOAL_MOVE | GOAL_LOOK,
        MobGoal::FindWater => 0,
        MobGoal::DolphinTreasure => GOAL_MOVE | GOAL_LOOK,
        MobGoal::SwimWithPlayer => GOAL_MOVE | GOAL_LOOK,
        MobGoal::DolphinJump => GOAL_MOVE | GOAL_JUMP,
        MobGoal::DolphinItem => GOAL_MOVE,
        MobGoal::DolphinPlay => 0,
        MobGoal::FollowBoat => 0,
        MobGoal::FollowNautilus => 0,
        MobGoal::AvoidGuardian => GOAL_MOVE,
        MobGoal::FollowFlockLeader => 0,
        MobGoal::FishSwim => GOAL_MOVE,
        MobGoal::PufferfishPuff => 0,
        MobGoal::BeeWander => GOAL_MOVE,
        MobGoal::FoxSleep => GOAL_MOVE | GOAL_LOOK | GOAL_JUMP,
        MobGoal::GoToLava | MobGoal::RaidGarden => GOAL_MOVE | GOAL_JUMP,
        MobGoal::PandaSit => GOAL_MOVE,
        MobGoal::PandaLieOnBack | MobGoal::PandaSneeze => 0,
        MobGoal::PandaRoll => GOAL_MOVE | GOAL_LOOK | GOAL_JUMP,
        MobGoal::Float | MobGoal::ClimbPowderSnow => GOAL_JUMP,
        MobGoal::CubeMobAttack | MobGoal::CubeMobRandomDirection => GOAL_LOOK,
        MobGoal::CubeMobFloat | MobGoal::CubeMobKeepOnJumping => GOAL_MOVE | GOAL_JUMP,
        MobGoal::SulfurCubeTempt | MobGoal::SulfurCubeSearchForItems => GOAL_LOOK,
        MobGoal::SitWhenOrdered | MobGoal::CatLieOnBlock | MobGoal::CatSitOnBlock => {
            GOAL_MOVE | GOAL_JUMP
        }
        MobGoal::LandOnShoulder | MobGoal::CatRelaxOnOwner => 0,
        MobGoal::FollowMob => GOAL_MOVE | GOAL_LOOK,
        MobGoal::SilverfishWakeUpFriends => 0,
        MobGoal::SilverfishMergeWithStone => GOAL_MOVE,
        MobGoal::DrownedGoToWater => GOAL_MOVE,
        MobGoal::DrownedTridentAttack => GOAL_MOVE | GOAL_LOOK,
        MobGoal::DrownedGoToBeach => GOAL_MOVE | GOAL_JUMP,
        MobGoal::DrownedSwimUp => 0,
        MobGoal::EndermanFreezeWhenLookedAt => GOAL_MOVE | GOAL_JUMP,
        MobGoal::EndermanLeaveBlock | MobGoal::EndermanTakeBlock => 0,
        MobGoal::PhantomAttackStrategy => 0,
        MobGoal::PhantomSweepAttack | MobGoal::PhantomCircleAroundAnchor => GOAL_MOVE,
        MobGoal::LeapAtTarget => GOAL_MOVE | GOAL_JUMP,
        MobGoal::FollowParent => 0,
        MobGoal::Panic
        | MobGoal::RandomStroll
        | MobGoal::CreeperSwell
        | MobGoal::AvoidEntity(_) => GOAL_MOVE,
        MobGoal::Breed
        | MobGoal::TemptStick
        | MobGoal::TemptFood
        | MobGoal::FollowOwner
        | MobGoal::MeleeChase
        | MobGoal::RangedBow
        | MobGoal::NetherMob => GOAL_MOVE | GOAL_LOOK,
        MobGoal::EndermanAnger => GOAL_LOOK,
    }
}

/// Control flags claimed by `goal` on `kind`, per the Paper registration.
pub fn mob_goal_flags(kind: MobKind, goal: MobGoal) -> u8 {
    match (kind.entity_type_name(), goal) {
        // Guardian.registerGoals: `randomStrollGoal.setFlags(MOVE, LOOK)`.
        ("minecraft:guardian" | "minecraft:elder_guardian", MobGoal::RandomStroll) => {
            GOAL_MOVE | GOAL_LOOK
        }
        // Enderman.registerGoals: `EndermanLookForPlayerGoal` is a target goal.
        ("minecraft:enderman", MobGoal::EndermanAnger) => GOAL_TARGET,
        ("minecraft:blaze", MobGoal::GuardianHome) => GOAL_MOVE,
        // Slime/MagmaCube.addBehaviourGoals: `CubeMobAttackGoal` claims LOOK.
        ("minecraft:slime" | "minecraft:magma_cube", MobGoal::MeleeChase) => GOAL_LOOK,
        // AbstractCubeMob.registerGoals: `CubeMobRandomDirectionGoal` claims LOOK.
        (
            "minecraft:slime" | "minecraft:magma_cube" | "minecraft:sulfur_cube",
            MobGoal::RandomStroll,
        ) => GOAL_LOOK,
        // Vex.registerGoals: `VexChargeAttackGoal` claims MOVE only.
        ("minecraft:vex", MobGoal::MeleeChase) => GOAL_MOVE,
        _ => default_mob_goal_flags(goal),
    }
}

/// Default registration priority of `goal`, matching the priorities the production
/// goal definitions used before the per-species lookup existed.
pub fn default_mob_goal_priority(goal: MobGoal) -> u8 {
    match goal {
        MobGoal::LandOnShoulder | MobGoal::FollowMob => 3,
        MobGoal::SitWhenOrdered => 2,
        MobGoal::CatRelaxOnOwner => 3,
        MobGoal::CatLieOnBlock => 5,
        MobGoal::CatSitOnBlock => 7,
        MobGoal::BreakDoor => 1,
        MobGoal::SpearUse => 2,
        MobGoal::AttackTurtleEgg => 4,
        MobGoal::MoveThroughVillage => 6,
        MobGoal::RestrictSun => 2,
        MobGoal::FleeSun => 3,
        MobGoal::Beg => 9,
        MobGoal::LookAtPlayer => 6,
        MobGoal::RandomLookAround => 7,
        MobGoal::EatBlock => 5,
        MobGoal::Float => 0,
        MobGoal::CubeMobFloat => 1,
        MobGoal::CubeMobAttack => 2,
        MobGoal::SulfurCubeTempt => 2,
        MobGoal::SulfurCubeSearchForItems => 3,
        MobGoal::CubeMobRandomDirection => 4,
        MobGoal::CubeMobKeepOnJumping => 5,
        MobGoal::ClimbPowderSnow => 1,
        MobGoal::RunWild => 1,
        MobGoal::RandomStand => 9,
        MobGoal::SkeletonTrap => 1,
        MobGoal::Caravan => 2,
        MobGoal::LlamaSpit => 3,
        MobGoal::TraderPanic => 1,
        MobGoal::Faceplant => 1,
        MobGoal::StalkPrey => 5,
        MobGoal::FoxPounce => 6,
        MobGoal::FoxVillage => 9,
        MobGoal::FoxBerries => 10,
        MobGoal::FoxItems => 11,
        MobGoal::Perch => 13,
        MobGoal::EnterHive => 1,
        MobGoal::ValidateHive => 3,
        MobGoal::ValidateFlower => 3,
        MobGoal::Pollinate => 4,
        MobGoal::LocateHive => 5,
        MobGoal::GoToHive => 5,
        MobGoal::GoToFlower => 6,
        MobGoal::GrowCrop => 7,
        MobGoal::SquidRandom => 0,
        MobGoal::SquidFlee => 1,
        MobGoal::BreathAir => 0,
        MobGoal::FindWater => 0,
        MobGoal::DolphinTreasure => 1,
        MobGoal::SwimWithPlayer => 2,
        MobGoal::DolphinJump => 5,
        MobGoal::DolphinItem => 7,
        MobGoal::DolphinPlay => 8,
        MobGoal::FollowBoat => 8,
        MobGoal::FollowNautilus => 8,
        MobGoal::AvoidGuardian => 9,
        MobGoal::FollowFlockLeader => 5,
        MobGoal::FishSwim => 4,
        MobGoal::PufferfishPuff => 1,
        MobGoal::BeeWander => 8,
        MobGoal::FoxSleep => 7,
        MobGoal::GoToLava => 4,
        MobGoal::TurtleTravel => 7,
        MobGoal::TurtleHome => 4,
        MobGoal::TurtleWater => 3,
        MobGoal::TurtleLayEgg => 1,
        MobGoal::GuardianBeam => 4,
        MobGoal::GhastLook | MobGoal::GhastShoot => 7,
        MobGoal::BlazeAttack => 4,
        MobGoal::GhastFloat | MobGoal::GuardianHome => 5,
        MobGoal::LookAtGuardian => 8,
        MobGoal::LookAtStrider => 9,
        MobGoal::RaidGarden => 5,
        MobGoal::PandaSit => 7,
        MobGoal::PandaLieOnBack | MobGoal::PandaSneeze => 8,
        MobGoal::PandaRoll => 12,
        MobGoal::SilverfishWakeUpFriends => 3,
        MobGoal::SilverfishMergeWithStone => 5,
        MobGoal::DrownedGoToWater => 1,
        MobGoal::DrownedTridentAttack => 2,
        MobGoal::DrownedGoToBeach => 5,
        MobGoal::DrownedSwimUp => 6,
        MobGoal::EndermanFreezeWhenLookedAt => 1,
        MobGoal::EndermanLeaveBlock => 10,
        MobGoal::EndermanTakeBlock => 11,
        MobGoal::PhantomAttackStrategy => 1,
        MobGoal::PhantomSweepAttack => 2,
        MobGoal::PhantomCircleAroundAnchor => 3,
        MobGoal::LeapAtTarget => 3,
        MobGoal::FollowParent => 4,
        MobGoal::Panic | MobGoal::EndermanAnger => 1,
        MobGoal::TemptFood | MobGoal::TemptStick => 3,
        MobGoal::Breed
        | MobGoal::MeleeChase
        | MobGoal::RangedBow
        | MobGoal::CreeperSwell
        | MobGoal::NetherMob => 2,
        MobGoal::AvoidEntity(AvoidSpecies::Armadillo) => 2,
        MobGoal::AvoidEntity(_) => 3,
        MobGoal::FollowOwner => 6,
        MobGoal::RandomStroll => 8,
    }
}

/// Registration priority of `goal` on `kind`, per the Paper `addGoal` priority of the
/// manifest rows that the Rust goal stands in for. Species without a Paper priority keep
/// `default_mob_goal_priority`.
pub fn mob_goal_priority(kind: MobKind, goal: MobGoal) -> u8 {
    if kind == MobKind::ZombifiedPiglin && goal == MobGoal::SpearUse {
        return 1;
    }
    if kind.is_abstract_fish() {
        match goal {
            MobGoal::Panic => return 0,
            MobGoal::AvoidEntity(AvoidSpecies::Player) => return 2,
            _ => {}
        }
    }
    if kind.is_equine() {
        match goal {
            MobGoal::Float => return 0,
            MobGoal::Panic => return if kind.is_llama() { 3 } else { 1 },
            MobGoal::Breed => return if kind.is_llama() { 4 } else { 2 },
            MobGoal::TemptFood => return if kind.is_llama() { 5 } else { 3 },
            MobGoal::FollowParent => return if kind.is_llama() { 6 } else { 4 },
            MobGoal::LookAtPlayer => return if kind.is_llama() { 8 } else { 7 },
            MobGoal::RandomLookAround => return if kind.is_llama() { 9 } else { 8 },
            _ => {}
        }
    }
    match (kind.entity_type_name(), goal) {
        ("minecraft:pig" | "minecraft:sheep" | "minecraft:endermite", MobGoal::LookAtPlayer) => 7,
        (
            "minecraft:pig" | "minecraft:sheep" | "minecraft:endermite",
            MobGoal::RandomLookAround,
        ) => 8,
        (
            "minecraft:creeper"
            | "minecraft:skeleton"
            | "minecraft:bogged"
            | "minecraft:stray"
            | "minecraft:parched"
            | "minecraft:wither_skeleton"
            | "minecraft:spider"
            | "minecraft:cave_spider",
            MobGoal::RandomLookAround,
        ) => 6,
        (
            "minecraft:zombie"
            | "minecraft:husk"
            | "minecraft:zombie_villager"
            | "minecraft:drowned"
            | "minecraft:enderman"
            | "minecraft:blaze"
            | "minecraft:zombified_piglin",
            MobGoal::LookAtPlayer | MobGoal::RandomLookAround,
        ) => 8,
        (
            "minecraft:creeper"
            | "minecraft:endermite"
            | "minecraft:silverfish"
            | "minecraft:spider"
            | "minecraft:cave_spider",
            MobGoal::Float,
        ) => 1,
        ("minecraft:fox", MobGoal::Float | MobGoal::ClimbPowderSnow) => 0,
        ("minecraft:bee", MobGoal::MeleeChase) => 0,
        ("minecraft:bee", MobGoal::Float) => 9,
        ("minecraft:turtle", MobGoal::Panic) => 0,
        ("minecraft:turtle", MobGoal::Breed) => 1,
        ("minecraft:turtle", MobGoal::TemptFood) => 2,
        ("minecraft:turtle", MobGoal::LookAtPlayer) => 8,
        ("minecraft:turtle", MobGoal::RandomStroll) => 9,
        ("minecraft:bee", MobGoal::Breed) => 2,
        ("minecraft:bee", MobGoal::FollowParent) => 5,
        ("minecraft:fox", MobGoal::FleeSun) => 6,
        ("minecraft:fox", MobGoal::MeleeChase) => 7,
        ("minecraft:fox", MobGoal::LeapAtTarget) => 10,
        ("minecraft:fox", MobGoal::Panic) => 2,
        ("minecraft:fox", MobGoal::Breed) => 3,
        ("minecraft:fox", MobGoal::AvoidEntity(_)) => 4,
        ("minecraft:fox", MobGoal::FollowParent) => 8,
        ("minecraft:fox", MobGoal::LookAtPlayer) => 12,
        ("minecraft:strider", MobGoal::LookAtPlayer | MobGoal::RandomLookAround) => 8,
        ("minecraft:strider" | "minecraft:pig", MobGoal::FollowParent) => 5,
        // Witch.registerGoals:68 FloatGoal at 1, :71/:72 LookAt/RandomLookAround at 3.
        ("minecraft:cat", MobGoal::TemptFood | MobGoal::AvoidEntity(AvoidSpecies::Player)) => 4,
        ("minecraft:parrot", MobGoal::Panic | MobGoal::Float) => 0,
        ("minecraft:parrot", MobGoal::LookAtPlayer) => 1,
        ("minecraft:parrot", MobGoal::RandomStroll | MobGoal::FollowOwner) => 2,
        ("minecraft:wolf", MobGoal::Float) => 1,
        ("minecraft:wolf", MobGoal::LeapAtTarget) => 4,
        ("minecraft:wolf", MobGoal::Breed) => 7,
        ("minecraft:wolf", MobGoal::LookAtPlayer | MobGoal::RandomLookAround) => 10,
        ("minecraft:cat", MobGoal::LeapAtTarget) => 8,
        ("minecraft:cat", MobGoal::MeleeChase) => 9,
        ("minecraft:cat", MobGoal::Breed) => 10,
        ("minecraft:cat", MobGoal::LookAtPlayer) => 12,
        ("minecraft:rabbit", MobGoal::Float | MobGoal::ClimbPowderSnow | MobGoal::Panic) => 1,
        ("minecraft:rabbit", MobGoal::Breed) => 2,
        ("minecraft:rabbit", MobGoal::TemptFood) => 3,
        (
            "minecraft:rabbit",
            MobGoal::AvoidEntity(AvoidSpecies::Player | AvoidSpecies::Wolf | AvoidSpecies::Monster),
        ) => 4,
        ("minecraft:rabbit", MobGoal::RaidGarden) => 5,
        ("minecraft:rabbit", MobGoal::LookAtPlayer) => 11,
        ("minecraft:rabbit", MobGoal::MeleeChase) => 4,
        ("minecraft:polar_bear", MobGoal::Float) => 0,
        ("minecraft:polar_bear", MobGoal::MeleeChase | MobGoal::Panic) => 1,
        ("minecraft:polar_bear", MobGoal::FollowParent) => 4,
        ("minecraft:panda", MobGoal::Float) => 0,
        ("minecraft:panda", MobGoal::Panic | MobGoal::Breed) => 2,
        ("minecraft:panda", MobGoal::MeleeChase) => 3,
        ("minecraft:panda", MobGoal::TemptFood) => 4,
        ("minecraft:panda", MobGoal::AvoidEntity(AvoidSpecies::Player | AvoidSpecies::Monster)) => {
            6
        }
        ("minecraft:panda", MobGoal::LookAtPlayer) => 9,
        ("minecraft:panda", MobGoal::RandomLookAround) => 10,
        ("minecraft:panda", MobGoal::FollowParent) => 13,
        ("minecraft:cat" | "minecraft:witch" | "minecraft:ocelot", MobGoal::Float) => 1,
        ("minecraft:ocelot", MobGoal::AvoidEntity(AvoidSpecies::Player)) => 4,
        ("minecraft:ocelot", MobGoal::LeapAtTarget) => 7,
        ("minecraft:ocelot", MobGoal::MeleeChase) => 8,
        ("minecraft:ocelot", MobGoal::Breed) => 9,
        ("minecraft:ocelot", MobGoal::LookAtPlayer) => 11,
        ("minecraft:witch", MobGoal::LookAtPlayer | MobGoal::RandomLookAround) => 3,
        ("minecraft:guardian" | "minecraft:elder_guardian", MobGoal::RandomLookAround) => 9,
        ("minecraft:guardian" | "minecraft:elder_guardian", MobGoal::LookAtPlayer) => 8,
        ("minecraft:dolphin", MobGoal::RandomLookAround) => 4,
        ("minecraft:dolphin", MobGoal::LookAtPlayer) => 5,
        ("minecraft:dolphin", MobGoal::MeleeChase) => 6,
        // SnowGolem.registerGoals:57 / Witch.registerGoals:70 at 2.
        ("minecraft:snow_golem" | "minecraft:witch", MobGoal::RandomStroll) => 2,
        // Endermite.registerGoals:44 at 3.
        ("minecraft:endermite", MobGoal::RandomStroll) => 3,
        // IronGolem.registerGoals:72, AbstractCubeMob.registerGoals:63 at 4.
        (
            "minecraft:iron_golem"
            | "minecraft:magma_cube"
            | "minecraft:slime"
            | "minecraft:sulfur_cube",
            MobGoal::RandomStroll,
        ) => 4,
        // AbstractSkeleton.registerGoals:81, Spider.registerGoals:62, Chicken.registerGoals:91,
        // AbstractCow.registerGoals:46, Creeper.registerGoals:71, Ghast.registerGoals:58,
        // HappyGhast.registerGoals:117, PolarBear.registerGoals:92, Ravager.registerGoals:79,
        // WitherBoss.registerGoals:104 at 5.
        (
            "minecraft:bogged"
            | "minecraft:cave_spider"
            | "minecraft:chicken"
            | "minecraft:cow"
            | "minecraft:creeper"
            | "minecraft:ghast"
            | "minecraft:mooshroom"
            | "minecraft:parched"
            | "minecraft:polar_bear"
            | "minecraft:ravager"
            | "minecraft:skeleton"
            | "minecraft:spider"
            | "minecraft:stray"
            | "minecraft:wither"
            | "minecraft:wither_skeleton",
            MobGoal::RandomStroll,
        ) => 5,
        // AbstractHorse.registerGoals:139, Pig.registerGoals:87, Rabbit.registerGoals:131,
        // Sheep.registerGoals:83 at 6.
        (
            "minecraft:donkey"
            | "minecraft:horse"
            | "minecraft:mule"
            | "minecraft:pig"
            | "minecraft:rabbit"
            | "minecraft:sheep"
            | "minecraft:skeleton_horse"
            | "minecraft:zombie_horse",
            MobGoal::RandomStroll,
        ) => 6,
        // Blaze.registerGoals:48, Zombie.addBehaviourGoals:139, Guardian.registerGoals:78,
        // Enderman.registerGoals:101, Llama.registerGoals:127, Strider.registerGoals:157,
        // ZombifiedPiglin.addBehaviourGoals:75 at 7.
        (
            "minecraft:blaze"
            | "minecraft:drowned"
            | "minecraft:elder_guardian"
            | "minecraft:enderman"
            | "minecraft:guardian"
            | "minecraft:husk"
            | "minecraft:llama"
            | "minecraft:strider"
            | "minecraft:trader_llama"
            | "minecraft:zombie"
            | "minecraft:zombie_villager"
            | "minecraft:zombified_piglin",
            MobGoal::RandomStroll,
        ) => 7,
        // Ocelot.registerGoals:111 at 10.
        ("minecraft:ocelot", MobGoal::RandomStroll) => 10,
        // Cat.registerGoals:119 / Fox.registerGoals:202 at 11.
        ("minecraft:cat" | "minecraft:fox", MobGoal::RandomStroll) => 11,
        // Panda.registerGoals:281 at 14.
        ("minecraft:panda", MobGoal::RandomStroll) => 14,
        // IronGolem.registerGoals:69 at 1.
        ("minecraft:iron_golem", MobGoal::MeleeChase) => 1,
        // Zombie.addBehaviourGoals:137 at 3.
        (
            "minecraft:husk" | "minecraft:zombie" | "minecraft:zombie_villager",
            MobGoal::MeleeChase,
        ) => 3,
        // AbstractSkeleton.reassessWeaponGoal:162, Spider.registerGoals:61,
        // Creeper.registerGoals:70, Guardian.registerGoals:76, Ravager.registerGoals:78,
        // Silverfish.registerGoals:46, Vex.registerGoals:89 at 4.
        (
            "minecraft:bogged"
            | "minecraft:cave_spider"
            | "minecraft:creeper"
            | "minecraft:elder_guardian"
            | "minecraft:guardian"
            | "minecraft:parched"
            | "minecraft:ravager"
            | "minecraft:silverfish"
            | "minecraft:skeleton"
            | "minecraft:spider"
            | "minecraft:stray"
            | "minecraft:vex"
            | "minecraft:wither_skeleton",
            MobGoal::MeleeChase,
        ) => 4,
        // Vindicator.registerGoals:68 / Wolf.registerGoals:135 at 5.
        ("minecraft:vindicator" | "minecraft:wolf", MobGoal::MeleeChase) => 5,
        // AbstractSkeleton.reassessWeaponGoal:160 at 4.
        (
            "minecraft:skeleton"
            | "minecraft:bogged"
            | "minecraft:stray"
            | "minecraft:parched"
            | "minecraft:wither_skeleton",
            MobGoal::RangedBow,
        ) => 4,
        // Illusioner.registerGoals:70 at 6.
        ("minecraft:illusioner", MobGoal::RangedBow) => 6,

        ("minecraft:happy_ghast", MobGoal::Float) => 3,
        ("minecraft:happy_ghast", MobGoal::TemptFood) => 4,
        // Pig.registerGoals:83 BreedGoal at 3 (TemptGoal rows sit at 4).
        ("minecraft:pig", MobGoal::Breed) => 3,
        ("minecraft:pig", MobGoal::TemptFood | MobGoal::TemptStick) => 4,
        // Enderman.registerGoals:106 at 1.
        ("minecraft:enderman", MobGoal::EndermanAnger) => 1,
        _ => default_mob_goal_priority(goal),
    }
}

/// Default registration priority of a target goal, matching the shared production tables.
pub(crate) const fn default_target_goal_priority(goal: TargetGoal) -> u8 {
    match goal {
        TargetGoal::HurtBy
        | TargetGoal::OwnerHurtBy
        | TargetGoal::EndermanLookForPlayer
        | TargetGoal::PhantomAttackPlayer => 1,
        TargetGoal::OwnerHurt => 2,
        TargetGoal::WitchHealRaiders => 2,
        TargetGoal::Nearest(TargetClass::Player) | TargetGoal::PolarBearAttackPlayers => 2,
        TargetGoal::Nearest(_) | TargetGoal::ResetUniversalAnger => 3,
    }
}

/// Generated species that need their own target table.
pub(crate) const PARROT: MobKind = generic_kind("minecraft:parrot");
pub(crate) const OCELOT: MobKind = generic_kind("minecraft:ocelot");
pub(crate) const MOOSHROOM: MobKind = generic_kind("minecraft:mooshroom");
pub(crate) const COPPER_GOLEM: MobKind = generic_kind("minecraft:copper_golem");
pub(crate) const CAMEL: MobKind = generic_kind("minecraft:camel");
pub(crate) const CAMEL_HUSK: MobKind = generic_kind("minecraft:camel_husk");
pub(crate) const HAPPY_GHAST: MobKind = generic_kind("minecraft:happy_ghast");
pub(crate) const PIGLIN_BRUTE: MobKind = generic_kind("minecraft:piglin_brute");
pub(crate) const HOGLIN: MobKind = generic_kind("minecraft:hoglin");
pub(crate) const ZOGLIN: MobKind = generic_kind("minecraft:zoglin");
pub(crate) const ALLAY: MobKind = generic_kind("minecraft:allay");
pub(crate) const SNIFFER: MobKind = generic_kind("minecraft:sniffer");
pub(crate) const GOAT: MobKind = generic_kind("minecraft:goat");
pub(crate) const ARMADILLO: MobKind = generic_kind("minecraft:armadillo");
pub(crate) const CAVE_SPIDER: MobKind = generic_kind("minecraft:cave_spider");
pub(crate) const BOGGED: MobKind = generic_kind("minecraft:bogged");
pub(crate) const STRAY: MobKind = generic_kind("minecraft:stray");
pub(crate) const PARCHED: MobKind = generic_kind("minecraft:parched");
pub(crate) const HUSK: MobKind = generic_kind("minecraft:husk");
pub(crate) const SILVERFISH: MobKind = generic_kind("minecraft:silverfish");
const SLIME: MobKind = generic_kind("minecraft:slime");
const VEX: MobKind = generic_kind("minecraft:vex");
const RAVAGER: MobKind = generic_kind("minecraft:ravager");
const EVOKER: MobKind = generic_kind("minecraft:evoker");
pub(crate) const HORSE: MobKind = generic_kind("minecraft:horse");
pub(crate) const DONKEY: MobKind = generic_kind("minecraft:donkey");
pub(crate) const MULE: MobKind = generic_kind("minecraft:mule");
pub(crate) const ZOMBIE_HORSE: MobKind = generic_kind("minecraft:zombie_horse");
pub(crate) const SKELETON_HORSE: MobKind = generic_kind("minecraft:skeleton_horse");
pub(crate) const LLAMA: MobKind = generic_kind("minecraft:llama");
pub(crate) const TRADER_LLAMA: MobKind = generic_kind("minecraft:trader_llama");
pub(crate) const FROG: MobKind = generic_kind("minecraft:frog");
pub(crate) const AXOLOTL: MobKind = generic_kind("minecraft:axolotl");
pub(crate) const NAUTILUS: MobKind = generic_kind("minecraft:nautilus");
pub(crate) const ZOMBIE_NAUTILUS: MobKind = generic_kind("minecraft:zombie_nautilus");
pub(crate) const TADPOLE: MobKind = generic_kind("minecraft:tadpole");
pub(crate) const TURTLE: MobKind = generic_kind("minecraft:turtle");
pub(crate) const ELDER: MobKind = generic_kind("minecraft:elder_guardian");
impl MobKind {
    pub(crate) fn is_guardian(self) -> bool {
        matches!(self, Self::Guardian | ELDER)
    }
}
pub(crate) const DOLPHIN: MobKind = generic_kind("minecraft:dolphin");
pub(crate) const SQUID: MobKind = generic_kind("minecraft:squid");
pub(crate) const BEE: MobKind = generic_kind("minecraft:bee");
pub(crate) const POLAR_BEAR: MobKind = generic_kind("minecraft:polar_bear");
pub(crate) const FOX: MobKind = generic_kind("minecraft:fox");
pub(crate) const STRIDER: MobKind = generic_kind("minecraft:strider");
pub(crate) const RABBIT: MobKind = generic_kind("minecraft:rabbit");
pub(crate) const PANDADATA: MobKind = generic_kind("minecraft:panda");

/// Registration priority of target `goal` on `kind`, per the Paper `addGoal` priority.
pub(crate) const fn target_goal_priority(kind: MobKind, goal: TargetGoal) -> u8 {
    match (kind, goal) {
        (_, TargetGoal::Nearest(TargetClass::GuardianPrey)) => 1,
        (FOX, TargetGoal::OwnerHurtBy) => 3,
        (FOX, TargetGoal::Nearest(_)) => 4,
        (LLAMA | TRADER_LLAMA, TargetGoal::Nearest(_)) => 2,
        (MobKind::Cat | OCELOT, TargetGoal::Nearest(_)) => 1,
        (
            MobKind::Zombie | MobKind::ZombieVillager | HUSK | MobKind::Drowned,
            TargetGoal::Nearest(TargetClass::BabyTurtle),
        ) => 5,
        // Creeper.registerGoals:75 at 2.
        (MobKind::Creeper | MobKind::Enderman | MobKind::IronGolem, TargetGoal::HurtBy) => 2,
        // Creeper.registerGoals:74, Ghast.registerGoals:61, MagmaCube.addTargetingGoals:44,
        // Slime.addTargetingGoals:43 at 1.
        (
            MobKind::Creeper | MobKind::Ghast | MobKind::MagmaCube | SLIME,
            TargetGoal::Nearest(TargetClass::Player),
        ) => 1,
        (MobKind::Enderman, TargetGoal::EndermanLookForPlayer) => 1,
        (MobKind::Phantom, TargetGoal::PhantomAttackPlayer) => 1,
        (MobKind::Witch, TargetGoal::WitchHealRaiders) => 2,
        // Witch.registerGoals:75, Vex.registerGoals:95, Ravager.registerGoals:83,
        // IronGolem.registerGoals:78, PolarBear.registerGoals:97 at 3.
        (
            MobKind::Witch | MobKind::IronGolem | VEX | RAVAGER | POLAR_BEAR,
            TargetGoal::Nearest(TargetClass::Player),
        ) => 3,
        (MobKind::Wolf, TargetGoal::Nearest(TargetClass::WolfPrey)) => 5,
        (MobKind::Wolf, TargetGoal::Nearest(TargetClass::BabyTurtle)) => 6,
        (MobKind::Wolf, TargetGoal::Nearest(TargetClass::AbstractSkeleton)) => 7,
        (MobKind::Wolf, TargetGoal::HurtBy) => 3,
        // Wolf.registerGoals:145 at 4.
        (MobKind::Wolf, TargetGoal::Nearest(TargetClass::Player)) => 4,
        (POLAR_BEAR, TargetGoal::PolarBearAttackPlayers) => 2,
        (POLAR_BEAR, TargetGoal::Nearest(TargetClass::Fox)) => 4,
        (RABBIT, TargetGoal::Nearest(TargetClass::Player | TargetClass::Wolf)) => 2,
        // ResetUniversalAngerTargetGoal priorities per species.
        (MobKind::ZombifiedPiglin | BEE, TargetGoal::ResetUniversalAnger) => 3,
        (MobKind::Enderman | MobKind::IronGolem, TargetGoal::ResetUniversalAnger) => 4,
        (POLAR_BEAR, TargetGoal::ResetUniversalAnger) => 5,
        (MobKind::Wolf, TargetGoal::ResetUniversalAnger) => 8,
        _ => default_target_goal_priority(goal),
    }
}

/// Paper `Goal.reducedTickDelay`: halve, rounding up.
pub(crate) const fn reduced_tick_delay(ticks: u32) -> u32 {
    ticks.div_ceil(2)
}

/// Raw Paper `randomInterval` of a target registration, per
/// `NearestAttackableTargetGoal`'s constructor argument.
pub(crate) const fn target_goal_interval(kind: MobKind, goal: TargetGoal) -> u32 {
    match (kind, goal) {
        (FOX, TargetGoal::Nearest(TargetClass::FoxFish)) => 20,
        (LLAMA | TRADER_LLAMA, TargetGoal::Nearest(TargetClass::Wolf)) => 16, // IronGolem.registerGoals:79 passes 5.
        (MobKind::IronGolem, TargetGoal::Nearest(TargetClass::Hostile)) => 5,
        (MobKind::Witch, TargetGoal::WitchHealRaiders) => 500,
        (POLAR_BEAR, TargetGoal::PolarBearAttackPlayers) => 20,
        _ => 10,
    }
}

/// Raw Paper `unseenMemoryTicks` of a target registration, per
/// `TargetGoal` (60), `HurtByTargetGoal` (300) and chained `setUnseenMemoryTicks`.
pub(crate) const fn target_goal_unseen_ticks(kind: MobKind, goal: TargetGoal) -> u32 {
    match (kind, goal) {
        // Illusioner.registerGoals:75-77 and Evoker.registerGoals:67-68 chain
        // `.setUnseenMemoryTicks(300)` on every Nearest registration.
        (MobKind::Illusioner | EVOKER, TargetGoal::Nearest(_)) => 300,
        // HurtByTargetGoal.start() sets unseenMemoryTicks to 300.
        (_, TargetGoal::HurtBy) => 300,
        _ => 60,
    }
}

/// Control flags claimed by target `goal` on `kind`, per the Paper registration.
pub(crate) const fn target_goal_flags(kind: MobKind, goal: TargetGoal) -> u8 {
    match (kind, goal) {
        // Phantom.registerGoals (`PhantomAttackPlayerTargetGoal`) and
        // `ResetUniversalAngerTargetGoal` claim no flags.
        (MobKind::Phantom, _) | (_, TargetGoal::ResetUniversalAnger) => 0,
        _ => GOAL_TARGET,
    }
}

/// Identity of a nearest-target registration. Equal priorities still compete
/// in registration order, and the incumbent keeps TARGET while it is valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetClass {
    GuardianPrey,
    FoxFish,
    FoxLand,
    Illager,
    ZombieFamily,
    WolfPrey,
    AbstractSkeleton,
    Rabbit,
    Chicken,
    BabyTurtle,
    Axolotl,
    Endermite,
    Player,
    Villager,
    IronGolem,
    Piglin,
    Hostile,
    Fox,
    Wolf,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TargetGoal {
    #[default]
    HurtBy,
    OwnerHurtBy,
    OwnerHurt,
    EndermanLookForPlayer,
    PhantomAttackPlayer,
    WitchHealRaiders,
    PolarBearAttackPlayers,
    Nearest(TargetClass),
    ResetUniversalAnger,
}

impl TargetGoal {
    /// NearestAttackableTargetGoal checks sight on acquisition even when
    /// mustSee is false. This flag only controls continuation.
    pub(crate) fn tracks_sight(self) -> bool {
        !matches!(
            self,
            Self::OwnerHurtBy
                | Self::OwnerHurt
                | Self::EndermanLookForPlayer
                | Self::PhantomAttackPlayer
                | Self::WitchHealRaiders
                | Self::Nearest(TargetClass::Villager | TargetClass::Hostile)
        )
    }

    const fn register(self, kind: MobKind) -> GoalDefinition<Self> {
        GoalDefinition {
            slot: 0,
            goal: self,
            priority: target_goal_priority(kind, self),
            flags: target_goal_flags(kind, self),
            interruptible: true,
        }
    }

    const fn with_slots<const N: usize>(
        mut defs: [GoalDefinition<Self>; N],
    ) -> [GoalDefinition<Self>; N] {
        let mut i = 0;
        while i < N {
            defs[i].slot = i as u8;
            i += 1;
        }
        defs
    }

    pub(crate) fn registrations(kind: MobKind) -> &'static [GoalDefinition<Self>] {
        use TargetClass::*;
        use TargetGoal::*;
        // Shared tables are registered for a species whose per-species flags and priorities
        // match `target_goal_flags` / `target_goal_priority`; species with different
        // priorities get their own table. `goal_manifest_tracks_rust_registrations`
        // re-checks every table entry against its own species.
        const PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(MobKind::Zombie);
        const CREEPER_PLAYER: GoalDefinition<TargetGoal> =
            Nearest(Player).register(MobKind::Creeper);
        const HURT: GoalDefinition<TargetGoal> = HurtBy.register(MobKind::Zombie);
        const CREEPER_HURT: GoalDefinition<TargetGoal> = HurtBy.register(MobKind::Creeper);
        const GOLEM: GoalDefinition<TargetGoal> = Nearest(IronGolem).register(MobKind::Zombie);
        const VILLAGER: GoalDefinition<TargetGoal> = Nearest(Villager).register(MobKind::Zombie);
        const AXOLOTL: GoalDefinition<TargetGoal> = Nearest(Axolotl).register(MobKind::Drowned);
        const PIGLIN: GoalDefinition<TargetGoal> =
            Nearest(Piglin).register(MobKind::WitherSkeleton);
        const GOLEM_PLAYER: GoalDefinition<TargetGoal> =
            Nearest(Player).register(MobKind::IronGolem);
        const HOSTILE: GoalDefinition<TargetGoal> = Nearest(Hostile).register(MobKind::IronGolem);
        const PHANTOM_PLAYER: GoalDefinition<TargetGoal> =
            PhantomAttackPlayer.register(MobKind::Phantom);
        const GHAST_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(MobKind::Ghast);
        const MAGMA_CUBE_PLAYER: GoalDefinition<TargetGoal> =
            Nearest(Player).register(MobKind::MagmaCube);
        const CUBE_GOLEM: GoalDefinition<TargetGoal> =
            Nearest(IronGolem).register(MobKind::MagmaCube);
        const SLIME_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(SLIME);
        const SLIME_GOLEM: GoalDefinition<TargetGoal> = Nearest(IronGolem).register(SLIME);
        const RAVAGER_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(RAVAGER);
        const VEX_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(VEX);
        const WITCH_HURT: GoalDefinition<TargetGoal> = HurtBy.register(MobKind::Witch);
        const WITCH_HEAL: GoalDefinition<TargetGoal> = WitchHealRaiders.register(MobKind::Witch);
        const WITCH_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(MobKind::Witch);
        const WOLF_DEFEND: GoalDefinition<TargetGoal> = OwnerHurtBy.register(MobKind::Wolf);
        const WOLF_ASSIST: GoalDefinition<TargetGoal> = OwnerHurt.register(MobKind::Wolf);
        const WOLF_HURT: GoalDefinition<TargetGoal> = HurtBy.register(MobKind::Wolf);
        const WOLF_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(MobKind::Wolf);
        const WOLF_RESET_ANGER: GoalDefinition<TargetGoal> =
            ResetUniversalAnger.register(MobKind::Wolf);
        const ENDERMAN_LOOK: GoalDefinition<TargetGoal> =
            EndermanLookForPlayer.register(MobKind::Enderman);
        const ENDERMAN_MITE: GoalDefinition<TargetGoal> =
            Nearest(Endermite).register(MobKind::Enderman);
        const CAT_TABLE: [GoalDefinition<TargetGoal>; 2] = TargetGoal::with_slots([
            Nearest(Rabbit).register(MobKind::Cat),
            Nearest(BabyTurtle).register(MobKind::Cat),
        ]);
        const OCELOT_TABLE: [GoalDefinition<TargetGoal>; 2] = TargetGoal::with_slots([
            Nearest(Chicken).register(OCELOT),
            Nearest(BabyTurtle).register(OCELOT),
        ]);
        const ENDERMAN_RESET_ANGER: GoalDefinition<TargetGoal> =
            ResetUniversalAnger.register(MobKind::Enderman);
        const GOLEM_RESET_ANGER: GoalDefinition<TargetGoal> =
            ResetUniversalAnger.register(MobKind::IronGolem);
        const PIGLIN_ZOMBIE_RESET_ANGER: GoalDefinition<TargetGoal> =
            ResetUniversalAnger.register(MobKind::ZombifiedPiglin);
        const GUARDIANS: [GoalDefinition<TargetGoal>; 1] =
            TargetGoal::with_slots([Nearest(GuardianPrey).register(MobKind::Guardian)]);
        const DOLPHIN_TABLE: [GoalDefinition<TargetGoal>; 1] =
            TargetGoal::with_slots([HurtBy.register(DOLPHIN)]);
        const BEE_HURT: GoalDefinition<TargetGoal> = HurtBy.register(BEE);
        const BEE_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(BEE);
        const BEE_RESET_ANGER: GoalDefinition<TargetGoal> = ResetUniversalAnger.register(BEE);
        const POLAR_BEAR_HURT: GoalDefinition<TargetGoal> = HurtBy.register(POLAR_BEAR);
        const POLAR_BEAR_ATTACK_PLAYERS: GoalDefinition<TargetGoal> =
            PolarBearAttackPlayers.register(POLAR_BEAR);
        const POLAR_BEAR_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(POLAR_BEAR);
        const POLAR_BEAR_FOX: GoalDefinition<TargetGoal> = Nearest(Fox).register(POLAR_BEAR);
        const POLAR_BEAR_RESET_ANGER: GoalDefinition<TargetGoal> =
            ResetUniversalAnger.register(POLAR_BEAR);
        const RABBIT_TABLE: [GoalDefinition<TargetGoal>; 3] = TargetGoal::with_slots([
            HurtBy.register(RABBIT),
            Nearest(Player).register(RABBIT),
            Nearest(Wolf).register(RABBIT),
        ]);
        const PANDADATA_TABLE: [GoalDefinition<TargetGoal>; 1] =
            TargetGoal::with_slots([HurtBy.register(PANDADATA)]);

        const CREEPER_TABLE: [GoalDefinition<TargetGoal>; 2] =
            TargetGoal::with_slots([CREEPER_PLAYER, CREEPER_HURT]);
        const ENDERMITE_TABLE: [GoalDefinition<TargetGoal>; 2] =
            TargetGoal::with_slots([HURT, PLAYER]);
        const ENDERMAN_TABLE: [GoalDefinition<TargetGoal>; 4] = TargetGoal::with_slots([
            ENDERMAN_LOOK,
            CREEPER_HURT,
            ENDERMAN_MITE,
            ENDERMAN_RESET_ANGER,
        ]);
        const ZOMBIE_TURTLE: [GoalDefinition<TargetGoal>; 5] = TargetGoal::with_slots([
            HURT,
            PLAYER,
            VILLAGER,
            GOLEM,
            Nearest(BabyTurtle).register(MobKind::Zombie),
        ]);
        const DROWNED_TABLE: [GoalDefinition<TargetGoal>; 6] = TargetGoal::with_slots([
            HURT,
            PLAYER,
            VILLAGER,
            GOLEM,
            AXOLOTL,
            Nearest(BabyTurtle).register(MobKind::Drowned),
        ]);
        const SKELETON_TURTLE: [GoalDefinition<TargetGoal>; 4] = TargetGoal::with_slots([
            HURT,
            PLAYER,
            GOLEM,
            Nearest(BabyTurtle).register(MobKind::Skeleton),
        ]);
        const ZOMBIE_TABLE: [GoalDefinition<TargetGoal>; 4] =
            TargetGoal::with_slots([HURT, PLAYER, VILLAGER, GOLEM]);
        const SKELETON_TABLE: [GoalDefinition<TargetGoal>; 3] =
            TargetGoal::with_slots([HURT, PLAYER, GOLEM]);
        const WITHER_SKELETON_TABLE: [GoalDefinition<TargetGoal>; 5] = TargetGoal::with_slots([
            PIGLIN,
            HURT,
            PLAYER,
            GOLEM,
            Nearest(BabyTurtle).register(MobKind::WitherSkeleton),
        ]);
        const GOLEM_TABLE: [GoalDefinition<TargetGoal>; 4] =
            TargetGoal::with_slots([CREEPER_HURT, GOLEM_PLAYER, HOSTILE, GOLEM_RESET_ANGER]);
        const PIGLIN_ZOMBIE_TABLE: [GoalDefinition<TargetGoal>; 3] =
            TargetGoal::with_slots([HURT, PLAYER, PIGLIN_ZOMBIE_RESET_ANGER]);
        const PHANTOM_TABLE: [GoalDefinition<TargetGoal>; 1] =
            TargetGoal::with_slots([PHANTOM_PLAYER]);
        const GHAST_TABLE: [GoalDefinition<TargetGoal>; 1] = TargetGoal::with_slots([GHAST_PLAYER]);
        const MAGMA_CUBE_TABLE: [GoalDefinition<TargetGoal>; 2] =
            TargetGoal::with_slots([MAGMA_CUBE_PLAYER, CUBE_GOLEM]);
        const WITCH_TABLE: [GoalDefinition<TargetGoal>; 3] =
            TargetGoal::with_slots([WITCH_HURT, WITCH_HEAL, WITCH_PLAYER]);
        const WOLF_TABLE: [GoalDefinition<TargetGoal>; 8] = TargetGoal::with_slots([
            WOLF_DEFEND,
            WOLF_ASSIST,
            WOLF_HURT,
            WOLF_PLAYER,
            Nearest(WolfPrey).register(MobKind::Wolf),
            Nearest(BabyTurtle).register(MobKind::Wolf),
            Nearest(AbstractSkeleton).register(MobKind::Wolf),
            WOLF_RESET_ANGER,
        ]);
        const LLAMA_TABLE: [GoalDefinition<TargetGoal>; 2] =
            TargetGoal::with_slots([HurtBy.register(LLAMA), Nearest(Wolf).register(LLAMA)]);
        const TRADER_LLAMA_TABLE: [GoalDefinition<TargetGoal>; 5] = TargetGoal::with_slots([
            OwnerHurtBy.register(TRADER_LLAMA),
            Nearest(ZombieFamily).register(TRADER_LLAMA),
            Nearest(Illager).register(TRADER_LLAMA),
            HurtBy.register(TRADER_LLAMA),
            Nearest(Wolf).register(TRADER_LLAMA),
        ]);
        const FOX_TABLE: [GoalDefinition<TargetGoal>; 4] = TargetGoal::with_slots([
            OwnerHurtBy.register(FOX),
            Nearest(FoxLand).register(FOX),
            Nearest(BabyTurtle).register(FOX),
            Nearest(FoxFish).register(FOX),
        ]);
        const BEE_TABLE: [GoalDefinition<TargetGoal>; 3] =
            TargetGoal::with_slots([BEE_HURT, BEE_PLAYER, BEE_RESET_ANGER]);
        const POLAR_BEAR_TABLE: [GoalDefinition<TargetGoal>; 5] = TargetGoal::with_slots([
            POLAR_BEAR_HURT,
            POLAR_BEAR_ATTACK_PLAYERS,
            POLAR_BEAR_PLAYER,
            POLAR_BEAR_FOX,
            POLAR_BEAR_RESET_ANGER,
        ]);
        const SLIME_TABLE: [GoalDefinition<TargetGoal>; 2] =
            TargetGoal::with_slots([SLIME_PLAYER, SLIME_GOLEM]);
        const RAVAGER_TABLE: [GoalDefinition<TargetGoal>; 1] =
            TargetGoal::with_slots([RAVAGER_PLAYER]);
        const VEX_TABLE: [GoalDefinition<TargetGoal>; 1] = TargetGoal::with_slots([VEX_PLAYER]);
        const DEFAULT_PLAYER_TABLE: [GoalDefinition<TargetGoal>; 1] =
            TargetGoal::with_slots([PLAYER]);

        match kind {
            MobKind::Cat => &CAT_TABLE,
            OCELOT => &OCELOT_TABLE,
            MobKind::Giant => &[],
            MobKind::Generic(_) if kind.entity_type_name() == "minecraft:ender_dragon" => &[],
            MobKind::Creeper => &CREEPER_TABLE,
            MobKind::Enderman => &ENDERMAN_TABLE,
            MobKind::Endermite | SILVERFISH | MobKind::Blaze => &ENDERMITE_TABLE,
            MobKind::Zombie | MobKind::ZombieVillager | HUSK => &ZOMBIE_TURTLE,
            MobKind::Drowned => &DROWNED_TABLE,
            MobKind::Illusioner => &ZOMBIE_TABLE,
            MobKind::Skeleton | BOGGED | STRAY | PARCHED => &SKELETON_TURTLE,
            MobKind::Spider | CAVE_SPIDER => &SKELETON_TABLE,
            // WitherSkeleton.registerGoals adds piglins before calling super.
            MobKind::WitherSkeleton => &WITHER_SKELETON_TABLE,
            MobKind::IronGolem => &GOLEM_TABLE,
            MobKind::ZombifiedPiglin => &PIGLIN_ZOMBIE_TABLE,
            MobKind::Phantom => &PHANTOM_TABLE,
            MobKind::Ghast => &GHAST_TABLE,
            MobKind::MagmaCube => &MAGMA_CUBE_TABLE,
            MobKind::Witch => &WITCH_TABLE,
            MobKind::Wolf => &WOLF_TABLE,
            ZOMBIE_HORSE => &[],
            LLAMA => &LLAMA_TABLE,
            TRADER_LLAMA => &TRADER_LLAMA_TABLE,
            FOX => &FOX_TABLE,
            MobKind::Guardian | ELDER => &GUARDIANS,
            DOLPHIN => &DOLPHIN_TABLE,
            SQUID
            | MobKind::GlowSquid
            | ZOMBIE_NAUTILUS
            | CAMEL
            | CAMEL_HUSK
            | HAPPY_GHAST
            | MobKind::Piglin
            | PIGLIN_BRUTE
            | HOGLIN
            | ZOGLIN => &[],
            BEE => &BEE_TABLE,
            POLAR_BEAR => &POLAR_BEAR_TABLE,
            RABBIT => &RABBIT_TABLE,
            PANDADATA => &PANDADATA_TABLE,
            SLIME => &SLIME_TABLE,
            RAVAGER => &RAVAGER_TABLE,
            VEX => &VEX_TABLE,
            _ => &DEFAULT_PLAYER_TABLE,
        }
    }
}

pub const MAX_REGISTERED_GOALS: usize = 32;
pub const MAX_RUNNING_GOALS: usize = 14;
pub type GoalSelector = RegisteredGoals<MAX_RUNNING_GOALS>;
/// Holds one TARGET-flagged goal plus optional flagless target goals (e.g. universal anger reset).
pub(crate) type TargetSelector = RegisteredGoals<2>;

impl GoalSelector {
    pub(crate) fn should_tick(&self, def: &GoalDefinition<MobGoal>, full: bool) -> bool {
        self.is_slot_running(def.slot) && (full || def.goal.requires_update_every_tick())
    }
}

/// Paper-style priority arbitration for registered goals keyed by registration `slot`.
/// A running goal keeps its controls until it fails `can_continue` or a strictly
/// higher-priority goal replaces it.
#[derive(Debug, Clone)]
pub struct RegisteredGoals<const N: usize> {
    // Only the prefix is live. Storing 1-byte registration slot indices keeps
    // the 13-slot action selector within the MobCore inline storage budget.
    running: [u8; N],
    len: u8,
    // Lower 4 bits store disabled GOAL_* control flags; bits 4..=5 store EAR 2 curRate mod 3.
    control_and_rate: u8,
}

impl<const N: usize> Default for RegisteredGoals<N> {
    fn default() -> Self {
        const {
            assert!(N <= u8::MAX as usize);
        }
        Self {
            running: [0; N],
            len: 0,
            control_and_rate: 0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoalChanges<K = u8> {
    pub started: Vec<K>,
    pub stopped: Vec<K>,
}

impl<const N: usize> RegisteredGoals<N> {
    pub fn running_slots(&self) -> &[u8] {
        &self.running[..usize::from(self.len)]
    }

    /// Stops all currently running goals whose flags intersect `flag`.
    pub fn stop_flag<G>(&mut self, definitions: &[GoalDefinition<G>], flag: u8) {
        self.retain(|slot| {
            definitions
                .iter()
                .find(|d| d.slot == slot)
                .is_none_or(|d| d.flags & flag == 0)
        });
    }

    fn retain(&mut self, mut keep: impl FnMut(u8) -> bool) {
        let mut count = 0;
        for i in 0..self.len {
            let slot = self.running[usize::from(i)];
            if keep(slot) {
                self.running[usize::from(count)] = slot;
                count += 1;
            }
        }
        self.len = count;
    }

    pub fn set_control_enabled(&mut self, flags: u8, enabled: bool) {
        let masked = flags & 0x0F;
        if enabled {
            self.control_and_rate &= !masked;
        } else {
            self.control_and_rate |= masked;
        }
    }

    pub fn disabled_flags(&self) -> u8 {
        self.control_and_rate & 0x0F
    }

    /// Stops any currently running registration whose flags overlap `disabled_flags`,
    /// invoking `on_stop` once for each stopped registration.
    pub fn stop_disabled<G>(
        &mut self,
        definitions: &[GoalDefinition<G>],
        mut on_stop: impl FnMut(&GoalDefinition<G>),
    ) -> bool {
        let before = self.len;
        let disabled = self.disabled_flags();
        for def in definitions {
            if def.flags & disabled != 0 && self.remove_slot(def.slot) {
                on_stop(def);
            }
        }
        self.len != before
    }

    /// Paper EAR 2 `GoalSelector.inactiveTick`: increments `curRate` and ticks every 3rd inactive pass.
    pub fn inactive_tick(&mut self) -> bool {
        let next = (((self.control_and_rate >> 4) + 1) % 3) & 0x03;
        self.control_and_rate = (self.control_and_rate & 0x0F) | (next << 4);
        next == 0
    }

    pub fn is_slot_running(&self, slot: u8) -> bool {
        self.running_slots().contains(&slot)
    }

    pub fn is_running_in<G: Eq>(&self, definitions: &[GoalDefinition<G>], goal: G) -> bool {
        definitions
            .iter()
            .any(|def| def.goal == goal && self.is_slot_running(def.slot))
    }

    pub fn remove_slot(&mut self, slot: u8) -> bool {
        let Some(index) = self.running_slots().iter().position(|&s| s == slot) else {
            return false;
        };
        self.running
            .copy_within(index + 1..usize::from(self.len), index);
        self.len -= 1;
        true
    }

    /// Dynamically removes any running registration matching `predicate`, invoking `on_stop` once
    /// per stopped registration (matching Paper `GoalSelector.removeAllGoals`).
    pub fn remove_matching<G>(
        &mut self,
        definitions: &[GoalDefinition<G>],
        mut predicate: impl FnMut(&GoalDefinition<G>) -> bool,
        mut on_stop: impl FnMut(&GoalDefinition<G>),
    ) -> bool {
        let mut stopped_any = false;
        for def in definitions {
            if predicate(def) && self.remove_slot(def.slot) {
                on_stop(def);
                stopped_any = true;
            }
        }
        stopped_any
    }

    pub fn has_running_goal(&self) -> bool {
        self.len != 0
    }

    pub fn stop_all(&mut self) -> GoalChanges<u8> {
        let stopped = self.running_slots().to_vec();
        self.len = 0;
        GoalChanges {
            started: Vec::new(),
            stopped,
        }
    }

    /// Definitions are visited in registration order. Priority controls replacement only.
    pub fn update<G>(
        &mut self,
        definitions: &[GoalDefinition<G>],
        can_use: impl FnMut(&GoalDefinition<G>) -> bool,
        can_continue: impl FnMut(&GoalDefinition<G>) -> bool,
    ) -> GoalChanges<u8> {
        self.update_traced(definitions, can_use, can_continue, |_, _| {})
    }

    pub(crate) fn update_traced<G>(
        &mut self,
        definitions: &[GoalDefinition<G>],
        mut can_use: impl FnMut(&GoalDefinition<G>) -> bool,
        mut can_continue: impl FnMut(&GoalDefinition<G>) -> bool,
        mut on_change: impl FnMut(u8, bool),
    ) -> GoalChanges<u8> {
        let mut changes = GoalChanges::default();
        // Dynamic removal precedes cleanup of the remaining registrations.
        self.retain(|slot| {
            let registered = definitions.iter().any(|d| d.slot == slot);
            if !registered {
                changes.stopped.push(slot);
                on_change(slot, false);
            }
            registered
        });

        let disabled = self.disabled_flags();
        let mut locks: [Option<&GoalDefinition<G>>; u8::BITS as usize] = [None; u8::BITS as usize];
        for entry in definitions {
            if !self.is_slot_running(entry.slot) {
                continue;
            }
            if entry.flags & disabled != 0 || !can_continue(entry) {
                self.remove_slot(entry.slot);
                changes.stopped.push(entry.slot);
                on_change(entry.slot, false);
            } else {
                for flag in control_indices(entry.flags) {
                    locks[flag] = Some(entry);
                }
            }
        }

        // Paper checks all locks before canUse (which may consume RNG). When a
        // goal loses MOVE, its other locks survive until the next cleanup.
        for candidate in definitions {
            if self.is_slot_running(candidate.slot)
                || candidate.flags & disabled != 0
                || control_indices(candidate.flags).any(|flag| {
                    locks[flag].is_some_and(|owner| {
                        !owner.interruptible || candidate.priority >= owner.priority
                    })
                })
                || !can_use(candidate)
            {
                continue;
            }
            for flag in control_indices(candidate.flags) {
                if let Some(owner) = locks[flag].replace(candidate)
                    && self.remove_slot(owner.slot)
                {
                    changes.stopped.push(owner.slot);
                    on_change(owner.slot, false);
                }
            }
            debug_assert!(usize::from(self.len) < N);
            self.running[usize::from(self.len)] = candidate.slot;
            self.len += 1;
            changes.started.push(candidate.slot);
            on_change(candidate.slot, true);
        }
        changes
    }
}

fn control_indices(mut flags: u8) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if flags == 0 {
            return None;
        }
        let index = flags.trailing_zeros() as usize;
        flags &= flags - 1;
        Some(index)
    })
}

/// Returns the ordered list of modular goals for a given `MobKind`.
pub fn goals_for_mob(kind: MobKind) -> &'static [MobGoal] {
    match kind {
        MobKind::Giant
        | COPPER_GOLEM
        | CAMEL
        | CAMEL_HUSK
        | MobKind::Piglin
        | PIGLIN_BRUTE
        | HOGLIN
        | ZOGLIN
        | ALLAY
        | SNIFFER
        | GOAT
        | ARMADILLO
        | FROG
        | AXOLOTL
        | NAUTILUS
        | ZOMBIE_NAUTILUS => &[],
        HAPPY_GHAST => &[MobGoal::Float, MobGoal::TemptFood, MobGoal::GhastFloat],
        TADPOLE => &[
            MobGoal::Panic,
            MobGoal::AvoidEntity(AvoidSpecies::Player),
            MobGoal::FishSwim,
        ],
        k if k.max_school_size().is_some() => &[
            MobGoal::Panic,
            MobGoal::AvoidEntity(AvoidSpecies::Player),
            MobGoal::FishSwim,
            MobGoal::FollowFlockLeader,
        ],
        k if k.is_pufferfish() => &[
            MobGoal::Panic,
            MobGoal::AvoidEntity(AvoidSpecies::Player),
            MobGoal::FishSwim,
            MobGoal::PufferfishPuff,
        ],
        MobKind::Generic(_) if kind.entity_type_name() == "minecraft:ender_dragon" => &[],
        PARROT => &[
            MobGoal::Panic,
            MobGoal::Float,
            MobGoal::LookAtPlayer,
            MobGoal::SitWhenOrdered,
            MobGoal::FollowOwner,
            MobGoal::RandomStroll,
            MobGoal::LandOnShoulder,
            MobGoal::FollowMob,
        ],
        OCELOT => &[
            MobGoal::Float,
            MobGoal::TemptFood,
            MobGoal::LeapAtTarget,
            MobGoal::MeleeChase,
            MobGoal::Breed,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::AvoidEntity(AvoidSpecies::Player),
        ],
        MOOSHROOM => goals_for_mob(MobKind::Cow),
        MobKind::Spider | CAVE_SPIDER => &[
            MobGoal::Float,
            MobGoal::AvoidEntity(AvoidSpecies::Armadillo),
            MobGoal::LeapAtTarget,
            MobGoal::MeleeChase,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ],
        SILVERFISH => &[
            MobGoal::Float,
            MobGoal::ClimbPowderSnow,
            MobGoal::SilverfishWakeUpFriends,
            MobGoal::MeleeChase,
            MobGoal::SilverfishMergeWithStone,
        ],
        MobKind::Skeleton | MobKind::WitherSkeleton | BOGGED | STRAY | PARCHED => &[
            MobGoal::RangedBow,
            MobGoal::MeleeChase,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::RestrictSun,
            MobGoal::FleeSun,
            MobGoal::AvoidEntity(AvoidSpecies::Wolf),
        ],
        HUSK | MobKind::Zombie | MobKind::ZombieVillager => &[
            MobGoal::AttackTurtleEgg,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::SpearUse,
            MobGoal::MeleeChase,
            MobGoal::MoveThroughVillage,
            MobGoal::RandomStroll,
            MobGoal::BreakDoor,
        ],
        MobKind::Generic(_) if kind.entity_type_name() == "minecraft:slime" => &[
            MobGoal::CubeMobFloat,
            MobGoal::CubeMobAttack,
            MobGoal::CubeMobRandomDirection,
            MobGoal::CubeMobKeepOnJumping,
        ],
        MobKind::Generic(_) if kind.is_sulfur_cube() => &[
            MobGoal::CubeMobFloat,
            MobGoal::SulfurCubeTempt,
            MobGoal::SulfurCubeSearchForItems,
            MobGoal::CubeMobRandomDirection,
            MobGoal::CubeMobKeepOnJumping,
        ],
        HORSE | DONKEY | MULE => &[
            MobGoal::RunWild,
            MobGoal::Breed,
            MobGoal::FollowParent,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::RandomStand,
            MobGoal::Float,
            MobGoal::Panic,
            MobGoal::TemptFood,
        ],
        SKELETON_HORSE => &[
            MobGoal::SkeletonTrap,
            MobGoal::RunWild,
            MobGoal::Breed,
            MobGoal::FollowParent,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::RandomStand,
        ],
        ZOMBIE_HORSE => &[
            MobGoal::RunWild,
            MobGoal::Breed,
            MobGoal::FollowParent,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::RandomStand,
            MobGoal::Float,
            MobGoal::TemptFood,
        ],
        LLAMA => &[
            MobGoal::Float,
            MobGoal::RunWild,
            MobGoal::Caravan,
            MobGoal::LlamaSpit,
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::TemptFood,
            MobGoal::FollowParent,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ],
        TRADER_LLAMA => &[
            MobGoal::TraderPanic,
            MobGoal::Float,
            MobGoal::RunWild,
            MobGoal::Caravan,
            MobGoal::LlamaSpit,
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::TemptFood,
            MobGoal::FollowParent,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ],
        BEE => &[
            MobGoal::MeleeChase,
            MobGoal::EnterHive,
            MobGoal::Breed,
            MobGoal::TemptFood,
            MobGoal::ValidateHive,
            MobGoal::ValidateFlower,
            MobGoal::Pollinate,
            MobGoal::FollowParent,
            MobGoal::LocateHive,
            MobGoal::GoToHive,
            MobGoal::GoToFlower,
            MobGoal::GrowCrop,
            MobGoal::BeeWander,
            MobGoal::Float,
        ],
        FOX => &[
            MobGoal::Float,
            MobGoal::ClimbPowderSnow,
            MobGoal::Faceplant,
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::AvoidEntity(AvoidSpecies::Player),
            MobGoal::AvoidEntity(AvoidSpecies::Wolf),
            MobGoal::AvoidEntity(AvoidSpecies::PolarBear),
            MobGoal::StalkPrey,
            MobGoal::FoxPounce,
            MobGoal::FleeSun,
            MobGoal::MeleeChase,
            MobGoal::FoxSleep,
            MobGoal::FollowParent,
            MobGoal::FoxVillage,
            MobGoal::FoxBerries,
            MobGoal::LeapAtTarget,
            MobGoal::RandomStroll,
            MobGoal::FoxItems,
            MobGoal::LookAtPlayer,
            MobGoal::Perch,
        ],
        STRIDER => &[
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::TemptFood,
            MobGoal::GoToLava,
            MobGoal::FollowParent,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::LookAtStrider,
        ],
        RABBIT => &[
            MobGoal::Float,
            MobGoal::ClimbPowderSnow,
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::TemptFood,
            MobGoal::AvoidEntity(AvoidSpecies::Player),
            MobGoal::AvoidEntity(AvoidSpecies::Wolf),
            MobGoal::AvoidEntity(AvoidSpecies::Monster),
            MobGoal::RaidGarden,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::MeleeChase,
        ],
        POLAR_BEAR => &[
            MobGoal::Float,
            MobGoal::MeleeChase,
            MobGoal::Panic,
            MobGoal::FollowParent,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ],
        PANDADATA => &[
            MobGoal::Float,
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::MeleeChase,
            MobGoal::TemptFood,
            MobGoal::AvoidEntity(AvoidSpecies::Player),
            MobGoal::AvoidEntity(AvoidSpecies::Monster),
            MobGoal::PandaSit,
            MobGoal::PandaLieOnBack,
            MobGoal::PandaSneeze,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::PandaRoll,
            MobGoal::FollowParent,
            MobGoal::RandomStroll,
        ],
        MobKind::Generic(_)
            if !kind.is_guardian() && kind.is_hostile() && kind.attack_damage() > 0.0 =>
        {
            &[MobGoal::MeleeChase, MobGoal::RandomStroll]
        }
        TURTLE => &[
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::TurtleLayEgg,
            MobGoal::TemptFood,
            MobGoal::TurtleWater,
            MobGoal::TurtleHome,
            MobGoal::TurtleTravel,
            MobGoal::LookAtPlayer,
            MobGoal::RandomStroll,
        ],
        SQUID | MobKind::GlowSquid => &[MobGoal::SquidRandom, MobGoal::SquidFlee],
        DOLPHIN => &[
            MobGoal::BreathAir,
            MobGoal::FindWater,
            MobGoal::DolphinTreasure,
            MobGoal::SwimWithPlayer,
            MobGoal::FishSwim,
            MobGoal::RandomLookAround,
            MobGoal::LookAtPlayer,
            MobGoal::DolphinJump,
            MobGoal::MeleeChase,
            MobGoal::DolphinItem,
            MobGoal::DolphinPlay,
            MobGoal::FollowBoat,
            MobGoal::FollowNautilus,
            MobGoal::AvoidGuardian,
        ],
        MobKind::Guardian | ELDER => &[
            MobGoal::GuardianBeam,
            MobGoal::GuardianHome,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::LookAtGuardian,
            MobGoal::RandomLookAround,
        ],
        MobKind::Generic(_) => &[MobGoal::RandomStroll],
        MobKind::Pig => &[
            MobGoal::Float,
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::TemptStick,
            MobGoal::TemptFood,
            MobGoal::FollowParent,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ],
        MobKind::Sheep => &[
            MobGoal::Float,
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::TemptFood,
            MobGoal::FollowParent,
            MobGoal::EatBlock,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ],
        MobKind::Cow | MobKind::Chicken => &[
            MobGoal::Float,
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::TemptFood,
            MobGoal::FollowParent,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ],
        MobKind::Bat => &[],
        MobKind::Villager => &[MobGoal::RandomStroll],
        MobKind::Cat => &[
            MobGoal::Float,
            MobGoal::Panic,
            MobGoal::SitWhenOrdered,
            MobGoal::CatRelaxOnOwner,
            MobGoal::TemptFood,
            MobGoal::CatLieOnBlock,
            MobGoal::FollowOwner,
            MobGoal::CatSitOnBlock,
            MobGoal::LeapAtTarget,
            MobGoal::MeleeChase,
            MobGoal::Breed,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::AvoidEntity(AvoidSpecies::Player),
        ],
        MobKind::Wolf => &[
            MobGoal::Float,
            MobGoal::Panic,
            MobGoal::SitWhenOrdered,
            MobGoal::AvoidEntity(AvoidSpecies::Llama),
            MobGoal::LeapAtTarget,
            MobGoal::MeleeChase,
            MobGoal::FollowOwner,
            MobGoal::Breed,
            MobGoal::RandomStroll,
            MobGoal::Beg,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ],
        MobKind::IronGolem => &[MobGoal::MeleeChase, MobGoal::RandomStroll],
        MobKind::Endermite => &[
            MobGoal::Float,
            MobGoal::ClimbPowderSnow,
            MobGoal::MeleeChase,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ],
        MobKind::Drowned => &[
            MobGoal::AttackTurtleEgg,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::DrownedGoToWater,
            MobGoal::DrownedTridentAttack,
            MobGoal::MeleeChase,
            MobGoal::DrownedGoToBeach,
            MobGoal::DrownedSwimUp,
            MobGoal::RandomStroll,
            MobGoal::BreakDoor,
        ],
        MobKind::MagmaCube => &[
            MobGoal::CubeMobFloat,
            MobGoal::CubeMobAttack,
            MobGoal::CubeMobRandomDirection,
            MobGoal::CubeMobKeepOnJumping,
        ],

        MobKind::Phantom => &[
            MobGoal::PhantomAttackStrategy,
            MobGoal::PhantomSweepAttack,
            MobGoal::PhantomCircleAroundAnchor,
        ],
        MobKind::Ghast => &[MobGoal::GhastFloat, MobGoal::GhastLook, MobGoal::GhastShoot],
        MobKind::Blaze => &[
            MobGoal::BlazeAttack,
            MobGoal::GuardianHome,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ],
        MobKind::Illusioner => &[MobGoal::RangedBow, MobGoal::RandomStroll],
        MobKind::Witch => &[
            MobGoal::Float,
            MobGoal::RangedBow,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ],
        MobKind::Creeper => &[
            MobGoal::Float,
            MobGoal::CreeperSwell,
            MobGoal::AvoidEntity(AvoidSpecies::Ocelot),
            MobGoal::AvoidEntity(AvoidSpecies::Cat),
            MobGoal::MeleeChase,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ],
        MobKind::Enderman => &[
            MobGoal::Float,
            MobGoal::EndermanFreezeWhenLookedAt,
            MobGoal::MeleeChase,
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::EndermanLeaveBlock,
            MobGoal::EndermanTakeBlock,
        ],
        MobKind::ZombifiedPiglin => &[
            MobGoal::AttackTurtleEgg,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::SpearUse,
            MobGoal::MeleeChase,
            MobGoal::RandomStroll,
            MobGoal::BreakDoor,
        ],
    }
}

const ALL_NAMED_MOBS: [MobKind; 29] = [
    MobKind::Pig,
    MobKind::Cow,
    MobKind::Sheep,
    MobKind::Chicken,
    MobKind::Bat,
    MobKind::GlowSquid,
    MobKind::Villager,
    MobKind::Wolf,
    MobKind::Cat,
    MobKind::IronGolem,
    MobKind::Zombie,
    MobKind::ZombieVillager,
    MobKind::Skeleton,
    MobKind::Creeper,
    MobKind::Spider,
    MobKind::Enderman,
    MobKind::ZombifiedPiglin,
    MobKind::Piglin,
    MobKind::Blaze,
    MobKind::Endermite,
    MobKind::Ghast,
    MobKind::WitherSkeleton,
    MobKind::MagmaCube,
    MobKind::Drowned,
    MobKind::Guardian,
    MobKind::Phantom,
    MobKind::Witch,
    MobKind::Giant,
    MobKind::Illusioner,
];

impl MobKind {
    fn table_index(self) -> usize {
        match self {
            Self::Pig => 0,
            Self::Cow => 1,
            Self::Sheep => 2,
            Self::Chicken => 3,
            Self::Bat => 4,
            Self::GlowSquid => 5,
            Self::Villager => 6,
            Self::Wolf => 7,
            Self::Cat => 8,
            Self::IronGolem => 9,
            Self::Zombie => 10,
            Self::ZombieVillager => 11,
            Self::Skeleton => 12,
            Self::Creeper => 13,
            Self::Spider => 14,
            Self::Enderman => 15,
            Self::ZombifiedPiglin => 16,
            Self::Piglin => 17,
            Self::Blaze => 18,
            Self::Endermite => 19,
            Self::Ghast => 20,
            Self::WitherSkeleton => 21,
            Self::MagmaCube => 22,
            Self::Drowned => 23,
            Self::Guardian => 24,
            Self::Phantom => 25,
            Self::Witch => 26,
            Self::Giant => 27,
            Self::Illusioner => 28,
            Self::Generic(species) => ALL_NAMED_MOBS.len() + usize::from(species.0),
        }
    }
}

/// Shared read-only action-goal registrations for `kind`, each assigned a stable `slot` ID.
pub fn mob_goal_definitions(kind: MobKind) -> &'static [GoalDefinition<MobGoal>] {
    static TABLES: std::sync::OnceLock<Vec<Vec<GoalDefinition<MobGoal>>>> =
        std::sync::OnceLock::new();
    let tables = TABLES.get_or_init(|| {
        let mut all = Vec::with_capacity(ALL_NAMED_MOBS.len() + SPAWN_EGGS.len());
        for named in ALL_NAMED_MOBS {
            all.push(build_mob_goal_definitions(named));
        }
        for i in 0..SPAWN_EGGS.len() {
            all.push(build_mob_goal_definitions(MobKind::Generic(EggSpecies(
                i as u8,
            ))));
        }
        all
    });
    tables[kind.table_index()].as_slice()
}

fn build_mob_goal_definitions(kind: MobKind) -> Vec<GoalDefinition<MobGoal>> {
    goals_for_mob(kind)
        .iter()
        .enumerate()
        .map(|(slot, &goal)| GoalDefinition {
            slot: slot as u8,
            goal,
            priority: mob_goal_priority(kind, goal),
            flags: mob_goal_flags(kind, goal),
            interruptible: !matches!(
                goal,
                MobGoal::FoxPounce
                    | MobGoal::BreathAir
                    | MobGoal::DolphinTreasure
                    | MobGoal::DolphinJump
            ),
        })
        .collect()
}

/// Active action-goal registrations for `kind` given current weapon state.
/// For `Skeleton`, mirrors `AbstractSkeleton.reassessWeaponGoal` by keeping stable slots:
/// slot 0 = `RangedBow`, slot 1 = `MeleeChase`, slot 2 = `RandomStroll`.
pub fn active_mob_goal_definitions(
    kind: MobKind,
    holds_bow: bool,
) -> &'static [GoalDefinition<MobGoal>] {
    if kind.is_abstract_skeleton() {
        // Paper `AbstractSkeleton`: `registerGoals` adds stroll first, then
        // `reassessWeaponGoal` appends either `bowGoal` or `meleeGoal`.
        static WEAPONS: std::sync::LazyLock<[Vec<GoalDefinition>; 2]> =
            std::sync::LazyLock::new(|| {
                let all = mob_goal_definitions(MobKind::Skeleton);
                std::array::from_fn(|slot| {
                    all[5..]
                        .iter()
                        .chain(&all[2..5])
                        .copied()
                        .chain(std::iter::once(all[slot]))
                        .collect()
                })
            });
        return &WEAPONS[usize::from(!holds_bow)];
    }
    mob_goal_definitions(kind)
}

/// Paper `Mth.wrapDegrees(float)` normalization to `[-180, 180)`.
#[inline]
pub fn wrap_degrees(angle: f32) -> f32 {
    let mut normalized = angle % 360.0;
    if normalized >= 180.0 {
        normalized -= 360.0;
    }
    if normalized < -180.0 {
        normalized += 360.0;
    }
    normalized
}

/// Paper `Mth.degreesDifference(fromAngle, toAngle)`.
#[inline]
pub fn degrees_difference(from_angle: f32, to_angle: f32) -> f32 {
    wrap_degrees(to_angle - from_angle)
}

/// Paper `Control.rotateTowards(fromAngle, toAngle, maxRot)`.
#[inline]
pub fn rotate_towards(from_angle: f32, to_angle: f32, max_rot: f32) -> f32 {
    let diff = degrees_difference(from_angle, to_angle).clamp(-max_rot, max_rot);
    from_angle + diff
}

/// Paper `Mth.rotateIfNecessary(baseAngle, targetAngle, maxAngleDiff)`.
#[inline]
pub fn rotate_if_necessary(base_angle: f32, target_angle: f32, max_angle_diff: f32) -> f32 {
    let delta = degrees_difference(base_angle, target_angle).clamp(-max_angle_diff, max_angle_diff);
    target_angle - delta
}

/// Paper `MoveControl.rotlerp(a, b, max)`: steps `a` toward `b` by at most `max` degrees
/// and normalizes into `[0, 360]`.
#[inline]
pub fn rotlerp(a: f32, b: f32, max: f32) -> f32 {
    let diff = wrap_degrees(b - a).clamp(-max, max);
    let mut result = a + diff;
    if result < 0.0 {
        result += 360.0;
    } else if result > 360.0 {
        result -= 360.0;
    }
    result
}

/// Paper `MoveControl.Operation`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MoveOperation {
    #[default]
    Wait,
    MoveTo,
    Strafe,
    Jumping,
}

/// Paper `net.minecraft.world.entity.ai.control.MoveControl`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoveControl {
    pub wanted: Vec3,
    pub speed_modifier: f64,
    pub strafe_forwards: f32,
    pub strafe_right: f32,
    pub operation: MoveOperation,
}

impl Default for MoveControl {
    fn default() -> Self {
        Self {
            wanted: Vec3::ZERO,
            speed_modifier: 1.0,
            strafe_forwards: 0.0,
            strafe_right: 0.0,
            operation: MoveOperation::Wait,
        }
    }
}

impl MoveControl {
    /// Paper `MoveControl.MIN_SPEED_SQR` (`2.5000003E-7F`).
    pub const MIN_SPEED_SQR: f64 = 2.5000003e-7;
    /// Paper `MoveControl.MAX_TURN` (90 degrees per tick).
    pub const MAX_TURN: f32 = 90.0;

    pub fn has_wanted(&self) -> bool {
        self.operation == MoveOperation::MoveTo
    }

    pub fn set_wanted_position(&mut self, pos: Vec3, speed_modifier: f64) {
        self.wanted = pos;
        self.speed_modifier = speed_modifier;
        if self.operation != MoveOperation::Jumping {
            self.operation = MoveOperation::MoveTo;
        }
    }

    pub fn strafe(&mut self, forwards: f32, right: f32) {
        self.operation = MoveOperation::Strafe;
        self.strafe_forwards = forwards;
        self.strafe_right = right;
        self.speed_modifier = 0.25;
    }

    pub fn set_wait(&mut self) {
        self.operation = MoveOperation::Wait;
    }

    /// Advances `MoveControl` one tick, updating body `yaw`, requesting jumps via `jump_control`,
    /// and returning the desired movement velocity vector in blocks/tick.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        pos: Vec3,
        on_ground: bool,
        in_fluid: bool,
        base_speed: f64,
        max_up_step: f64,
        bb_width: f64,
        ground_mode: bool,
        water_landing: bool,
        block_obstruction: bool,
        yaw: &mut f32,
        jump_control: &mut JumpControl,
        mut is_walkable: impl FnMut(f64, f64) -> bool,
    ) -> Vec3 {
        match self.operation {
            MoveOperation::Strafe => {
                let speed_modified = base_speed * self.speed_modifier;
                let mut xa = f64::from(self.strafe_forwards);
                let mut za = f64::from(self.strafe_right);
                let mut dist = xa.hypot(za);
                if dist < 1.0 {
                    dist = 1.0;
                }
                let scale = speed_modified / dist;
                xa *= scale;
                za *= scale;
                let rad = f64::from(*yaw).to_radians();
                let sin = rad.sin();
                let cos = rad.cos();
                // Paper `MoveControl.tick` STRAFE walkability check & world-space projection:
                // forward = (-sin, cos), left/strafe = (cos, sin).
                let dx = za * cos - xa * sin;
                let dz = xa * cos + za * sin;
                let velocity = if !is_walkable(dx, dz) {
                    self.strafe_forwards = 1.0;
                    self.strafe_right = 0.0;
                    Vec3::new(-sin * speed_modified, 0.0, cos * speed_modified)
                } else {
                    Vec3::new(dx, 0.0, dz)
                };
                self.operation = MoveOperation::Wait;
                velocity
            }
            MoveOperation::MoveTo => {
                self.operation = MoveOperation::Wait;
                let xd = self.wanted.x - pos.x;
                let yd = self.wanted.y - pos.y;
                let zd = self.wanted.z - pos.z;
                let dd = xd * xd + yd * yd + zd * zd;
                if dd < Self::MIN_SPEED_SQR {
                    return Vec3::ZERO;
                }
                let horiz = xd.hypot(zd);
                if horiz > 1.0e-7 {
                    let y_rot_d = zd.atan2(xd).to_degrees() as f32 - 90.0;
                    *yaw = rotlerp(*yaw, y_rot_d, Self::MAX_TURN);
                }
                let speed = base_speed * self.speed_modifier;
                let velocity = if ground_mode {
                    if horiz > 1.0e-7 && !(water_landing && yd < 0.0) {
                        Vec3::new(xd / horiz * speed, 0.0, zd / horiz * speed)
                    } else {
                        Vec3::ZERO
                    }
                } else {
                    let d = dd.sqrt();
                    Vec3::new(xd / d * speed, yd / d * speed, zd / d * speed)
                };
                if ground_mode
                    && ((yd > max_up_step && xd * xd + zd * zd < bb_width.max(1.0))
                        || block_obstruction)
                {
                    jump_control.jump();
                    self.operation = MoveOperation::Jumping;
                }
                velocity
            }
            MoveOperation::Jumping => {
                let xd = self.wanted.x - pos.x;
                let zd = self.wanted.z - pos.z;
                let horiz = xd.hypot(zd);
                let speed = base_speed * self.speed_modifier;
                let velocity = if horiz > 1.0e-7 {
                    Vec3::new(xd / horiz * speed, 0.0, zd / horiz * speed)
                } else {
                    let rad = f64::from(*yaw).to_radians();
                    Vec3::new(-rad.sin() * speed, 0.0, rad.cos() * speed)
                };
                if on_ground || in_fluid {
                    self.operation = MoveOperation::Wait;
                }
                velocity
            }
            MoveOperation::Wait => Vec3::ZERO,
        }
    }

    /// Paper `FlyingMoveControl.tick`: 3D steering with independent ground/flying speed,
    /// pitch rotation capped by `max_turn`, and `no_gravity` management.
    #[allow(clippy::too_many_arguments)]
    pub fn tick_flying(
        &mut self,
        pos: Vec3,
        on_ground: bool,
        ground_speed: f64,
        flying_speed: f64,
        max_turn: f32,
        hovers_in_place: bool,
        yaw: &mut f32,
        pitch: &mut f32,
        no_gravity: &mut bool,
    ) -> Vec3 {
        if self.operation == MoveOperation::MoveTo {
            self.operation = MoveOperation::Wait;
            *no_gravity = true;
            let xd = self.wanted.x - pos.x;
            let yd = self.wanted.y - pos.y;
            let zd = self.wanted.z - pos.z;
            let dd = xd * xd + yd * yd + zd * zd;
            if dd < Self::MIN_SPEED_SQR {
                return Vec3::ZERO;
            }
            let y_rot_d = zd.atan2(xd).to_degrees() as f32 - 90.0;
            *yaw = rotlerp(*yaw, y_rot_d, Self::MAX_TURN);
            let speed = self.speed_modifier
                * if on_ground {
                    ground_speed
                } else {
                    flying_speed
                };
            let sd = xd.hypot(zd);
            if yd.abs() > 1.0e-5 || sd.abs() > 1.0e-5 {
                let x_rot_d = -(yd.atan2(sd).to_degrees() as f32);
                *pitch = rotlerp(*pitch, x_rot_d, max_turn);
            }
            let dist = dd.sqrt();
            Vec3::new(xd / dist * speed, yd / dist * speed, zd / dist * speed)
        } else {
            if !hovers_in_place {
                *no_gravity = false;
            }
            Vec3::ZERO
        }
    }

    /// AbstractFish.FishMoveControl keeps MOVE_TO active and eases speed every tick.
    pub(crate) fn tick_fish(
        &self,
        pos: Vec3,
        nav_done: bool,
        base_speed: f64,
        speed: &mut f32,
        yaw: &mut f32,
    ) -> Vec3 {
        if !self.has_wanted() || nav_done {
            *speed = 0.;
            return Vec3::ZERO;
        }
        let target = (base_speed * self.speed_modifier) as f32;
        *speed += 0.125 * (target - *speed);
        let dx = self.wanted.x - pos.x;
        let dy = self.wanted.y - pos.y;
        let dz = self.wanted.z - pos.z;
        if dx != 0. || dz != 0. {
            *yaw = rotlerp(*yaw, dz.atan2(dx).to_degrees() as f32 - 90., Self::MAX_TURN);
        }
        let angle = f64::from(*yaw).to_radians();
        let forward = f64::from(*speed);
        let lift = if dy == 0. {
            0.
        } else {
            0.1 * forward * dy / pos.distance_squared(self.wanted).sqrt()
        };
        Vec3::new(-angle.sin() * forward, lift, angle.cos() * forward)
    }

    /// Paper `SmoothSwimmingMoveControl.tick`: smooth yaw/pitch aquatic steering with
    /// optional water buoyancy drift (`+0.005` Y/tick) and out-of-water turning slowdown.
    /// Returns `(desired_velocity, buoyancy_dy)`.
    #[allow(clippy::too_many_arguments)]
    pub fn tick_smooth_swimming(
        &mut self,
        pos: Vec3,
        in_water: bool,
        nav_done: bool,
        base_speed: f64,
        params: SmoothSwimParams,
        yaw: &mut f32,
        body_yaw: &mut f32,
        head_yaw: &mut f32,
        pitch: &mut f32,
    ) -> (Vec3, f64) {
        let buoyancy_dy = if params.apply_gravity && in_water {
            0.005
        } else {
            0.0
        };
        if self.operation != MoveOperation::MoveTo || nav_done {
            return (Vec3::ZERO, buoyancy_dy);
        }
        let xd = self.wanted.x - pos.x;
        let yd = self.wanted.y - pos.y;
        let zd = self.wanted.z - pos.z;
        let dd = xd * xd + yd * yd + zd * zd;
        if dd < Self::MIN_SPEED_SQR {
            return (Vec3::ZERO, buoyancy_dy);
        }
        let y_rot_d = zd.atan2(xd).to_degrees() as f32 - 90.0;
        *yaw = rotlerp(*yaw, y_rot_d, params.max_turn_y);
        *body_yaw = *yaw;
        *head_yaw = *yaw;
        let speed = self.speed_modifier * base_speed;
        if in_water {
            let sd = xd.hypot(zd);
            if yd.abs() > 1.0e-5 || sd.abs() > 1.0e-5 {
                let raw_x_rot = -(yd.atan2(sd).to_degrees() as f32);
                let clamped_x_rot =
                    wrap_degrees(raw_x_rot).clamp(-params.max_turn_x, params.max_turn_x);
                *pitch = rotate_towards(*pitch, clamped_x_rot, 5.0);
            }
            let pitch_rad = f64::from(*pitch).to_radians();
            let yaw_rad = f64::from(*yaw).to_radians();
            let horiz_speed = pitch_rad.cos() * speed * f64::from(params.in_water_speed_modifier);
            let vert_speed = -pitch_rad.sin() * speed * f64::from(params.in_water_speed_modifier);
            (
                Vec3::new(
                    -yaw_rad.sin() * horiz_speed,
                    vert_speed,
                    yaw_rad.cos() * horiz_speed,
                ),
                buoyancy_dy,
            )
        } else {
            let left_to_turn = wrap_degrees(*yaw - y_rot_d).abs();
            let turn_factor = 1.0 - ((left_to_turn - 10.0) / 50.0).clamp(0.0, 1.0);
            let effective = speed * f64::from(params.outside_water_speed_modifier * turn_factor);
            let yaw_rad = f64::from(*yaw).to_radians();
            (
                Vec3::new(-yaw_rad.sin() * effective, 0.0, yaw_rad.cos() * effective),
                buoyancy_dy,
            )
        }
    }
}

/// Configuration for Paper `SmoothSwimmingMoveControl`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmoothSwimParams {
    pub max_turn_x: f32,
    pub max_turn_y: f32,
    pub in_water_speed_modifier: f32,
    pub outside_water_speed_modifier: f32,
    pub apply_gravity: bool,
}

impl SmoothSwimParams {
    /// Paper `Dolphin` smooth swimming parameters `(85, 10, 0.02, 0.1, true)`.
    pub const DOLPHIN: Self = Self {
        max_turn_x: 85.0,
        max_turn_y: 10.0,
        in_water_speed_modifier: 1.0,
        outside_water_speed_modifier: 0.1,
        apply_gravity: true,
    };

    /// Paper `Axolotl` smooth swimming parameters `(85, 10, 0.1, 0.5, false)`.
    pub const AXOLOTL: Self = Self {
        max_turn_x: 85.0,
        max_turn_y: 10.0,
        in_water_speed_modifier: 0.1,
        outside_water_speed_modifier: 0.5,
        apply_gravity: false,
    };
}

/// Paper `net.minecraft.world.entity.ai.control.LookControl`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LookControl {
    pub wanted: Vec3,
    pub y_max_rot_speed: f32,
    pub x_max_rot_angle: f32,
    pub look_at_cooldown: u8,
}

impl Default for LookControl {
    fn default() -> Self {
        Self {
            wanted: Vec3::ZERO,
            y_max_rot_speed: 10.0,
            x_max_rot_angle: 40.0,
            look_at_cooldown: 0,
        }
    }
}

impl LookControl {
    pub const DEFAULT_HEAD_ROT_SPEED: f32 = 10.0;
    pub const DEFAULT_MAX_HEAD_X_ROT: f32 = 40.0;
    pub const DEFAULT_MAX_HEAD_Y_ROT: f32 = 75.0;

    pub fn set_look_at(&mut self, target: Vec3, y_max_rot_speed: f32, x_max_rot_angle: f32) {
        self.wanted = target;
        self.y_max_rot_speed = y_max_rot_speed;
        self.x_max_rot_angle = x_max_rot_angle;
        self.look_at_cooldown = 2;
    }

    pub fn set_look_at_default(&mut self, target: Vec3) {
        self.set_look_at(
            target,
            Self::DEFAULT_HEAD_ROT_SPEED,
            Self::DEFAULT_MAX_HEAD_X_ROT,
        );
    }

    pub fn clear(&mut self) {
        self.look_at_cooldown = 0;
    }

    pub fn is_looking_at_target(&self) -> bool {
        self.look_at_cooldown > 0
    }

    /// Advances `LookControl` one tick (`LookControl.tick`), rotating `head_yaw` and `pitch`
    /// independently of body `yaw` and clamping head yaw to body yaw while navigating.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        mob_pos: Vec3,
        mob_eye_y: f64,
        nav_done: bool,
        body_yaw: f32,
        head_yaw: &mut f32,
        pitch: &mut f32,
        max_head_y_rot: f32,
        reset_x_rot: bool,
    ) {
        if reset_x_rot {
            *pitch = 0.0;
        }
        if self.look_at_cooldown > 0 {
            self.look_at_cooldown -= 1;
            let xd = self.wanted.x - mob_pos.x;
            let yd = self.wanted.y - mob_eye_y;
            let zd = self.wanted.z - mob_pos.z;
            let sd = xd.hypot(zd);
            if zd.abs() > 1.0e-5 || xd.abs() > 1.0e-5 {
                let y_rot_d = zd.atan2(xd).to_degrees() as f32 - 90.0;
                *head_yaw = rotate_towards(*head_yaw, y_rot_d, self.y_max_rot_speed);
            }
            if yd.abs() > 1.0e-5 || sd.abs() > 1.0e-5 {
                let x_rot_d = -(yd.atan2(sd).to_degrees() as f32);
                *pitch = rotate_towards(*pitch, x_rot_d, self.x_max_rot_angle);
            }
        } else {
            *head_yaw = rotate_towards(*head_yaw, body_yaw, 10.0);
        }
        if !nav_done {
            *head_yaw = rotate_if_necessary(*head_yaw, body_yaw, max_head_y_rot);
        }
    }

    /// Paper `SmoothSwimmingLookControl.tick`: applies `+20°` yaw and `+10°` pitch tilt while
    /// looking, decays pitch at `5°/tick` when idle, and turns `body_yaw` by `±4°/tick` once
    /// head yaw exceeds `max_y_rot_from_center`.
    #[allow(clippy::too_many_arguments)]
    pub fn tick_smooth_swimming(
        &mut self,
        mob_pos: Vec3,
        mob_eye_y: f64,
        nav_done: bool,
        max_y_rot_from_center: f32,
        body_yaw: &mut f32,
        head_yaw: &mut f32,
        pitch: &mut f32,
    ) {
        if self.look_at_cooldown > 0 {
            self.look_at_cooldown -= 1;
            let xd = self.wanted.x - mob_pos.x;
            let yd = self.wanted.y - mob_eye_y;
            let zd = self.wanted.z - mob_pos.z;
            let sd = xd.hypot(zd);
            if zd.abs() > 1.0e-5 || xd.abs() > 1.0e-5 {
                let y_rot_d = zd.atan2(xd).to_degrees() as f32 - 90.0;
                *head_yaw = rotate_towards(*head_yaw, y_rot_d + 20.0, self.y_max_rot_speed);
            }
            if yd.abs() > 1.0e-5 || sd.abs() > 1.0e-5 {
                let x_rot_d = -(yd.atan2(sd).to_degrees() as f32);
                *pitch = rotate_towards(*pitch, x_rot_d + 10.0, self.x_max_rot_angle);
            }
        } else {
            if nav_done {
                *pitch = rotate_towards(*pitch, 0.0, 5.0);
            }
            *head_yaw = rotate_towards(*head_yaw, *body_yaw, self.y_max_rot_speed);
        }
        let head_diff = wrap_degrees(*head_yaw - *body_yaw);
        if head_diff < -max_y_rot_from_center {
            *body_yaw -= 4.0;
        } else if head_diff > max_y_rot_from_center {
            *body_yaw += 4.0;
        }
    }
}

/// Paper `net.minecraft.world.entity.ai.control.BodyRotationControl`: couples `yBodyRot` to
/// movement direction and gradually turns the body to face the head after 10 stationary ticks.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BodyRotationControl {
    pub head_stable_time: u16,
    pub last_stable_head_yaw: f32,
}

impl BodyRotationControl {
    const HEAD_STABLE_ANGLE: f32 = 15.0;
    const DELAY_UNTIL_FACING_FORWARD: u16 = 10;
    const FACE_FORWARD_TICKS: f32 = 10.0;

    pub fn tick(
        &mut self,
        moved_dist_sq: f64,
        carrying_mob_passenger: bool,
        yaw: f32,
        body_yaw: &mut f32,
        head_yaw: &mut f32,
        max_head_y_rot: f32,
    ) {
        if moved_dist_sq > MoveControl::MIN_SPEED_SQR {
            *body_yaw = yaw;
            *head_yaw = rotate_if_necessary(*head_yaw, *body_yaw, max_head_y_rot);
            self.last_stable_head_yaw = *head_yaw;
            self.head_stable_time = 0;
        } else if !carrying_mob_passenger {
            if (*head_yaw - self.last_stable_head_yaw).abs() > Self::HEAD_STABLE_ANGLE {
                self.head_stable_time = 0;
                self.last_stable_head_yaw = *head_yaw;
                *body_yaw = rotate_if_necessary(*body_yaw, *head_yaw, max_head_y_rot);
            } else {
                self.head_stable_time = self.head_stable_time.saturating_add(1);
                if self.head_stable_time > Self::DELAY_UNTIL_FACING_FORWARD {
                    let elapsed =
                        f32::from(self.head_stable_time - Self::DELAY_UNTIL_FACING_FORWARD);
                    let fraction = (elapsed / Self::FACE_FORWARD_TICKS).clamp(0.0, 1.0);
                    let remaining = max_head_y_rot * (1.0 - fraction);
                    *body_yaw = rotate_if_necessary(*body_yaw, *head_yaw, remaining);
                }
            }
        }
    }
}

/// Paper `net.minecraft.world.entity.ai.control.JumpControl`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JumpControl {
    pub jump: bool,
}

impl JumpControl {
    pub fn jump(&mut self) {
        self.jump = true;
    }

    pub fn clear(&mut self) {
        self.jump = false;
    }

    pub fn tick(&mut self) -> bool {
        std::mem::take(&mut self.jump)
    }
}

/// Combined movement, look, jump, and body-rotation controllers mounted on every mob
/// (`Mob.{move,look,jump,bodyRotation}Control`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MobControls {
    pub move_control: MoveControl,
    pub look_control: LookControl,
    pub jump_control: JumpControl,
    pub body_control: BodyRotationControl,
    /// Independent body yaw (`LivingEntity.yBodyRot`).
    pub body_yaw: f32,
    /// Independent head yaw (`LivingEntity.yHeadRot`), synced via `PLAY_CB_ROTATE_HEAD`.
    pub head_yaw: f32,
    /// Set by `FlyingMoveControl` while actively steering in flight.
    pub no_gravity: bool,
}

impl MobControls {
    pub fn reset_inputs(&mut self) {
        self.move_control.set_wait();
        self.look_control.clear();
        self.jump_control.clear();
    }
}

/// Paper `TargetGoal` 3-state reachability cache (`EMPTY_REACH_CACHE = 0`, `CAN_REACH_CACHE = 1`,
/// `CANT_REACH_CACHE = 2`) with `reducedTickDelay(10 + random.nextInt(5))` expiry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TargetReachCache {
    target: Option<crate::entity::EntityId>,
    state: u8,
    remaining_passes: u8,
}

impl TargetReachCache {
    pub const EMPTY: u8 = 0;
    pub const CAN_REACH: u8 = 1;
    pub const CANT_REACH: u8 = 2;

    /// Paper `TargetGoal.start()`: resets cached reachability state and countdown.
    pub fn reset(&mut self) {
        self.state = Self::EMPTY;
        self.remaining_passes = 0;
    }

    pub(crate) fn select_target(&mut self, id: crate::entity::EntityId) {
        if self.target != Some(id) {
            self.reset();
            self.target = Some(id);
        }
    }

    pub fn cached_state(&self) -> u8 {
        self.state
    }

    pub fn remaining_passes(&self) -> u8 {
        self.remaining_passes
    }

    /// Paper `TargetGoal.canReach` endpoint check: horizontal squared distance `<= 2.25` blocks.
    pub fn endpoint_reaches(end_node: BlockPos, target_block: BlockPos) -> bool {
        let dx = i64::from(end_node.x - target_block.x);
        let dz = i64::from(end_node.z - target_block.z);
        (dx * dx + dz * dz) as f64 <= 2.25
    }

    /// Paper `TargetGoal.canAttack` reachability gate when `mustReach == true`.
    /// `next_random_0_to_4` supplies `mob.getRandom().nextInt(5)` only when a cache miss runs `probe`.
    pub fn check(
        &mut self,
        next_random_0_to_4: impl FnOnce() -> u32,
        probe: impl FnOnce() -> Option<BlockPos>,
        target_block: BlockPos,
    ) -> bool {
        self.remaining_passes = self.remaining_passes.saturating_sub(1);
        if self.remaining_passes == 0 {
            self.state = Self::EMPTY;
        }
        if self.state == Self::EMPTY {
            self.remaining_passes = reduced_tick_delay(10 + (next_random_0_to_4() % 5)) as u8;
            let reachable =
                probe().is_some_and(|end_node| Self::endpoint_reaches(end_node, target_block));
            self.state = if reachable {
                Self::CAN_REACH
            } else {
                Self::CANT_REACH
            };
        }
        self.state != Self::CANT_REACH
    }
}

/// Paper `net.minecraft.world.entity.ai.sensing.Sensing`: per-mob per-tick line-of-sight cache
/// cleared at the start of `Mob.serverAiStep`.
#[derive(Debug, Default)]
pub struct MobSensing {
    seen: Vec<crate::entity::EntityId>,
    unseen: Vec<crate::entity::EntityId>,
}

impl MobSensing {
    pub fn tick(&mut self) {
        self.seen.clear();
        self.unseen.clear();
    }

    pub fn has_line_of_sight(
        &mut self,
        target_id: crate::entity::EntityId,
        check: impl FnOnce() -> bool,
    ) -> bool {
        if self.seen.contains(&target_id) {
            return true;
        }
        if self.unseen.contains(&target_id) {
            return false;
        }
        let visible = check();
        if visible {
            self.seen.push(target_id);
        } else {
            self.unseen.push(target_id);
        }
        visible
    }
}

/// Runtime record of a door approached while following a path.
#[derive(Debug, Clone, Copy)]
pub struct DoorVisit {
    pub pos: BlockPos,
    pub approach: Vec3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Node {
    pos: BlockPos,
    g_cost: i32,
    f_cost: i32,
}

impl Ord for Node {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .f_cost
            .cmp(&self.f_cost)
            .then_with(|| other.g_cost.cmp(&self.g_cost))
    }
}

impl PartialOrd for Node {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn manhattan(a: BlockPos, b: BlockPos) -> i32 {
    (a.x - b.x).abs() + (a.y - b.y).abs() + (a.z - b.z).abs()
}

/// Computes a shortest walkable grid path from `start` to `goal` using A* search
/// (cardinal steps with +/-1 Y step-up/step-down). `is_walkable(pos)` should return `true`
/// when `pos` and `pos + (0, 1, 0)` are passable and `pos + (0, -1, 0)` is solid.
pub fn find_path<F>(
    start: BlockPos,
    goal: BlockPos,
    max_expanded: usize,
    mut is_walkable: F,
) -> Option<Vec<BlockPos>>
where
    F: FnMut(BlockPos) -> bool,
{
    find_path_with_vertical(start, goal, max_expanded, false, &mut is_walkable)
}

/// A* variant for swimming and flying mobs that can change height in place.
pub fn find_path_with_vertical<F>(
    start: BlockPos,
    goal: BlockPos,
    max_expanded: usize,
    allow_vertical: bool,
    mut is_walkable: F,
) -> Option<Vec<BlockPos>>
where
    F: FnMut(BlockPos) -> bool,
{
    find_path_with_cost(start, goal, max_expanded, allow_vertical, |p| {
        is_walkable(p).then_some(1)
    })
}

/// A* over passable nodes with an integer traversal cost of at least one per node.
/// `None` blocks a node. Extra costs model Paper's nonnegative `PathType` malus.
pub fn find_path_with_cost<F>(
    start: BlockPos,
    goal: BlockPos,
    max_expanded: usize,
    allow_vertical: bool,
    node_cost: F,
) -> Option<Vec<BlockPos>>
where
    F: FnMut(BlockPos) -> Option<i32>,
{
    find_path_with_neighbors(start, goal, max_expanded, node_cost, |current, out| {
        for dir in [
            Direction::North,
            Direction::South,
            Direction::West,
            Direction::East,
        ] {
            let base = current.relative(dir);
            for dy in [0, 1, -1] {
                out.push(base.offset(0, dy, 0));
            }
        }
        if allow_vertical {
            out.push(current.offset(0, -1, 0));
            out.push(current.offset(0, 1, 0));
        }
    })
}

struct Visit {
    parent: BlockPos,
    cost: i32,
}

/// Reusable scratch buffers for repeated A* pathfinding searches on a single tick thread.
#[derive(Default)]
pub struct PathScratch {
    open: BinaryHeap<Node>,
    visited: HashMap<BlockPos, Visit>,
    adjacent: Vec<BlockPos>,
}

/// A* with shared mutable search context and reusable scratch buffers so `node_cost` and
/// `neighbors` can share block/height caches without re-allocating search maps per call.
pub fn find_path_with_context<C, F, N>(
    start: BlockPos,
    goal: BlockPos,
    max_expanded: usize,
    ctx: &mut C,
    scratch: &mut PathScratch,
    mut node_cost: F,
    mut neighbors: N,
) -> Option<Vec<BlockPos>>
where
    F: FnMut(&mut C, BlockPos) -> Option<i32>,
    N: FnMut(&mut C, BlockPos, &mut Vec<BlockPos>),
{
    if start == goal {
        return Some(Vec::new());
    }

    scratch.open.clear();
    scratch.visited.clear();
    scratch.visited.insert(
        start,
        Visit {
            parent: start,
            cost: 0,
        },
    );
    scratch.open.push(Node {
        pos: start,
        g_cost: 0,
        f_cost: manhattan(start, goal),
    });

    let mut expanded = 0usize;
    while let Some(current) = scratch.open.pop() {
        if current.pos == goal {
            let mut path = Vec::new();
            let mut cur = goal;
            while cur != start {
                path.push(cur);
                cur = scratch.visited.get(&cur)?.parent;
            }
            path.reverse();
            return Some(path);
        }

        expanded += 1;
        if expanded > max_expanded {
            return None;
        }

        if current.g_cost > scratch.visited[&current.pos].cost {
            continue;
        }

        scratch.adjacent.clear();
        neighbors(ctx, current.pos, &mut scratch.adjacent);
        for i in 0..scratch.adjacent.len() {
            let next = scratch.adjacent[i];
            let Some(cost) = node_cost(ctx, next) else {
                continue;
            };
            let vertical_cost = (next.y - current.pos.y).abs();
            let tentative_g = current.g_cost + cost.max(1) + vertical_cost;
            let visit = scratch.visited.entry(next).or_insert(Visit {
                parent: current.pos,
                cost: i32::MAX,
            });
            if tentative_g < visit.cost {
                *visit = Visit {
                    parent: current.pos,
                    cost: tentative_g,
                };
                scratch.open.push(Node {
                    pos: next,
                    g_cost: tentative_g,
                    f_cost: tentative_g + manhattan(next, goal),
                });
            }
        }
    }

    None
}

/// A* with a navigator-supplied neighbor set (ground, swimming, and flying differ).
pub fn find_path_with_neighbors<F, N>(
    start: BlockPos,
    goal: BlockPos,
    max_expanded: usize,
    mut node_cost: F,
    mut neighbors: N,
) -> Option<Vec<BlockPos>>
where
    F: FnMut(BlockPos) -> Option<i32>,
    N: FnMut(BlockPos, &mut Vec<BlockPos>),
{
    let mut scratch = PathScratch::default();
    find_path_with_context(
        start,
        goal,
        max_expanded,
        &mut (),
        &mut scratch,
        |_, pos| node_cost(pos),
        |_, pos, out| neighbors(pos, out),
    )
}

/// Paper `PathFinder.FUDGING` heuristic multiplier (`1.5F`).
pub const PAPER_PATH_FUDGING: f32 = 1.5;

/// Single node in a reconstructed Paper `Path`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaperPathNode {
    pub pos: BlockPos,
    pub path_type: u8,
    pub cost_malus: f32,
}

/// Reconstructed Paper `Path` including start node, target position, and `reached` flag.
#[derive(Debug, Clone, PartialEq)]
pub struct PaperPath {
    pub nodes: Vec<PaperPathNode>,
    pub target: BlockPos,
    pub reached: bool,
    pub dist_to_target: f32,
}

impl PaperPath {
    /// Paper `Path.getEntityPosAtNode(entity, index)`: aligns mobs with `bb_width >= 1.0` to
    /// integer grid corners (`+1.0`) and narrow mobs (`bb_width < 1.0`) to block centers (`+0.5`).
    pub fn entity_pos_at_node(bb_width: f64, pos: BlockPos) -> Vec3 {
        let offset = ((bb_width + 1.0).floor() as i32) as f64 * 0.5;
        Vec3::new(
            f64::from(pos.x) + offset,
            f64::from(pos.y),
            f64::from(pos.z) + offset,
        )
    }

    pub fn end_pos(&self) -> Option<BlockPos> {
        self.nodes.last().map(|n| n.pos)
    }
}

/// Candidate neighbor emitted by a `NodeEvaluator` during Paper A* expansion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaperNeighbor {
    pub pos: BlockPos,
    pub path_type: u8,
    pub cost_malus: f32,
}

#[derive(Debug, Clone, Copy)]
struct PaperArenaNode {
    pos: BlockPos,
    path_type: u8,
    cost_malus: f32,
    g: f32,
    h: f32,
    f: f32,
    walked_distance: f32,
    came_from: u32,
    heap_idx: i32,
    closed: bool,
}

/// Paper `net.minecraft.world.level.pathfinder.BinaryHeap` indexed min-heap over arena node IDs.
#[derive(Default)]
struct PaperBinaryHeap {
    heap: Vec<u32>,
}

impl PaperBinaryHeap {
    fn clear(&mut self) {
        self.heap.clear();
    }

    fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    fn insert(&mut self, node_id: u32, nodes: &mut [PaperArenaNode]) {
        let idx = self.heap.len();
        self.heap.push(node_id);
        nodes[node_id as usize].heap_idx = idx as i32;
        self.up_heap(idx, nodes);
    }

    fn pop(&mut self, nodes: &mut [PaperArenaNode]) -> u32 {
        let popped = self.heap[0];
        let last = self.heap.pop().unwrap();
        if !self.heap.is_empty() {
            self.heap[0] = last;
            nodes[last as usize].heap_idx = 0;
            self.down_heap(0, nodes);
        }
        nodes[popped as usize].heap_idx = -1;
        popped
    }

    fn change_cost(&mut self, node_id: u32, new_cost: f32, nodes: &mut [PaperArenaNode]) {
        let old_cost = nodes[node_id as usize].f;
        let idx = nodes[node_id as usize].heap_idx as usize;
        nodes[node_id as usize].f = new_cost;
        if new_cost < old_cost {
            self.up_heap(idx, nodes);
        } else {
            self.down_heap(idx, nodes);
        }
    }

    fn up_heap(&mut self, mut idx: usize, nodes: &mut [PaperArenaNode]) {
        let node_id = self.heap[idx];
        let cost = nodes[node_id as usize].f;
        while idx > 0 {
            let parent_idx = (idx - 1) >> 1;
            let parent_id = self.heap[parent_idx];
            if cost >= nodes[parent_id as usize].f {
                break;
            }
            self.heap[idx] = parent_id;
            nodes[parent_id as usize].heap_idx = idx as i32;
            idx = parent_idx;
        }
        self.heap[idx] = node_id;
        nodes[node_id as usize].heap_idx = idx as i32;
    }

    fn down_heap(&mut self, mut idx: usize, nodes: &mut [PaperArenaNode]) {
        let node_id = self.heap[idx];
        let cost = nodes[node_id as usize].f;
        let len = self.heap.len();
        loop {
            let left_idx = 1 + (idx << 1);
            let right_idx = left_idx + 1;
            if left_idx >= len {
                break;
            }
            let left_id = self.heap[left_idx];
            let left_cost = nodes[left_id as usize].f;
            let (right_id, right_cost) = if right_idx >= len {
                (u32::MAX, f32::INFINITY)
            } else {
                let id = self.heap[right_idx];
                (id, nodes[id as usize].f)
            };
            if left_cost < right_cost {
                if left_cost >= cost {
                    break;
                }
                self.heap[idx] = left_id;
                nodes[left_id as usize].heap_idx = idx as i32;
                idx = left_idx;
            } else {
                if right_cost >= cost {
                    break;
                }
                self.heap[idx] = right_id;
                nodes[right_id as usize].heap_idx = idx as i32;
                idx = right_idx;
            }
        }
        self.heap[idx] = node_id;
        nodes[node_id as usize].heap_idx = idx as i32;
    }
}

/// Reusable scratch buffers for `paper_find_path` (zero heap allocations across searches).
#[derive(Default)]
pub struct PaperPathScratch {
    open: PaperBinaryHeap,
    nodes: Vec<PaperArenaNode>,
    index: HashMap<BlockPos, u32>,
    neighbors: Vec<PaperNeighbor>,
}

impl PaperPathScratch {
    fn clear(&mut self) {
        self.open.clear();
        self.nodes.clear();
        self.index.clear();
        self.neighbors.clear();
    }

    fn get_or_create(&mut self, pos: BlockPos, path_type: u8, cost_malus: f32) -> u32 {
        if let Some(&id) = self.index.get(&pos) {
            let node = &mut self.nodes[id as usize];
            node.path_type = path_type;
            node.cost_malus = node.cost_malus.max(cost_malus);
            return id;
        }
        let id = self.nodes.len() as u32;
        self.nodes.push(PaperArenaNode {
            pos,
            path_type,
            cost_malus,
            g: 0.0,
            h: 0.0,
            f: 0.0,
            walked_distance: 0.0,
            came_from: u32::MAX,
            heap_idx: -1,
            closed: false,
        });
        self.index.insert(pos, id);
        id
    }
}

#[inline]
fn node_euclidean_f32(a: BlockPos, b: BlockPos) -> f32 {
    let xd = (b.x - a.x) as f32;
    let yd = (b.y - a.y) as f32;
    let zd = (b.z - a.z) as f32;
    (xd * xd + yd * yd + zd * zd).sqrt()
}

#[inline]
fn node_manhattan_f32(a: BlockPos, b: BlockPos) -> f32 {
    ((b.x - a.x).abs() + (b.y - a.y).abs() + (b.z - a.z).abs()) as f32
}

/// Paper `PathFinder.findPath` implementation: Euclidean `f32` costs, `FUDGING = 1.5`,
/// `walkedDistance < maxPathLength`, `reachRange` Manhattan target check, and closest-node
/// partial-path reconstruction when targets are unreachable or `max_visited_nodes` is hit.
#[allow(clippy::too_many_arguments)]
pub fn paper_find_path<C, N>(
    start: BlockPos,
    start_type: u8,
    start_malus: f32,
    targets: &[BlockPos],
    max_path_length: f32,
    reach_range: i32,
    max_visited_nodes: usize,
    ctx: &mut C,
    scratch: &mut PaperPathScratch,
    mut expand_neighbors: N,
) -> Option<PaperPath>
where
    N: FnMut(&mut C, BlockPos, u8, f32, &mut Vec<PaperNeighbor>),
{
    if targets.is_empty() {
        return None;
    }

    struct TargetState {
        pos: BlockPos,
        best_h: f32,
        best_node: u32,
        reached: bool,
    }

    scratch.clear();
    let from_id = scratch.get_or_create(start, start_type, start_malus);

    let mut target_states: Vec<TargetState> = targets
        .iter()
        .map(|&pos| TargetState {
            pos,
            best_h: f32::MAX,
            best_node: from_id,
            reached: false,
        })
        .collect();

    let update_best_h = |node_id: u32, pos: BlockPos, states: &mut [TargetState]| -> f32 {
        let mut best_h = f32::MAX;
        for target in states.iter_mut() {
            let h = node_euclidean_f32(pos, target.pos);
            if h < target.best_h {
                target.best_h = h;
                target.best_node = node_id;
            }
            best_h = best_h.min(h);
        }
        best_h
    };

    let start_h = update_best_h(from_id, start, &mut target_states);
    {
        let from = &mut scratch.nodes[from_id as usize];
        from.g = 0.0;
        from.h = start_h;
        from.f = start_h;
    }
    scratch.open.insert(from_id, &mut scratch.nodes);

    let mut count = 0usize;
    let mut any_reached = false;
    let reach_range_f = reach_range as f32;

    while !scratch.open.is_empty() {
        count += 1;
        if count >= max_visited_nodes {
            break;
        }
        let current_id = scratch.open.pop(&mut scratch.nodes);
        scratch.nodes[current_id as usize].closed = true;
        let current = scratch.nodes[current_id as usize];

        for target in &mut target_states {
            if node_manhattan_f32(current.pos, target.pos) <= reach_range_f {
                target.reached = true;
                any_reached = true;
            }
        }
        if any_reached {
            break;
        }

        if node_euclidean_f32(current.pos, start) < max_path_length {
            scratch.neighbors.clear();
            expand_neighbors(
                ctx,
                current.pos,
                current.path_type,
                current.cost_malus,
                &mut scratch.neighbors,
            );
            let neighbor_len = scratch.neighbors.len();
            for i in 0..neighbor_len {
                let nb = scratch.neighbors[i];
                let neighbor_id = scratch.get_or_create(nb.pos, nb.path_type, nb.cost_malus);
                if scratch.nodes[neighbor_id as usize].closed {
                    continue;
                }
                let distance = node_euclidean_f32(current.pos, nb.pos);
                let walked_distance = current.walked_distance + distance;
                let neighbor_malus = scratch.nodes[neighbor_id as usize].cost_malus;
                let tentative_g = current.g + distance + neighbor_malus;
                scratch.nodes[neighbor_id as usize].walked_distance = walked_distance;
                let in_open = scratch.nodes[neighbor_id as usize].heap_idx >= 0;
                if walked_distance < max_path_length
                    && (!in_open || tentative_g < scratch.nodes[neighbor_id as usize].g)
                {
                    let h =
                        update_best_h(neighbor_id, nb.pos, &mut target_states) * PAPER_PATH_FUDGING;
                    {
                        let node = &mut scratch.nodes[neighbor_id as usize];
                        node.came_from = current_id;
                        node.g = tentative_g;
                        node.h = h;
                    }
                    if in_open {
                        scratch
                            .open
                            .change_cost(neighbor_id, tentative_g + h, &mut scratch.nodes);
                    } else {
                        scratch.nodes[neighbor_id as usize].f = tentative_g + h;
                        scratch.open.insert(neighbor_id, &mut scratch.nodes);
                    }
                }
            }
        }
    }

    let mut best: Option<PaperPath> = None;
    for target in &target_states {
        if any_reached && !target.reached {
            continue;
        }
        let mut nodes = Vec::new();
        let mut cur = target.best_node;
        while cur != u32::MAX {
            let n = scratch.nodes[cur as usize];
            nodes.push(PaperPathNode {
                pos: n.pos,
                path_type: n.path_type,
                cost_malus: n.cost_malus,
            });
            cur = n.came_from;
        }
        nodes.reverse();
        let dist_to_target = nodes
            .last()
            .map_or(f32::MAX, |n| node_manhattan_f32(n.pos, target.pos));
        let candidate = PaperPath {
            nodes,
            target: target.pos,
            reached: any_reached,
            dist_to_target,
        };
        let better = match &best {
            None => true,
            Some(prev) => {
                if any_reached {
                    candidate.nodes.len() < prev.nodes.len()
                } else {
                    candidate
                        .dist_to_target
                        .total_cmp(&prev.dist_to_target)
                        .then_with(|| candidate.nodes.len().cmp(&prev.nodes.len()))
                        == Ordering::Less
                }
            }
        };
        if better {
            best = Some(candidate);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_spawn_eggs_resolve_registered_and_persistable_species() {
        use crate::core::{GameRegistries, Identifier};
        let regs = GameRegistries::global();
        let mut count = 0;
        for (_, item, _) in regs.items.iter() {
            let name = item.to_string();
            if !name.ends_with("_spawn_egg") {
                continue;
            }
            let kind = MobKind::from_spawn_egg(&name).unwrap_or_else(|| panic!("{name}"));
            let entity = kind.entity_type_name();
            assert!(
                regs.entity_types
                    .id_of(&Identifier::parse(entity).unwrap())
                    .is_some(),
                "{entity}"
            );
            assert_eq!(MobKind::from_saved_name(entity), Some(kind));
            assert_eq!(entity, name.strip_suffix("_spawn_egg").unwrap());
            count += 1;
        }
        assert_eq!(count, SPAWN_EGGS.len());
    }

    #[test]
    fn navigation_stuck_clears_a_stalled_path() {
        let mut nav = crate::entity::MobNavigation::default();
        let waypoint = BlockPos::new(4, 64, 0);
        nav.path = vec![waypoint];
        let pos = Vec3::new(0.5, 64.0, 0.5);
        for _ in 0..100 {
            assert!(!nav.navigation_stuck(pos, 0.23, waypoint));
        }
        assert!(nav.navigation_stuck(pos, 0.23, waypoint));
        assert!(nav.path.is_empty());
        assert_eq!(nav.repath_cooldown, 0);
    }

    #[test]
    fn navigation_progress_prevents_false_stuck_detection() {
        let mut nav = crate::entity::MobNavigation::default();
        let waypoint = BlockPos::new(30, 64, 0);
        nav.path = vec![waypoint];
        for tick in 0..=100 {
            let pos = Vec3::new(0.5 + f64::from(tick) * 0.03, 64.0, 0.5);
            assert!(!nav.navigation_stuck(pos, 0.23, waypoint));
        }
        assert_eq!(nav.path, vec![waypoint]);
    }

    #[test]
    fn astar_navigates_around_wall() {
        // Wall blocking x = 2 for z in 0..=2 at y = 0
        let path = find_path(BlockPos::new(0, 0, 1), BlockPos::new(4, 0, 1), 256, |p| {
            p.y == 0 && !(p.x == 2 && (0..=2).contains(&p.z))
        })
        .expect("path around wall should exist");

        assert_eq!(*path.last().unwrap(), BlockPos::new(4, 0, 1));
        assert!(path.iter().all(|p| !(p.x == 2 && (0..=2).contains(&p.z))));
        // Shortest detour goes around z=-1 or z=3 (8 steps total)
        assert_eq!(path.len(), 8);
    }

    #[test]
    fn astar_rejects_blocked_goal() {
        let start = BlockPos::new(0, 0, 0);
        let blocked = BlockPos::new(3, 0, 0);
        assert!(find_path(start, blocked, 128, |p| p.y == 0 && p != blocked).is_none());
    }

    #[test]
    fn flying_path_can_ascend_in_place() {
        let start = BlockPos::new(0, 0, 0);
        let above = BlockPos::new(0, 3, 0);
        let path = find_path_with_vertical(start, above, 16, true, |p| p.x == 0 && p.z == 0)
            .expect("vertical air path");
        assert_eq!(
            path,
            vec![BlockPos::new(0, 1, 0), BlockPos::new(0, 2, 0), above]
        );
    }

    #[test]
    fn weighted_path_avoids_expensive_water() {
        let start = BlockPos::new(0, 0, 0);
        let goal = BlockPos::new(4, 0, 0);
        let path = find_path_with_cost(start, goal, 128, false, |p| {
            (p.y == 0 && (-2..=2).contains(&p.z) && (0..=4).contains(&p.x))
                .then_some(if p.x == 2 && p.z == 0 { 9 } else { 1 })
        })
        .expect("dry detour");
        assert!(!path.contains(&BlockPos::new(2, 0, 0)));
        assert_eq!(*path.last().unwrap(), goal);
    }

    #[test]
    fn inline_goals_keep_start_and_stop_order_at_full_capacity() {
        use MobGoal::*;
        let goals = [
            Panic,
            RandomStroll,
            Breed,
            TemptStick,
            TemptFood,
            FollowOwner,
            AvoidEntity(AvoidSpecies::Ocelot),
            AvoidEntity(AvoidSpecies::Cat),
            MeleeChase,
            RangedBow,
            CreeperSwell,
            EndermanAnger,
            NetherMob,
        ];
        let definitions: [GoalDefinition<MobGoal>; 13] =
            std::array::from_fn(|slot| GoalDefinition {
                slot: slot as u8,
                goal: goals[slot],
                priority: 1,
                flags: 0,
                interruptible: true,
            });
        let mut selector = GoalSelector::default();
        assert!(selector.running.len() >= goals.len());
        assert_eq!(
            selector.update(&definitions, |_| true, |_| true).started,
            (0u8..13).collect::<Vec<_>>()
        );
        assert_eq!(
            selector
                .update(
                    &definitions,
                    |_| false,
                    |d| d.goal != Panic && d.goal != RangedBow
                )
                .stopped,
            [0u8, 9u8]
        );
        assert_eq!(
            selector.update(&definitions, |_| true, |_| true).started,
            [0u8, 9u8]
        );
        assert_eq!(
            selector.stop_all().stopped,
            [1u8, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 0, 9]
        );
        assert!(selector.stop_all().stopped.is_empty());
        assert_eq!(size_of::<MobGoal>(), 1);
        assert!(size_of::<GoalSelector>() <= 16);
        assert!(size_of::<crate::entity::MobCore>() <= 40);
    }

    #[test]
    fn follow_ranges_match_patched_paper() {
        let ranges = include_str!("../../tests/fixtures/ai/follow_ranges.txt");
        assert_eq!(ranges.lines().count(), 90);
        for row in ranges.lines() {
            let (name, range) = row.split_once(' ').unwrap();
            let expected = range.parse::<f64>().unwrap();
            assert_eq!(MobKind::base_follow_range(name), expected, "{name}");
            let kind = MobKind::by_name(name).unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(kind.follow_range(), expected, "{name}");
        }
    }

    fn goal_manifest_name(goal: MobGoal) -> &'static str {
        match goal {
            MobGoal::BreakDoor => "BreakDoor",
            MobGoal::SpearUse => "SpearUse",
            MobGoal::AttackTurtleEgg => "AttackTurtleEgg",
            MobGoal::MoveThroughVillage => "MoveThroughVillage",

            MobGoal::RestrictSun => "RestrictSun",
            MobGoal::FleeSun => "FleeSun",

            MobGoal::LookAtPlayer => "LookAtPlayer",
            MobGoal::RandomLookAround => "RandomLookAround",
            MobGoal::EatBlock => "EatBlock",

            MobGoal::Float => "Float",
            MobGoal::CubeMobAttack => "CubeMobAttack",
            MobGoal::CubeMobFloat => "CubeMobFloat",
            MobGoal::CubeMobRandomDirection => "CubeMobRandomDirection",
            MobGoal::CubeMobKeepOnJumping => "CubeMobKeepOnJumping",
            MobGoal::SulfurCubeTempt => "SulfurCubeTempt",
            MobGoal::SulfurCubeSearchForItems => "SulfurCubeSearchForItems",
            MobGoal::ClimbPowderSnow => "ClimbPowderSnow",
            MobGoal::RunWild => "RunWild",
            MobGoal::RandomStand => "RandomStand",
            MobGoal::SkeletonTrap => "SkeletonTrap",
            MobGoal::Caravan => "Caravan",
            MobGoal::LlamaSpit => "LlamaSpit",
            MobGoal::TraderPanic => "TraderPanic",
            MobGoal::Faceplant => "Faceplant",
            MobGoal::StalkPrey => "StalkPrey",
            MobGoal::FoxPounce => "FoxPounce",
            MobGoal::FoxVillage => "FoxVillage",
            MobGoal::FoxBerries => "FoxBerries",
            MobGoal::FoxItems => "FoxItems",
            MobGoal::Perch => "Perch",
            MobGoal::EnterHive => "EnterHive",
            MobGoal::ValidateHive => "ValidateHive",
            MobGoal::ValidateFlower => "ValidateFlower",
            MobGoal::Pollinate => "Pollinate",
            MobGoal::LocateHive => "LocateHive",
            MobGoal::GoToHive => "GoToHive",
            MobGoal::GoToFlower => "GoToFlower",
            MobGoal::GrowCrop => "GrowCrop",
            MobGoal::SquidRandom => "SquidRandom",
            MobGoal::SquidFlee => "SquidFlee",
            MobGoal::BreathAir => "BreathAir",
            MobGoal::FindWater => "FindWater",
            MobGoal::DolphinTreasure => "DolphinTreasure",
            MobGoal::SwimWithPlayer => "SwimWithPlayer",
            MobGoal::DolphinJump => "DolphinJump",
            MobGoal::DolphinItem => "DolphinItem",
            MobGoal::DolphinPlay => "DolphinPlay",
            MobGoal::FollowBoat => "FollowBoat",
            MobGoal::FollowNautilus => "FollowNautilus",
            MobGoal::AvoidGuardian => "AvoidGuardian",
            MobGoal::FollowFlockLeader => "FollowFlockLeader",
            MobGoal::FishSwim => "FishSwim",
            MobGoal::PufferfishPuff => "PufferfishPuff",
            MobGoal::BeeWander => "BeeWander",
            MobGoal::FoxSleep => "FoxSleep",
            MobGoal::GoToLava => "GoToLava",
            MobGoal::TurtleLayEgg => "TurtleLayEgg",
            MobGoal::TurtleWater => "TurtleWater",
            MobGoal::TurtleHome => "TurtleHome",
            MobGoal::TurtleTravel => "TurtleTravel",
            MobGoal::BlazeAttack => "BlazeAttack",
            MobGoal::GhastLook => "GhastLook",
            MobGoal::GhastFloat => "GhastFloat",
            MobGoal::GhastShoot => "GhastShoot",
            MobGoal::GuardianBeam => "GuardianBeam",
            MobGoal::GuardianHome => "GuardianHome",
            MobGoal::LookAtGuardian => "LookAtGuardian",
            MobGoal::LookAtStrider => "LookAtStrider",
            MobGoal::RaidGarden => "RaidGarden",
            MobGoal::PandaSit => "PandaSit",
            MobGoal::PandaLieOnBack => "PandaLieOnBack",
            MobGoal::PandaSneeze => "PandaSneeze",
            MobGoal::PandaRoll => "PandaRoll",
            MobGoal::SilverfishWakeUpFriends => "SilverfishWakeUpFriends",
            MobGoal::SilverfishMergeWithStone => "SilverfishMergeWithStone",
            MobGoal::DrownedGoToWater => "DrownedGoToWater",
            MobGoal::DrownedTridentAttack => "DrownedTridentAttack",
            MobGoal::DrownedGoToBeach => "DrownedGoToBeach",
            MobGoal::DrownedSwimUp => "DrownedSwimUp",
            MobGoal::EndermanFreezeWhenLookedAt => "EndermanFreezeWhenLookedAt",
            MobGoal::EndermanLeaveBlock => "EndermanLeaveBlock",
            MobGoal::EndermanTakeBlock => "EndermanTakeBlock",
            MobGoal::PhantomAttackStrategy => "PhantomAttackStrategyGoal",
            MobGoal::PhantomSweepAttack => "PhantomSweepAttackGoal",
            MobGoal::PhantomCircleAroundAnchor => "PhantomCircleAroundAnchorGoal",
            MobGoal::LeapAtTarget => "LeapAtTarget",
            MobGoal::FollowParent => "FollowParent",
            MobGoal::RandomStroll => "RandomStroll",
            MobGoal::Panic => "Panic",
            MobGoal::Breed => "Breed",
            MobGoal::TemptStick => "TemptStick",
            MobGoal::TemptFood => "TemptFood",
            MobGoal::Beg => "Beg",
            MobGoal::LandOnShoulder => "LandOnShoulder",
            MobGoal::FollowMob => "FollowMob",
            MobGoal::SitWhenOrdered => "SitWhenOrdered",
            MobGoal::CatRelaxOnOwner => "CatRelaxOnOwner",
            MobGoal::CatLieOnBlock => "CatLieOnBlock",
            MobGoal::CatSitOnBlock => "CatSitOnBlock",
            MobGoal::FollowOwner => "FollowOwner",
            MobGoal::AvoidEntity(AvoidSpecies::Ocelot) => "AvoidOcelot",
            MobGoal::AvoidEntity(AvoidSpecies::Cat) => "AvoidCat",
            MobGoal::AvoidEntity(AvoidSpecies::Monster) => "AvoidMonster",
            MobGoal::AvoidEntity(AvoidSpecies::Armadillo) => "AvoidArmadillo",
            MobGoal::AvoidEntity(AvoidSpecies::Player) => "AvoidPlayer",
            MobGoal::AvoidEntity(AvoidSpecies::Llama) => "AvoidLlama",
            MobGoal::AvoidEntity(AvoidSpecies::PolarBear) => "AvoidPolarBear",
            MobGoal::AvoidEntity(AvoidSpecies::Wolf) => "AvoidWolf",
            MobGoal::MeleeChase => "MeleeChase",
            MobGoal::RangedBow => "RangedBow",
            MobGoal::CreeperSwell => "CreeperSwell",
            MobGoal::EndermanAnger => "EndermanAnger",
            MobGoal::NetherMob => "NetherMob",
        }
    }

    fn mob_goal_by_manifest_name(name: &str) -> Option<MobGoal> {
        [
            MobGoal::Beg,
            MobGoal::LandOnShoulder,
            MobGoal::FollowMob,
            MobGoal::SitWhenOrdered,
            MobGoal::CatRelaxOnOwner,
            MobGoal::CatLieOnBlock,
            MobGoal::CatSitOnBlock,
            MobGoal::BreakDoor,
            MobGoal::SpearUse,
            MobGoal::AttackTurtleEgg,
            MobGoal::MoveThroughVillage,
            MobGoal::RestrictSun,
            MobGoal::FleeSun,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::EatBlock,
            MobGoal::Float,
            MobGoal::CubeMobAttack,
            MobGoal::CubeMobFloat,
            MobGoal::CubeMobRandomDirection,
            MobGoal::CubeMobKeepOnJumping,
            MobGoal::SulfurCubeTempt,
            MobGoal::SulfurCubeSearchForItems,
            MobGoal::ClimbPowderSnow,
            MobGoal::RunWild,
            MobGoal::RandomStand,
            MobGoal::SkeletonTrap,
            MobGoal::Caravan,
            MobGoal::LlamaSpit,
            MobGoal::TraderPanic,
            MobGoal::Faceplant,
            MobGoal::StalkPrey,
            MobGoal::FoxPounce,
            MobGoal::FoxVillage,
            MobGoal::FoxBerries,
            MobGoal::FoxItems,
            MobGoal::Perch,
            MobGoal::EnterHive,
            MobGoal::ValidateHive,
            MobGoal::ValidateFlower,
            MobGoal::Pollinate,
            MobGoal::LocateHive,
            MobGoal::GoToHive,
            MobGoal::GoToFlower,
            MobGoal::GrowCrop,
            MobGoal::BeeWander,
            MobGoal::SquidRandom,
            MobGoal::SquidFlee,
            MobGoal::BreathAir,
            MobGoal::FindWater,
            MobGoal::DolphinTreasure,
            MobGoal::SwimWithPlayer,
            MobGoal::DolphinJump,
            MobGoal::DolphinItem,
            MobGoal::DolphinPlay,
            MobGoal::FollowBoat,
            MobGoal::FollowNautilus,
            MobGoal::AvoidGuardian,
            MobGoal::FollowFlockLeader,
            MobGoal::FishSwim,
            MobGoal::PufferfishPuff,
            MobGoal::FoxSleep,
            MobGoal::GoToLava,
            MobGoal::TurtleLayEgg,
            MobGoal::TurtleWater,
            MobGoal::TurtleHome,
            MobGoal::TurtleTravel,
            MobGoal::BlazeAttack,
            MobGoal::GhastLook,
            MobGoal::GhastFloat,
            MobGoal::GhastShoot,
            MobGoal::GuardianBeam,
            MobGoal::GuardianHome,
            MobGoal::LookAtGuardian,
            MobGoal::LookAtStrider,
            MobGoal::RaidGarden,
            MobGoal::PandaSit,
            MobGoal::PandaLieOnBack,
            MobGoal::PandaSneeze,
            MobGoal::PandaRoll,
            MobGoal::SilverfishWakeUpFriends,
            MobGoal::SilverfishMergeWithStone,
            MobGoal::DrownedGoToWater,
            MobGoal::DrownedTridentAttack,
            MobGoal::DrownedGoToBeach,
            MobGoal::DrownedSwimUp,
            MobGoal::EndermanFreezeWhenLookedAt,
            MobGoal::EndermanLeaveBlock,
            MobGoal::EndermanTakeBlock,
            MobGoal::PhantomAttackStrategy,
            MobGoal::PhantomSweepAttack,
            MobGoal::PhantomCircleAroundAnchor,
            MobGoal::LeapAtTarget,
            MobGoal::AvoidEntity(AvoidSpecies::Armadillo),
            MobGoal::FollowParent,
            MobGoal::RandomStroll,
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::TemptStick,
            MobGoal::TemptFood,
            MobGoal::FollowOwner,
            MobGoal::AvoidEntity(AvoidSpecies::Ocelot),
            MobGoal::AvoidEntity(AvoidSpecies::Cat),
            MobGoal::AvoidEntity(AvoidSpecies::Monster),
            MobGoal::AvoidEntity(AvoidSpecies::Player),
            MobGoal::AvoidEntity(AvoidSpecies::Llama),
            MobGoal::AvoidEntity(AvoidSpecies::PolarBear),
            MobGoal::AvoidEntity(AvoidSpecies::Wolf),
            MobGoal::MeleeChase,
            MobGoal::RangedBow,
            MobGoal::CreeperSwell,
            MobGoal::EndermanAnger,
            MobGoal::NetherMob,
        ]
        .into_iter()
        .find(|goal| goal_manifest_name(*goal) == name)
    }

    fn target_goal_by_manifest_name(name: &str) -> Option<TargetGoal> {
        [
            TargetGoal::HurtBy,
            TargetGoal::OwnerHurtBy,
            TargetGoal::OwnerHurt,
            TargetGoal::EndermanLookForPlayer,
            TargetGoal::PhantomAttackPlayer,
            TargetGoal::WitchHealRaiders,
            TargetGoal::PolarBearAttackPlayers,
            TargetGoal::Nearest(TargetClass::Player),
            TargetGoal::Nearest(TargetClass::Villager),
            TargetGoal::Nearest(TargetClass::IronGolem),
            TargetGoal::Nearest(TargetClass::Axolotl),
            TargetGoal::Nearest(TargetClass::WolfPrey),
            TargetGoal::Nearest(TargetClass::AbstractSkeleton),
            TargetGoal::Nearest(TargetClass::ZombieFamily),
            TargetGoal::Nearest(TargetClass::Illager),
            TargetGoal::Nearest(TargetClass::FoxLand),
            TargetGoal::Nearest(TargetClass::GuardianPrey),
            TargetGoal::Nearest(TargetClass::FoxFish),
            TargetGoal::Nearest(TargetClass::Rabbit),
            TargetGoal::Nearest(TargetClass::Chicken),
            TargetGoal::Nearest(TargetClass::Endermite),
            TargetGoal::Nearest(TargetClass::Piglin),
            TargetGoal::Nearest(TargetClass::Hostile),
            TargetGoal::Nearest(TargetClass::BabyTurtle),
            TargetGoal::Nearest(TargetClass::Fox),
            TargetGoal::Nearest(TargetClass::Wolf),
            TargetGoal::ResetUniversalAnger,
        ]
        .into_iter()
        .find(|goal| target_manifest_name(*goal) == name)
    }

    /// Manifest flag column for a Rust control-flag bit set.
    fn manifest_flags(flags: u8) -> String {
        let names: Vec<&str> = [
            (GOAL_MOVE, "MOVE"),
            (GOAL_LOOK, "LOOK"),
            (GOAL_JUMP, "JUMP"),
            (GOAL_TARGET, "TARGET"),
        ]
        .into_iter()
        .filter(|(bit, _)| flags & bit != 0)
        .map(|(_, name)| name)
        .collect();
        if names.is_empty() {
            "-".to_owned()
        } else {
            names.join("|")
        }
    }

    fn target_manifest_name(goal: TargetGoal) -> &'static str {
        match goal {
            TargetGoal::HurtBy => "HurtBy",
            TargetGoal::OwnerHurtBy => "OwnerHurtBy",
            TargetGoal::OwnerHurt => "OwnerHurt",
            TargetGoal::EndermanLookForPlayer => "EndermanLookForPlayer",
            TargetGoal::PhantomAttackPlayer => "PhantomAttackPlayerTargetGoal",
            TargetGoal::WitchHealRaiders => "WitchHealRaiders",
            TargetGoal::PolarBearAttackPlayers => "PolarBearAttackPlayers",
            TargetGoal::Nearest(TargetClass::Player) => "NearestPlayer",
            TargetGoal::Nearest(TargetClass::Villager) => "NearestVillager",
            TargetGoal::Nearest(TargetClass::IronGolem) => "NearestIronGolem",
            TargetGoal::Nearest(TargetClass::Axolotl) => "NearestAxolotl",
            TargetGoal::Nearest(TargetClass::WolfPrey) => "NearestWolfPrey",
            TargetGoal::Nearest(TargetClass::AbstractSkeleton) => "NearestAbstractSkeleton",
            TargetGoal::Nearest(TargetClass::ZombieFamily) => "NearestZombieFamily",
            TargetGoal::Nearest(TargetClass::Illager) => "NearestIllager",
            TargetGoal::Nearest(TargetClass::FoxLand) => "NearestFoxLand",
            TargetGoal::Nearest(TargetClass::GuardianPrey) => "NearestGuardianPrey",
            TargetGoal::Nearest(TargetClass::FoxFish) => "NearestFoxFish",
            TargetGoal::Nearest(TargetClass::Rabbit) => "NearestRabbit",
            TargetGoal::Nearest(TargetClass::Chicken) => "NearestChicken",
            TargetGoal::Nearest(TargetClass::Endermite) => "NearestEndermite",
            TargetGoal::Nearest(TargetClass::Piglin) => "NearestPiglin",
            TargetGoal::Nearest(TargetClass::Hostile) => "NearestHostile",
            TargetGoal::Nearest(TargetClass::BabyTurtle) => "NearestBabyTurtle",
            TargetGoal::Nearest(TargetClass::Fox) => "NearestFox",
            TargetGoal::Nearest(TargetClass::Wolf) => "NearestWolf",
            TargetGoal::ResetUniversalAnger => "ResetUniversalAnger",
        }
    }

    /// Every modelled Rust registration must be claimed by a manifest row and every
    /// claim must name a registration that the species really has. Paper-side
    /// completeness and evidence are checked by `tools/check_ai_parity.py`.
    #[test]
    fn goal_manifest_tracks_rust_registrations() {
        use std::collections::{BTreeMap, BTreeSet};
        let manifest = include_str!("../../tests/fixtures/ai/goal_manifest.txt");
        let mut claims: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        let mut keys = BTreeSet::new();
        // (species, goal) -> (minimum Paper priority, row that carries it).
        let mut target_order: BTreeMap<&str, Vec<TargetGoal>> = BTreeMap::new();
        let mut paper_priorities: BTreeMap<(&str, &str), (u8, &str)> = BTreeMap::new();
        for row in manifest.lines().filter(|l| !l.starts_with('#')) {
            let cols: Vec<&str> = row.split('\t').collect();
            assert_eq!(cols.len(), 10, "{row}");
            // Raw Paper ticks on target rows, `-` on every other row.
            if cols[1] != "target" {
                assert_eq!((cols[6], cols[7]), ("-", "-"), "ticks on {row}");
            } else {
                for value in [cols[6], cols[7]] {
                    assert!(
                        value == "-" || value.parse::<u32>().is_ok(),
                        "bad ticks in {row}"
                    );
                }
            }
            let source = cols[4].split(':').next().unwrap();
            if cols[1] != "custom" {
                assert!(
                    keys.insert((cols[0], cols[1], cols[2], cols[3], source)),
                    "duplicate {row}"
                );
            }
            // Goal.Flag list in Paper order, or `-` when the goal claims no flags.
            if cols[5] != "-" {
                let mut previous: Option<usize> = None;
                for flag in cols[5].split('|') {
                    let index = ["MOVE", "LOOK", "JUMP", "TARGET"]
                        .iter()
                        .position(|known| *known == flag)
                        .unwrap_or_else(|| panic!("unknown flag {flag} in {row}"));
                    assert!(
                        previous.is_none_or(|p| p < index),
                        "flags out of order in {row}"
                    );
                    previous = Some(index);
                }
            }
            let entry = claims.entry(cols[0]).or_default();
            if let Some((state, goal)) = cols[8].split_once(':') {
                assert!(matches!(state, "approx" | "pass"), "{row}");
                assert!(state != "pass" || cols[9].starts_with("test:"), "{row}");
                if cols[1] == "brain" {
                    let kind = MobKind::by_name(cols[0]).unwrap();
                    assert_eq!(goal, "MobBrain", "{row}");
                    assert!(
                        crate::entity::mob_uses_brain(kind)
                            && crate::entity::MobBrain::for_species(kind, false, None).is_some(),
                        "{row}"
                    );
                    continue;
                }
                entry.insert(goal);
                // Paper-derived and custom rows alike must claim the Rust flags of the goal.
                let kind =
                    MobKind::by_name(cols[0]).unwrap_or_else(|| panic!("unknown species in {row}"));
                let flags = if let Some(goal) = mob_goal_by_manifest_name(goal) {
                    mob_goal_flags(kind, goal)
                } else if let Some(goal) = target_goal_by_manifest_name(goal) {
                    target_goal_flags(kind, goal)
                } else {
                    panic!("unknown Rust goal in {row}");
                };
                assert_eq!(cols[5], manifest_flags(flags), "flags mismatch in {row}");
                // Paper goals outside the Nearest / TargetGoal family carry `-`.
                if cols[1] == "target"
                    && let Some(target) = target_goal_by_manifest_name(goal)
                {
                    let order = target_order.entry(cols[0]).or_default();
                    if !order.contains(&target) {
                        order.push(target);
                    }
                    if let Ok(interval) = cols[6].parse::<u32>() {
                        assert_eq!(
                            target_goal_interval(kind, target),
                            interval,
                            "interval mismatch in {row}"
                        );
                    }
                    if let Ok(unseen) = cols[7].parse::<u32>() {
                        assert_eq!(
                            target_goal_unseen_ticks(kind, target),
                            unseen,
                            "unseen mismatch in {row}"
                        );
                    }
                }
                // Custom rows carry no Paper priority; Paper rows do.
                if let Ok(priority) = cols[2].parse::<u8>() {
                    let slot = paper_priorities
                        .entry((cols[0], goal))
                        .or_insert((priority, row));
                    if priority < slot.0 {
                        *slot = (priority, row);
                    }
                }
            } else {
                assert!(matches!(cols[8], "pending" | "absent"), "{row}");
            }
        }
        let registry = include_str!("../../tests/fixtures/ai/mob_registry.txt");
        assert_eq!(claims.len(), registry.lines().count());
        for row in registry.lines() {
            let id = row.split('\t').next().unwrap();
            let kind = MobKind::by_name(id).unwrap();
            let name = id.trim_start_matches("minecraft:");
            let targeting = kind.is_feline()
                || kind.is_hostile()
                || kind.uses_persistent_anger()
                || kind.is_llama()
                || kind == FOX
                || matches!(kind, RABBIT | PANDADATA | DOLPHIN);
            let rust: BTreeSet<&str> = goals_for_mob(kind)
                .iter()
                .map(|g| goal_manifest_name(*g))
                .chain(
                    TargetGoal::registrations(kind)
                        .iter()
                        .filter(|_| targeting)
                        .map(|d| target_manifest_name(d.goal)),
                )
                .collect();
            for definition in TargetGoal::registrations(kind) {
                assert_eq!(
                    definition.flags,
                    target_goal_flags(kind, definition.goal),
                    "{name}: registration flags vs per-species lookup"
                );
                assert_eq!(
                    definition.priority,
                    target_goal_priority(kind, definition.goal),
                    "{name}: registration priority vs per-species lookup"
                );
            }
            if let Some(expected) = target_order.get(name) {
                let actual: Vec<_> = TargetGoal::registrations(kind)
                    .iter()
                    .map(|d| d.goal)
                    .filter(|goal| expected.contains(goal))
                    .collect();
                assert_eq!(
                    &actual, expected,
                    "{name}: targetSelector registration order"
                );
            }
            let claimed = claims.get(name).unwrap_or_else(|| panic!("{name} missing"));
            assert_eq!(
                &rust, claimed,
                "{name}: Rust registrations vs manifest claims"
            );
        }
        // The Rust priority of every claimed goal is the minimum Paper priority of its rows.
        for ((species, goal), (paper, row)) in &paper_priorities {
            let kind =
                MobKind::by_name(species).unwrap_or_else(|| panic!("unknown species in {row}"));
            let rust = if let Some(goal) = mob_goal_by_manifest_name(goal) {
                mob_goal_priority(kind, goal)
            } else if let Some(goal) = target_goal_by_manifest_name(goal) {
                target_goal_priority(kind, goal)
            } else {
                panic!("unknown Rust goal in {row}");
            };
            assert_eq!(
                rust, *paper,
                "{species} {goal}: Rust priority {rust} vs Paper priority {paper} from row {row}"
            );
        }
    }

    #[test]
    fn mob_registry_matches_patched_paper() {
        let registry = include_str!("../../tests/fixtures/ai/mob_registry.txt");
        assert_eq!(registry.lines().count(), 90);
        for row in registry.lines() {
            let cols: Vec<&str> = row.split('\t').collect();
            assert_eq!(cols.len(), 15, "{row}");
            let id = cols[0];
            let kind = MobKind::by_name(id).unwrap_or_else(|| panic!("missing {id}"));
            assert_eq!(kind.entity_type_name(), id);
            assert_eq!(
                MobKind::by_name(id.trim_start_matches("minecraft:")),
                Some(kind)
            );

            let width = cols[2].parse::<f64>().unwrap();
            let height = cols[3].parse::<f64>().unwrap();
            let eye = cols[4].parse::<f64>().unwrap();
            let spawn_w = cols[5].parse::<f64>().unwrap();
            let spawn_h = cols[6].parse::<f64>().unwrap();
            let max_health = cols[10].parse::<f32>().unwrap();
            let follow_range = cols[13].parse::<f64>().unwrap();
            let kb_resist = cols[14].parse::<f32>().unwrap();

            let (half_w, h) = kind.dimensions();
            assert!((half_w * 2.0 - width).abs() < 1e-5, "{id} width");
            assert!((h - height).abs() < 1e-5, "{id} height");
            assert!((kind.eye_height() - eye).abs() < 1e-5, "{id} eye_height");

            let (spawn_half_w, spawn_height) = kind.spawn_dimensions();
            assert!((spawn_half_w * 2.0 - spawn_w).abs() < 1e-4, "{id} spawn_w");
            assert!((spawn_height - spawn_h).abs() < 1e-4, "{id} spawn_h");

            // Cube mobs apply size=1 (health = 1.0) on spawn over Monster's base 20.0.
            let expected_health = if matches!(id, "minecraft:slime" | "minecraft:magma_cube") {
                1.0
            } else {
                max_health
            };
            assert!(
                (kind.max_health() - expected_health).abs() < 1e-4,
                "{id} max_health"
            );
            assert_eq!(kind.follow_range(), follow_range, "{id} follow_range");
            assert!(
                (kind.knockback_resistance() - kb_resist).abs() < 1e-5,
                "{id} knockback_resistance"
            );
        }
        assert!(goals_for_mob(MobKind::Giant).is_empty());
        assert!(TargetGoal::registrations(MobKind::Giant).is_empty());
        let dragon = MobKind::by_name("minecraft:ender_dragon").unwrap();
        assert!(goals_for_mob(dragon).is_empty());
        assert!(TargetGoal::registrations(dragon).is_empty());
    }

    #[test]
    fn goal_selector_replays_patched_paper_callbacks() {
        use MobGoal::*;
        use std::cell::RefCell;
        let mut definitions = [
            (0u8, RandomStroll, 8, GOAL_MOVE),
            (1u8, TemptFood, 2, GOAL_MOVE | GOAL_LOOK),
            (2u8, Panic, 1, GOAL_MOVE),
            (3u8, EndermanAnger, 3, GOAL_LOOK),
        ]
        .into_iter()
        .map(|(slot, goal, priority, flags)| GoalDefinition {
            slot,
            goal,
            priority,
            flags,
            interruptible: true,
        })
        .collect::<Vec<_>>();
        let mut selector = GoalSelector::default();
        let trace = include_str!("../../tests/fixtures/ai/goal_selector.txt");
        assert_eq!(trace.lines().count(), 6);
        for (step, expected) in (1..).zip(trace.lines()) {
            match step {
                4 => selector.set_control_enabled(GOAL_MOVE, false),
                5 => selector.set_control_enabled(GOAL_MOVE, true),
                6 => definitions.retain(|d| d.slot != 1),
                _ => {}
            }
            let events = RefCell::new(Vec::new());
            let record = |event: char, slot: u8| {
                let name = match slot {
                    0 => "stroll",
                    1 => "tempt",
                    2 => "panic",
                    3 => "look",
                    _ => unreachable!(),
                };
                events.borrow_mut().push(format!("{event}{name}"));
                step < 3 || slot != 2
            };
            selector.update_traced(
                &definitions,
                |d| record('?', d.slot),
                |d| record('=', d.slot),
                |slot, started| {
                    record(if started { '+' } else { '-' }, slot);
                },
            );
            for entry in &definitions {
                if selector.is_slot_running(entry.slot) {
                    record('*', entry.slot);
                }
            }
            assert_eq!(events.into_inner().join(" "), expected, "step {step}");
        }
    }

    #[test]
    fn goal_selector_replays_patched_paper_pair() {
        use TargetClass::*;
        use TargetGoal::*;
        use std::cell::RefCell;

        let trace = include_str!("../../tests/fixtures/ai/paired_selectors.txt");
        let mut lines = trace.lines();
        let definitions = TargetGoal::registrations(MobKind::Zombie);
        let melee = GoalDefinition {
            slot: 0,
            goal: MobGoal::MeleeChase,
            priority: 2,
            flags: GOAL_MOVE,
            interruptible: true,
        };
        for id in [100, 101] {
            let mut combat = crate::entity::MobCombatTarget::default();
            let mut actions = GoalSelector::default();
            for age in 1..=6 {
                let events = RefCell::new(vec![format!("{id}/{age}")]);
                let record = |op: char, name: &str| events.borrow_mut().push(format!("{op}{name}"));
                let target = |op, goal| {
                    let (name, enabled) = match goal {
                        HurtBy => ("hurt", age == 3 || age == 4),
                        Nearest(Player) => ("player", age >= 6),
                        Nearest(Villager) => ("villager", age >= 2),
                        Nearest(IronGolem) => ("golem", true),
                        _ => unreachable!(),
                    };
                    record(op, name);
                    enabled
                };
                let full = combat.advance_ai_tick(id);
                if full {
                    combat.target_selector.update_traced(
                        definitions,
                        |d| target('?', d.goal),
                        |d| target('=', d.goal),
                        |slot, start| {
                            let goal = definitions.iter().find(|d| d.slot == slot).unwrap().goal;
                            target(if start { '+' } else { '-' }, goal);
                        },
                    );
                    for d in definitions {
                        if combat.target_selector.is_slot_running(d.slot) {
                            target('*', d.goal);
                        }
                    }
                    actions.update_traced(
                        &[melee],
                        |_| {
                            record('?', "melee");
                            true
                        },
                        |_| {
                            record('=', "melee");
                            true
                        },
                        |_, start| record(if start { '+' } else { '-' }, "melee"),
                    );
                }
                if actions.should_tick(&melee, full) {
                    record('*', "melee");
                }
                assert_eq!(events.into_inner().join(" "), lines.next().unwrap());
            }
        }
        assert_eq!(lines.next(), None);
    }

    #[test]
    fn goal_selector_replays_patched_paper_instances() {
        use MobGoal::*;
        use std::cell::RefCell;

        // Two registrations share the exact same `MobGoal::AvoidEntity` / `TemptFood` class
        // while differing only by registration `slot`.
        let definitions = [
            GoalDefinition::new(0, CreeperSwell, 2, GOAL_MOVE, true),
            GoalDefinition::new(1, AvoidEntity(AvoidSpecies::Ocelot), 3, GOAL_MOVE, true),
            GoalDefinition::new(2, AvoidEntity(AvoidSpecies::Cat), 3, GOAL_MOVE, true),
            GoalDefinition::new(3, TemptFood, 4, GOAL_MOVE | GOAL_LOOK, false),
            GoalDefinition::new(4, MeleeChase, 4, GOAL_MOVE | GOAL_LOOK, true),
            GoalDefinition::new(5, RandomStroll, 5, GOAL_MOVE, true),
        ];
        let name_of = |slot: u8| match slot {
            0 => "swell",
            1 => "avoid_ocelot",
            2 => "avoid_cat",
            3 => "eat",
            4 => "chase",
            5 => "stroll",
            _ => unreachable!(),
        };

        let trace = include_str!("../../tests/fixtures/ai/goal_instances.txt");
        let mut lines = trace.lines();
        let mut selector = GoalSelector::default();
        for step in 1..=5 {
            let events = RefCell::new(vec![format!("active/{step}")]);
            let eval = |op: char, slot: u8| {
                events.borrow_mut().push(format!("{op}{}", name_of(slot)));
                match slot {
                    0 => step == 2,
                    1 => (2..=4).contains(&step),
                    2 => step >= 2,
                    3 => step <= 2,
                    4 => step >= 2,
                    5 => true,
                    _ => unreachable!(),
                }
            };
            selector.update_traced(
                &definitions,
                |d| eval('?', d.slot),
                |d| eval('=', d.slot),
                |slot, start| {
                    events.borrow_mut().push(format!(
                        "{}{}",
                        if start { '+' } else { '-' },
                        name_of(slot)
                    ));
                },
            );
            for d in &definitions {
                if selector.is_slot_running(d.slot) {
                    events.borrow_mut().push(format!("*{}", name_of(d.slot)));
                }
            }
            assert_eq!(events.into_inner().join(" "), lines.next().unwrap());
        }
        let mut avoid_cat_enabled = true;
        for inactive in 1..=6 {
            if inactive == 3 {
                avoid_cat_enabled = false;
            }
            let events = RefCell::new(vec![format!("inactive/{inactive}")]);
            if selector.inactive_tick() {
                let eval = |op: char, slot: u8| {
                    events.borrow_mut().push(format!("{op}{}", name_of(slot)));
                    match slot {
                        0 => false,
                        1 => false,
                        2 => avoid_cat_enabled,
                        3 => false,
                        4 => true,
                        5 => true,
                        _ => unreachable!(),
                    }
                };
                selector.update_traced(
                    &definitions,
                    |d| eval('?', d.slot),
                    |d| eval('=', d.slot),
                    |slot, start| {
                        events.borrow_mut().push(format!(
                            "{}{}",
                            if start { '+' } else { '-' },
                            name_of(slot)
                        ));
                    },
                );
                for d in &definitions {
                    if selector.is_slot_running(d.slot) {
                        events.borrow_mut().push(format!("*{}", name_of(d.slot)));
                    }
                }
            }
            assert_eq!(events.into_inner().join(" "), lines.next().unwrap());
        }
        assert_eq!(lines.next(), None);
    }

    #[test]
    fn goal_selector_distinguishes_identical_goal_variants_by_registration_slot() {
        use std::cell::Cell;
        // Two registrations with the exact same `MobGoal::TemptFood` variant and equal priority
        // carry distinct parameters (simulated by per-slot cooldowns & eligibility).
        let defs = [
            GoalDefinition::new(0, MobGoal::TemptFood, 3, GOAL_MOVE | GOAL_LOOK, true),
            GoalDefinition::new(1, MobGoal::TemptFood, 3, GOAL_MOVE | GOAL_LOOK, true),
        ];
        let mut selector = GoalSelector::default();
        let cooldowns = [Cell::new(0u8), Cell::new(0u8)];

        // Slot 0 starts first in registration order; slot 1 cannot preempt equal priority.
        let c1 = selector.update(
            &defs,
            |d| cooldowns[usize::from(d.slot)].get() == 0,
            |d| d.slot == 0,
        );
        assert_eq!(c1.started, vec![0]);
        assert!(selector.is_slot_running(0));
        assert!(!selector.is_slot_running(1));

        // Slot 0 fails can_continue -> stops and enters its own cooldown; slot 1 starts immediately.
        let c2 = selector.update_traced(
            &defs,
            |d| cooldowns[usize::from(d.slot)].get() == 0,
            |_| false,
            |slot, started| {
                if !started {
                    cooldowns[usize::from(slot)].set(50);
                }
            },
        );
        assert_eq!(c2.stopped, vec![0]);
        assert_eq!(c2.started, vec![1]);
        assert_eq!(cooldowns.map(Cell::into_inner), [50, 0]);
        assert!(!selector.is_slot_running(0));
        assert!(selector.is_slot_running(1));
    }

    #[test]
    fn dynamic_removal_stops_running_goal_once_and_ignores_idle_goals() {
        let mut defs = vec![
            GoalDefinition::new(0, MobGoal::RangedBow, 4, GOAL_MOVE | GOAL_LOOK, true),
            GoalDefinition::new(2, MobGoal::RandomStroll, 5, GOAL_MOVE, true),
        ];
        let mut selector = GoalSelector::default();
        selector.update(&defs, |_| true, |_| true);
        assert!(selector.is_slot_running(0));
        assert!(!selector.is_slot_running(2));

        // Removing an idle slot does not fire stop.
        let mut stops = Vec::new();
        assert!(!selector.remove_matching(&defs, |d| d.slot == 2, |d| stops.push(d.slot)));
        assert!(stops.is_empty());

        // Removing the running slot fires stop exactly once.
        assert!(selector.remove_matching(&defs, |d| d.slot == 0, |d| stops.push(d.slot)));
        assert_eq!(stops, vec![0]);
        assert!(!selector.is_slot_running(0));

        // Removing it from definitions before the next tick must not fire stop a second time.
        defs.retain(|d| d.slot != 0);
        let changes = selector.update(&defs, |_| true, |_| true);
        assert!(changes.stopped.is_empty());
        assert_eq!(changes.started, vec![2]);
    }

    #[test]
    fn goal_selector_preempts_only_with_higher_priority() {
        let definitions = [
            GoalDefinition::new(0, MobGoal::RandomStroll, 8, GOAL_MOVE, true),
            GoalDefinition::new(1, MobGoal::TemptFood, 2, GOAL_MOVE | GOAL_LOOK, true),
            GoalDefinition::new(2, MobGoal::Panic, 1, GOAL_MOVE, true),
        ];
        let mut selector = GoalSelector::default();
        let change = selector.update(&definitions, |d| d.goal == MobGoal::RandomStroll, |_| true);
        assert_eq!(change.started, vec![0]);
        let change = selector.update(&definitions, |d| d.goal != MobGoal::Panic, |_| true);
        assert_eq!(change.stopped, vec![0]);
        assert_eq!(change.started, vec![1]);
        let change = selector.update(&definitions, |_| true, |_| true);
        assert_eq!(change.stopped, vec![1]);
        assert_eq!(change.started, vec![2]);
        let change = selector.update(&definitions, |_| true, |_| true);
        assert_eq!(change, GoalChanges::default());
    }

    #[test]
    fn goal_selector_keeps_equal_priority_and_allows_independent_controls() {
        let definitions = [
            GoalDefinition::new(0, MobGoal::RandomStroll, 2, GOAL_MOVE, true),
            GoalDefinition::new(1, MobGoal::FollowOwner, 2, GOAL_MOVE, true),
            GoalDefinition::new(2, MobGoal::EndermanAnger, 3, GOAL_TARGET, true),
        ];
        let mut selector = GoalSelector::default();
        let change = selector.update(&definitions, |_| true, |_| true);
        assert_eq!(change.started, vec![0, 2]);
        assert!(!selector.is_slot_running(1));

        let unsorted = [definitions[2], definitions[1], definitions[0]];
        let mut selector = GoalSelector::default();
        let change = selector.update(&unsorted, |_| true, |_| true);
        assert_eq!(change.started, vec![2, 1]);
    }

    #[test]
    fn shared_species_definitions_match_goals_and_skeleton_weapon_slots() {
        let registry = include_str!("../../tests/fixtures/ai/mob_registry.txt");
        for row in registry.lines() {
            let id = row.split('\t').next().unwrap();
            let kind = MobKind::by_name(id).unwrap();
            let defs = mob_goal_definitions(kind);
            assert_eq!(defs.len(), goals_for_mob(kind).len(), "{id}");
            for (idx, (def, &goal)) in defs.iter().zip(goals_for_mob(kind)).enumerate() {
                assert_eq!(def.slot, idx as u8, "{id}");
                assert_eq!(def.goal, goal, "{id}");
                assert_eq!(def.priority, mob_goal_priority(kind, goal), "{id}");
                assert_eq!(def.flags, mob_goal_flags(kind, goal), "{id}");
            }
        }
        let bow = active_mob_goal_definitions(MobKind::Skeleton, true);
        let melee = active_mob_goal_definitions(MobKind::Skeleton, false);
        assert_eq!(bow.len(), goals_for_mob(MobKind::Skeleton).len() - 1);
        assert_eq!(melee.len(), bow.len());
        // Stroll keeps its stable slot 2 across weapon swaps; bow=0, melee=1.
        assert_eq!(bow[3].slot, 2);
        assert_eq!(melee[3].slot, 2);
        assert_eq!(
            (bow.last().unwrap().slot, bow.last().unwrap().goal),
            (0, MobGoal::RangedBow)
        );
        assert_eq!(
            (melee.last().unwrap().slot, melee.last().unwrap().goal),
            (1, MobGoal::MeleeChase)
        );
    }

    #[test]
    fn move_control_turns_by_90_degrees_triggers_jump_and_strafes_with_fallback() {
        let mut move_ctrl = MoveControl::default();
        let mut jump_ctrl = JumpControl::default();
        let mut yaw = 0.0_f32;

        // Target directly behind (-Z, yRotD = -180): wrapDegrees(-180) == -180, so rotlerp
        // steps -90 and wraps into [0, 360] -> 270 deg.
        move_ctrl.set_wanted_position(Vec3::new(0.0, 0.0, -4.0), 1.0);
        let vel = move_ctrl.tick(
            Vec3::ZERO,
            true,
            false,
            0.2,
            0.6,
            0.6,
            true,
            false,
            false,
            &mut yaw,
            &mut jump_ctrl,
            |_, _| true,
        );
        assert!((yaw - 270.0).abs() < 1e-4, "yaw={yaw}");
        assert!((vel.z + 0.2).abs() < 1e-6);
        assert_eq!(move_ctrl.operation, MoveOperation::Wait);
        assert!(!jump_ctrl.tick());

        // Close step-up (yd = 1.0 > 0.6, horiz^2 < 1.0) triggers JumpControl and Jumping state.
        move_ctrl.set_wanted_position(Vec3::new(0.0, 1.0, -0.8), 1.0);
        let _ = move_ctrl.tick(
            Vec3::ZERO,
            true,
            false,
            0.2,
            0.6,
            0.6,
            true,
            false,
            false,
            &mut yaw,
            &mut jump_ctrl,
            |_, _| true,
        );
        assert_eq!(move_ctrl.operation, MoveOperation::Jumping);
        assert!(jump_ctrl.tick());
        assert!(!jump_ctrl.tick(), "JumpControl must consume the pulse once");

        // While Jumping, set_wanted_position must NOT overwrite Jumping until landing.
        move_ctrl.set_wanted_position(Vec3::new(0.0, 1.0, -0.5), 1.0);
        assert_eq!(move_ctrl.operation, MoveOperation::Jumping);
        let _ = move_ctrl.tick(
            Vec3::new(0.0, 0.5, -0.4),
            false,
            false,
            0.2,
            0.6,
            0.6,
            true,
            false,
            false,
            &mut yaw,
            &mut jump_ctrl,
            |_, _| true,
        );
        assert_eq!(move_ctrl.operation, MoveOperation::Jumping);
        let _ = move_ctrl.tick(
            Vec3::new(0.0, 1.0, -0.6),
            true,
            false,
            0.2,
            0.6,
            0.6,
            true,
            false,
            false,
            &mut yaw,
            &mut jump_ctrl,
            |_, _| true,
        );
        assert_eq!(move_ctrl.operation, MoveOperation::Wait);

        // Strafe with unwalkable side falls back to straight forward (1.0, 0.0).
        yaw = 0.0;
        move_ctrl.strafe(0.0, 1.0);
        let vel = move_ctrl.tick(
            Vec3::ZERO,
            true,
            false,
            0.4,
            0.6,
            0.6,
            true,
            false,
            false,
            &mut yaw,
            &mut jump_ctrl,
            |_, _| false,
        );
        assert_eq!(move_ctrl.strafe_forwards, 1.0);
        assert_eq!(move_ctrl.strafe_right, 0.0);
        assert!((vel.z - 0.1).abs() < 1e-6);
        assert!(vel.x.abs() < 1e-6);
        assert_eq!(move_ctrl.operation, MoveOperation::Wait);
    }

    #[test]
    fn look_control_tracks_head_independently_persists_two_ticks_and_clamps_while_navigating() {
        let mut look = LookControl::default();
        let mut head_yaw = 0.0_f32;
        let mut pitch = 0.0_f32;
        let body_yaw = 0.0_f32;

        // Target directly east (+X -> yRotD = -90) and 4 blocks above eye -> negative pitch.
        look.set_look_at(Vec3::new(4.0, 5.62, 0.0), 30.0, 40.0);
        assert_eq!(look.look_at_cooldown, 2);

        // Tick 1 (stationary, nav_done = true): head turns -30 deg, pitch looks up -40 deg.
        look.tick(
            Vec3::ZERO,
            1.62,
            true,
            body_yaw,
            &mut head_yaw,
            &mut pitch,
            LookControl::DEFAULT_MAX_HEAD_Y_ROT,
            true,
        );
        assert_eq!(look.look_at_cooldown, 1);
        assert!((head_yaw + 30.0).abs() < 1e-4, "head_yaw={head_yaw}");
        assert!((pitch + 40.0).abs() < 1e-4, "pitch={pitch}");

        // Tick 2 (odd tick, no new set_look_at): cooldown 1->0 still tracks target!
        look.tick(
            Vec3::ZERO,
            1.62,
            true,
            body_yaw,
            &mut head_yaw,
            &mut pitch,
            LookControl::DEFAULT_MAX_HEAD_Y_ROT,
            true,
        );
        assert_eq!(look.look_at_cooldown, 0);
        assert!((head_yaw + 60.0).abs() < 1e-4, "head_yaw={head_yaw}");
        assert!((pitch + 40.0).abs() < 1e-4, "pitch={pitch}");

        // Tick 3 (cooldown exhausted): pitch resets to 0 and head returns toward body_yaw by 10 deg.
        look.tick(
            Vec3::ZERO,
            1.62,
            true,
            body_yaw,
            &mut head_yaw,
            &mut pitch,
            LookControl::DEFAULT_MAX_HEAD_Y_ROT,
            true,
        );
        assert_eq!(pitch, 0.0);
        assert!((head_yaw + 50.0).abs() < 1e-4, "head_yaw={head_yaw}");

        // While navigating (!nav_done), head_yaw is clamped within ±75 deg of body_yaw.
        look.set_look_at(Vec3::new(0.0, 1.62, -4.0), 180.0, 40.0); // directly behind (180 deg)
        look.tick(
            Vec3::ZERO,
            1.62,
            false,
            0.0,
            &mut head_yaw,
            &mut pitch,
            LookControl::DEFAULT_MAX_HEAD_Y_ROT,
            true,
        );
        assert!(
            degrees_difference(0.0, head_yaw).abs() <= 75.001,
            "head_yaw={head_yaw} exceeded ±75 clamp"
        );
    }

    #[test]
    fn sensing_caches_seen_and_unseen_until_tick_reset() {
        let mut sensing = MobSensing::default();
        let mut calls = 0;
        assert!(sensing.has_line_of_sight(1, || {
            calls += 1;
            true
        }));
        assert!(sensing.has_line_of_sight(1, || {
            calls += 1;
            false
        }));
        assert!(!sensing.has_line_of_sight(2, || {
            calls += 1;
            false
        }));
        assert!(!sensing.has_line_of_sight(2, || {
            calls += 1;
            true
        }));
        assert_eq!(calls, 2);

        sensing.tick();
        assert!(!sensing.has_line_of_sight(1, || {
            calls += 1;
            false
        }));
        assert_eq!(calls, 3);
    }

    #[test]
    fn target_reach_cache_matches_paper_cooldown_and_endpoint_radius() {
        let target = BlockPos::new(10, 64, 10);
        // Horizontal squared distance <= 2.25 allows |dx|<=1, |dz|<=1 (max 1^2 + 1^2 = 2 <= 2.25)
        // and rejects dx=2 (4 > 2.25).
        assert!(TargetReachCache::endpoint_reaches(
            BlockPos::new(11, 64, 11),
            target
        ));
        assert!(!TargetReachCache::endpoint_reaches(
            BlockPos::new(12, 64, 10),
            target
        ));

        let mut cache = TargetReachCache::default();
        let mut probes = 0;
        // Miss 1: random=2 -> reducedTickDelay(12) = 6 passes; path fails -> CANT_REACH.
        assert!(!cache.check(
            || 2,
            || {
                probes += 1;
                None
            },
            target
        ));
        assert_eq!(probes, 1);
        assert_eq!(cache.cached_state(), TargetReachCache::CANT_REACH);
        assert_eq!(cache.remaining_passes(), 6);

        // Next 5 passes hit cache without calling probe (remaining: 5, 4, 3, 2, 1).
        for expected_rem in (1..=5).rev() {
            assert!(!cache.check(
                || panic!("must not consume RNG on cache hit"),
                || {
                    probes += 1;
                    Some(target)
                },
                target
            ));
            assert_eq!(cache.remaining_passes(), expected_rem);
        }
        assert_eq!(probes, 1);

        // 6th pass decrements 1 -> 0 -> cache clears -> re-probes and succeeds!
        assert!(cache.check(
            || 0, // reducedTickDelay(10) = 5
            || {
                probes += 1;
                Some(BlockPos::new(9, 64, 11))
            },
            target
        ));
        assert_eq!(probes, 2);
        assert_eq!(cache.cached_state(), TargetReachCache::CAN_REACH);
        assert_eq!(cache.remaining_passes(), 5);

        // TargetGoal.start() resets cache completely.
        cache.reset();
        assert_eq!(cache.cached_state(), TargetReachCache::EMPTY);
        assert_eq!(cache.remaining_passes(), 0);
    }

    #[test]
    fn reused_path_scratch_forgets_previous_route() {
        let mut scratch = PathScratch::default();
        let start = BlockPos::new(0, 0, 0);
        let goal = BlockPos::new(2, 0, 0);
        let direct = BlockPos::new(1, 0, 0);
        let detour = BlockPos::new(1, 0, 1);
        for (blocked, expected) in [(detour, direct), (direct, detour)] {
            let path = find_path_with_context(
                start,
                goal,
                8,
                &mut (),
                &mut scratch,
                |_, pos| (pos != blocked).then_some(1),
                |_, pos, out| {
                    if pos == start {
                        out.extend([direct, detour]);
                    } else {
                        out.push(goal);
                    }
                },
            );
            assert_eq!(path, Some(vec![expected, goal]));
            assert!(!scratch.visited.contains_key(&blocked));
        }
    }

    #[test]
    fn controls_replay_patched_paper() {
        let trace = include_str!("../../tests/fixtures/ai/controls.txt");
        let mut look = LookControl::default();
        look.set_look_at(Vec3::new(3.0, 3.0, 3.0), 60.0, 40.0);
        let mut head_yaw = 0.0_f32;
        let mut body_yaw = 0.0_f32;
        let mut pitch = 15.0_f32;
        let mut look_steps = 0_u32;

        for line in trace.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts[0] {
                "rotlerp" => {
                    let a: f32 = parts[1].parse().unwrap();
                    let b: f32 = parts[2].parse().unwrap();
                    let max: f32 = parts[3].parse().unwrap();
                    let expected: f32 = parts[4].parse().unwrap();
                    let actual = rotlerp(a, b, max);
                    assert!(
                        (actual - expected).abs() < 1e-4,
                        "{line}: rust={actual} vs paper={expected}"
                    );
                }
                "rotateTowards" => {
                    let from: f32 = parts[1].parse().unwrap();
                    let to: f32 = parts[2].parse().unwrap();
                    let max: f32 = parts[3].parse().unwrap();
                    let expected: f32 = parts[4].parse().unwrap();
                    let actual = rotate_towards(from, to, max);
                    assert!(
                        (actual - expected).abs() < 1e-4,
                        "{line}: rust={actual} vs paper={expected}"
                    );
                }
                "rotateIfNecessary" => {
                    let base: f32 = parts[1].parse().unwrap();
                    let target: f32 = parts[2].parse().unwrap();
                    let max: f32 = parts[3].parse().unwrap();
                    let expected: f32 = parts[4].parse().unwrap();
                    let actual = rotate_if_necessary(base, target, max);
                    assert!(
                        (actual - expected).abs() < 1e-4,
                        "{line}: rust={actual} vs paper={expected}"
                    );
                }
                "look" => {
                    let step: u32 = parts[1].parse().unwrap();
                    let exp_body: f32 = parts[2].parse().unwrap();
                    let exp_head: f32 = parts[3].parse().unwrap();
                    let exp_pitch: f32 = parts[4].parse().unwrap();
                    look_steps += 1;
                    assert_eq!(step, look_steps);
                    let nav_done = step != 4;
                    if !nav_done {
                        body_yaw = 150.0;
                    }
                    look.tick(
                        Vec3::ZERO,
                        1.0,
                        nav_done,
                        body_yaw,
                        &mut head_yaw,
                        &mut pitch,
                        LookControl::DEFAULT_MAX_HEAD_Y_ROT,
                        true,
                    );
                    assert!((body_yaw - exp_body).abs() < 1e-4, "{line}");
                    assert!(
                        (head_yaw - exp_head).abs() < 1e-3,
                        "{line}: rust_head={head_yaw} vs paper_head={exp_head}"
                    );
                    assert!(
                        (pitch - exp_pitch).abs() < 1e-3,
                        "{line}: rust_pitch={pitch} vs paper_pitch={exp_pitch}"
                    );
                }
                "reducedTickDelay" => {
                    let expected: Vec<u32> = parts[1]
                        .split(',')
                        .map(|n| n.parse::<u32>().unwrap())
                        .collect();
                    let actual: Vec<u32> =
                        (0..expected.len() as u32).map(reduced_tick_delay).collect();
                    assert_eq!(actual, expected);
                }
                other => panic!("unexpected trace entry: {other}"),
            }
        }
        assert_eq!(look_steps, 5);
    }

    #[test]
    fn paper_pathfinder_computes_euclidean_costs_fudging_reach_range_and_partial_paths() {
        let mut scratch = PaperPathScratch::default();
        let start = BlockPos::new(0, 64, 0);
        let goal = BlockPos::new(6, 64, 0);

        // 1. Sealed wall at x = 3 across all Z: must return a partial path stopping at (2, 64, 0).
        let partial = paper_find_path(
            start,
            2,
            0.0,
            &[goal],
            16.0,
            0,
            256,
            &mut (),
            &mut scratch,
            |_, pos, _, _, out| {
                for (dx, dz) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                    let next = pos.offset(dx, 0, dz);
                    if next.x != 3 && next.x.abs() <= 8 && next.z.abs() <= 8 {
                        out.push(PaperNeighbor {
                            pos: next,
                            path_type: 2,
                            cost_malus: 0.0,
                        });
                    }
                }
            },
        )
        .expect("Paper PathFinder returns partial path when target is sealed");
        assert!(!partial.reached);
        assert_eq!(partial.end_pos(), Some(BlockPos::new(2, 64, 0)));
        assert_eq!(partial.dist_to_target, 4.0);
        assert_eq!(partial.nodes.first().unwrap().pos, start);

        // 2. Open grid with reach_range = 1 stops at Manhattan distance 1 from goal.
        let reached = paper_find_path(
            start,
            2,
            0.0,
            &[goal],
            16.0,
            1,
            256,
            &mut (),
            &mut scratch,
            |_, pos, _, _, out| {
                for (dx, dz) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                    out.push(PaperNeighbor {
                        pos: pos.offset(dx, 0, dz),
                        path_type: 2,
                        cost_malus: 0.0,
                    });
                }
            },
        )
        .unwrap();
        assert!(reached.reached);
        assert_eq!(reached.end_pos(), Some(BlockPos::new(5, 64, 0)));
        assert_eq!(reached.nodes.len(), 6);

        // 3. EntityPosAtNode aligns wide mobs (>= 1.0) to integer grid corners (+1.0) and narrow mobs to +0.5.
        assert_eq!(
            PaperPath::entity_pos_at_node(0.6, BlockPos::new(3, 64, 5)),
            Vec3::new(3.5, 64.0, 5.5)
        );
        assert_eq!(
            PaperPath::entity_pos_at_node(1.4, BlockPos::new(3, 64, 5)),
            Vec3::new(4.0, 64.0, 6.0)
        );
    }

    #[test]
    fn body_rotation_control_tracks_movement_and_gradually_aligns_after_10_ticks() {
        let mut ctrl = BodyRotationControl::default();
        let mut body_yaw = 0.0_f32;
        let mut head_yaw = 60.0_f32;

        // While moving: body snaps to yaw and clamps head within maxHeadYRot (75).
        ctrl.tick(0.01, false, 180.0, &mut body_yaw, &mut head_yaw, 75.0);
        assert_eq!(body_yaw, 180.0);
        assert_eq!(head_yaw, 105.0);
        assert_eq!(ctrl.head_stable_time, 0);

        // Stationary head turn > 15 deg clamps body within 75 deg of head and resets timer.
        head_yaw = 0.0;
        ctrl.tick(0.0, false, 180.0, &mut body_yaw, &mut head_yaw, 75.0);
        assert_eq!(ctrl.head_stable_time, 0);
        assert_eq!(body_yaw, 75.0);

        // Stationary for 10 ticks: body holds at 75 deg.
        for _ in 0..10 {
            ctrl.tick(0.0, false, 180.0, &mut body_yaw, &mut head_yaw, 75.0);
        }
        assert_eq!(ctrl.head_stable_time, 10);
        assert_eq!(body_yaw, 75.0);

        // Ticks 11..20 linearly close the remaining angle from 75 -> 0.
        ctrl.tick(0.0, false, 180.0, &mut body_yaw, &mut head_yaw, 75.0);
        assert!((body_yaw - 67.5).abs() < 1e-4, "body_yaw={body_yaw}");
        for _ in 0..9 {
            ctrl.tick(0.0, false, 180.0, &mut body_yaw, &mut head_yaw, 75.0);
        }
        assert!(body_yaw.abs() < 1e-4, "body_yaw={body_yaw}");
    }

    #[test]
    fn a7_fish_move_control_accelerates_turns_and_stops() {
        let mut control = MoveControl::default();
        let (mut speed, mut yaw) = (0., 0.);
        control.set_wanted_position(Vec3::new(3., 4., 0.), 1.);
        let first = control.tick_fish(Vec3::ZERO, false, 0.7, &mut speed, &mut yaw);
        assert_eq!(speed, 0.0875);
        assert_eq!(yaw, 270.);
        assert!((first.y - 0.007).abs() < 1e-8);
        assert!((first.x - 0.0875).abs() < 1e-8);
        let second = control.tick_fish(Vec3::ZERO, false, 0.7, &mut speed, &mut yaw);
        assert!(second.x > first.x);
        assert_eq!(
            control.tick_fish(Vec3::ZERO, true, 0.7, &mut speed, &mut yaw),
            Vec3::ZERO
        );
        assert_eq!(speed, 0.);
    }

    #[test]
    fn flying_and_smooth_swimming_controls_match_paper_turn_and_pitch_math() {
        // FlyingMoveControl: enables no_gravity on MoveTo, uses flying_speed off ground, clears on Wait.
        let mut mc = MoveControl::default();
        let mut yaw = 0.0_f32;
        let mut pitch = 0.0_f32;
        let mut no_gravity = false;
        mc.set_wanted_position(Vec3::new(0.0, 4.0, 4.0), 1.0);
        let vel = mc.tick_flying(
            Vec3::ZERO,
            false,
            0.2,
            0.4,
            20.0,
            false,
            &mut yaw,
            &mut pitch,
            &mut no_gravity,
        );
        assert!(no_gravity);
        assert!((vel.length_squared().sqrt() - 0.4).abs() < 1e-6);
        assert!(vel.y > 0.0 && vel.z > 0.0);
        // Pitch moves toward -45 deg capped by max_turn=20, normalized by rotlerp into [0, 360] -> 340.
        assert!((pitch - 340.0).abs() < 1e-4, "pitch={pitch}");
        // Idle tick when !hovers_in_place disables no_gravity.
        let idle = mc.tick_flying(
            Vec3::ZERO,
            false,
            0.2,
            0.4,
            20.0,
            false,
            &mut yaw,
            &mut pitch,
            &mut no_gravity,
        );
        assert_eq!(idle, Vec3::ZERO);
        assert!(!no_gravity);

        // SmoothSwimmingMoveControl & SmoothSwimmingLookControl:
        let mut swim = MoveControl::default();
        swim.set_wanted_position(Vec3::new(4.0, 4.0, 0.0), 1.0);
        let mut syaw = 0.0_f32;
        let mut sbody = 0.0_f32;
        let mut shead = 0.0_f32;
        let mut spitch = 0.0_f32;
        let (svel, buoyancy) = swim.tick_smooth_swimming(
            Vec3::ZERO,
            true,
            false,
            0.2,
            SmoothSwimParams::DOLPHIN,
            &mut syaw,
            &mut sbody,
            &mut shead,
            &mut spitch,
        );
        assert_eq!(buoyancy, 0.005);
        assert_eq!(syaw, 350.0); // 0 -> -90 clamped to -10 -> 350
        assert_eq!(sbody, 350.0);
        assert_eq!(shead, 350.0);
        assert!((spitch - -5.0).abs() < 1e-4); // pitch steps 5 deg/tick toward -45
        assert!(svel.y > 0.0);

        let mut slook = LookControl::default();
        slook.set_look_at(Vec3::new(4.0, 1.0, 0.0), 10.0, 10.0);
        let mut lbody = 0.0_f32;
        let mut lhead = 0.0_f32;
        let mut lpitch = 0.0_f32;
        slook.tick_smooth_swimming(
            Vec3::ZERO,
            1.0,
            false,
            10.0,
            &mut lbody,
            &mut lhead,
            &mut lpitch,
        );
        // Target yaw = -90, SmoothSwimmingLookControl adds +20 -> -70, stepped by 10 -> -10.
        assert!((lhead - -10.0).abs() < 1e-4, "lhead={lhead}");
        // Target pitch = 0, SmoothSwimmingLookControl adds +10 -> +10, stepped by 10 -> +10.
        assert!((lpitch - 10.0).abs() < 1e-4, "lpitch={lpitch}");
    }

    #[test]
    fn navigation_and_pathfinder_replay_patched_paper() {
        use crate::world::path_type::{self, kind as pt};

        let fixture = include_str!("../../tests/fixtures/ai/navigation.txt");
        let pathtype_id = |name: &str| -> u8 {
            match name {
                "BLOCKED" => pt::BLOCKED,
                "OPEN" => pt::OPEN,
                "WALKABLE" => pt::WALKABLE,
                "WALKABLE_DOOR" => pt::WALKABLE_DOOR,
                "TRAPDOOR" => pt::TRAPDOOR,
                "POWDER_SNOW" => pt::POWDER_SNOW,
                "ON_TOP_OF_POWDER_SNOW" => pt::ON_TOP_OF_POWDER_SNOW,
                "FENCE" => pt::FENCE,
                "LAVA" => pt::LAVA,
                "WATER" => pt::WATER,
                "WATER_BORDER" => pt::WATER_BORDER,
                "RAIL" => pt::RAIL,
                "UNPASSABLE_RAIL" => pt::UNPASSABLE_RAIL,
                "FIRE_IN_NEIGHBOR" => pt::FIRE_IN_NEIGHBOR,
                "FIRE" => pt::FIRE,
                "DAMAGING_IN_NEIGHBOR" => pt::DAMAGING_IN_NEIGHBOR,
                "DAMAGING" => pt::DAMAGING,
                "DOOR_OPEN" => pt::DOOR_OPEN,
                "DOOR_WOOD_CLOSED" => pt::DOOR_WOOD_CLOSED,
                "DOOR_IRON_CLOSED" => pt::DOOR_IRON_CLOSED,
                "BREACH" => pt::BREACH,
                "LEAVES" => pt::LEAVES,
                "STICKY_HONEY" => pt::STICKY_HONEY,
                "COCOA" => pt::COCOA,
                "DAMAGE_CAUTIOUS" => pt::DAMAGE_CAUTIOUS,
                "ON_TOP_OF_TRAPDOOR" => pt::ON_TOP_OF_TRAPDOOR,
                "BIG_MOBS_CLOSE_TO_DANGER" => pt::BIG_MOBS_CLOSE_TO_DANGER,
                other => panic!("unexpected Paper PathType {other}"),
            }
        };

        let run_grid = |start: BlockPos,
                        target: BlockPos,
                        max_len: f32,
                        reach: i32,
                        allow_diag: bool,
                        malus_map: &HashMap<BlockPos, f32>|
         -> String {
            let mut scratch = PaperPathScratch::default();
            let start_malus = *malus_map.get(&start).unwrap_or(&0.0);
            let mut ctx = ();
            let path = paper_find_path(
                start,
                pt::WALKABLE,
                start_malus,
                &[target],
                max_len,
                reach,
                256,
                &mut ctx,
                &mut scratch,
                |_, pos, _, _, out| {
                    let cardinals = [(0, -1), (1, 0), (0, 1), (-1, 0)];
                    let mut pass = [false; 4];
                    for (i, (dx, dz)) in cardinals.iter().enumerate() {
                        let p = pos.offset(*dx, 0, *dz);
                        let m = *malus_map.get(&p).unwrap_or(&0.0);
                        if m >= 0.0 {
                            pass[i] = true;
                            out.push(PaperNeighbor {
                                pos: p,
                                path_type: if m > 0.0 { pt::WATER } else { pt::WALKABLE },
                                cost_malus: m,
                            });
                        }
                    }
                    if allow_diag {
                        for i in 0..4 {
                            let j = (i + 1) % 4;
                            if pass[i] && pass[j] {
                                let p = pos.offset(
                                    cardinals[i].0 + cardinals[j].0,
                                    0,
                                    cardinals[i].1 + cardinals[j].1,
                                );
                                let m = *malus_map.get(&p).unwrap_or(&0.0);
                                if m >= 0.0 {
                                    out.push(PaperNeighbor {
                                        pos: p,
                                        path_type: if m > 0.0 { pt::WATER } else { pt::WALKABLE },
                                        cost_malus: m,
                                    });
                                }
                            }
                        }
                    }
                },
            )
            .expect("pathfinder result");
            let nodes: Vec<String> = path
                .nodes
                .iter()
                .map(|n| format!("{},{},{}", n.pos.x, n.pos.y, n.pos.z))
                .collect();
            format!(
                "{} {:.4} {}",
                path.reached,
                path.dist_to_target,
                nodes.join(";")
            )
        };

        let mut hazard_grid = HashMap::new();
        for z in 0..=2 {
            hazard_grid.insert(BlockPos::new(2, 0, z), 8.0_f32);
        }
        for x in -3..=9 {
            hazard_grid.insert(BlockPos::new(x, 0, -4), -1.0_f32);
            hazard_grid.insert(BlockPos::new(x, 0, 6), -1.0_f32);
        }
        for z in -4..=6 {
            hazard_grid.insert(BlockPos::new(-3, 0, z), -1.0_f32);
            hazard_grid.insert(BlockPos::new(9, 0, z), -1.0_f32);
        }
        let mut blocked_goal = hazard_grid.clone();
        blocked_goal.insert(BlockPos::new(4, 0, 1), -1.0_f32);

        let mut sealed_grid = HashMap::new();
        for x in -1..=3 {
            sealed_grid.insert(BlockPos::new(x, 0, -1), -1.0_f32);
            sealed_grid.insert(BlockPos::new(x, 0, 3), -1.0_f32);
        }
        for z in -1..=3 {
            sealed_grid.insert(BlockPos::new(-1, 0, z), -1.0_f32);
            sealed_grid.insert(BlockPos::new(3, 0, z), -1.0_f32);
        }

        let mut corridor = HashMap::new();
        for x in -1..=21 {
            corridor.insert(BlockPos::new(x, 0, -1), -1.0_f32);
            corridor.insert(BlockPos::new(x, 0, 1), -1.0_f32);
        }
        corridor.insert(BlockPos::new(-1, 0, 0), -1.0_f32);

        let mut body_ctrl = BodyRotationControl::default();
        let mut body_yaw = 0.0_f32;
        let mut head_yaw = -90.0_f32;
        let mut pathtypes_checked = 0usize;
        let mut paths_checked = 0usize;
        let mut body_ticks_checked = 0usize;

        for line in fixture.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts[0] {
                "pathtype" => {
                    let id = pathtype_id(parts[1]);
                    let expected: f32 = parts[2].parse().unwrap();
                    assert_eq!(
                        path_type::default_malus(id),
                        expected,
                        "PathType {} malus mismatch",
                        parts[1]
                    );
                    pathtypes_checked += 1;
                }
                "path" => {
                    let actual = match parts[1] {
                        "detour" => run_grid(
                            BlockPos::new(0, 0, 1),
                            BlockPos::new(4, 0, 1),
                            16.0,
                            0,
                            true,
                            &hazard_grid,
                        ),
                        "reach1" => run_grid(
                            BlockPos::new(0, 0, 1),
                            BlockPos::new(4, 0, 1),
                            16.0,
                            1,
                            true,
                            &hazard_grid,
                        ),
                        "reach1_blocked" => run_grid(
                            BlockPos::new(0, 0, 1),
                            BlockPos::new(4, 0, 1),
                            16.0,
                            1,
                            true,
                            &blocked_goal,
                        ),
                        "partial" => run_grid(
                            BlockPos::new(0, 0, 1),
                            BlockPos::new(6, 0, 1),
                            16.0,
                            0,
                            true,
                            &sealed_grid,
                        ),
                        "limit" => run_grid(
                            BlockPos::new(0, 0, 0),
                            BlockPos::new(20, 0, 0),
                            5.0,
                            0,
                            false,
                            &corridor,
                        ),
                        other => panic!("unexpected path case {other}"),
                    };
                    let expected = parts[2..].join(" ");
                    assert_eq!(
                        actual, expected,
                        "Paper PathFinder mismatch on {}",
                        parts[1]
                    );
                    paths_checked += 1;
                }
                "body" => {
                    let tick: usize = parts[1].parse().unwrap();
                    let moving = tick == 22;
                    let moved_sq = if moving { 0.01 } else { 0.0 };
                    let yaw = if moving { 45.0 } else { 0.0 };
                    body_ctrl.tick(moved_sq, false, yaw, &mut body_yaw, &mut head_yaw, 75.0);
                    let expected_body: f32 = parts[2].parse().unwrap();
                    let expected_head: f32 = parts[3].parse().unwrap();
                    let expected_stable: u16 = parts[4].parse().unwrap();
                    assert!(
                        (body_yaw - expected_body).abs() < 1e-3,
                        "body tick {tick}: {body_yaw} vs {expected_body}"
                    );
                    assert!(
                        (head_yaw - expected_head).abs() < 1e-3,
                        "head tick {tick}: {head_yaw} vs {expected_head}"
                    );
                    assert_eq!(body_ctrl.head_stable_time, expected_stable);
                    body_ticks_checked += 1;
                }
                other => panic!("unexpected navigation probe record: {other}"),
            }
        }
        assert_eq!(pathtypes_checked, 27);
        assert_eq!(paths_checked, 5);
        assert_eq!(body_ticks_checked, 22);
    }
}
