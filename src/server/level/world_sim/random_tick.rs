//! Chunk Random Tick scheduler (Phase 8 Step 4).
//!
//! Drives crop growth, sugar cane / cactus upward growth, sapling tree growth,
//! farmland hydration/drying, grass spread/decay, leaf decay, fire spread/extinguish,
//! and ice melting.

use crate::core::{Aabb, BlockPos, BlockStateTable, Direction, GameRegistries, Vec3};
use crate::entity::ItemStack;
use crate::world::noise::coord_hash;

use super::super::ServerLevel;
use super::interactions::set_prop;

/// Vanilla default `randomTickSpeed` game rule value.
pub const DEFAULT_RANDOM_TICK_SPEED: usize = 3;

impl ServerLevel {
    /// Runs `DEFAULT_RANDOM_TICK_SPEED` random block ticks per chunk section in loaded chunks
    /// near online players (or all loaded chunks when small).
    pub(in crate::server::level) async fn tick_random_blocks(&mut self) {
        let dims: Vec<String> = self.dimensions.keys().cloned().collect();
        let tick = self.current_tick as i64;
        let mut work: Vec<(String, BlockPos)> = Vec::new();
        let mut precipitation = Vec::new();

        for dim in dims {
            let Some(dim_world) = self.dimensions.get(&dim) else {
                continue;
            };
            let min_y = dim_world.dimension_type.min_y;
            let height = dim_world.dimension_type.height;
            let sections = (height / 16).max(1);
            let loaded = dim_world.chunks.loaded_positions_sync();
            // Cap per-tick scan to keep tick time fast even in huge test worlds.
            for chunk_pos in loaded.into_iter().take(64) {
                if dim == crate::world::DIM_OVERWORLD && self.level_data.raining {
                    for i in 0..DEFAULT_RANDOM_TICK_SPEED {
                        let h = coord_hash(tick, chunk_pos.x, i as i32 + 4096, chunk_pos.z);
                        if h.is_multiple_of(48) {
                            let pos = BlockPos::new(
                                chunk_pos.x * 16 + ((h >> 8) & 15) as i32,
                                0,
                                chunk_pos.z * 16 + ((h >> 12) & 15) as i32,
                            );
                            precipitation.push((pos, ((h >> 16) & 0xff_ffff) as f32 / 16_777_216.));
                        }
                    }
                }
                for sec in 0..sections {
                    let base_y = min_y + sec * 16;
                    for i in 0..DEFAULT_RANDOM_TICK_SPEED {
                        let h = coord_hash(
                            tick,
                            chunk_pos.x * 31 + sec,
                            chunk_pos.z * 17 + i as i32,
                            i as i32,
                        );
                        let lx = (h & 0xF) as i32;
                        let ly = ((h >> 4) & 0xF) as i32;
                        let lz = ((h >> 8) & 0xF) as i32;
                        let pos = BlockPos::new(
                            chunk_pos.x * 16 + lx,
                            base_y + ly,
                            chunk_pos.z * 16 + lz,
                        );
                        let st = self.get_world_block_sync(&dim, pos);
                        if st != 0 && is_random_tickable(st) {
                            work.push((dim.clone(), pos));
                        }
                    }
                }
            }
        }

        self.profile
            .count(crate::server::level::TickPhase::WorldSimulation, work.len());
        for (pos, roll) in precipitation {
            self.cauldron_precipitation(pos, roll).await;
        }
        for (dim, pos) in work {
            self.random_tick_block(&dim, pos).await;
        }
    }

    async fn cauldron_precipitation(&mut self, pos: BlockPos, roll: f32) {
        if roll >= 0.1 {
            return;
        }
        let Some(chunk) = self.chunks.get_loaded_sync(pos.chunk_pos()) else {
            return;
        };
        let sample = chunk
            .read()
            .expect("chunk lock poisoned")
            .precipitation_surface((pos.x & 15) as usize, (pos.z & 15) as usize);
        let Some((y, state, biome)) = sample else {
            return;
        };
        let Some(temp) =
            crate::world::climate::precipitation_temperature(biome, BlockPos::new(pos.x, y, pos.z))
        else {
            return;
        };
        let target = if temp < 0.15 {
            "minecraft:powder_snow_cauldron"
        } else if roll < 0.05 {
            "minecraft:water_cauldron"
        } else {
            return;
        };
        if let Some(next) = Self::cauldron_increment(state, target) {
            self.set_world_block_in(
                crate::world::DIM_OVERWORLD,
                BlockPos::new(pos.x, y, pos.z),
                next,
            )
            .await;
        }
    }

