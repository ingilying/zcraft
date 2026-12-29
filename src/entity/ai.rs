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

    /// Species that spend their air supply out of water.
    pub(crate) fn aquatic_air(self) -> Option<i32> {
        match self.entity_type_name() {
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

    pub fn is_hostile(self) -> bool {
        self.category() == MobCategory::Monster
    }

    /// Base FOLLOW_RANGE from DefaultAttributes and the species' attribute builder.
    pub fn follow_range(self) -> f64 {
        Self::base_follow_range(self.entity_type_name())
    }

    pub(crate) fn uses_persistent_anger(self) -> bool {
        matches!(
            self,
            Self::Enderman | Self::ZombifiedPiglin | Self::Wolf | Self::IronGolem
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
            Self::Zombie | Self::ZombieVillager | Self::Skeleton | Self::Drowned | Self::Phantom
        )
    }

    pub fn move_speed(self) -> f64 {
        match self {
            Self::Generic(_) => 0.10,
            Self::Enderman | Self::Spider | Self::Piglin | Self::Wolf | Self::Cat => 0.16,
            Self::Zombie
            | Self::ZombieVillager
            | Self::Skeleton
            | Self::Creeper
            | Self::ZombifiedPiglin
            | Self::Blaze
            | Self::WitherSkeleton
            | Self::Drowned
            | Self::Guardian
            | Self::Phantom
            | Self::Witch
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

    pub fn attack_damage(self) -> f32 {
        match self {
            Self::Generic(species) => species.spec().damage,
            Self::Giant => 50.0,
            Self::IronGolem => 15.0,
            Self::WitherSkeleton => 4.0,
            Self::Skeleton | Self::Illusioner => 2.0,
            Self::Enderman => 7.0,
            Self::Guardian => 6.0,
            Self::Piglin | Self::ZombifiedPiglin | Self::Blaze => 5.0,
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
                "minecraft:armadillo" => {
                    let (hw, h) = self.dimensions();
                    (hw * 0.6, h * 0.6)
                }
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
            ),
            _ => false,
        }
    }

    /// Returns the food item IDs that tempt & breed this passive mob.
    pub fn tempt_item_names(self) -> &'static [&'static str] {
        match self {
            Self::Cow | Self::Sheep => &["minecraft:wheat"],
            Self::Pig => &["minecraft:carrot", "minecraft:potato", "minecraft:beetroot"],
            Self::Chicken => &[
                "minecraft:wheat_seeds",
                "minecraft:melon_seeds",
                "minecraft:pumpkin_seeds",
                "minecraft:beetroot_seeds",
                "minecraft:torchflower_seeds",
                "minecraft:pitcher_pod",
            ],
            Self::Wolf => &["minecraft:beef", "minecraft:porkchop", "minecraft:mutton"],
            Self::Cat => &["minecraft:cod", "minecraft:salmon"],
            _ => &[],
        }
    }
}

/// Feline species avoided by `Creeper` at equal priority 3 (`Creeper.registerGoals`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvoidSpecies {
    Ocelot,
    Cat,
}

/// Modular AI goal types evaluated by `GoalSelector`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MobGoal {
    #[default]
    RandomStroll,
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
            Self::TemptFood => Some(1),
            _ => None,
        }
    }
}

/// One registered goal. Flags describe controls reserved while it runs.
#[derive(Debug, Clone, Copy)]
pub struct GoalDefinition<G = MobGoal> {
    pub goal: G,
    pub priority: u8,
    pub flags: u8,
    pub interruptible: bool,
}

pub const GOAL_MOVE: u8 = 1;
pub const GOAL_LOOK: u8 = 2;
pub const GOAL_JUMP: u8 = 4;
pub const GOAL_TARGET: u8 = 8;

