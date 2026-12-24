//! Basic fluid spread (water/lava) and redstone signal evaluation
//! (`net.minecraft.world.level.material` & `net.minecraft.world.level.redstone`).

use std::collections::{HashMap, VecDeque};

use crate::core::{BlockPos, Direction, GameRegistries};

/// Vanilla water flow tick delay (5 ticks = 0.25s).
pub const WATER_TICK_DELAY: u64 = 5;

/// Vanilla overworld lava flow tick delay (30 ticks = 1.5s).
pub const LAVA_TICK_DELAY: u64 = 30;

/// Maximum redstone wire signal strength.
pub const MAX_REDSTONE_POWER: u8 = 15;

/// Cached registry block IDs for fluid and redstone logic.
#[derive(Debug, Clone, Copy)]
pub struct SimulationBlocks {
    pub water: u32,
    pub lava: u32,
    pub redstone_block: u32,
    pub redstone_torch: u32,
    pub lever: u32,
    pub redstone_wire: u32,
    pub redstone_lamp: u32,
    pub repeater: u32,
}

impl SimulationBlocks {
    pub fn load() -> Self {
        let regs = GameRegistries::global();
        Self {
            water: regs.block_state_id("minecraft:water").unwrap_or(u32::MAX),
            lava: regs.block_state_id("minecraft:lava").unwrap_or(u32::MAX),
            redstone_block: regs
                .block_state_id("minecraft:redstone_block")
                .unwrap_or(u32::MAX),
            redstone_torch: regs
                .block_state_id("minecraft:redstone_torch")
                .unwrap_or(u32::MAX),
            lever: regs.block_state_id("minecraft:lever").unwrap_or(u32::MAX),
            redstone_wire: regs
                .block_state_id("minecraft:redstone_wire")
                .unwrap_or(u32::MAX),
            redstone_lamp: regs
                .block_state_id("minecraft:redstone_lamp")
                .unwrap_or(u32::MAX),
            repeater: regs
                .block_state_id("minecraft:repeater")
                .unwrap_or(u32::MAX),
        }
    }

    fn state_props(block_id: u32) -> Vec<(String, String)> {
        crate::core::BlockStateTable::global().properties(block_id)
    }

    fn prop_is_true(block_id: u32, key: &str) -> bool {
        Self::state_props(block_id)
            .iter()
            .any(|(k, v)| k == key && v == "true")
    }

    fn block_state_name(block_id: u32) -> Option<String> {
        crate::core::GameRegistries::global().block_name_from_state(block_id)
    }

    pub fn is_water(&self, block_id: u32) -> bool {
        Self::block_state_name(block_id).as_deref() == Some("minecraft:water")
    }

    pub fn is_lava(&self, block_id: u32) -> bool {
        Self::block_state_name(block_id).as_deref() == Some("minecraft:lava")
    }

    pub fn fluid_delay(&self, block_id: u32) -> Option<u64> {
        if self.is_water(block_id) {
            Some(WATER_TICK_DELAY)
        } else if self.is_lava(block_id) {
            Some(LAVA_TICK_DELAY)
        } else {
            None
        }
    }

    pub fn is_power_source(&self, block_id: u32) -> bool {
        let Some(name) = Self::block_state_name(block_id) else {
            return false;
        };
        match name.as_str() {
            "minecraft:redstone_block" => true,
            "minecraft:redstone_torch" | "minecraft:redstone_wall_torch" => {
                Self::prop_is_true(block_id, "lit")
            }
            "minecraft:lever"
            | "minecraft:repeater"
            | "minecraft:comparator"
            | "minecraft:observer"
            | "minecraft:tripwire_hook" => Self::prop_is_true(block_id, "powered"),
            _ if name.ends_with("_button") || name.ends_with("_pressure_plate") => {
                Self::prop_is_true(block_id, "powered")
            }
            _ => false,
        }
    }

    pub fn is_redstone_wire(&self, block_id: u32) -> bool {
        Self::block_state_name(block_id).as_deref() == Some("minecraft:redstone_wire")
    }

    pub fn is_redstone_lamp(&self, block_id: u32) -> bool {
        Self::block_state_name(block_id).as_deref() == Some("minecraft:redstone_lamp")
    }

    pub fn is_redstone_component(&self, block_id: u32) -> bool {
        let Some(name) = Self::block_state_name(block_id) else {
            return false;
        };
        matches!(
            name.as_str(),
            "minecraft:redstone_block"
                | "minecraft:redstone_torch"
                | "minecraft:redstone_wall_torch"
                | "minecraft:lever"
                | "minecraft:redstone_wire"
                | "minecraft:redstone_lamp"
                | "minecraft:repeater"
                | "minecraft:comparator"
                | "minecraft:observer"
                | "minecraft:piston"
                | "minecraft:sticky_piston"
                | "minecraft:tnt"
                | "minecraft:dispenser"
                | "minecraft:dropper"
                | "minecraft:hopper"
                | "minecraft:note_block"
                | "minecraft:tripwire_hook"
                | "minecraft:iron_door"
                | "minecraft:iron_trapdoor"
        ) || name.ends_with("_button")
            || name.ends_with("_pressure_plate")
            || name.ends_with("_fence_gate")
    }
}

