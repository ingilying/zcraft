//! Grid A* pathfinder and basic passive/hostile mob AI (`net.minecraft.world.level.pathfinder`
//! & `net.minecraft.world.entity.ai`).

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use tinyvec::ArrayVec;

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

    pub(super) fn from_saved_name(name: &str) -> Option<Self> {
        Self::from_name(name).or_else(|| {
            SPAWN_EGGS
                .iter()
                .position(|spec| spec.entity == name)
                .map(|i| Self::Generic(EggSpecies(i as u8)))
        })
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
            | Self::Witch => MobCategory::Monster,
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
            Self::Enderman => 40.0,
            Self::IronGolem => 100.0,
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
            | Self::Witch => 0.14,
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
            Self::IronGolem => 15.0,
            Self::WitherSkeleton => 4.0,
            Self::Skeleton => 2.0,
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
            Self::Ghast => (2.0, 4.0),
            Self::WitherSkeleton => (0.35, 2.4),
            Self::MagmaCube => (0.26, 0.52),
            Self::Guardian => (0.425, 0.85),
            Self::Phantom => (0.45, 0.5),
            Self::Villager | Self::Witch => (0.3, 1.95),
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
            "minecraft:evoker" | "minecraft:pillager" | "minecraft:vindicator" => 1.6575,
            "minecraft:fox" => 0.4,
            "minecraft:frog" => 0.425,
            "minecraft:ghast" | "minecraft:happy_ghast" => 2.6,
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
            ],
            Self::Wolf => &["minecraft:beef", "minecraft:porkchop", "minecraft:mutton"],
            Self::Cat => &["minecraft:cod", "minecraft:salmon"],
            _ => &[],
        }
    }
}

/// Modular AI goal types evaluated by `GoalSelector`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MobGoal {
    #[default]
    RandomStroll,
    Panic,
    TemptAndBreed,
    FollowOwner,
    MeleeChase,
    RangedBow,
    CreeperSwell,
    EndermanAnger,
    // Keep last. GoalSelector reserves one slot per distinct goal.
    NetherMob,
}

/// One registered goal. Flags describe controls reserved while it runs.
#[derive(Debug, Clone, Copy)]
pub struct GoalDefinition {
    pub goal: MobGoal,
    pub priority: u8,
    pub flags: u8,
    pub interruptible: bool,
}

pub const GOAL_MOVE: u8 = 1;
pub const GOAL_LOOK: u8 = 2;
pub const GOAL_JUMP: u8 = 4;
pub const GOAL_TARGET: u8 = 8;

/// Paper-style priority arbitration for registered goals. A running goal keeps its controls
/// until it fails `can_continue` or a strictly higher-priority goal replaces it.
#[derive(Debug, Clone, Default)]
pub struct GoalSelector {
    // Each distinct goal can run at most once. Keep insertion order for callbacks and stop_all.
    running: ArrayVec<[MobGoal; MobGoal::NetherMob as usize + 1]>,
    disabled_flags: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoalChanges {
    pub started: Vec<MobGoal>,
    pub stopped: Vec<MobGoal>,
}

impl GoalSelector {
    pub fn set_control_enabled(&mut self, flags: u8, enabled: bool) {
        if enabled {
            self.disabled_flags &= !flags;
        } else {
            self.disabled_flags |= flags;
        }
    }

    pub fn is_running(&self, goal: MobGoal) -> bool {
        self.running.contains(&goal)
    }

    pub fn stop_all(&mut self) -> GoalChanges {
        GoalChanges {
            started: Vec::new(),
            stopped: self.running.drain(..).collect(),
        }
    }

    pub fn update(
        &mut self,
        definitions: &[GoalDefinition],
        mut can_use: impl FnMut(MobGoal) -> bool,
        mut can_continue: impl FnMut(MobGoal) -> bool,
    ) -> GoalChanges {
        let mut changes = GoalChanges::default();
        let disabled_flags = self.disabled_flags;
        self.running.retain(|goal| {
            let keep = definitions
                .iter()
                .any(|entry| entry.goal == *goal && entry.flags & disabled_flags == 0)
                && can_continue(*goal);
            if !keep {
                changes.stopped.push(*goal);
            }
            keep
        });

        let mut sorted;
        let ordered = if definitions.is_sorted_by_key(|entry| entry.priority) {
            definitions
        } else {
            sorted = definitions.to_vec();
            sorted.sort_by_key(|entry| entry.priority);
            &sorted
        };
        for candidate in ordered {
            if self.is_running(candidate.goal)
                || candidate.flags & self.disabled_flags != 0
                || !can_use(candidate.goal)
            {
                continue;
            }
            let conflicts: Vec<GoalDefinition> = definitions
                .iter()
                .copied()
                .filter(|entry| self.is_running(entry.goal) && (entry.flags & candidate.flags) != 0)
                .collect();
            if conflicts
                .iter()
                .any(|entry| !entry.interruptible || candidate.priority >= entry.priority)
            {
                continue;
            }
            for conflict in conflicts {
                self.running.retain(|goal| *goal != conflict.goal);
                changes.stopped.push(conflict.goal);
            }
            self.running.push(candidate.goal);
            changes.started.push(candidate.goal);
        }
        changes
    }
}

/// Returns the ordered list of modular goals for a given `MobKind`.
pub fn goals_for_mob(kind: MobKind) -> &'static [MobGoal] {
    match kind {
        MobKind::Generic(_) if kind.is_hostile() && kind.attack_damage() > 0.0 => {
            &[MobGoal::MeleeChase, MobGoal::RandomStroll]
        }
        MobKind::Generic(_) => &[MobGoal::RandomStroll],
        MobKind::Pig | MobKind::Cow | MobKind::Sheep | MobKind::Chicken => &[
            MobGoal::Panic,
            MobGoal::TemptAndBreed,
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
        MobKind::Ghast | MobKind::Witch => &[MobGoal::RangedBow, MobGoal::RandomStroll],
        MobKind::Creeper => &[MobGoal::CreeperSwell, MobGoal::RandomStroll],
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
            TemptAndBreed,
            FollowOwner,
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
        assert_eq!(selector.running.capacity(), goals.len());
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
                TemptAndBreed,
                FollowOwner,
                MeleeChase,
                CreeperSwell,
                EndermanAnger,
                NetherMob,
                Panic,
                RangedBow
            ]
        );
        assert!(selector.stop_all().stopped.is_empty());
        assert!(size_of::<GoalSelector>() <= 16);
        assert!(size_of::<crate::entity::MobCore>() <= 32);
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
                goal: MobGoal::TemptAndBreed,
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
        assert_eq!(change.started, vec![MobGoal::TemptAndBreed]);
        let change = selector.update(&definitions, |_| true, |_| true);
        assert_eq!(change.stopped, vec![MobGoal::TemptAndBreed]);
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
            vec![MobGoal::FollowOwner, MobGoal::EndermanAnger]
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