    /// Executes one random tick on the block at `(dim, pos)`.
    pub async fn random_tick_block(&mut self, dim: &str, pos: BlockPos) {
        let state = self.get_world_block_sync(dim, pos);
        if state == 0 {
            return;
        }
        let regs = GameRegistries::global();
        let table = BlockStateTable::global();
        let Some(name) = regs.block_name_from_state(state) else {
            return;
        };
        let hash = coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z);

        if name == "minecraft:pointed_dripstone" {
            self.random_tick_pointed_dripstone(dim, pos, state, hash)
                .await;
            return;
        }

        // 1. Crops (wheat, carrots, potatoes, beetroots, nether_wart)
        let crop_max_age = match name.as_str() {
            "minecraft:wheat" | "minecraft:carrots" | "minecraft:potatoes" => Some(7u32),
            "minecraft:beetroots" | "minecraft:nether_wart" => Some(3u32),
            _ => None,
        };
        if let Some(max_age) = crop_max_age {
            if name != "minecraft:nether_wart" && self.light_level_at_sync(dim, pos) < 9 {
                return;
            }
            let mut props = table.properties(state);
            let age = props
                .iter()
                .find(|(k, _)| k == "age")
                .and_then(|(_, v)| v.parse::<u32>().ok())
                .unwrap_or(0);
            if age < max_age {
                set_prop(&mut props, "age", (age + 1).to_string());
                if let Some(new_state) = table.state_id(&name, &props) {
                    self.set_world_block_in(dim, pos, new_state).await;
                }
            }
            return;
        }

        // 2. Sugar cane & cactus: grow upward up to height 3.
        if matches!(name.as_str(), "minecraft:sugar_cane" | "minecraft:cactus") {
            let above = pos.offset(0, 1, 0);
            if self.get_world_block_sync(dim, above) == 0 {
                let mut h = 1;
                while h < 3
                    && regs
                        .block_name_from_state(self.get_world_block_sync(dim, pos.offset(0, -h, 0)))
                        .as_deref()
                        == Some(name.as_str())
                {
                    h += 1;
                }
                if h < 3 {
                    if let Some(st) = regs.block_state_id(&name) {
                        self.set_world_block_in(dim, above, st).await;
                    }
                }
            }
            return;
        }

        // 3. Saplings: stage 0 -> 1 -> tree.
        if name.ends_with("_sapling") {
            let mut props = table.properties(state);
            let stage = props
                .iter()
                .find(|(k, _)| k == "stage")
                .and_then(|(_, v)| v.parse::<u32>().ok())
                .unwrap_or(0);
            if stage == 0 {
                set_prop(&mut props, "stage", "1".to_owned());
                if let Some(new_state) = table.state_id(&name, &props) {
                    self.set_world_block_in(dim, pos, new_state).await;
                }
            } else {
                self.grow_simple_tree(dim, pos, &name).await;
            }
            return;
        }