/// Computes target air positions that a fluid block at `origin` should spread into:
/// flows downward first if open, otherwise spreads to all open horizontal neighbors.
pub fn compute_fluid_spread<F>(origin: BlockPos, mut get_block: F) -> Vec<BlockPos>
where
    F: FnMut(BlockPos) -> u32,
{
    let below = origin.relative(Direction::Down);
    if get_block(below) == 0 {
        return vec![below];
    }

    let mut targets = Vec::with_capacity(4);
    for dir in [
        Direction::North,
        Direction::South,
        Direction::West,
        Direction::East,
    ] {
        let next = origin.relative(dir);
        if get_block(next) == 0 {
            targets.push(next);
        }
    }
    targets
}

/// Evaluates the redstone power level (`0..=15`) reaching `target` by BFS traversal over
/// connected `redstone_wire` blocks and adjacent power sources.
pub fn evaluate_redstone_power<F>(
    blocks: &SimulationBlocks,
    target: BlockPos,
    mut get_block: F,
) -> u8
where
    F: FnMut(BlockPos) -> u32,
{
    let mut visited: HashMap<BlockPos, u8> = HashMap::new();
    let mut queue = VecDeque::new();
    let mut max_power = 0u8;

    // Seed with all 6 neighbors of `target` (plus `target` itself if it is wire/source)
    let target_block = get_block(target);
    if blocks.is_power_source(target_block) {
        return MAX_REDSTONE_POWER;
    }

    visited.insert(target, 0);
    queue.push_back((target, 0u8));

    while let Some((pos, dist)) = queue.pop_front() {
        if dist >= MAX_REDSTONE_POWER {
            continue;
        }
        let above_blocked = get_block(pos.offset(0, 1, 0)) != 0;
        for dir in Direction::ALL {
            let next = pos.relative(dir);
            let next_dist = dist + 1;
            if visited.get(&next).is_some_and(|&d| d <= next_dist) {
                continue;
            }
            let bid = get_block(next);
            if blocks.is_power_source(bid) {
                let power = MAX_REDSTONE_POWER.saturating_sub(dist);
                max_power = max_power.max(power);
                visited.insert(next, next_dist);
            } else if blocks.is_redstone_wire(bid) {
                visited.insert(next, next_dist);
                queue.push_back((next, next_dist));
            } else if bid != 0 && dist == 0 {
                // Strong-powered solid block conducts signal from adjacent power sources.
                for sdir in Direction::ALL {
                    let sbid = get_block(next.relative(sdir));
                    if blocks.is_power_source(sbid) {
                        max_power = MAX_REDSTONE_POWER;
                    }
                }
            }
        }
        // 3D redstone wire stair-climbing (up/down 1 block along horizontal axes).
        for hdir in [
            Direction::North,
            Direction::South,
            Direction::West,
            Direction::East,
        ] {
            let horiz = pos.relative(hdir);
            let next_dist = dist + 1;
            if !above_blocked {
                let up = horiz.offset(0, 1, 0);
                if !visited.get(&up).is_some_and(|&d| d <= next_dist) {
                    let ubid = get_block(up);
                    if blocks.is_redstone_wire(ubid) {
                        visited.insert(up, next_dist);
                        queue.push_back((up, next_dist));
                    }
                }
            }
            if get_block(horiz) == 0 {
                let down = horiz.offset(0, -1, 0);
                if !visited.get(&down).is_some_and(|&d| d <= next_dist) {
                    let dbid = get_block(down);
                    if blocks.is_redstone_wire(dbid) {
                        visited.insert(down, next_dist);
                        queue.push_back((down, next_dist));
                    }
                }
            }
        }
    }

    max_power
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redstone_signal_decays_over_wire_and_powers_lamp() {
        let sim = SimulationBlocks::load();
        let mut world = HashMap::new();
        // Power source at (0, 0, 0), wire along x=1..=3, lamp at x=4
        world.insert(BlockPos::new(0, 0, 0), sim.redstone_block);
        world.insert(BlockPos::new(1, 0, 0), sim.redstone_wire);
        world.insert(BlockPos::new(2, 0, 0), sim.redstone_wire);
        world.insert(BlockPos::new(3, 0, 0), sim.redstone_wire);
        world.insert(BlockPos::new(4, 0, 0), sim.redstone_lamp);

        let get = |p: BlockPos| world.get(&p).copied().unwrap_or(0);
        assert_eq!(
            evaluate_redstone_power(&sim, BlockPos::new(1, 0, 0), get),
            15
        );
        assert_eq!(
            evaluate_redstone_power(&sim, BlockPos::new(3, 0, 0), get),
            13
        );
        assert_eq!(
            evaluate_redstone_power(&sim, BlockPos::new(4, 0, 0), get),
            12
        );

        // Removing the power source drops power to 0
        world.remove(&BlockPos::new(0, 0, 0));
        assert_eq!(
            evaluate_redstone_power(&sim, BlockPos::new(4, 0, 0), |p| {
                world.get(&p).copied().unwrap_or(0)
            }),
            0
        );
    }

    #[test]
    fn fluid_flows_down_before_horizontal() {
        let mut world = HashMap::new();
        world.insert(BlockPos::new(0, 10, 0), 1); // fluid source

        // Open below -> flows straight down only
        let down = compute_fluid_spread(BlockPos::new(0, 10, 0), |p| {
            world.get(&p).copied().unwrap_or(0)
        });
        assert_eq!(down, vec![BlockPos::new(0, 9, 0)]);

        // Solid floor below -> spreads to all 4 horizontal neighbors
        world.insert(BlockPos::new(0, 9, 0), 1);
        let horiz = compute_fluid_spread(BlockPos::new(0, 10, 0), |p| {
            world.get(&p).copied().unwrap_or(0)
        });
        assert_eq!(horiz.len(), 4);
    }
}
