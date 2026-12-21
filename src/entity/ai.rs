//! Grid A* pathfinder and basic passive/hostile mob AI (`net.minecraft.world.level.pathfinder`
//! & `net.minecraft.world.entity.ai`).

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use crate::core::{BlockPos, Direction, MobCategory};

use super::EntityId;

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
}

impl MobKind {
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

    pub fn entity_type_name(self) -> &'static str {
        match self {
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

    pub fn max_health(self) -> f32 {
        match self {
            Self::Pig | Self::Cow | Self::GlowSquid | Self::Cat | Self::Ghast => 10.0,
            Self::Sheep | Self::Endermite | Self::Wolf => 8.0,
            Self::Chicken => 4.0,
            Self::Bat => 6.0,
            Self::Spider | Self::Piglin | Self::MagmaCube => 16.0,
            Self::Witch => 26.0,
            Self::Guardian => 30.0,
            Self::Enderman => 40.0,
            Self::IronGolem => 100.0,
            Self::Villager
            | Self::Zombie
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
        matches!(
            self,
            Self::Zombie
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
        )
    }

    pub fn burns_in_daylight(self) -> bool {
        matches!(
            self,
            Self::Zombie | Self::Skeleton | Self::Drowned | Self::Phantom
        )
    }

    pub fn move_speed(self) -> f64 {
        match self {
            Self::Enderman | Self::Spider | Self::Piglin | Self::Wolf | Self::Cat => 0.16,
            Self::Zombie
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
            Self::IronGolem => 15.0,
            Self::WitherSkeleton => 8.0,
            Self::Enderman => 7.0,
            Self::Guardian => 6.0,
            Self::Piglin | Self::ZombifiedPiglin | Self::Blaze => 5.0,
            Self::Wolf | Self::MagmaCube => 4.0,
            Self::Zombie | Self::Drowned | Self::Phantom => 3.0,
            Self::Spider | Self::Endermite => 2.0,
            _ => 0.0,
        }
    }

    pub fn dimensions(self) -> (f64, f64) {
        match self {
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
            Self::MagmaCube => (0.5, 1.0),
            Self::Guardian => (0.425, 0.85),
            Self::Phantom => (0.45, 0.5),
            Self::Villager | Self::Witch => (0.3, 1.95),
            Self::Zombie
            | Self::Skeleton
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobGoal {
    RandomStroll,
    Panic,
    TemptAndBreed,
    MeleeChase,
    RangedBow,
    CreeperSwell,
    EndermanAnger,
    NetherMob,
}

/// Returns the ordered list of modular goals for a given `MobKind`.
pub fn goals_for_mob(kind: MobKind) -> &'static [MobGoal] {
    match kind {
        MobKind::Pig | MobKind::Cow | MobKind::Sheep | MobKind::Chicken => &[
            MobGoal::Panic,
            MobGoal::TemptAndBreed,
            MobGoal::RandomStroll,
        ],
        MobKind::Bat | MobKind::GlowSquid | MobKind::Villager | MobKind::Cat => {
            &[MobGoal::RandomStroll]
        }
        MobKind::Wolf | MobKind::IronGolem => &[MobGoal::MeleeChase, MobGoal::RandomStroll],
        MobKind::Zombie
        | MobKind::Spider
        | MobKind::Endermite
        | MobKind::WitherSkeleton
        | MobKind::MagmaCube
        | MobKind::Drowned
        | MobKind::Guardian
        | MobKind::Phantom => &[MobGoal::MeleeChase, MobGoal::RandomStroll],
        MobKind::Skeleton | MobKind::Ghast | MobKind::Witch => {
            &[MobGoal::RangedBow, MobGoal::RandomStroll]
        }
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

/// Per-mob AI state stored on `Entity`.
#[derive(Debug, Clone)]
pub struct MobData {
    pub mob_kind: MobKind,
    pub target_entity: Option<EntityId>,
    /// UUID of the persisted target, resolved to a live `target_entity` after loading.
    pub target_uuid: Option<uuid::Uuid>,
    pub path: Vec<BlockPos>,
    pub path_index: usize,
    pub repath_cooldown: u16,
    pub attack_cooldown: u16,
    /// Ticks since last player proximity / action (for 32..128 random despawn sphere).
    pub no_action_ticks: u32,
    /// Persistent mobs (bred, named, or tamed) never naturally despawn.
    pub persistence_required: bool,
    /// Creeper swell fuse (`0..=30` ticks; detonates at `30`).
    pub creeper_fuse: u8,
    /// Creeper swell direction (`-1` idle, `1` swelling) synced via `DATA_SWELL_DIR = 16`.
    pub creeper_swell_dir: i32,
    /// Whether this ageable mob is a baby (`DATA_BABY_ID = 16`).
    pub is_baby: bool,
    /// Whether this sheep has been sheared.
    pub sheared: bool,
    /// Remaining ticks of anger/panic state.
    pub angry_ticks: u16,
    /// Remaining ticks of love/breeding state.
    pub love_ticks: u16,
    /// Remaining ticks of panic fleeing after taking damage.
    pub panic_ticks: u16,
    /// Bow/fireball charge ticks for Skeleton / Blaze.
    pub ranged_cooldown: u16,
    /// Remaining ticks of burning (e.g. undead in daylight).
    pub fire_ticks: u16,
    /// Villager profession ID (`0` = none, `1` = armorer, ..., `5` = farmer, etc.).
    pub villager_profession: i32,
    /// Villager trade tier (`1..=5`), XP, and per-offer use counters for locking/restocking.
    pub villager_level: i32,
    pub villager_xp: i32,
    pub trade_uses: Vec<i32>,
    /// Owner UUID for tamed pets (Wolf / Cat).
    pub owner_uuid: Option<uuid::Uuid>,
    /// Whether a tamed pet is currently sitting.
    pub sitting: bool,
    /// Entity ID of the player holding this mob on a lead.
    pub leashed_to: Option<EntityId>,
    /// Cooldown until next random stroll pick.
    pub stroll_cooldown: u16,
}

impl MobData {
    pub fn new(mob_kind: MobKind) -> Self {
        Self {
            mob_kind,
            target_entity: None,
            target_uuid: None,
            path: Vec::new(),
            path_index: 0,
            repath_cooldown: 0,
            attack_cooldown: 0,
            no_action_ticks: 0,
            persistence_required: matches!(mob_kind, MobKind::Villager | MobKind::IronGolem),
            creeper_fuse: 0,
            creeper_swell_dir: -1,
            is_baby: false,
            sheared: false,
            angry_ticks: 0,
            love_ticks: 0,
            panic_ticks: 0,
            ranged_cooldown: 0,
            fire_ticks: 0,
            villager_profession: 0,
            villager_level: 1,
            villager_xp: 0,
            trade_uses: Vec::new(),
            owner_uuid: None,
            sitting: false,
            leashed_to: None,
            stroll_cooldown: 40,
        }
    }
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
    if start == goal {
        return Some(Vec::new());
    }

    let mut open = BinaryHeap::new();
    let mut came_from: HashMap<BlockPos, BlockPos> = HashMap::new();
    let mut g_score: HashMap<BlockPos, i32> = HashMap::new();

    g_score.insert(start, 0);
    open.push(Node {
        pos: start,
        g_cost: 0,
        f_cost: manhattan(start, goal),
    });

    let mut expanded = 0usize;
    while let Some(current) = open.pop() {
        if current.pos == goal {
            let mut path = Vec::new();
            let mut cur = goal;
            while cur != start {
                path.push(cur);
                cur = *came_from.get(&cur)?;
            }
            path.reverse();
            return Some(path);
        }

        expanded += 1;
        if expanded > max_expanded {
            return None;
        }

        if current.g_cost > *g_score.get(&current.pos).unwrap_or(&i32::MAX) {
            continue;
        }

        for dir in [
            Direction::North,
            Direction::South,
            Direction::West,
            Direction::East,
        ] {
            let base = current.pos.relative(dir);
            for dy in [0, 1, -1] {
                let next = base.offset(0, dy, 0);
                if next != goal && !is_walkable(next) {
                    continue;
                }
                let tentative_g = current.g_cost + 1 + dy.abs();
                if tentative_g < *g_score.get(&next).unwrap_or(&i32::MAX) {
                    came_from.insert(next, current.pos);
                    g_score.insert(next, tentative_g);
                    open.push(Node {
                        pos: next,
                        g_cost: tentative_g,
                        f_cost: tentative_g + manhattan(next, goal),
                    });
                }
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
