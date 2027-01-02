#![allow(clippy::collapsible_if, clippy::if_same_then_else)]
//! Scheduled fluid flow, lava/water interactions, and redstone propagation.

use std::collections::HashMap;
use std::sync::Arc;

use crate::core::{BlockPos, Direction, GameRegistries};

use crate::entity::physics::{fluid_cell, is_water as water_state};
use crate::entity::{EntityIdentity, Transform};
use crate::world::{
    DIM_OVERWORLD, MAX_SCHEDULED_TICKS_PER_TICK, TickKind, TickPriority, evaluate_redstone_power,
};

use super::super::ServerLevel;

const SIDES: [Direction; 4] = [
    Direction::North,
    Direction::South,
    Direction::West,
    Direction::East,
];

#[derive(Clone, Copy, PartialEq)]
enum PathCell {
    Wall,
    Floor,
    Drop,
}

/// FlowingFluid.getSpread compares the shortest path to a drop from each
/// first step. Keep equal directions, including all open sides on flat ground.
fn spread_directions(
    origin: BlockPos,
    slow_lava: bool,
    mut classify: impl FnMut(BlockPos, BlockPos, Direction) -> PathCell,
) -> smallvec::SmallVec<[Direction; 4]> {
    let limit = if slow_lava { 2 } else { 4 };
    // One initial step plus at most four further steps in each direction.
    let index = |p: BlockPos| ((p.x - origin.x + 5) * 11 + (p.z - origin.z + 5)) as usize;
    let mut best = u8::MAX;
    let mut winners = smallvec::SmallVec::new();
    for dir in SIDES {
        let first = origin.relative(dir);
        let first_cell = classify(origin, first, dir);
        if first_cell == PathCell::Wall {
            continue;
        }
        let mut seen = [false; 121];
        seen[index(origin)] = true;
        seen[index(first)] = true;
        let mut queue = smallvec::SmallVec::<[(BlockPos, u8); 48]>::new();
        queue.push((first, 0));
        let mut distance = if first_cell == PathCell::Drop {
            0
        } else {
            u8::MAX
        };
        let mut cursor = 0;
        'search: while cursor < queue.len() {
            let (pos, cost) = queue[cursor];
            cursor += 1;
            if cost >= limit || cost >= best || cost >= distance {
                continue;
            }
            for next in SIDES {
                let p = pos.relative(next);
                if seen[index(p)] {
                    continue;
                }
                // A blocked face does not rule out entry from a different side.
                match classify(pos, p, next) {
                    PathCell::Wall => continue,
                    PathCell::Drop => {
                        distance = cost + 1;
                        break 'search;
                    }
                    PathCell::Floor => {
                        seen[index(p)] = true;
                        queue.push((p, cost + 1));
                    }
                }
            }
        }
        if distance < best {
            winners.clear();
            best = distance;
        }
        if distance == best {
            winners.push(dir);
        }
    }
    winners
}

fn column_cell(state: u32) -> bool {
    matches!(
        GameRegistries::global().block_name_static_from_state(state),
        Some("minecraft:water" | "minecraft:bubble_column")
    ) && fluid_level_of(state) == 0
}

impl ServerLevel {
    pub(super) fn column_change(&self, dim: &str, pos: BlockPos, state: u32) -> Option<(u32, u64)> {
        if !column_cell(state) {
            return None;
        }
        let regs = GameRegistries::global();
        let below = self.get_world_block_sync(dim, pos.relative(Direction::Down));
        let current = fluid_cell(state)?.bubble_down;
        let desired = match regs.block_name_static_from_state(below) {
            Some("minecraft:bubble_column") => fluid_cell(below)?.bubble_down,
            Some("minecraft:magma_block") => Some(true),
            Some("minecraft:soul_sand") => Some(false),
            _ => None,
        };
        if current == desired {
            return None;
        }
        let target = if let Some(down) = desired {
            let drag = if down { "true" } else { "false" };
            crate::core::BlockStateTable::global()
                .state_id_from_str_pairs("minecraft:bubble_column", &[("drag", drag)])?
        } else {
            regs.block_state_id("minecraft:water")?
        };
        let delay =
            if current.is_some() || fluid_cell(below).is_some_and(|c| c.bubble_down.is_some()) {
                5
            } else {
                20
            };
        Some((target, delay))
    }

    /// Re-evaluate the support at execution time. Only source water and
    /// existing columns are replaceable, never waterlogged blocks.
    async fn update_bubble_column(&mut self, dim: &str, mut pos: BlockPos, state: u32) {
        let Some((target, _)) = self.column_change(dim, pos, state) else {
            return;
        };
        loop {
            let state = self.get_world_block_sync(dim, pos);
            if !column_cell(state) || state == target {
                break;
            }
            self.set_world_block_in(dim, pos, target).await;
            pos = pos.relative(Direction::Up);
        }
    }

    /// Water beside or above lava solidifies the lava cell. Lava falling
    /// into water is handled separately at the destination during spread.
    async fn solidify_lava(&mut self, dim: &str, pos: BlockPos, state: u32) -> bool {
        let regs = GameRegistries::global();
        let soul_soil = regs.block_name_static_from_state(
            self.get_world_block_sync(dim, pos.relative(Direction::Down)),
        ) == Some("minecraft:soul_soil");
        for dir in [
            Direction::Up,
            Direction::North,
            Direction::South,
            Direction::West,
            Direction::East,
        ] {
            let nb = self.get_world_block_sync(dim, pos.relative(dir));
            let product = if water_state(nb) {
                if fluid_level_of(state) == 0 {
                    "minecraft:obsidian"
                } else {
                    "minecraft:cobblestone"
                }
            } else if soul_soil
                && regs.block_name_static_from_state(nb) == Some("minecraft:blue_ice")
            {
                "minecraft:basalt"
            } else {
                continue;
            };
            if let Some(id) = regs.block_state_id(product) {
                self.set_world_block_in(dim, pos, id).await;
                return true;
            }
        }
        false
    }

