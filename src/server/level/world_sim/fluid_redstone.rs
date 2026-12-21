#![allow(clippy::collapsible_if, clippy::if_same_then_else)]
//! Scheduled fluid flow, lava/water interactions, and redstone propagation.

use std::collections::HashMap;

use crate::core::{BlockPos, Direction, GameRegistries};
use crate::world::{DIM_OVERWORLD, TickKind, TickPriority, evaluate_redstone_power};

use super::super::ServerLevel;

impl ServerLevel {
    pub(in crate::server::level) async fn process_scheduled_ticks(&mut self) {
        let dims: Vec<String> = self.dimensions.keys().cloned().collect();
        for dim in dims {
            let due = self
                .dimensions
                .get_mut(&dim)
                .map(|d| d.runtime.ticks.drain_due(self.current_tick, 256))
                .unwrap_or_default();
            for tick in due {
                match tick.kind {
                    TickKind::Fluid => self.process_fluid_tick(&dim, tick.pos).await,
                    TickKind::Redstone => self.process_redstone_tick(&dim, tick.pos).await,
                    TickKind::Block => self.process_block_tick(&dim, tick.pos).await,
                }
            }
        }
    }

    async fn process_fluid_tick(&mut self, dim: &str, pos: BlockPos) {
        let state = self.get_world_block_in(dim, pos).await;
        let Some(name) = GameRegistries::global().block_name_from_state(state) else {
            return;
        };
        let is_water = name == "minecraft:water";
        let is_lava = name == "minecraft:lava";
        if !is_water && !is_lava {
            return;
        }
        let props = crate::core::BlockStateTable::global().properties(state);
        let level = props
            .iter()
            .find(|(k, _)| k == "level")
            .and_then(|(_, v)| v.parse::<u32>().ok())
            .unwrap_or(0);
        let max_dist = if is_water {
            7
        } else if dim == "minecraft:the_nether" {
            7
        } else {
            3
        };

        let state_with_level = |lvl: u32| -> u32 {
            crate::core::BlockStateTable::global()
                .state_id(&name, &[("level".to_owned(), lvl.min(15).to_string())])
                .unwrap_or(state)
        };

        let below_pos = pos.relative(Direction::Down);
        let below_state = self.get_world_block_in(dim, below_pos).await;
        let below_name = GameRegistries::global().block_name_from_state(below_state);
        let is_fluid_block =
            |n: &Option<String>| matches!(n.as_deref(), Some("minecraft:water" | "minecraft:lava"));
        if below_state == 0 {
            self.set_world_block_in(dim, below_pos, state).await;
            return;
        }
        if is_fluid_block(&below_name)
            && !(is_water && below_name.as_deref() == Some("minecraft:water"))
            && !(is_lava && below_name.as_deref() == Some("minecraft:lava"))
        {
            let new_block = if is_lava {
                "minecraft:stone"
            } else {
                "minecraft:cobblestone"
            };
            if let Some(new_state) = GameRegistries::global().block_state_id(new_block) {
                self.set_world_block_in(dim, below_pos, new_state).await;
            }
            return;
        }
        if is_fluid_block(&below_name) {
            return;
        }
        if level >= max_dist {
            return;
        }
        let next_level = level + 1;
        for dir in [
            Direction::North,
            Direction::South,
            Direction::West,
            Direction::East,
        ] {
            let next_pos = pos.relative(dir);
            let next_state = self.get_world_block_in(dim, next_pos).await;
            let next_name = GameRegistries::global().block_name_from_state(next_state);
            if next_state == 0 {
                let mut lvl = next_level;
                if is_water && lvl == 1 {
                    let mut sources = 0;
                    for ndir in [
                        Direction::North,
                        Direction::South,
                        Direction::West,
                        Direction::East,
                    ] {
                        let ns = self.get_world_block_in(dim, next_pos.relative(ndir)).await;
                        if GameRegistries::global()
                            .block_name_from_state(ns)
                            .as_deref()
                            == Some("minecraft:water")
                        {
                            let nprops = crate::core::BlockStateTable::global().properties(ns);
                            if nprops
                                .iter()
                                .find(|(k, _)| k == "level")
                                .and_then(|(_, v)| v.parse::<u32>().ok())
                                .unwrap_or(0)
                                == 0
                            {
                                sources += 1;
                            }
                        }
                    }
                    if sources >= 2 {
                        lvl = 0;
                    }
                }
                self.set_world_block_in(dim, next_pos, state_with_level(lvl))
                    .await;
            } else if matches!(next_name.as_deref(), Some("minecraft:water")) && is_lava {
                let solid = if is_lava {
                    "minecraft:stone"
                } else {
                    "minecraft:cobblestone"
                };
                if let Some(new_state) = GameRegistries::global().block_state_id(solid) {
                    self.set_world_block_in(dim, next_pos, new_state).await;
                }
            } else if matches!(next_name.as_deref(), Some("minecraft:lava")) && is_water {
                let nprops = crate::core::BlockStateTable::global().properties(next_state);
                let nlevel = nprops
                    .iter()
                    .find(|(k, _)| k == "level")
                    .and_then(|(_, v)| v.parse::<u32>().ok())
                    .unwrap_or(1);
                let solid = if nlevel == 0 {
                    "minecraft:obsidian"
                } else {
                    "minecraft:cobblestone"
                };
                if let Some(new_state) = GameRegistries::global().block_state_id(solid) {
                    self.set_world_block_in(dim, next_pos, new_state).await;
                }
            } else if next_name.as_deref() == Some(name.as_str()) {
                let nprops = crate::core::BlockStateTable::global().properties(next_state);
                let nlevel = nprops
                    .iter()
                    .find(|(k, _)| k == "level")
                    .and_then(|(_, v)| v.parse::<u32>().ok())
                    .unwrap_or(0);
                if nlevel > next_level {
                    self.set_world_block_in(dim, next_pos, state_with_level(next_level))
                        .await;
                } else if is_water && level == 0 && nlevel == 1 {
                    let mut sources = 0;
                    for ndir in [
                        Direction::North,
                        Direction::South,
                        Direction::West,
                        Direction::East,
                    ] {
                        let ns = self.get_world_block_in(dim, next_pos.relative(ndir)).await;
                        if GameRegistries::global()
                            .block_name_from_state(ns)
                            .as_deref()
                            == Some("minecraft:water")
                        {
                            let props = crate::core::BlockStateTable::global().properties(ns);
                            if props
                                .iter()
                                .find(|(k, _)| k == "level")
                                .and_then(|(_, v)| v.parse::<u32>().ok())
                                .unwrap_or(0)
                                == 0
                            {
                                sources += 1;
                            }
                        }
                    }
                    if sources >= 2 {
                        self.set_world_block_in(dim, next_pos, state_with_level(0))
                            .await;
                    }
                }
            }
        }
    }

