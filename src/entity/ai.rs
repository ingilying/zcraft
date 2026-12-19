//! Grid A* pathfinder and basic passive/hostile mob AI (`net.minecraft.world.level.pathfinder`
//! & `net.minecraft.world.entity.ai`).

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use crate::core::{BlockPos, Direction};

use super::EntityId;

/// Supported basic passive and hostile mob species.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MobKind {
    Pig,
    Cow,
    Sheep,
    Zombie,
}

impl MobKind {
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().trim_start_matches("minecraft:") {
            "pig" => Some(Self::Pig),
            "cow" => Some(Self::Cow),
            "sheep" => Some(Self::Sheep),
            "zombie" => Some(Self::Zombie),
            _ => None,
        }
    }

    pub fn entity_type_name(self) -> &'static str {
        match self {
            Self::Pig => "minecraft:pig",
            Self::Cow => "minecraft:cow",
            Self::Sheep => "minecraft:sheep",
            Self::Zombie => "minecraft:zombie",
        }
    }

    pub fn max_health(self) -> f32 {
        match self {
            Self::Pig | Self::Cow => 10.0,
            Self::Sheep => 8.0,
            Self::Zombie => 20.0,
        }
    }

    pub fn is_hostile(self) -> bool {
        matches!(self, Self::Zombie)
    }

    pub fn move_speed(self) -> f64 {
        match self {
            Self::Zombie => 0.14,
            Self::Pig | Self::Cow | Self::Sheep => 0.10,
        }
    }

    pub fn attack_damage(self) -> f32 {
        match self {
            Self::Zombie => 3.0,
            _ => 0.0,
        }
    }

    pub fn dimensions(self) -> (f64, f64) {
        match self {
            Self::Pig => (0.45, 0.9),
            Self::Cow => (0.45, 1.4),
            Self::Sheep => (0.45, 1.3),
            Self::Zombie => (0.3, 1.95),
        }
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