    pub(in crate::server::level) async fn process_block_ticks(&mut self) {
        let dims: Vec<String> = self.dimensions.keys().cloned().collect();
        for dim in dims {
            let due = self
                .dimensions
                .get_mut(&dim)
                .map(|d| {
                    let chunks = Arc::clone(&d.chunks);
                    d.runtime.block_ticks.drain_due_if(
                        self.current_tick,
                        MAX_SCHEDULED_TICKS_PER_TICK,
                        |cpos| chunks.get_loaded_sync(cpos).is_some(),
                    )
                })
                .unwrap_or_default();
            self.profile
                .count(crate::server::level::TickPhase::ScheduledBlocks, due.len());
            for tick in due {
                match tick.kind {
                    TickKind::Redstone => self.process_redstone_tick(&dim, tick.pos).await,
                    TickKind::CauldronDrip { was_water } => {
                        self.receive_drip(&dim, tick.pos, was_water).await
                    }
                    TickKind::Block => self.process_block_tick(&dim, tick.pos).await,
                    TickKind::Water | TickKind::Lava | TickKind::Fluid => {}
                }
            }
        }
    }

    pub(in crate::server::level) async fn process_fluid_ticks(&mut self) {
        let dims: Vec<String> = self.dimensions.keys().cloned().collect();
        for dim in dims {
            let due = self
                .dimensions
                .get_mut(&dim)
                .map(|d| {
                    let chunks = Arc::clone(&d.chunks);
                    d.runtime.fluid_ticks.drain_due_if(
                        self.current_tick,
                        MAX_SCHEDULED_TICKS_PER_TICK,
                        |cpos| chunks.get_loaded_sync(cpos).is_some(),
                    )
                })
                .unwrap_or_default();
            self.profile
                .count(crate::server::level::TickPhase::ScheduledBlocks, due.len());
            for tick in due {
                let state = self.get_world_block_sync(&dim, tick.pos);
                let matches = match tick.kind {
                    TickKind::Water => water_state(state),
                    TickKind::Lava => {
                        GameRegistries::global().block_name_static_from_state(state)
                            == Some("minecraft:lava")
                    }
                    _ => true,
                };
                if matches {
                    self.process_fluid_tick(&dim, tick.pos).await;
                }
            }
        }
    }

