//! Grid A* pathfinder and basic passive/hostile mob AI (`net.minecraft.world.level.pathfinder`
//! & `net.minecraft.world.entity.ai`).

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use crate::core::{BlockPos, Direction, GameRegistries, MobCategory, Vec3};

use super::{EntityId, ItemStack};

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
        matches!(
            self,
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
        )
    }

    pub fn burns_in_daylight(self) -> bool {
        matches!(
            self,
            Self::Zombie | Self::ZombieVillager | Self::Skeleton | Self::Drowned | Self::Phantom
        )
    }

    pub fn move_speed(self) -> f64 {
        match self {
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
            Self::IronGolem => 15.0,
            Self::WitherSkeleton => 4.0,
            Self::Skeleton => 2.0,
            Self::Enderman => 7.0,
            Self::Guardian => 6.0,
            Self::Piglin | Self::ZombifiedPiglin | Self::Blaze => 5.0,
            Self::Wolf | Self::MagmaCube => 4.0,
            Self::Zombie | Self::ZombieVillager | Self::Drowned | Self::Phantom => 3.0,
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
            | Self::ZombieVillager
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
    FollowOwner,
    MeleeChase,
    RangedBow,
    CreeperSwell,
    EndermanAnger,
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
    running: Vec<MobGoal>,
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
            stopped: std::mem::take(&mut self.running),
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

        let mut ordered = definitions.to_vec();
        ordered.sort_by_key(|entry| entry.priority);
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

/// Per-mob AI state stored on `Entity`.
#[derive(Debug, Clone)]
pub struct MobData {
    pub mob_kind: MobKind,
    /// Runtime goal ownership; rebuilt from current conditions after loading.
    pub goal_selector: GoalSelector,
    pub target_entity: Option<EntityId>,
    /// Main hand equipment determines the skeleton's bow or melee goal.
    pub main_hand: ItemStack,
    /// HurtByTargetGoal's attacker memory, ahead of nearest-target goals.
    pub hurt_by_target: Option<EntityId>,
    pub hurt_by_ticks: u16,
    /// UUID of the persisted target, resolved to a live `target_entity` after loading.
    pub target_uuid: Option<uuid::Uuid>,
    pub path: Vec<BlockPos>,
    pub path_index: usize,
    pub repath_cooldown: u16,
    /// Runtime progress check for Paper's 100-tick stuck detection.
    pub stuck_check_pos: Option<Vec3>,
    pub stuck_check_ticks: u16,
    pub timeout_node: Option<BlockPos>,
    pub timeout_ticks: u16,
    /// Doors opened while following a path; closed after the mob passes through.
    pub opened_doors: Vec<DoorVisit>,
    pub attack_cooldown: u16,
    /// Ticks since last player proximity / action (for 32..128 random despawn sphere).
    pub no_action_ticks: u32,
    /// Persistent mobs (bred, named, or tamed) never naturally despawn.
    pub persistence_required: bool,
    /// Creeper swell fuse (`0..=30` ticks; detonates at `30`).
    pub creeper_fuse: u8,
    /// Creeper swell direction (`-1` idle, `1` swelling) synced via `DATA_SWELL_DIR = 16`.
    pub creeper_swell_dir: i32,
    /// Charged creepers have twice the explosion radius.
    pub creeper_powered: bool,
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
    /// Consecutive visible ticks and bow-use ticks for Skeleton's ranged goal.
    pub bow_see_ticks: i16,
    pub bow_draw_ticks: u8,
    pub bow_strafe_ticks: u8,
    pub bow_strafe_clockwise: bool,
    pub bow_strafe_backwards: bool,
    pub attack_goal_ticks: u16,
    pub aggressive: bool,
    /// Guardian beam charge; resets when the target is lost or leaves sight.
    pub guardian_beam_ticks: u16,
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
        let main_hand = match mob_kind {
            MobKind::Skeleton => ItemStack::from_name("minecraft:bow", 1),
            MobKind::WitherSkeleton => ItemStack::from_name("minecraft:stone_sword", 1),
            _ => None,
        }
        .unwrap_or_default();
        Self {
            mob_kind,
            goal_selector: GoalSelector::default(),
            target_entity: None,
            main_hand,
            hurt_by_target: None,
            hurt_by_ticks: 0,
            target_uuid: None,
            path: Vec::new(),
            path_index: 0,
            repath_cooldown: 0,
            stuck_check_pos: None,
            stuck_check_ticks: 0,
            timeout_node: None,
            timeout_ticks: 0,
            opened_doors: Vec::new(),
            attack_cooldown: 0,
            no_action_ticks: 0,
            persistence_required: matches!(mob_kind, MobKind::Villager | MobKind::IronGolem),
            creeper_fuse: 0,
            creeper_swell_dir: -1,
            creeper_powered: false,
            is_baby: false,
            sheared: false,
            angry_ticks: 0,
            love_ticks: 0,
            panic_ticks: 0,
            ranged_cooldown: 0,
            bow_see_ticks: 0,
            bow_draw_ticks: 0,
            bow_strafe_ticks: 0,
            bow_strafe_clockwise: false,
            bow_strafe_backwards: false,
            attack_goal_ticks: 0,
            aggressive: false,
            guardian_beam_ticks: 0,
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

    pub fn holds_bow(&self) -> bool {
        !self.main_hand.is_empty()
            && GameRegistries::global().item_id("minecraft:bow") == Some(self.main_hand.item_id)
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
        let stalled = self.stuck_check_ticks > 100
            && pos.distance_squared(anchor) < (speed.min(1.0).powi(2) * 25.0).powi(2);
        if self.stuck_check_ticks > 100 {
            self.stuck_check_ticks = 0;
            self.stuck_check_pos = Some(pos);
        }
        if stalled || timed_out {
            self.path.clear();
            self.path_index = 0;
            self.repath_cooldown = 0;
            self.timeout_node = None;
            self.timeout_ticks = 0;
            return true;
        }
        false
    }

    pub fn reset_navigation_progress(&mut self) {
        self.stuck_check_pos = None;
        self.stuck_check_ticks = 0;
        self.timeout_node = None;
        self.timeout_ticks = 0;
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

        let mut adjacent = Vec::with_capacity(26);
        neighbors(current.pos, &mut adjacent);
        for next in adjacent {
            let Some(cost) = node_cost(next) else {
                continue;
            };
            let vertical_cost = (next.y - current.pos.y).abs();
            let tentative_g = current.g_cost + cost.max(1) + vertical_cost;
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

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_stuck_clears_a_stalled_path() {
        let mut mob = MobData::new(MobKind::Zombie);
        let waypoint = BlockPos::new(4, 64, 0);
        mob.path = vec![waypoint];
        let pos = Vec3::new(0.5, 64.0, 0.5);
        for _ in 0..100 {
            assert!(!mob.navigation_stuck(pos, 0.23, waypoint));
        }
        assert!(mob.navigation_stuck(pos, 0.23, waypoint));
        assert!(mob.path.is_empty());
        assert_eq!(mob.repath_cooldown, 0);
    }

    #[test]
    fn navigation_progress_prevents_false_stuck_detection() {
        let mut mob = MobData::new(MobKind::Zombie);
        let waypoint = BlockPos::new(30, 64, 0);
        mob.path = vec![waypoint];
        for tick in 0..=100 {
            let pos = Vec3::new(0.5 + f64::from(tick) * 0.03, 64.0, 0.5);
            assert!(!mob.navigation_stuck(pos, 0.23, waypoint));
        }
        assert_eq!(mob.path, vec![waypoint]);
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
    }
}