/// Default control flags claimed by a goal (`Goal.Flag` set in Paper).
pub fn default_mob_goal_flags(goal: MobGoal) -> u8 {
    match goal {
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
        // Ghast.registerGoals: `GhastShootFireballGoal` claims no flags.
        ("minecraft:ghast", MobGoal::RangedBow) => 0,
        // Squid.registerGoals: `SquidRandomMovementGoal` claims no flags.
        ("minecraft:squid" | "minecraft:glow_squid", MobGoal::RandomStroll) => 0,
        // Slime/MagmaCube.addBehaviourGoals: `CubeMobAttackGoal` claims LOOK.
        ("minecraft:slime" | "minecraft:magma_cube", MobGoal::MeleeChase) => GOAL_LOOK,
        // AbstractCubeMob.registerGoals: `CubeMobRandomDirectionGoal` claims LOOK.
        (
            "minecraft:slime" | "minecraft:magma_cube" | "minecraft:sulfur_cube",
            MobGoal::RandomStroll,
        ) => GOAL_LOOK,
        // Phantom.registerGoals: `PhantomAttackStrategyGoal` claims no flags.
        ("minecraft:phantom", MobGoal::MeleeChase) => 0,
        // Vex.registerGoals: `VexChargeAttackGoal` claims MOVE only.
        ("minecraft:vex", MobGoal::MeleeChase) => GOAL_MOVE,
        _ => default_mob_goal_flags(goal),
    }
}

/// Default registration priority of `goal`, matching the priorities the production
/// goal definitions used before the per-species lookup existed.
pub fn default_mob_goal_priority(goal: MobGoal) -> u8 {
    match goal {
        MobGoal::Panic | MobGoal::EndermanAnger => 1,
        MobGoal::TemptFood | MobGoal::TemptStick => 3,
        MobGoal::Breed
        | MobGoal::MeleeChase
        | MobGoal::RangedBow
        | MobGoal::CreeperSwell
        | MobGoal::NetherMob => 2,
        MobGoal::AvoidEntity(_) => 3,
        MobGoal::FollowOwner => 6,
        MobGoal::RandomStroll => 8,
    }
}