    async fn process_fluid_tick(&mut self, dim: &str, pos: BlockPos) {
        let state = self.get_world_block_sync(dim, pos);
        let Some(name) = GameRegistries::global().block_name_from_state(state) else {
            return;
        };
        let is_water = water_state(state);
        let is_lava = name == "minecraft:lava";
        if !is_water && !is_lava {
            return;
        }
        if is_lava && self.solidify_lava(dim, pos, state).await {
            return;
        }
        let mut level = fluid_level_of(state);
        let drop_off = if is_lava && dim != crate::world::DIM_THE_NETHER {
            2
        } else {
            1
        };
        let liquid_name = if is_water {
            "minecraft:water"
        } else {
            "minecraft:lava"
        };
        let same_fluid = |id| {
            if is_water {
                water_state(id)
            } else {
                GameRegistries::global().block_name_static_from_state(id) == Some("minecraft:lava")
            }
        };

        let state_with_level = |lvl: u32| -> u32 {
            crate::core::BlockStateTable::global()
                .state_id_from_str_pairs(liquid_name, &[("level", &lvl.min(15).to_string())])
                .unwrap_or(state)
        };

        // 1. Non-source fluid: verify upstream support and drain/recalculate if disconnected.
        if level > 0 {
            let above_state = self.get_world_block_sync(dim, pos.relative(Direction::Up));
            let above_same = same_fluid(above_state)
                && !crate::world::BlockCollisionTable::global().merged_face_occludes(
                    state,
                    above_state,
                    Direction::Up,
                );

            let expected_level: Option<u32> = if is_water && self.can_form_water_source(dim, pos) {
                Some(0)
            } else if above_same {
                Some(8)
            } else {
                let mut min_nb: Option<u32> = None;
                for dir in [
                    Direction::North,
                    Direction::South,
                    Direction::West,
                    Direction::East,
                ] {
                    let ns = self.get_world_block_sync(dim, pos.relative(dir));
                    if same_fluid(ns)
                        && !crate::world::BlockCollisionTable::global()
                            .merged_face_occludes(state, ns, dir)
                    {
                        let nlevel = fluid_level_of(ns);
                        let eff = if nlevel >= 8 { 0 } else { nlevel };
                        min_nb = Some(min_nb.map_or(eff, |m| m.min(eff)));
                    }
                }
                min_nb.and_then(|m| {
                    let next = m + drop_off;
                    (next <= 7).then_some(next)
                })
            };

            match expected_level {
                None => {
                    // Drain completely and cascade to neighbors.
                    self.set_world_block_in(dim, pos, 0).await;
                    return;
                }
                Some(exp) if exp != level => {
                    level = exp;
                    self.set_world_block_in(dim, pos, state_with_level(exp))
                        .await;
                    // Continue to flow below/outward with updated level.
                }
                _ => {}
            }
        }

        // 2. Downward spread uses getNewLiquid, including valid two-source refill.
        let below_pos = pos.relative(Direction::Down);
        let below_state = self.get_world_block_sync(dim, below_pos);
        let below_name = GameRegistries::global().block_name_from_state(below_state);
        let is_fluid_block = |n: &Option<String>| {
            matches!(
                n.as_deref(),
                Some("minecraft:water" | "minecraft:bubble_column" | "minecraft:lava")
            )
        };
        let open_below = !crate::world::BlockCollisionTable::global().merged_face_occludes(
            state,
            below_state,
            Direction::Down,
        );
        let forms_source = open_below && is_water && self.can_form_water_source(dim, below_pos);
        let logged = if forms_source && waterloggable(below_state) {
            waterlogged_state(below_state)
        } else {
            None
        };
        if open_below
            && (is_air_block(below_state) || is_washable_block(below_state) || logged.is_some())
        {
            if !is_air_block(below_state) && logged.is_none() {
                self.drop_washed_block(dim, below_pos, below_state);
            }
            let below =
                logged.unwrap_or_else(|| state_with_level(if forms_source { 0 } else { 8 }));
            self.set_world_block_in(dim, below_pos, below).await;
            // FlowingFluid.spread allows a horizontal outlet in the same tick
            // after a successful downward spread surrounded by three sources.
            let sources = SIDES
                .into_iter()
                .filter(|&dir| {
                    let neighbor = self.get_world_block_sync(dim, pos.relative(dir));
                    same_fluid(neighbor) && fluid_level_of(neighbor) == 0
                })
                .count();
            if sources < 3 {
                return;
            }
        }
        if open_below
            && is_fluid_block(&below_name)
            && !(is_water && water_state(below_state))
            && !(is_lava && below_name.as_deref() == Some("minecraft:lava"))
        {
            let new_block = if is_lava {
                "minecraft:stone"
            } else if fluid_level_of(below_state) == 0 {
                "minecraft:obsidian"
            } else {
                "minecraft:cobblestone"
            };
            if let Some(new_state) = GameRegistries::global().block_state_id(new_block) {
                self.set_world_block_in(dim, below_pos, new_state).await;
            }
            return;
        }
        // Only stop horizontal spread when flowing into non-source falling/flowing same fluid.
        // If the block below is a same-fluid source (`level == 0`, e.g. a 2+ block deep pool/lake),
        // continue into horizontal spread so surface sources refill adjacent gaps (2x2 infinite water).
        if open_below
            && level > 0
            && is_fluid_block(&below_name)
            && fluid_level_of(below_state) != 0
        {
            return;
        }

        // 3. Flow horizontally (falling fluid spreads from full height).
        let eff_level = if level >= 8 { 0 } else { level };
        if eff_level + drop_off > 7 {
            return;
        }
        let next_level = eff_level + drop_off;
        let chunks = self.chunks_for_dimension(dim);
        let mut cache = super::ChunkReadCache::new(&chunks);
        let directions = spread_directions(pos, drop_off == 2, |from, p, dir| {
            if !cache.is_loaded(p.chunk_pos()) {
                return PathCell::Wall;
            }
            let from_state = if from == pos {
                state
            } else {
                cache.get_block(from)
            };
            let state_at = cache.get_block(p);
            let waterlog =
                is_water && waterloggable(state_at) && self.can_form_water_source(dim, p);
            let can_enter = is_air_block(state_at)
                || is_washable_block(state_at)
                || (same_fluid(state_at) && fluid_level_of(state_at) > 0)
                || waterlog;
            if !can_enter
                || crate::world::BlockCollisionTable::global()
                    .merged_face_occludes(from_state, state_at, dir)
            {
                return PathCell::Wall;
            }
            let below = cache.get_block(p.relative(Direction::Down));
            if (is_air_block(below) || is_washable_block(below) || same_fluid(below))
                && !crate::world::BlockCollisionTable::global().merged_face_occludes(
                    state_at,
                    below,
                    Direction::Down,
                )
            {
                PathCell::Drop
            } else {
                PathCell::Floor
            }
        });
        for dir in directions {
            let next_pos = pos.relative(dir);
            let next_state = self.get_world_block_sync(dim, next_pos);
            let next_name = GameRegistries::global().block_name_from_state(next_state);
            if is_water
                && waterloggable(next_state)
                && self.can_form_water_source(dim, next_pos)
                && let Some(logged) = waterlogged_state(next_state)
            {
                self.set_world_block_in(dim, next_pos, logged).await;
            } else if is_air_block(next_state) || is_washable_block(next_state) {
                if !is_air_block(next_state) {
                    self.drop_washed_block(dim, next_pos, next_state);
                }
                let lvl = if is_water && self.can_form_water_source(dim, next_pos) {
                    0
                } else {
                    next_level
                };
                self.set_world_block_in(dim, next_pos, state_with_level(lvl))
                    .await;
            } else if next_name.as_deref() == Some(name.as_str()) {
                let nlevel = fluid_level_of(next_state);
                if is_water && nlevel != 0 && self.can_form_water_source(dim, next_pos) {
                    self.set_world_block_in(dim, next_pos, state_with_level(0))
                        .await;
                } else if nlevel > next_level && nlevel < 8 {
                    self.set_world_block_in(dim, next_pos, state_with_level(next_level))
                        .await;
                }
            }
        }
    }