        // 4. Farmland hydration & drying.
        if name == "minecraft:farmland" {
            let mut has_water = false;
            'water_scan: for dx in -4..=4 {
                for dy in 0..=1 {
                    for dz in -4..=4 {
                        let st = self.get_world_block_sync(dim, pos.offset(dx, dy, dz));
                        if regs.block_name_from_state(st).as_deref() == Some("minecraft:water") {
                            has_water = true;
                            break 'water_scan;
                        }
                    }
                }
            }
            let mut props = table.properties(state);
            let moisture = props
                .iter()
                .find(|(k, _)| k == "moisture")
                .and_then(|(_, v)| v.parse::<u32>().ok())
                .unwrap_or(0);
            if has_water {
                if moisture < 7 {
                    set_prop(&mut props, "moisture", "7".to_owned());
                    if let Some(new_state) = table.state_id(&name, &props) {
                        self.set_world_block_in(dim, pos, new_state).await;
                    }
                }
            } else if moisture > 0 {
                set_prop(&mut props, "moisture", (moisture - 1).to_string());
                if let Some(new_state) = table.state_id(&name, &props) {
                    self.set_world_block_in(dim, pos, new_state).await;
                }
            } else {
                let above = self.get_world_block_sync(dim, pos.offset(0, 1, 0));
                if above == 0
                    && let Some(dirt) = regs.block_state_id("minecraft:dirt")
                {
                    self.set_world_block_in(dim, pos, dirt).await;
                }
            }
            return;
        }

        // 5. Grass block & mycelium spread / decay.
        if matches!(
            name.as_str(),
            "minecraft:grass_block" | "minecraft:mycelium"
        ) {
            let above_pos = pos.offset(0, 1, 0);
            let above = self.get_world_block_sync(dim, above_pos);
            let above_light = self.light_level_at_sync(dim, above_pos);
            if above != 0
                && above_light < 4
                && regs.block_name_from_state(above).is_some_and(|n| {
                    !n.contains("grass") && !n.contains("flower") && n != "minecraft:snow"
                })
            {
                if let Some(dirt) = regs.block_state_id("minecraft:dirt") {
                    self.set_world_block_in(dim, pos, dirt).await;
                }
                return;
            }
            if above_light < 9 {
                return;
            }
            let dx = (hash % 3) as i32 - 1;
            let dy = ((hash >> 3) % 5) as i32 - 3;
            let dz = ((hash >> 6) % 3) as i32 - 1;
            let target = pos.offset(dx, dy, dz);
            let target_st = self.get_world_block_sync(dim, target);
            if regs.block_name_from_state(target_st).as_deref() == Some("minecraft:dirt")
                && self.get_world_block_sync(dim, target.offset(0, 1, 0)) == 0
                && let Some(spread_st) = regs.block_state_id(&name)
            {
                self.set_world_block_in(dim, target, spread_st).await;
            }
            return;
        }

        // 6. Leaf decay: persistent=false && distance==7.
        if name.ends_with("_leaves") {
            let props = table.properties(state);
            let persistent = props.iter().any(|(k, v)| k == "persistent" && v == "true");
            let distance = props
                .iter()
                .find(|(k, _)| k == "distance")
                .and_then(|(_, v)| v.parse::<u32>().ok())
                .unwrap_or(1);
            if !persistent && distance >= 7 {
                self.set_world_block_in(dim, pos, 0).await;
                let wood = name
                    .strip_prefix("minecraft:")
                    .and_then(|s| s.strip_suffix("_leaves"))
                    .unwrap_or("oak");
                let drop_pos = Vec3::new(
                    f64::from(pos.x) + 0.5,
                    f64::from(pos.y) + 0.5,
                    f64::from(pos.z) + 0.5,
                );
                if hash.is_multiple_of(20) {
                    let sapling = format!("minecraft:{wood}_sapling");
                    if let Some(stack) = ItemStack::from_name(&sapling, 1) {
                        self.spawn_item_entity_in(dim, stack, drop_pos, 10);
                    }
                } else if hash.is_multiple_of(50)
                    && let Some(stack) = ItemStack::from_name("minecraft:stick", 1)
                {
                    self.spawn_item_entity_in(dim, stack, drop_pos, 10);
                }
            }
            return;
        }

        // 7. Fire aging / extinguish & spread to adjacent flammable blocks.
        if name == "minecraft:fire" {
            let mut props = table.properties(state);
            let age = props
                .iter()
                .find(|(k, _)| k == "age")
                .and_then(|(_, v)| v.parse::<u32>().ok())
                .unwrap_or(0);
            let below = self.get_world_block_sync(dim, pos.offset(0, -1, 0));
            let eternal = regs.block_name_static_from_state(below) == Some("minecraft:netherrack");
            if !eternal
                && (age >= 15
                    || (self.level_data.raining
                        && dim == crate::world::DIM_OVERWORLD
                        && super::ChunkReadCache::new(&self.chunks).exposed_to_rain(pos)))
            {
                self.set_world_block_in(dim, pos, 0).await;
                return;
            }
            // Choose among actual fuel and air next to fuel. Use independent
            // bits for chance and direction so every side can ignite.
            if hash.is_multiple_of(3) {
                let mut candidates = Vec::new();
                for dir in Direction::ALL {
                    let next = pos.relative(dir);
                    let block = self.get_world_block_sync(dim, next);
                    if flammable(block)
                        || (state_is_air(block) && self.has_flammable_neighbor(dim, next))
                    {
                        candidates.push(next);
                    }
                }
                if !candidates.is_empty() {
                    let next = candidates[(hash >> 8) as usize % candidates.len()];
                    let fire = regs.block_state_id("minecraft:fire").unwrap();
                    self.set_world_block_in(dim, next, fire).await;
                }
            }
            let next_age = (age + 1).min(15);
            set_prop(&mut props, "age", next_age.to_string());
            if let Some(new_state) = table.state_id(&name, &props)
                && new_state != state
            {
                self.set_world_block_in(dim, pos, new_state).await;
            } else {
                self.schedule_dim_tick(
                    dim,
                    pos,
                    crate::world::TickKind::Block,
                    30 + hash % 10,
                    crate::world::TickPriority::Normal,
                );
            }
            return;
        }

        // 8. Ice melting (Nether or high block light > 11).
        if name == "minecraft:ice" {
            if dim == crate::world::DIM_THE_NETHER {
                self.set_world_block_in(dim, pos, 0).await;
            } else if self.block_light_at_sync(dim, pos) > 11
                && let Some(water_st) = regs.block_state_id("minecraft:water")
            {
                self.set_world_block_in(dim, pos, water_st).await;
            }
        }
    }

    async fn random_tick_pointed_dripstone(
        &mut self,
        dim: &str,
        pos: BlockPos,
        state: u32,
        hash: u64,
    ) {
        use crate::world::placement;
        let random_value = (hash & 0xFF_FFFF) as f32 / 16_777_216.0_f32;
        let tip_direction = placement::pointed_dripstone_direction(state);
        let above = self.get_world_block_sync(dim, pos.offset(0, 1, 0));
        let above_name = GameRegistries::global().block_name_from_state(above);
        let is_stalactite_start = tip_direction == Some(Direction::Down)
            && above_name.as_deref() != Some("minecraft:pointed_dripstone");
        if is_stalactite_start && random_value < 0.17578125 {
            self.try_cauldron_drip(dim, pos, state, random_value).await;
        }
        if random_value >= 0.011_377_778_f32 || !is_stalactite_start {
            return;
        }
        if !self.pointed_dripstone_can_grow(dim, pos) {
            return;
        }
        let Some(tip_pos) = self.pointed_dripstone_find_tip(state, dim, pos, 7, false) else {
            return;
        };
        let tip_state = self.get_world_block_sync(dim, tip_pos);
        if !self.is_free_hanging_stalactite(tip_state)
            || !self.pointed_dripstone_can_tip_grow(dim, tip_state, tip_pos)
        {
            return;
        }
        if (hash >> 40) & 1 == 0 {
            self.grow_pointed_dripstone(dim, tip_pos, Direction::Down)
                .await;
        } else {
            self.grow_stalagmite_below_pointed_tip(dim, tip_pos).await;
        }
    }

    async fn try_cauldron_drip(&mut self, dim: &str, pos: BlockPos, state: u32, roll: f32) {
        use crate::entity::physics::{Liquid, fluid_cell};
        use crate::world::{TickKind, TickPriority};
        let source = pos.offset(0, 2, 0);
        let src = self.get_world_block_sync(dim, source);
        let regs = GameRegistries::global();
        let mud = regs.block_name_static_from_state(src) == Some("minecraft:mud")
            && self
                .dimensions
                .get(dim)
                .is_some_and(|d| !d.dimension_type.water_evaporates);
        let water = if mud {
            true
        } else {
            let Some(cell) = fluid_cell(src).filter(|c| c.level == 0) else {
                return;
            };
            if cell.kind == Liquid::Lava && roll >= 0.05859375 {
                return;
            }
            cell.kind == Liquid::Water
        };
        let Some(tip) = self.pointed_dripstone_find_tip(state, dim, pos, 11, false) else {
            return;
        };
        if !self.is_free_hanging_stalactite(self.get_world_block_sync(dim, tip)) {
            return;
        }
        if mud {
            if let Some(clay) = regs.block_state_id("minecraft:clay") {
                self.set_world_block_in(dim, source, clay).await;
            }
            return;
        }
        for distance in 1..11 {
            let target = tip.offset(0, -distance, 0);
            let st = self.get_world_block_sync(dim, target);
            let name = regs.block_name_static_from_state(st);
            let was_water = name == Some("minecraft:water_cauldron");
            if name == Some("minecraft:cauldron") || (water && was_water) {
                self.schedule_dim_tick(
                    dim,
                    target,
                    TickKind::CauldronDrip { was_water },
                    50 + distance as u64,
                    TickPriority::Normal,
                );
                return;
            }
            if !self.can_drip_through_pointed(dim, target, st) {
                return;
            }
        }
    }

    pub(super) async fn receive_drip(&mut self, dim: &str, pos: BlockPos, was_water: bool) {
        use crate::entity::physics::{Liquid, fluid_cell};
        let regs = GameRegistries::global();
        let state = self.get_world_block_sync(dim, pos);
        let expected = if was_water {
            "minecraft:water_cauldron"
        } else {
            "minecraft:cauldron"
        };
        if regs.block_name_static_from_state(state) != Some(expected) {
            return;
        }
        for distance in 1..11 {
            let tip = pos.offset(0, distance, 0);
            let st = self.get_world_block_sync(dim, tip);
            if self.is_free_hanging_stalactite(st) {
                for height in 1..11 {
                    let root = tip.offset(0, height, 0);
                    let block = self.get_world_block_sync(dim, root);
                    if crate::world::placement::pointed_dripstone_direction(block)
                        == Some(Direction::Down)
                    {
                        continue;
                    }
                    if regs.block_name_static_from_state(block)
                        == Some("minecraft:pointed_dripstone")
                    {
                        return;
                    }
                    let source = self.get_world_block_sync(dim, root.offset(0, 1, 0));
                    if let Some(cell) = fluid_cell(source).filter(|c| c.level == 0) {
                        let target = if cell.kind == Liquid::Water {
                            "minecraft:water_cauldron"
                        } else {
                            "minecraft:lava_cauldron"
                        };
                        if let Some(next) = Self::cauldron_increment(state, target) {
                            self.set_world_block_in(dim, pos, next).await;
                        }
                    }
                    return;
                }
                return;
            }
            if !self.can_drip_through_pointed(dim, tip, st) {
                return;
            }
        }
    }

    pub(in crate::server::level) fn cauldron_increment(state: u32, target: &str) -> Option<u32> {
        let regs = GameRegistries::global();
        let table = BlockStateTable::global();
        let name = regs.block_name_static_from_state(state)?;
        if name == "minecraft:cauldron" {
            return regs.block_state_id(target);
        }
        if name != target {
            return None;
        }
        let next = match table.get_property(state, "level")? {
            "1" => "2",
            "2" => "3",
            _ => return None,
        };
        Some(table.with_property(state, "level", next))
    }

    fn pointed_dripstone_can_grow(&self, dim: &str, pos: BlockPos) -> bool {
        let above = self.get_world_block_sync(dim, pos.offset(0, 1, 0));
        let above_name = GameRegistries::global().block_name_from_state(above);
        if above_name.as_deref() != Some("minecraft:dripstone_block") {
            return false;
        }
        let two_above = self.get_world_block_sync(dim, pos.offset(0, 2, 0));
        state_is_water_source(two_above)
    }

    fn pointed_dripstone_find_tip(
        &self,
        state: u32,
        dim: &str,
        pos: BlockPos,
        max_search_length: i32,
        include_merged_tip: bool,
    ) -> Option<BlockPos> {
        use crate::world::placement;
        if is_pointed_tip(state, include_merged_tip) {
            return Some(pos);
        }
        let search_direction = placement::pointed_dripstone_direction(state)?;
        let mut p = pos;
        for _ in 1..max_search_length {
            p = p.relative(search_direction);
            let st = self.get_world_block_sync(dim, p);
            if is_pointed_tip(st, include_merged_tip) {
                return Some(p);
            }
            if placement::pointed_dripstone_direction(st) != Some(search_direction) {
                return None;
            }
        }
        None
    }

    fn is_free_hanging_stalactite(&self, state: u32) -> bool {
        use crate::world::placement;
        placement::pointed_dripstone_direction(state) == Some(Direction::Down)
            && placement::pointed_dripstone_thickness(state) == Some("tip")
            && !pointed_is_waterlogged(state)
    }

    fn pointed_dripstone_can_tip_grow(&self, dim: &str, tip_state: u32, tip_pos: BlockPos) -> bool {
        use crate::world::placement;
        let Some(grow_direction) = placement::pointed_dripstone_direction(tip_state) else {
            return false;
        };
        let grow_pos = tip_pos.relative(grow_direction);
        let state_at_grow_pos = self.get_world_block_sync(dim, grow_pos);
        !state_has_fluid(state_at_grow_pos)
            && (state_is_air(state_at_grow_pos)
                || self
                    .is_unmerged_tip_with_direction(state_at_grow_pos, grow_direction.opposite()))
    }

    fn is_unmerged_tip_with_direction(&self, state: u32, direction: Direction) -> bool {
        use crate::world::placement;
        placement::pointed_dripstone_direction(state) == Some(direction)
            && placement::pointed_dripstone_thickness(state) == Some("tip")
    }

    async fn grow_pointed_dripstone(
        &mut self,
        dim: &str,
        grow_from_pos: BlockPos,
        grow_to_direction: Direction,
    ) {
        use crate::world::placement;
        let target_pos = grow_from_pos.relative(grow_to_direction);
        let existing = self.get_world_block_sync(dim, target_pos);
        if self.is_unmerged_tip_with_direction(existing, grow_to_direction.opposite()) {
            self.create_merged_pointed_tips(dim, existing, target_pos)
                .await;
        } else if state_is_air(existing) || state_is_water(existing) {
            let waterlogged = state_is_water(existing);
            if let Some(new_state) =
                placement::pointed_dripstone_state(grow_to_direction, "tip", waterlogged)
            {
                self.set_world_block_in(dim, target_pos, new_state).await;
            }
        }
    }

    async fn create_merged_pointed_tips(&mut self, dim: &str, tip_state: u32, tip_pos: BlockPos) {
        use crate::world::placement;
        let (stalactite_pos, stalagmite_pos) =
            if placement::pointed_dripstone_direction(tip_state) == Some(Direction::Up) {
                (tip_pos.offset(0, 1, 0), tip_pos)
            } else {
                (tip_pos, tip_pos.offset(0, -1, 0))
            };
        for (pos, direction) in [
            (stalactite_pos, Direction::Down),
            (stalagmite_pos, Direction::Up),
        ] {
            let current = self.get_world_block_sync(dim, pos);
            let waterlogged = state_is_water(current) || pointed_is_waterlogged(current);
            if let Some(new_state) =
                placement::pointed_dripstone_state(direction, "tip_merge", waterlogged)
            {
                self.set_world_block_in(dim, pos, new_state).await;
            }
        }
    }

    async fn grow_stalagmite_below_pointed_tip(&mut self, dim: &str, tip_pos: BlockPos) {
        use crate::world::placement;
        let mut p = tip_pos;
        for _ in 0..10 {
            p = p.offset(0, -1, 0);
            let state = self.get_world_block_sync(dim, p);
            if state_has_fluid(state) {
                return;
            }
            if self.is_unmerged_tip_with_direction(state, Direction::Up)
                && self.pointed_dripstone_can_tip_grow(dim, state, p)
            {
                self.grow_pointed_dripstone(dim, p, Direction::Up).await;
                return;
            }
            let below = self.get_world_block_sync(dim, p.offset(0, -1, 0));
            let below_is_water = crate::entity::physics::fluid_cell(below)
                .is_some_and(|cell| cell.kind == crate::entity::physics::Liquid::Water);
            if placement::pointed_dripstone_valid_placement(p, Direction::Up, |q| {
                self.get_world_block_sync(dim, q)
            }) && !below_is_water
            {
                self.grow_pointed_dripstone(dim, p.offset(0, -1, 0), Direction::Up)
                    .await;
                return;
            }
            if !self.can_drip_through_pointed(dim, p, state) {
                return;
            }
        }
    }

    fn can_drip_through_pointed(&self, _dim: &str, pos: BlockPos, state: u32) -> bool {
        if state_is_air(state) {
            return true;
        }
        if state_has_fluid(state) {
            return false;
        }
        let table = crate::world::BlockCollisionTable::global();
        let x = f64::from(pos.x);
        let y = f64::from(pos.y);
        let z = f64::from(pos.z);
        let required = Aabb::new(x + 0.375, y, z + 0.375, x + 0.625, y + 1.0, z + 0.625);
        !table.boxes(state).iter().any(|&b| {
            crate::world::placement::aabbs_intersect_strict(
                table.world_box_at(state, b, pos),
                required,
            )
        })
    }

    fn light_level_at_sync(&self, dim: &str, pos: BlockPos) -> u8 {
        let chunks = self.chunks_for_dimension(dim);
        let Some(handle) = chunks.get_loaded_sync(pos.chunk_pos()) else {
            return 15;
        };
        let guard = handle.read().expect("chunk lock poisoned");
        let min_y = guard.min_y();
        let rel_y = pos.y - min_y;
        if rel_y < 0 {
            return 0;
        }
        let sec_idx = (rel_y / 16) as usize;
        let lx = pos.x.rem_euclid(16) as usize;
        let ly = rel_y.rem_euclid(16) as usize;
        let lz = pos.z.rem_euclid(16) as usize;
        let sky = guard
            .sky_light()
            .and_then(|layers| layers.get(sec_idx + 1))
            .map(|l| l.get(lx, ly, lz))
            .unwrap_or(15);
        let block = guard
            .block_light()
            .and_then(|layers| layers.get(sec_idx + 1))
            .map(|l| l.get(lx, ly, lz))
            .unwrap_or(0);
        sky.max(block)
    }

    fn block_light_at_sync(&self, dim: &str, pos: BlockPos) -> u8 {
        let chunks = self.chunks_for_dimension(dim);
        let Some(handle) = chunks.get_loaded_sync(pos.chunk_pos()) else {
            return 0;
        };
        let guard = handle.read().expect("chunk lock poisoned");
        let min_y = guard.min_y();
        let rel_y = pos.y - min_y;
        if rel_y < 0 {
            return 0;
        }
        let sec_idx = (rel_y / 16) as usize;
        let lx = pos.x.rem_euclid(16) as usize;
        let ly = rel_y.rem_euclid(16) as usize;
        let lz = pos.z.rem_euclid(16) as usize;
        guard
            .block_light()
            .and_then(|layers| layers.get(sec_idx + 1))
            .map(|l| l.get(lx, ly, lz))
            .unwrap_or(0)
    }

    fn has_flammable_neighbor(&self, dim: &str, pos: BlockPos) -> bool {
        Direction::ALL
            .into_iter()
            .any(|dir| flammable(self.get_world_block_sync(dim, pos.relative(dir))))
    }
}