/// Registration priority of `goal` on `kind`, per the Paper `addGoal` priority of the
/// manifest rows that the Rust goal stands in for. Species without a Paper priority keep
/// `default_mob_goal_priority`.
pub fn mob_goal_priority(kind: MobKind, goal: MobGoal) -> u8 {
    match (kind.entity_type_name(), goal) {
        // Squid.registerGoals:60 `SquidRandomMovementGoal` at 0.
        ("minecraft:glow_squid" | "minecraft:squid", MobGoal::RandomStroll) => 0,
        // SnowGolem.registerGoals:57 / Witch.registerGoals:70 at 2.
        ("minecraft:snow_golem" | "minecraft:witch", MobGoal::RandomStroll) => 2,
        // Endermite.registerGoals:44 / Phantom.registerGoals:78 at 3.
        ("minecraft:endermite" | "minecraft:phantom", MobGoal::RandomStroll) => 3,
        // Dolphin.registerGoals:171, IronGolem.registerGoals:72, AbstractCubeMob.registerGoals:63 at 4.
        (
            "minecraft:dolphin"
            | "minecraft:iron_golem"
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
            | "minecraft:happy_ghast"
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
        // IronGolem.registerGoals:69 / Phantom.registerGoals:76 at 1.
        ("minecraft:iron_golem" | "minecraft:phantom", MobGoal::MeleeChase) => 1,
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
        ("minecraft:skeleton", MobGoal::RangedBow) => 4,
        // Illusioner.registerGoals:70 at 6.
        ("minecraft:illusioner", MobGoal::RangedBow) => 6,
        // Ghast.registerGoals:60 at 7.
        ("minecraft:ghast", MobGoal::RangedBow) => 7,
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
        TargetGoal::HurtBy | TargetGoal::OwnerHurtBy => 1,
        TargetGoal::OwnerHurt => 2,
        TargetGoal::Nearest(TargetClass::Player) => 2,
        TargetGoal::Nearest(_) => 3,
    }
}

/// Generated species that need their own target table.
const SLIME: MobKind = generic_kind("minecraft:slime");
const VEX: MobKind = generic_kind("minecraft:vex");
const RAVAGER: MobKind = generic_kind("minecraft:ravager");
const EVOKER: MobKind = generic_kind("minecraft:evoker");

/// Registration priority of target `goal` on `kind`, per the Paper `addGoal` priority.
pub(crate) const fn target_goal_priority(kind: MobKind, goal: TargetGoal) -> u8 {
    match (kind, goal) {
        // Creeper.registerGoals:75 at 2.
        (MobKind::Creeper | MobKind::Enderman | MobKind::IronGolem, TargetGoal::HurtBy) => 2,
        // Creeper.registerGoals:74, Ghast.registerGoals:61, MagmaCube.addTargetingGoals:44,
        // Slime.addTargetingGoals:43, Phantom.registerGoals:79 at 1.
        (
            MobKind::Creeper
            | MobKind::Enderman
            | MobKind::Ghast
            | MobKind::MagmaCube
            | MobKind::Phantom
            | SLIME,
            TargetGoal::Nearest(TargetClass::Player),
        ) => 1,
        // Witch.registerGoals:75, Vex.registerGoals:95, Ravager.registerGoals:83 at 3.
        (
            MobKind::Witch | MobKind::IronGolem | VEX | RAVAGER,
            TargetGoal::Nearest(TargetClass::Player),
        ) => 3,
        (MobKind::Wolf, TargetGoal::HurtBy) => 3,
        // Wolf.registerGoals:145 at 4.
        (MobKind::Wolf, TargetGoal::Nearest(TargetClass::Player)) => 4,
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
        // IronGolem.registerGoals:79 passes 5.
        (MobKind::IronGolem, TargetGoal::Nearest(TargetClass::Hostile)) => 5,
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
pub(crate) const fn target_goal_flags(kind: MobKind, _goal: TargetGoal) -> u8 {
    match kind {
        // Phantom.registerGoals: `PhantomAttackPlayerTargetGoal` claims no flags.
        MobKind::Phantom => 0,
        _ => GOAL_TARGET,
    }
}

/// Identity of a nearest-target registration. Equal priorities still compete
/// in registration order, and the incumbent keeps TARGET while it is valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetClass {
    Player,
    Villager,
    IronGolem,
    Piglin,
    Hostile,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TargetGoal {
    #[default]
    HurtBy,
    OwnerHurtBy,
    OwnerHurt,
    Nearest(TargetClass),
}

impl TargetGoal {
    /// NearestAttackableTargetGoal checks sight on acquisition even when
    /// mustSee is false. This flag only controls continuation.
    pub(crate) fn tracks_sight(self) -> bool {
        !matches!(
            self,
            Self::OwnerHurtBy
                | Self::OwnerHurt
                | Self::Nearest(TargetClass::Villager | TargetClass::Hostile)
        )
    }

    const fn register(self, kind: MobKind) -> GoalDefinition<Self> {
        GoalDefinition {
            goal: self,
            priority: target_goal_priority(kind, self),
            flags: target_goal_flags(kind, self),
            interruptible: true,
        }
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
        const PIGLIN: GoalDefinition<TargetGoal> =
            Nearest(Piglin).register(MobKind::WitherSkeleton);
        const GOLEM_PLAYER: GoalDefinition<TargetGoal> =
            Nearest(Player).register(MobKind::IronGolem);
        const HOSTILE: GoalDefinition<TargetGoal> = Nearest(Hostile).register(MobKind::IronGolem);
        const PHANTOM_PLAYER: GoalDefinition<TargetGoal> =
            Nearest(Player).register(MobKind::Phantom);
        const GHAST_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(MobKind::Ghast);
        const MAGMA_CUBE_PLAYER: GoalDefinition<TargetGoal> =
            Nearest(Player).register(MobKind::MagmaCube);
        const SLIME_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(SLIME);
        const RAVAGER_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(RAVAGER);
        const VEX_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(VEX);
        const WITCH_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(MobKind::Witch);
        const WOLF_DEFEND: GoalDefinition<TargetGoal> = OwnerHurtBy.register(MobKind::Wolf);
        const WOLF_ASSIST: GoalDefinition<TargetGoal> = OwnerHurt.register(MobKind::Wolf);
        const WOLF_HURT: GoalDefinition<TargetGoal> = HurtBy.register(MobKind::Wolf);
        const WOLF_PLAYER: GoalDefinition<TargetGoal> = Nearest(Player).register(MobKind::Wolf);
        match kind {
            MobKind::Giant => &[],
            MobKind::Generic(_) if kind.entity_type_name() == "minecraft:ender_dragon" => &[],
            MobKind::Creeper => &[CREEPER_PLAYER, CREEPER_HURT],
            MobKind::Zombie | MobKind::ZombieVillager | MobKind::Drowned | MobKind::Illusioner => {
                &[HURT, PLAYER, VILLAGER, GOLEM]
            }
            MobKind::Skeleton | MobKind::Spider => &[HURT, PLAYER, GOLEM],
            // WitherSkeleton.registerGoals adds piglins before calling super.
            MobKind::WitherSkeleton => &[PIGLIN, HURT, PLAYER, GOLEM],
            MobKind::IronGolem => &[CREEPER_HURT, GOLEM_PLAYER, HOSTILE],
            MobKind::ZombifiedPiglin => &[HURT, PLAYER],
            MobKind::Enderman => &[CREEPER_PLAYER, CREEPER_HURT],
            MobKind::Phantom => &[PHANTOM_PLAYER],
            MobKind::Ghast => &[GHAST_PLAYER],
            MobKind::MagmaCube => &[MAGMA_CUBE_PLAYER],
            MobKind::Witch => &[WITCH_PLAYER],
            MobKind::Wolf => &[WOLF_DEFEND, WOLF_ASSIST, WOLF_HURT, WOLF_PLAYER],
            SLIME => &[SLIME_PLAYER],
            RAVAGER => &[RAVAGER_PLAYER],
            VEX => &[VEX_PLAYER],
            _ => &[PLAYER],
        }
    }
}

pub const MAX_RUNNING_GOALS: usize = 13;
pub type GoalSelector = RegisteredGoals<MobGoal, MAX_RUNNING_GOALS>;
/// Every species has at most one target goal that claims TARGET, so at most one can run.
pub(crate) type TargetSelector = RegisteredGoals<TargetGoal, 1>;

impl GoalSelector {
    pub(crate) fn should_tick(&self, goal: MobGoal, full: bool) -> bool {
        self.is_running(goal)
            && (full
                || matches!(
                    goal,
                    MobGoal::MeleeChase | MobGoal::RangedBow | MobGoal::CreeperSwell
                ))
    }
}

/// Paper-style priority arbitration for registered goals. A running goal keeps its controls
/// until it fails `can_continue` or a strictly higher-priority goal replaces it.
#[derive(Debug, Clone)]
pub struct RegisteredGoals<G, const N: usize> {
    // Only the prefix is live. One byte for its length keeps the 13-slot
    // action selector within the MobCore inline storage budget.
    running: [G; N],
    len: u8,
    // Lower 4 bits store disabled GOAL_* control flags; bits 4..=5 store EAR 2 curRate mod 3.
    control_and_rate: u8,
}

impl<G: Copy + Default, const N: usize> Default for RegisteredGoals<G, N> {
    fn default() -> Self {
        const {
            assert!(N <= u8::MAX as usize);
        }
        Self {
            running: [G::default(); N],
            len: 0,
            control_and_rate: 0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoalChanges<G = MobGoal> {
    pub started: Vec<G>,
    pub stopped: Vec<G>,
}

impl<G: Copy + Default + Eq, const N: usize> RegisteredGoals<G, N> {
    fn active(&self) -> &[G] {
        &self.running[..usize::from(self.len)]
    }

    fn retain(&mut self, mut keep: impl FnMut(G) -> bool) {
        let mut count = 0;
        for i in 0..self.len {
            let goal = self.running[usize::from(i)];
            if keep(goal) {
                self.running[usize::from(count)] = goal;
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

    /// Stops any currently running goal whose `flags_of(goal)` overlaps `disabled_flags`.
    pub fn stop_disabled(&mut self, mut flags_of: impl FnMut(G) -> u8) -> bool {
        let before = self.len;
        let disabled = self.disabled_flags();
        self.retain(|goal| flags_of(goal) & disabled == 0);
        self.len != before
    }

    /// Paper EAR 2 `GoalSelector.inactiveTick`: increments `curRate` and ticks every 3rd inactive pass.
    pub fn inactive_tick(&mut self) -> bool {
        let next = (((self.control_and_rate >> 4) + 1) % 3) & 0x03;
        self.control_and_rate = (self.control_and_rate & 0x0F) | (next << 4);
        next == 0
    }

    pub fn is_running(&self, goal: G) -> bool {
        self.active().contains(&goal)
    }

    pub fn remove(&mut self, goal: G) -> bool {
        let Some(index) = self.active().iter().position(|g| *g == goal) else {
            return false;
        };
        self.running
            .copy_within(index + 1..usize::from(self.len), index);
        self.len -= 1;
        true
    }

    pub fn has_running_goal(&self) -> bool {
        self.len != 0
    }

    pub fn stop_all(&mut self) -> GoalChanges<G> {
        let stopped = self.active().to_vec();
        self.len = 0;
        GoalChanges {
            started: Vec::new(),
            stopped,
        }
    }

    /// Definitions are visited in registration order. Priority controls replacement only.
    pub fn update(
        &mut self,
        definitions: &[GoalDefinition<G>],
        can_use: impl FnMut(G) -> bool,
        can_continue: impl FnMut(G) -> bool,
    ) -> GoalChanges<G> {
        self.update_traced(definitions, can_use, can_continue, |_, _| {})
    }

    pub(crate) fn update_traced(
        &mut self,
        definitions: &[GoalDefinition<G>],
        mut can_use: impl FnMut(G) -> bool,
        mut can_continue: impl FnMut(G) -> bool,
        mut on_change: impl FnMut(G, bool),
    ) -> GoalChanges<G> {
        let mut changes = GoalChanges::default();
        // Dynamic removal precedes cleanup of the remaining registrations.
        self.retain(|goal| {
            let registered = definitions.iter().any(|d| d.goal == goal);
            if !registered {
                changes.stopped.push(goal);
                on_change(goal, false);
            }
            registered
        });

        let disabled = self.disabled_flags();
        let mut locks = [None; u8::BITS as usize];
        for entry in definitions {
            if !self.is_running(entry.goal) {
                continue;
            }
            if entry.flags & disabled != 0 || !can_continue(entry.goal) {
                self.remove(entry.goal);
                changes.stopped.push(entry.goal);
                on_change(entry.goal, false);
            } else {
                for flag in control_indices(entry.flags) {
                    locks[flag] = Some(entry);
                }
            }
        }

        // Paper checks all locks before canUse (which may consume RNG). When a
        // goal loses MOVE, its other locks survive until the next cleanup.
        for candidate in definitions {
            if self.is_running(candidate.goal)
                || candidate.flags & disabled != 0
                || control_indices(candidate.flags).any(|flag| {
                    locks[flag].is_some_and(|owner| {
                        !owner.interruptible || candidate.priority >= owner.priority
                    })
                })
                || !can_use(candidate.goal)
            {
                continue;
            }
            for flag in control_indices(candidate.flags) {
                if let Some(owner) = locks[flag].replace(candidate)
                    && self.remove(owner.goal)
                {
                    changes.stopped.push(owner.goal);
                    on_change(owner.goal, false);
                }
            }
            self.running[usize::from(self.len)] = candidate.goal;
            self.len += 1;
            changes.started.push(candidate.goal);
            on_change(candidate.goal, true);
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
        MobKind::Giant => &[],
        MobKind::Generic(_) if kind.entity_type_name() == "minecraft:ender_dragon" => &[],
        MobKind::Generic(_) if kind.is_hostile() && kind.attack_damage() > 0.0 => {
            &[MobGoal::MeleeChase, MobGoal::RandomStroll]
        }
        MobKind::Generic(_) => &[MobGoal::RandomStroll],
        MobKind::Pig => &[
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::TemptStick,
            MobGoal::TemptFood,
            MobGoal::RandomStroll,
        ],
        MobKind::Cow | MobKind::Sheep | MobKind::Chicken => &[
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::TemptFood,
            MobGoal::RandomStroll,
        ],
        MobKind::Bat | MobKind::GlowSquid | MobKind::Villager => &[MobGoal::RandomStroll],
        MobKind::Cat => &[MobGoal::FollowOwner, MobGoal::RandomStroll],
        MobKind::Wolf => &[
            MobGoal::MeleeChase,
            MobGoal::FollowOwner,
            MobGoal::RandomStroll,
        ],
        MobKind::IronGolem => &[MobGoal::MeleeChase, MobGoal::RandomStroll],
        MobKind::Zombie
        | MobKind::ZombieVillager
        | MobKind::Spider
        | MobKind::Endermite
        | MobKind::WitherSkeleton
        | MobKind::MagmaCube
        | MobKind::Drowned
        | MobKind::Guardian
        | MobKind::Phantom => &[MobGoal::MeleeChase, MobGoal::RandomStroll],
        MobKind::Skeleton => &[
            MobGoal::RangedBow,
            MobGoal::MeleeChase,
            MobGoal::RandomStroll,
        ],
        MobKind::Ghast | MobKind::Witch | MobKind::Illusioner => {
            &[MobGoal::RangedBow, MobGoal::RandomStroll]
        }
        MobKind::Creeper => &[
            MobGoal::CreeperSwell,
            MobGoal::AvoidEntity(AvoidSpecies::Ocelot),
            MobGoal::AvoidEntity(AvoidSpecies::Cat),
            MobGoal::MeleeChase,
            MobGoal::RandomStroll,
        ],
        MobKind::Enderman => &[
            MobGoal::EndermanAnger,
            MobGoal::MeleeChase,
            MobGoal::RandomStroll,
        ],
        MobKind::ZombifiedPiglin | MobKind::Piglin | MobKind::Blaze => &[
            MobGoal::NetherMob,
            MobGoal::MeleeChase,
            MobGoal::RandomStroll,
        ],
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
        let definitions = goals.map(|goal| GoalDefinition {
            goal,
            priority: 1,
            flags: 0,
            interruptible: true,
        });
        let mut selector = GoalSelector::default();
        assert!(selector.running.len() >= goals.len());
        assert_eq!(
            selector.update(&definitions, |_| true, |_| true).started,
            goals
        );
        assert_eq!(
            selector
                .update(&definitions, |_| false, |g| g != Panic && g != RangedBow)
                .stopped,
            [Panic, RangedBow]
        );
        assert_eq!(
            selector.update(&definitions, |_| true, |_| true).started,
            [Panic, RangedBow]
        );
        assert_eq!(
            selector.stop_all().stopped,
            [
                RandomStroll,
                Breed,
                TemptStick,
                TemptFood,
                FollowOwner,
                AvoidEntity(AvoidSpecies::Ocelot),
                AvoidEntity(AvoidSpecies::Cat),
                MeleeChase,
                CreeperSwell,
                EndermanAnger,
                NetherMob,
                Panic,
                RangedBow
            ]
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
            MobGoal::RandomStroll => "RandomStroll",
            MobGoal::Panic => "Panic",
            MobGoal::Breed => "Breed",
            MobGoal::TemptStick => "TemptStick",
            MobGoal::TemptFood => "TemptFood",
            MobGoal::FollowOwner => "FollowOwner",
            MobGoal::AvoidEntity(AvoidSpecies::Ocelot) => "AvoidOcelot",
            MobGoal::AvoidEntity(AvoidSpecies::Cat) => "AvoidCat",
            MobGoal::MeleeChase => "MeleeChase",
            MobGoal::RangedBow => "RangedBow",
            MobGoal::CreeperSwell => "CreeperSwell",
            MobGoal::EndermanAnger => "EndermanAnger",
            MobGoal::NetherMob => "NetherMob",
        }
    }

    fn mob_goal_by_manifest_name(name: &str) -> Option<MobGoal> {
        [
            MobGoal::RandomStroll,
            MobGoal::Panic,
            MobGoal::Breed,
            MobGoal::TemptStick,
            MobGoal::TemptFood,
            MobGoal::FollowOwner,
            MobGoal::AvoidEntity(AvoidSpecies::Ocelot),
            MobGoal::AvoidEntity(AvoidSpecies::Cat),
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
            TargetGoal::Nearest(TargetClass::Player),
            TargetGoal::Nearest(TargetClass::Villager),
            TargetGoal::Nearest(TargetClass::IronGolem),
            TargetGoal::Nearest(TargetClass::Piglin),
            TargetGoal::Nearest(TargetClass::Hostile),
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
            TargetGoal::Nearest(TargetClass::Player) => "NearestPlayer",
            TargetGoal::Nearest(TargetClass::Villager) => "NearestVillager",
            TargetGoal::Nearest(TargetClass::IronGolem) => "NearestIronGolem",
            TargetGoal::Nearest(TargetClass::Piglin) => "NearestPiglin",
            TargetGoal::Nearest(TargetClass::Hostile) => "NearestHostile",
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
            let targeting = kind.is_hostile()
                || matches!(
                    kind,
                    MobKind::Wolf | MobKind::IronGolem | MobKind::ZombifiedPiglin
                );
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
            (RandomStroll, 8, GOAL_MOVE),
            (TemptFood, 2, GOAL_MOVE | GOAL_LOOK),
            (Panic, 1, GOAL_MOVE),
            (EndermanAnger, 3, GOAL_LOOK),
        ]
        .into_iter()
        .map(|(goal, priority, flags)| GoalDefinition {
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
                6 => definitions.retain(|d| d.goal != TemptFood),
                _ => {}
            }
            let events = RefCell::new(Vec::new());
            let record = |event: char, goal| {
                let name = match goal {
                    RandomStroll => "stroll",
                    TemptFood => "tempt",
                    Panic => "panic",
                    EndermanAnger => "look",
                    _ => unreachable!(),
                };
                events.borrow_mut().push(format!("{event}{name}"));
                step < 3 || goal != Panic
            };
            selector.update_traced(
                &definitions,
                |g| record('?', g),
                |g| record('=', g),
                |g, started| {
                    record(if started { '+' } else { '-' }, g);
                },
            );
            for entry in &definitions {
                if selector.is_running(entry.goal) {
                    record('*', entry.goal);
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
                        |g| target('?', g),
                        |g| target('=', g),
                        |g, start| {
                            target(if start { '+' } else { '-' }, g);
                        },
                    );
                    for d in definitions {
                        if combat.target_selector.is_running(d.goal) {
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
                if actions.should_tick(melee.goal, full) {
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

        // Distinct registration slot indices `(u8, MobGoal)` also verify same-variant instances.
        let definitions = [
            GoalDefinition {
                goal: (0u8, CreeperSwell),
                priority: 2,
                flags: GOAL_MOVE,
                interruptible: true,
            },
            GoalDefinition {
                goal: (1u8, AvoidEntity(AvoidSpecies::Ocelot)),
                priority: 3,
                flags: GOAL_MOVE,
                interruptible: true,
            },
            GoalDefinition {
                goal: (2u8, AvoidEntity(AvoidSpecies::Cat)),
                priority: 3,
                flags: GOAL_MOVE,
                interruptible: true,
            },
            GoalDefinition {
                goal: (3u8, TemptFood),
                priority: 4,
                flags: GOAL_MOVE | GOAL_LOOK,
                interruptible: false,
            },
            GoalDefinition {
                goal: (4u8, MeleeChase),
                priority: 4,
                flags: GOAL_MOVE | GOAL_LOOK,
                interruptible: true,
            },
            GoalDefinition {
                goal: (5u8, RandomStroll),
                priority: 5,
                flags: GOAL_MOVE,
                interruptible: true,
            },
        ];
        let name_of = |(slot, _): (u8, MobGoal)| match slot {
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
        let mut selector = RegisteredGoals::<(u8, MobGoal), 6>::default();
        for step in 1..=5 {
            let events = RefCell::new(vec![format!("active/{step}")]);
            let eval = |op: char, key: (u8, MobGoal)| {
                events.borrow_mut().push(format!("{op}{}", name_of(key)));
                match key.0 {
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
                |k| eval('?', k),
                |k| eval('=', k),
                |k, start| {
                    events.borrow_mut().push(format!(
                        "{}{}",
                        if start { '+' } else { '-' },
                        name_of(k)
                    ));
                },
            );
            for d in &definitions {
                if selector.is_running(d.goal) {
                    events.borrow_mut().push(format!("*{}", name_of(d.goal)));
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
                let eval = |op: char, key: (u8, MobGoal)| {
                    events.borrow_mut().push(format!("{op}{}", name_of(key)));
                    match key.0 {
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
                    |k| eval('?', k),
                    |k| eval('=', k),
                    |k, start| {
                        events.borrow_mut().push(format!(
                            "{}{}",
                            if start { '+' } else { '-' },
                            name_of(k)
                        ));
                    },
                );
                for d in &definitions {
                    if selector.is_running(d.goal) {
                        events.borrow_mut().push(format!("*{}", name_of(d.goal)));
                    }
                }
            }
            assert_eq!(events.into_inner().join(" "), lines.next().unwrap());
        }
        assert_eq!(lines.next(), None);
    }

    #[test]
    fn goal_selector_preempts_only_with_higher_priority() {
        let definitions = [
            GoalDefinition {
                goal: MobGoal::RandomStroll,
                priority: 8,
                flags: GOAL_MOVE,
                interruptible: true,
            },
            GoalDefinition {
                goal: MobGoal::TemptFood,
                priority: 2,
                flags: GOAL_MOVE | GOAL_LOOK,
                interruptible: true,
            },
            GoalDefinition {
                goal: MobGoal::Panic,
                priority: 1,
                flags: GOAL_MOVE,
                interruptible: true,
            },
        ];
        let mut selector = GoalSelector::default();
        let change = selector.update(&definitions, |g| g == MobGoal::RandomStroll, |_| true);
        assert_eq!(change.started, vec![MobGoal::RandomStroll]);
        let change = selector.update(&definitions, |g| g != MobGoal::Panic, |_| true);
        assert_eq!(change.stopped, vec![MobGoal::RandomStroll]);
        assert_eq!(change.started, vec![MobGoal::TemptFood]);
        let change = selector.update(&definitions, |_| true, |_| true);
        assert_eq!(change.stopped, vec![MobGoal::TemptFood]);
        assert_eq!(change.started, vec![MobGoal::Panic]);
        let change = selector.update(&definitions, |_| true, |_| true);
        assert_eq!(change, GoalChanges::default());
    }

    #[test]
    fn goal_selector_keeps_equal_priority_and_allows_independent_controls() {
        let definitions = [
            GoalDefinition {
                goal: MobGoal::RandomStroll,
                priority: 2,
                flags: GOAL_MOVE,
                interruptible: true,
            },
            GoalDefinition {
                goal: MobGoal::FollowOwner,
                priority: 2,
                flags: GOAL_MOVE,
                interruptible: true,
            },
            GoalDefinition {
                goal: MobGoal::EndermanAnger,
                priority: 3,
                flags: GOAL_TARGET,
                interruptible: true,
            },
        ];
        let mut selector = GoalSelector::default();
        let change = selector.update(&definitions, |_| true, |_| true);
        assert_eq!(
            change.started,
            vec![MobGoal::RandomStroll, MobGoal::EndermanAnger]
        );
        assert!(!selector.is_running(MobGoal::FollowOwner));

        let unsorted = [definitions[2], definitions[1], definitions[0]];
        let mut selector = GoalSelector::default();
        let change = selector.update(&unsorted, |_| true, |_| true);
        assert_eq!(
            change.started,
            vec![MobGoal::EndermanAnger, MobGoal::FollowOwner]
        );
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
}