    /// Vanilla infinite-water check: at least 2 horizontal `minecraft:water` source neighbors
    /// (`level == 0`) AND the block below is either solid or a `minecraft:water` source.
    fn can_form_water_source(&self, dim: &str, pos: BlockPos) -> bool {
        let below_state = self.get_world_block_sync(dim, pos.relative(Direction::Down));
        let below_supports = crate::world::BlockLightTable::global().is_top_face_full(below_state)
            || (water_state(below_state) && fluid_level_of(below_state) == 0);
        if !below_supports {
            return false;
        }
        let target = self.get_world_block_sync(dim, pos);
        let mut sources = 0u32;
        for dir in [
            Direction::North,
            Direction::South,
            Direction::West,
            Direction::East,
        ] {
            let ns = self.get_world_block_sync(dim, pos.relative(dir));
            if water_state(ns)
                && fluid_level_of(ns) == 0
                && !crate::world::BlockCollisionTable::global()
                    .merged_face_occludes(target, ns, dir)
            {
                sources += 1;
                if sources >= 2 {
                    return true;
                }
            }
        }
        false
    }

    fn drop_washed_block(&mut self, dim: &str, pos: BlockPos, state_id: u32) {
        if let Some(name) = GameRegistries::global().block_name_from_state(state_id) {
            let item_name = if name == "minecraft:redstone_wire" {
                "minecraft:redstone"
            } else {
                name.as_str()
            };
            if let Some(stack) = crate::entity::ItemStack::from_name(item_name, 1) {
                let drop_pos = crate::core::Vec3::new(
                    f64::from(pos.x) + 0.5,
                    f64::from(pos.y) + 0.5,
                    f64::from(pos.z) + 0.5,
                );
                self.spawn_item_entity_in(dim, stack, drop_pos, 10);
            }
        }
    }