fn flammable(state: u32) -> bool {
    GameRegistries::global()
        .block_name_static_from_state(state)
        .is_some_and(|name| {
            !name.starts_with("minecraft:warped_")
                && !name.starts_with("minecraft:crimson_")
                && !BlockStateTable::global().has_property(state, "waterlogged", "true")
                && (["_planks", "_log", "_wood", "_leaves", "_wool"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
                    || matches!(name, "minecraft:hay_block" | "minecraft:bookshelf"))
        })
}

fn state_is_air(state_id: u32) -> bool {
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

fn state_is_water(state_id: u32) -> bool {
    GameRegistries::global()
        .block_name_from_state(state_id)
        .as_deref()
        == Some("minecraft:water")
}

fn state_is_water_source(state_id: u32) -> bool {
    crate::entity::physics::fluid_cell(state_id)
        .is_some_and(|cell| cell.kind == crate::entity::physics::Liquid::Water && cell.level == 0)
}

fn state_has_fluid(state_id: u32) -> bool {
    crate::entity::physics::fluid_cell(state_id).is_some()
}

fn pointed_is_waterlogged(state_id: u32) -> bool {
    BlockStateTable::global()
        .properties(state_id)
        .iter()
        .any(|(k, v)| k == "waterlogged" && v == "true")
}

fn is_pointed_tip(state_id: u32, include_merged_tip: bool) -> bool {
    use crate::world::placement;
    match placement::pointed_dripstone_thickness(state_id) {
        Some("tip") => true,
        Some("tip_merge") => include_merged_tip,
        _ => false,
    }
}

fn is_random_tickable(state_id: u32) -> bool {
    let Some(name) = GameRegistries::global().block_name_from_state(state_id) else {
        return false;
    };
    matches!(
        name.as_str(),
        "minecraft:wheat"
            | "minecraft:carrots"
            | "minecraft:potatoes"
            | "minecraft:beetroots"
            | "minecraft:nether_wart"
            | "minecraft:sugar_cane"
            | "minecraft:cactus"
            | "minecraft:farmland"
            | "minecraft:grass_block"
            | "minecraft:mycelium"
            | "minecraft:fire"
            | "minecraft:ice"
            | "minecraft:pointed_dripstone"
    ) || name.ends_with("_sapling")
        || name.ends_with("_leaves")
}