    async fn process_redstone_tick(&mut self, dim: &str, pos: BlockPos) {
        let state = self.get_world_block_in(dim, pos).await;
        let Some(name) = GameRegistries::global().block_name_from_state(state) else {
            return;
        };
        match name.as_str() {
            "minecraft:redstone_wire" => {
                let power = self.redstone_power_at_in(dim, pos).await;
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
                let power = self.redstone_power_at_in(dim, pos).await;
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
                    let nb_state = self.get_world_block_in(dim, nb).await;
                    if self.sim_blocks.is_power_source(nb_state)
                        || self.redstone_power_at_in(dim, nb).await > 0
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
                let props = crate::core::BlockStateTable::global().properties(state);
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
                let input_dir = match facing.as_str() {
                    "north" => Direction::South,
                    "south" => Direction::North,
                    "east" => Direction::West,
                    _ => Direction::East,
                };
                let input_pos = pos.relative(input_dir);
                let input_power = self.redstone_power_at_in(dim, input_pos).await;
                let desired = input_power > 0
                    || self
                        .sim_blocks
                        .is_power_source(self.get_world_block_in(dim, input_pos).await);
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
        let state = self.get_world_block_in(dim, pos).await;
        let Some(name) = GameRegistries::global().block_name_from_state(state) else {
            return;
        };
        if name == "minecraft:repeater" {
            let props = crate::core::BlockStateTable::global().properties(state);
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
            let input_state = self.get_world_block_in(dim, input_pos).await;
            let desired = self.sim_blocks.is_power_source(input_state)
                || self.redstone_power_at_in(dim, input_pos).await > 0;
            let powered = props.iter().any(|(k, v)| k == "powered" && v == "true");
            if desired != powered
                && let Some(new_state) = crate::core::BlockStateTable::global()
                    .state_id(&name, &[("powered".to_owned(), desired.to_string())])
            {
                self.set_world_block_in(dim, pos, new_state).await;
            }
        }
    }

    /// Evaluates redstone signal strength (`0..=15`) at `pos` in a dimension.
    pub async fn redstone_power_at_in(&self, dim: &str, pos: BlockPos) -> u8 {
        let mut cache = HashMap::new();
        for dx in -15..=15 {
            for dz in -15..=15 {
                let p = pos.offset(dx, 0, dz);
                let b = self.get_world_block_in(dim, p).await;
                if b != 0 {
                    cache.insert(p, b);
                }
            }
        }
        evaluate_redstone_power(&self.sim_blocks, pos, |p| {
            cache.get(&p).copied().unwrap_or(0)
        })
    }

    /// Evaluates redstone signal strength (`0..=15`) at `pos` using the currently loaded chunks.
    pub async fn redstone_power_at(&self, pos: BlockPos) -> u8 {
        self.redstone_power_at_in(DIM_OVERWORLD, pos).await
    }
}