    async fn process_redstone_tick(&mut self, dim: &str, pos: BlockPos) {
        let state = self.get_world_block_sync(dim, pos);
        let Some(name) = GameRegistries::global().block_name_from_state(state) else {
            return;
        };
        match name.as_str() {
            "minecraft:piston" | "minecraft:sticky_piston" => {
                self.update_piston(dim, pos, state, &name).await;
            }
            "minecraft:tnt" => {
                if self.redstone_power_at_sync(dim, pos) > 0 {
                    self.prime_tnt(dim, pos, None, 80).await;
                }
            }
            "minecraft:hopper" => {
                let table = crate::core::BlockStateTable::global();
                let mut props = table.properties(state);
                let enabled = self.redstone_power_at_sync(dim, pos) == 0;
                if props
                    .iter()
                    .any(|(key, value)| key == "enabled" && (value == "true") != enabled)
                {
                    super::interactions::set_prop(&mut props, "enabled", enabled.to_string());
                    if let Some(new_state) = table.state_id(&name, &props) {
                        self.set_world_block_in(dim, pos, new_state).await;
                    }
                }
            }
            "minecraft:comparator" => {
                let props = crate::core::BlockStateTable::global().properties(state);
                let facing = props
                    .iter()
                    .find(|(k, _)| k == "facing")
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| "north".to_owned());
                let mode = props
                    .iter()
                    .find(|(k, _)| k == "mode")
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("compare");
                let (back_dir, side_a, side_b) = match facing.as_str() {
                    "north" => (Direction::South, Direction::East, Direction::West),
                    "south" => (Direction::North, Direction::East, Direction::West),
                    "east" => (Direction::West, Direction::North, Direction::South),
                    _ => (Direction::East, Direction::North, Direction::South),
                };
                let rear_pos = pos.relative(back_dir);
                let mut rear_signal = self.redstone_power_at_sync(dim, rear_pos);
                let rear_state = self.get_world_block_sync(dim, rear_pos);
                if GameRegistries::global()
                    .block_name_from_state(rear_state)
                    .as_deref()
                    == Some("minecraft:composter")
                {
                    let lvl = crate::core::BlockStateTable::global()
                        .properties(rear_state)
                        .iter()
                        .find(|(k, _)| k == "level")
                        .and_then(|(_, v)| v.parse::<u8>().ok())
                        .unwrap_or(0);
                    rear_signal = rear_signal.max(lvl);
                }
                let chunks = self.chunks_for_dimension(dim);
                if let Some(handle) = chunks.get_loaded_sync(rear_pos.chunk_pos()) {
                    let guard = handle.read().expect("chunk lock poisoned");
                    if let Some(be) = guard.block_entity(rear_pos) {
                        let (filled, total) = match be {
                            crate::world::BlockEntity::Chest { items } => {
                                (items.values().filter(|s| !s.is_empty()).count(), 27)
                            }
                            crate::world::BlockEntity::Hopper { items } => (
                                items.iter().filter(|s| !s.is_empty()).count(),
                                items.len().max(1),
                            ),
                            crate::world::BlockEntity::Furnace { items, .. } => (
                                items.iter().filter(|s| !s.is_empty()).count(),
                                items.len().max(1),
                            ),
                            _ => (0, 1),
                        };
                        if filled > 0 {
                            let sig = (1 + (filled * 14) / total).min(15) as u8;
                            rear_signal = rear_signal.max(sig);
                        }
                    }
                }
                let side_signal = self
                    .redstone_power_at_sync(dim, pos.relative(side_a))
                    .max(self.redstone_power_at_sync(dim, pos.relative(side_b)));
                let output_signal = if mode == "subtract" {
                    rear_signal.saturating_sub(side_signal)
                } else if side_signal > rear_signal {
                    0
                } else {
                    rear_signal
                };
                let powered = props.iter().any(|(k, v)| k == "powered" && v == "true");
                let desired = output_signal > 0;
                if desired != powered {
                    let mut new_props = props;
                    super::interactions::set_prop(&mut new_props, "powered", desired.to_string());
                    if let Some(new_state) =
                        crate::core::BlockStateTable::global().state_id(&name, &new_props)
                    {
                        self.set_world_block_in(dim, pos, new_state).await;
                    }
                }
            }
            "minecraft:observer" => {
                let mut props = crate::core::BlockStateTable::global().properties(state);
                let powered = props.iter().any(|(k, v)| k == "powered" && v == "true");
                if !powered {
                    super::interactions::set_prop(&mut props, "powered", "true".to_owned());
                    if let Some(new_state) =
                        crate::core::BlockStateTable::global().state_id(&name, &props)
                    {
                        self.set_world_block_in(dim, pos, new_state).await;
                    }
                    self.schedule_dim_tick(dim, pos, TickKind::Block, 2, TickPriority::High);
                }
            }
            "minecraft:dispenser" | "minecraft:dropper" => {
                let mut props = crate::core::BlockStateTable::global().properties(state);
                let triggered = props.iter().any(|(k, v)| k == "triggered" && v == "true");
                let powered = self.redstone_power_at_sync(dim, pos) > 0;
                if powered && !triggered {
                    super::interactions::set_prop(&mut props, "triggered", "true".to_owned());
                    if let Some(new_state) =
                        crate::core::BlockStateTable::global().state_id(&name, &props)
                    {
                        self.set_world_block_in(dim, pos, new_state).await;
                    }
                    let facing = props
                        .iter()
                        .find(|(k, _)| k == "facing")
                        .map(|(_, v)| v.as_str())
                        .unwrap_or("north");
                    self.activate_dispenser(dim, pos, facing, name == "minecraft:dispenser")
                        .await;
                } else if !powered && triggered {
                    super::interactions::set_prop(&mut props, "triggered", "false".to_owned());
                    if let Some(new_state) =
                        crate::core::BlockStateTable::global().state_id(&name, &props)
                    {
                        self.set_world_block_in(dim, pos, new_state).await;
                    }
                }
            }
            "minecraft:note_block" => {
                let mut props = crate::core::BlockStateTable::global().properties(state);
                let was_powered = props.iter().any(|(k, v)| k == "powered" && v == "true");
                let now_powered = self.redstone_power_at_sync(dim, pos) > 0;
                if now_powered != was_powered {
                    super::interactions::set_prop(&mut props, "powered", now_powered.to_string());
                    if let Some(new_state) =
                        crate::core::BlockStateTable::global().state_id(&name, &props)
                    {
                        self.set_world_block_in(dim, pos, new_state).await;
                    }
                    if now_powered {
                        let note = props
                            .iter()
                            .find(|(k, _)| k == "note")
                            .and_then(|(_, v)| v.parse::<u32>().ok())
                            .unwrap_or(0);
                        self.play_note_block_sound(dim, pos, note);
                    }
                }
            }
            "minecraft:iron_door" | "minecraft:iron_trapdoor" => {
                let powered = self.redstone_power_at_sync(dim, pos) > 0;
                let mut props = crate::core::BlockStateTable::global().properties(state);
                let open = props.iter().any(|(k, v)| k == "open" && v == "true");
                if powered != open {
                    super::interactions::set_prop(&mut props, "open", powered.to_string());
                    if let Some(new_state) =
                        crate::core::BlockStateTable::global().state_id(&name, &props)
                    {
                        self.set_world_block_in(dim, pos, new_state).await;
                    }
                }
            }
            "minecraft:redstone_wire" => {
                let power = self.redstone_power_at_sync(dim, pos);
                let props = crate::core::BlockStateTable::global().properties(state);
                let old_power = props
                    .iter()
                    .find(|(k, _)| k == "power")
                    .and_then(|(_, v)| v.parse::<u32>().ok())
                    .unwrap_or(0);
                if power as u32 != old_power
                    && let Some(new_state) = crate::core::BlockStateTable::global()
                        .state_id(&name, &[("power".to_owned(), power.to_string())])
                {
                    self.set_world_block_in(dim, pos, new_state).await;
                }
            }
            "minecraft:redstone_lamp" => {
                let power = self.redstone_power_at_sync(dim, pos);
                let lit = power > 0;
                let current_lit = crate::core::BlockStateTable::global()
                    .properties(state)
                    .iter()
                    .any(|(k, v)| k == "lit" && v == "true");
                if lit != current_lit
                    && let Some(new_state) = crate::core::BlockStateTable::global()
                        .state_id(&name, &[("lit".to_owned(), lit.to_string())])
                {
                    self.set_world_block_in(dim, pos, new_state).await;
                }
            }
            "minecraft:redstone_torch" | "minecraft:redstone_wall_torch" => {
                let props = crate::core::BlockStateTable::global().properties(state);
                let lit = props.iter().any(|(k, v)| k == "lit" && v == "true");
                let mut supplied = false;
                for dir in Direction::ALL {
                    let nb = pos.relative(dir);
                    let nb_state = self.get_world_block_sync(dim, nb);
                    if self.sim_blocks.is_power_source(nb_state)
                        || self.redstone_power_at_sync(dim, nb) > 0
                    {
                        supplied = true;
                        break;
                    }
                }
                let should_lit = !supplied;
                if lit != should_lit
                    && let Some(new_state) = crate::core::BlockStateTable::global()
                        .state_id(&name, &[("lit".to_owned(), should_lit.to_string())])
                {
                    self.set_world_block_in(dim, pos, new_state).await;
                }
            }
            "minecraft:repeater" => {
                let mut props = crate::core::BlockStateTable::global().properties(state);
                let facing = props
                    .iter()
                    .find(|(k, _)| k == "facing")
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| "north".to_owned());
                let delay = props
                    .iter()
                    .find(|(k, _)| k == "delay")
                    .and_then(|(_, v)| v.parse::<u64>().ok())
                    .unwrap_or(1);
                let (input_dir, side_a, side_b) = match facing.as_str() {
                    "north" => (Direction::South, Direction::East, Direction::West),
                    "south" => (Direction::North, Direction::East, Direction::West),
                    "east" => (Direction::West, Direction::North, Direction::South),
                    _ => (Direction::East, Direction::North, Direction::South),
                };
                // Side locking by an adjacent powered repeater or comparator.
                let is_side_diode = |st: u32| {
                    GameRegistries::global()
                        .block_name_from_state(st)
                        .is_some_and(|n| {
                            matches!(n.as_str(), "minecraft:repeater" | "minecraft:comparator")
                        })
                        && crate::core::BlockStateTable::global()
                            .properties(st)
                            .iter()
                            .any(|(k, v)| k == "powered" && v == "true")
                };
                let should_lock =
                    is_side_diode(self.get_world_block_sync(dim, pos.relative(side_a)))
                        || is_side_diode(self.get_world_block_sync(dim, pos.relative(side_b)));
                let was_locked = props.iter().any(|(k, v)| k == "locked" && v == "true");
                if should_lock != was_locked {
                    super::interactions::set_prop(&mut props, "locked", should_lock.to_string());
                    if let Some(new_state) =
                        crate::core::BlockStateTable::global().state_id(&name, &props)
                    {
                        self.set_world_block_in(dim, pos, new_state).await;
                    }
                }
                if should_lock {
                    return;
                }
                let input_pos = pos.relative(input_dir);
                let input_power = self.redstone_power_at_sync(dim, input_pos);
                let desired = input_power > 0
                    || self
                        .sim_blocks
                        .is_power_source(self.get_world_block_sync(dim, input_pos));
                let powered = props.iter().any(|(k, v)| k == "powered" && v == "true");
                if desired != powered {
                    self.schedule_dim_tick(
                        dim,
                        pos,
                        TickKind::Block,
                        delay * 2,
                        TickPriority::Normal,
                    );
                }
            }
            _ => {}
        }
    }

    async fn process_block_tick(&mut self, dim: &str, pos: BlockPos) {
        let state = self.get_world_block_sync(dim, pos);
        let Some(name) = GameRegistries::global().block_name_from_state(state) else {
            return;
        };
        if name == "minecraft:frogspawn" {
            let wet = water_state(self.get_world_block_sync(dim, pos.offset(0, -1, 0)));
            self.set_world_block_in(dim, pos, 0).await;
            if wet && self.get_world_block_sync(dim, pos) == 0 {
                let mut rng = crate::world::noise::LegacyRandomSource::new(
                    crate::world::noise::coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z)
                        as i64,
                );
                self.play_block_sound(dim, pos, "minecraft:block.frogspawn.hatch");
                for _ in 0..2 + rng.next_u32_bounded(4) {
                    let mut offset = || rng.next_f64().clamp(0.2, 0.8);
                    let p = crate::core::Vec3::new(
                        pos.x as f64 + offset(),
                        pos.y as f64 - 0.5,
                        pos.z as f64 + offset(),
                    );
                    self.spawn_mob_initialized(dim, crate::entity::ai::TADPOLE, p, |b| {
                        b.get_mut::<&mut crate::entity::MobCore>()
                            .unwrap()
                            .persistence_required = true;
                        b.get_mut::<&mut Transform>().unwrap().yaw =
                            (1 + rng.next_u32_bounded(360)) as f32;
                    });
                }
            }
            return;
        }
        if name == "minecraft:fire" {
            self.random_tick_block(dim, pos).await;
            return;
        }
        if column_cell(state) {
            self.update_bubble_column(dim, pos, state).await;
            return;
        }
        if name == "minecraft:lava" {
            self.solidify_lava(dim, pos, state).await;
            return;
        }
        if super::falling::is_gravity_block(&name) {
            let _ = self.try_start_falling_block(dim, pos).await;
            return;
        }
        if name.ends_with("_button") {
            let mut props = crate::core::BlockStateTable::global().properties(state);
            if props.iter().any(|(k, v)| k == "powered" && v == "true") {
                super::interactions::set_prop(&mut props, "powered", "false".to_owned());
                if let Some(new_state) =
                    crate::core::BlockStateTable::global().state_id(&name, &props)
                {
                    self.set_world_block_in(dim, pos, new_state).await;
                }
            }
            return;
        }
        if name.ends_with("_pressure_plate") {
            let still_pressed = self
                .entities
                .query::<(&EntityIdentity, &Transform)>()
                .iter()
                .any(|(ident, tf)| ident.dimension == dim && tf.position.block_pos() == pos);
            if still_pressed {
                self.schedule_dim_tick(dim, pos, TickKind::Block, 20, TickPriority::High);
            } else {
                let mut props = crate::core::BlockStateTable::global().properties(state);
                if props.iter().any(|(k, v)| k == "powered" && v == "true") {
                    super::interactions::set_prop(&mut props, "powered", "false".to_owned());
                    if let Some(new_state) =
                        crate::core::BlockStateTable::global().state_id(&name, &props)
                    {
                        self.set_world_block_in(dim, pos, new_state).await;
                    }
                }
            }
            return;
        }
        if name == "minecraft:observer" {
            let mut props = crate::core::BlockStateTable::global().properties(state);
            if props.iter().any(|(k, v)| k == "powered" && v == "true") {
                super::interactions::set_prop(&mut props, "powered", "false".to_owned());
                if let Some(new_state) =
                    crate::core::BlockStateTable::global().state_id(&name, &props)
                {
                    self.set_world_block_in(dim, pos, new_state).await;
                }
            }
            return;
        }
        if name == "minecraft:tripwire" || name == "minecraft:tripwire_hook" {
            let mut props = crate::core::BlockStateTable::global().properties(state);
            if props.iter().any(|(k, v)| k == "powered" && v == "true") {
                super::interactions::set_prop(&mut props, "powered", "false".to_owned());
                if let Some(new_state) =
                    crate::core::BlockStateTable::global().state_id(&name, &props)
                {
                    self.set_world_block_in(dim, pos, new_state).await;
                }
            }
            return;
        }
        if name == "minecraft:repeater" {
            let mut props = crate::core::BlockStateTable::global().properties(state);
            if props.iter().any(|(k, v)| k == "locked" && v == "true") {
                return;
            }
            let facing = props
                .iter()
                .find(|(k, _)| k == "facing")
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| "north".to_owned());
            let input_dir = match facing.as_str() {
                "north" => Direction::South,
                "south" => Direction::North,
                "east" => Direction::West,
                _ => Direction::East,
            };
            let input_pos = pos.relative(input_dir);
            let input_state = self.get_world_block_sync(dim, input_pos);
            let desired = self.sim_blocks.is_power_source(input_state)
                || self.redstone_power_at_sync(dim, input_pos) > 0;
            let powered = props.iter().any(|(k, v)| k == "powered" && v == "true");
            if desired != powered {
                super::interactions::set_prop(&mut props, "powered", desired.to_string());
                if let Some(new_state) =
                    crate::core::BlockStateTable::global().state_id(&name, &props)
                {
                    self.set_world_block_in(dim, pos, new_state).await;
                }
            }
        }
    }

    async fn activate_dispenser(
        &mut self,
        dim: &str,
        pos: BlockPos,
        facing: &str,
        is_dispenser: bool,
    ) {
        let dir = match facing {
            "down" => Direction::Down,
            "up" => Direction::Up,
            "north" => Direction::North,
            "south" => Direction::South,
            "west" => Direction::West,
            _ => Direction::East,
        };
        let Some(crate::world::BlockEntity::Chest { mut items }) =
            self.read_block_entity(dim, pos).await
        else {
            return;
        };
        let non_empty: Vec<u8> = items
            .iter()
            .filter(|(_, s)| !s.is_empty())
            .map(|(k, _)| *k)
            .collect();
        if non_empty.is_empty() {
            return;
        }
        let pick_idx =
            (crate::world::noise::coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z)
                as usize)
                % non_empty.len();
        let slot_key = non_empty[pick_idx];
        let dispensed = items
            .get_mut(&slot_key)
            .map(|s| s.split(1))
            .unwrap_or_default();
        if items.get(&slot_key).is_some_and(|s| s.is_empty()) {
            items.remove(&slot_key);
        }
        let target_bp = pos.relative(dir);
        let spawn_pos = crate::core::Vec3::new(
            f64::from(target_bp.x) + 0.5,
            f64::from(target_bp.y) + 0.5,
            f64::from(target_bp.z) + 0.5,
        );
        let item_name = GameRegistries::global()
            .items
            .get_key_by_id(dispensed.item_id)
            .map(ToString::to_string)
            .unwrap_or_default();

        let result = if is_dispenser
            && let Some(bucket) = super::Bucket::for_dispenser(&item_name, &dispensed)
        {
            self.apply_bucket(None, dim, bucket, target_bp, dir).await
        } else {
            None
        };
        if let Some(name) = result {
            let stack = crate::entity::ItemStack::from_name(name, 1).expect("registered bucket");
            // Replace the source slot when exhausted. With stacked empty buckets
            // insert the filled result into the first free slot or eject it.
            let dest = std::iter::once(slot_key)
                .chain(0..9)
                .find(|k| !items.contains_key(k));
            if let Some(dest) = dest {
                items.insert(dest, stack);
            } else {
                self.spawn_item_entity_in(dim, stack, spawn_pos, 10);
            }
        }
        self.write_block_entity(dim, pos, crate::world::BlockEntity::Chest { items })
            .await;
        for (id, _) in self.viewer_container_ids(dim, pos).await {
            self.sync_menu_content(id).await;
        }
        if result.is_some() {
            return;
        }
        if is_dispenser {
            match item_name.as_str() {
                "minecraft:tnt" => {
                    self.prime_tnt(dim, target_bp, None, 80).await;
                    return;
                }
                "minecraft:arrow" => {
                    let (sx, sy, sz) = dir.step();
                    let vel = crate::core::Vec3::new(
                        f64::from(sx) * 1.1,
                        f64::from(sy) * 1.1 + 0.1,
                        f64::from(sz) * 1.1,
                    );
                    self.spawn_projectile_in(
                        dim,
                        0,
                        crate::entity::ProjectileKind::Arrow,
                        spawn_pos,
                        vel,
                    );
                    return;
                }
                _ => {}
            }
        }
        if !dispensed.is_empty() {
            self.spawn_item_entity_in(dim, dispensed, spawn_pos, 10);
        }
    }

    pub(super) fn play_note_block_sound(&self, dim: &str, pos: BlockPos, note: u32) {
        self.hear_note(dim, pos);
        if let Some(sound_id) =
            crate::core::GameplayTables::global().sound_event_id("minecraft:block.note_block.harp")
        {
            let pitch = 2.0f32.powf((note as f32 - 12.0) / 12.0);
            self.broadcast_chunk_in_dimension(
                dim,
                pos.chunk_pos(),
                super::super::OutboundPacket::new(
                    crate::protocol::packets::ids::PLAY_CB_SOUND,
                    crate::protocol::packets::encode_sound(
                        sound_id,
                        0,
                        crate::core::Vec3::new(
                            f64::from(pos.x) + 0.5,
                            f64::from(pos.y) + 0.5,
                            f64::from(pos.z) + 0.5,
                        ),
                        3.0,
                        pitch,
                        self.current_tick as i64,
                    ),
                ),
            );
        }
    }

    /// Synchronously evaluates redstone signal strength (`0..=15`) at `pos` using `TickChunkCache`.
    pub fn redstone_power_at_sync(&self, dim: &str, pos: BlockPos) -> u8 {
        let mut chunk_cache = crate::world::TickChunkCache::new(self.chunks_for_dimension(dim));
        let mut cache = HashMap::new();
        for dx in -15..=15 {
            for dy in -4..=4 {
                for dz in -15..=15 {
                    let p = pos.offset(dx, dy, dz);
                    let b = chunk_cache.get_block(p);
                    if b != 0 {
                        cache.insert(p, b);
                    }
                }
            }
        }
        evaluate_redstone_power(&self.sim_blocks, pos, |p| {
            cache.get(&p).copied().unwrap_or(0)
        })
    }

    /// Evaluates redstone signal strength (`0..=15`) at `pos` in a dimension.
    pub async fn redstone_power_at_in(&self, dim: &str, pos: BlockPos) -> u8 {
        self.redstone_power_at_sync(dim, pos)
    }

    /// Evaluates redstone signal strength (`0..=15`) at `pos` using the currently loaded chunks.
    pub async fn redstone_power_at(&self, pos: BlockPos) -> u8 {
        self.redstone_power_at_in(DIM_OVERWORLD, pos).await
    }
}

fn is_air_block(state_id: u32) -> bool {
    if state_id == 0 {
        return true;
    }
    matches!(
        GameRegistries::global()
            .block_name_from_state(state_id)
            .as_deref(),
        Some("minecraft:air" | "minecraft:cave_air" | "minecraft:void_air")
    )
}

fn fluid_level_of(state: u32) -> u32 {
    fluid_cell(state).map_or(0, |cell| u32::from(cell.level))
}

fn is_washable_block(state_id: u32) -> bool {
    if state_id == 0 || is_air_block(state_id) || fluid_cell(state_id).is_some() {
        return false;
    }
    let Some(name) = GameRegistries::global().block_name_static_from_state(state_id) else {
        return false;
    };
    crate::core::TagRegistry::global().has_block_tag("minecraft:washed_away_by_fluids", name)
}

/// SimpleWaterloggedBlock.canPlaceLiquid: not already waterlogged and not a double slab.
pub(super) fn waterloggable(state_id: u32) -> bool {
    if state_id == 0 {
        return false;
    }
    let props = crate::core::BlockStateTable::global().properties(state_id);
    props
        .iter()
        .any(|(key, value)| key == "waterlogged" && value == "false")
        && !props
            .iter()
            .any(|(key, value)| key == "type" && value == "double")
}

pub(super) fn waterlogged_state(state_id: u32) -> Option<u32> {
    let name = GameRegistries::global().block_name_from_state(state_id)?;
    let mut props = crate::core::BlockStateTable::global().properties(state_id);
    super::interactions::set_prop(&mut props, "waterlogged", "true".to_owned());
    crate::core::BlockStateTable::global().state_id(&name, &props)
}

#[cfg(test)]
mod slope_tests {
    use super::*;

    #[test]
    fn spread_prefers_shortest_route_and_preserves_ties() {
        let center = BlockPos::new(-16, 64, 15);
        let route = |slow| {
            spread_directions(center, slow, |_, p, _| {
                match (p.x - center.x, p.z - center.z) {
                    (1, 0) => PathCell::Wall,
                    (2, 0) => PathCell::Drop,
                    _ => PathCell::Floor,
                }
            })
        };
        // Both detours around the wall need three steps after the first.
        assert_eq!(
            route(false).as_slice(),
            &[Direction::North, Direction::South]
        );
        assert_eq!(
            route(true).as_slice(),
            &[Direction::North, Direction::South, Direction::West]
        );
        assert_eq!(
            spread_directions(center, false, |_, _, _| PathCell::Floor).as_slice(),
            &SIDES
        );
        assert!(spread_directions(center, false, |_, _, _| PathCell::Wall).is_empty());
    }
}
