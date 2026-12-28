//! General block right-click interaction & tool action dispatcher (Phase 8 Step 3).
//!
//! Handles:
//! - Wooden doors (two-block sync), trapdoors, fence gates
//! - Buttons (scheduled auto-reset) and pressure plates (entity stepping)
//! - Empty bucket scooping of water/lava sources & waterlogged blocks
//! - Flint & steel fire placement + obsidian frame Nether portal ignition
//! - Hoe tilling (`farmland`), axe stripping (`stripped_*`), shovel pathing (`dirt_path`)
//! - Bone meal crop aging & sapling tree growth (`LevelEvent(1505)`)

use crate::core::{BlockPos, BlockStateTable, Direction, GameRegistries, GameplayTables, Vec3};
use crate::entity::{
    ActivationState, EntityId, EntityIdentity, EntityKind, GameMode, ItemStack, OFFHAND_SLOT,
    Transform,
};
use crate::protocol::packets::{encode_level_event, encode_sound, ids};
use crate::world::block_transformer::{TransformContext, apply_transformer};
use crate::world::noise::coord_hash;
use crate::world::{TickKind, TickPriority};

use super::super::{OutboundPacket, ServerLevel};

fn bucket_pickup(state: u32, name: &str) -> Option<(u32, &'static str)> {
    let table = BlockStateTable::global();
    let mut props = table.properties(state);
    if matches!(name, "minecraft:water" | "minecraft:lava") {
        if props.iter().any(|(k, v)| k == "level" && v != "0") {
            return None;
        }
        return Some((
            0,
            if name == "minecraft:water" {
                "minecraft:water_bucket"
            } else {
                "minecraft:lava_bucket"
            },
        ));
    }
    if props.iter().any(|(k, v)| k == "waterlogged" && v == "true") {
        set_prop(&mut props, "waterlogged", "false".to_owned());
        return Some((table.state_id(name, &props)?, "minecraft:water_bucket"));
    }
    None
}

impl ServerLevel {
    /// Wind charge TRIGGER explosions use the normal explosion ray shell, but
    /// only blocks in blocks_wind_charge_explosions stop the rays.
    pub(in crate::server::level) async fn trigger_wind_blocks(
        &mut self,
        dim: &str,
        center: Vec3,
        radius: f32,
    ) {
        let mut affected = std::collections::HashSet::new();
        let mut cache = crate::world::TickChunkCache::new(self.chunks_for_dimension(dim));
        let regs = GameRegistries::global();
        for x in 0..16 {
            for y in 0..16 {
                for z in 0..16 {
                    if ![x, y, z].iter().any(|&n| n == 0 || n == 15) {
                        continue;
                    }
                    let [dx, dy, dz] = [x, y, z].map(|n| f64::from(n) - 7.5);
                    let scale = 0.3 / dx.hypot(dy).hypot(dz);
                    let mut power = radius * (0.7 + 0.6 * rand::random::<f32>());
                    let mut point = center;
                    while power > 0. {
                        let pos = point.block_pos();
                        let state = cache.get_block(pos);
                        if state != 0
                            && let Some(name) = regs.block_name_static_from_state(state)
                        {
                            if matches!(name, "minecraft:bedrock" | "minecraft:barrier")
                                || self
                                    .gameplay_data
                                    .tags
                                    .has_block_tag("minecraft:blocks_wind_charge_explosions", name)
                            {
                                break;
                            }
                            affected.insert(pos);
                        }
                        point.x += dx * scale;
                        point.y += dy * scale;
                        point.z += dz * scale;
                        power -= 0.225;
                    }
                }
            }
        }
        let table = BlockStateTable::global();
        for pos in affected {
            let state = self.get_world_block_sync(dim, pos);
            let Some(name) = regs.block_name_static_from_state(state) else {
                continue;
            };
            if name == "minecraft:bell" {
                self.play_block_sound(dim, pos, "minecraft:block.bell.use");
            } else if name == "minecraft:lever"
                || ((name.ends_with("_button")
                    || name.ends_with("_trapdoor")
                    || name.ends_with("_fence_gate")
                    || (name.ends_with("_door") && table.has_property(state, "half", "lower")))
                    && !table.has_property(state, "powered", "true"))
            {
                self.try_interact_block(dim, pos, state, name).await;
            }
        }
    }

    /// Attempts to handle a non-sneaking block interaction (doors, trapdoors, fence gates,
    /// buttons). Returns `true` if the click was consumed.
    pub(super) async fn try_interact_block(
        &mut self,
        dim: &str,
        pos: BlockPos,
        clicked_state: u32,
        name: &str,
    ) -> bool {
        let table = BlockStateTable::global();

        if name == "minecraft:lever" {
            let powered = table.has_property(clicked_state, "powered", "true");
            self.set_world_block_in(
                dim,
                pos,
                table.with_property(
                    clicked_state,
                    "powered",
                    if powered { "false" } else { "true" },
                ),
            )
            .await;
            self.play_block_sound(dim, pos, "minecraft:block.lever.click");
            return true;
        }

        // 1. Wooden doors (iron_door only opens via redstone).
        if name.ends_with("_door") && name != "minecraft:iron_door" {
            let mut props = table.properties(clicked_state);
            let open = props.iter().any(|(k, v)| k == "open" && v == "true");
            let half = props
                .iter()
                .find(|(k, _)| k == "half")
                .map(|(_, v)| v.as_str())
                .unwrap_or("lower")
                .to_owned();
            set_prop(&mut props, "open", (!open).to_string());
            if let Some(new_state) = table.state_id(name, &props) {
                self.set_world_block_in(dim, pos, new_state).await;
            }
            let other_pos = if half == "lower" {
                pos.offset(0, 1, 0)
            } else {
                pos.offset(0, -1, 0)
            };
            let other_state = self.get_world_block_in(dim, other_pos).await;
            if GameRegistries::global()
                .block_name_from_state(other_state)
                .as_deref()
                == Some(name)
            {
                let mut oprops = table.properties(other_state);
                set_prop(&mut oprops, "open", (!open).to_string());
                if let Some(new_other) = table.state_id(name, &oprops) {
                    self.set_world_block_in(dim, other_pos, new_other).await;
                }
            }
            self.play_block_sound(
                dim,
                pos,
                if !open {
                    "minecraft:block.wooden_door.open"
                } else {
                    "minecraft:block.wooden_door.close"
                },
            );
            return true;
        }

        // 2. Wooden trapdoors & fence gates.
        if (name.ends_with("_trapdoor") && name != "minecraft:iron_trapdoor")
            || name.ends_with("_fence_gate")
        {
            let mut props = table.properties(clicked_state);
            let open = props.iter().any(|(k, v)| k == "open" && v == "true");
            set_prop(&mut props, "open", (!open).to_string());
            if let Some(new_state) = table.state_id(name, &props) {
                self.set_world_block_in(dim, pos, new_state).await;
            }
            self.play_block_sound(
                dim,
                pos,
                if !open {
                    "minecraft:block.wooden_trapdoor.open"
                } else {
                    "minecraft:block.wooden_trapdoor.close"
                },
            );
            return true;
        }

        // 3. Buttons: power for 20 ticks (stone) or 30 ticks (wood).
        if name.ends_with("_button") {
            let mut props = table.properties(clicked_state);
            let powered = props.iter().any(|(k, v)| k == "powered" && v == "true");
            if !powered {
                set_prop(&mut props, "powered", "true".to_owned());
                if let Some(new_state) = table.state_id(name, &props) {
                    self.set_world_block_in(dim, pos, new_state).await;
                }
                let delay = if name.contains("stone") || name.contains("blackstone") {
                    20
                } else {
                    30
                };
                self.schedule_dim_tick(dim, pos, TickKind::Block, delay, TickPriority::High);
                self.play_block_sound(dim, pos, "minecraft:block.stone_button.click_on");
            }
            return true;
        }

        // 4. Note block: increment note (0..=24) and play sound.
        if name == "minecraft:note_block" {
            let mut props = table.properties(clicked_state);
            let note = props
                .iter()
                .find(|(k, _)| k == "note")
                .and_then(|(_, v)| v.parse::<u32>().ok())
                .unwrap_or(0);
            let next_note = (note + 1) % 25;
            set_prop(&mut props, "note", next_note.to_string());
            if let Some(new_state) = table.state_id(name, &props) {
                self.set_world_block_in(dim, pos, new_state).await;
            }
            self.play_note_block_sound(dim, pos, next_note);
            return true;
        }

        // 5. Comparator: toggle compare / subtract mode.
        if name == "minecraft:comparator" {
            let mut props = table.properties(clicked_state);
            let mode = props
                .iter()
                .find(|(k, _)| k == "mode")
                .map(|(_, v)| v.as_str())
                .unwrap_or("compare");
            let next_mode = if mode == "subtract" {
                "compare"
            } else {
                "subtract"
            };
            set_prop(&mut props, "mode", next_mode.to_owned());
            if let Some(new_state) = table.state_id(name, &props) {
                self.set_world_block_in(dim, pos, new_state).await;
            }
            return true;
        }

        false
    }

    /// Attempts to handle a held-item / tool right-click action on a block (empty bucket,
    /// flint and steel, hoe, axe, shovel, bone meal). Returns `true` if handled.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn try_tool_or_item_block_action(
        &mut self,
        entity_id: EntityId,
        hand: i32,
        dim: &str,
        pos: BlockPos,
        direction: Direction,
        clicked_state: u32,
        clicked_name: &str,
        held_name: &str,
    ) -> bool {
        let regs = GameRegistries::global();
        let table = BlockStateTable::global();
        let slot_idx = self
            .with_player(entity_id, |p| {
                if hand == 1 {
                    OFFHAND_SLOT
                } else {
                    p.inventory.selected_slot_index()
                }
            })
            .unwrap_or(0);
        let is_survival = self
            .with_player(entity_id, |p| p.game_mode == GameMode::Survival)
            .unwrap_or(false);

        // 1. Empty bucket scooping water/lava source or waterlogged block.
        if held_name == "minecraft:bucket" {
            let (target, pickup) = if let Some(result) = bucket_pickup(clicked_state, clicked_name)
            {
                (pos, Some(result))
            } else if matches!(clicked_name, "minecraft:water" | "minecraft:lava") {
                return false;
            } else {
                let adj = pos.relative(direction);
                let state = self.get_world_block_in(dim, adj).await;
                let pickup = regs
                    .block_name_from_state(state)
                    .filter(|name| matches!(name.as_str(), "minecraft:water" | "minecraft:lava"))
                    .and_then(|name| bucket_pickup(state, &name));
                (adj, pickup)
            };
            if let Some((new_state, filled)) = pickup {
                self.set_world_block_in(dim, target, new_state).await;
                self.replace_bucket_item(entity_id, slot_idx, is_survival, filled);
                return true;
            }
            return false;
        }

        // 2. Flint and steel: ignite fire or Nether portal frame (or prime TNT).
        if held_name == "minecraft:flint_and_steel" {
            if clicked_name == "minecraft:tnt" {
                self.prime_tnt(dim, pos, Some(entity_id), 80).await;
                if is_survival {
                    self.damage_inventory_slot(entity_id, Some(slot_idx), 1);
                }
                return true;
            }
            let fire_pos = pos.relative(direction);
            if self.get_world_block_in(dim, fire_pos).await == 0 {
                if self.try_ignite_nether_portal(dim, fire_pos).await {
                    if is_survival {
                        self.damage_inventory_slot(entity_id, Some(slot_idx), 1);
                    }
                    return true;
                }
                if let Some(fire_state) = regs.block_state_id("minecraft:fire") {
                    self.set_world_block_in(dim, fire_pos, fire_state).await;
                    if is_survival {
                        self.damage_inventory_slot(entity_id, Some(slot_idx), 1);
                    }
                    return true;
                }
            }
            return false;
        }

        // 3. Data-driven axe/hoe/shovel transformations
        // (`data/minecraft/block_transformer/{axe,hoe,shovel}.json`): stripping/scraping/
        // wax-off, tilling, and path flattening.
        if held_name.ends_with("_axe")
            || held_name.ends_with("_hoe")
            || held_name.ends_with("_shovel")
        {
            let above_state = self.get_world_block_in(dim, pos.offset(0, 1, 0)).await;
            let above_name = regs.block_name_from_state(above_state).unwrap_or_default();
            let face = match direction {
                Direction::Down => "down",
                Direction::Up => "up",
                Direction::North => "north",
                Direction::South => "south",
                Direction::West => "west",
                Direction::East => "east",
            };
            let current_props = table.properties(clicked_state);
            let transformed = {
                let data = self.gameplay_data.clone();
                let pack = if data.block_transformers.is_empty() {
                    crate::world::BlockTransformerPack::global()
                } else {
                    &data.block_transformers
                };
                let tags = if data.tags.is_empty() {
                    crate::world::TagRegistry::global()
                } else {
                    &data.tags
                };
                pack.for_tool(held_name).and_then(|datas| {
                    let ctx = TransformContext {
                        current_state: clicked_state,
                        current_name: clicked_name,
                        current_props: &current_props,
                        above_state,
                        above_name: &above_name,
                        clicked_face: face,
                    };
                    apply_transformer(datas, &ctx, tags)
                })
            };
            if let Some((new_state, damage)) = transformed {
                self.set_world_block_in(dim, pos, new_state).await;
                if is_survival && damage > 0 {
                    for _ in 0..damage {
                        self.damage_inventory_slot(entity_id, Some(slot_idx), 1);
                    }
                }
                return true;
            }
        }

        // 6. Bone meal: accelerate crop growth or grow sapling into a tree.
        if held_name == "minecraft:bone_meal" {
            let max_age = match clicked_name {
                "minecraft:wheat" | "minecraft:carrots" | "minecraft:potatoes" => Some(7u32),
                "minecraft:beetroots" | "minecraft:nether_wart" => Some(3u32),
                _ => None,
            };
            if let Some(max_age) = max_age {
                let mut props = table.properties(clicked_state);
                let age = props
                    .iter()
                    .find(|(k, _)| k == "age")
                    .and_then(|(_, v)| v.parse::<u32>().ok())
                    .unwrap_or(0);
                if age < max_age {
                    let bonus =
                        2 + (coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z) % 4) as u32;
                    let next_age = (age + bonus).min(max_age);
                    set_prop(&mut props, "age", next_age.to_string());
                    if let Some(new_state) = table.state_id(clicked_name, &props) {
                        self.set_world_block_in(dim, pos, new_state).await;
                    }
                    self.consume_one_in_slot(entity_id, slot_idx, is_survival);
                    self.broadcast_chunk_in_dimension(
                        dim,
                        pos.chunk_pos(),
                        OutboundPacket::new(
                            ids::PLAY_CB_LEVEL_EVENT,
                            encode_level_event(1505, pos, 0, false),
                        ),
                    );
                    return true;
                }
            } else if clicked_name.ends_with("_sapling") {
                self.grow_simple_tree(dim, pos, clicked_name).await;
                self.consume_one_in_slot(entity_id, slot_idx, is_survival);
                self.broadcast_chunk_in_dimension(
                    dim,
                    pos.chunk_pos(),
                    OutboundPacket::new(
                        ids::PLAY_CB_LEVEL_EVENT,
                        encode_level_event(1505, pos, 0, false),
                    ),
                );
                return true;
            }
        }

        false
    }

    /// Detects a valid obsidian Nether portal frame (`2..=21` wide, `3..=21` tall) containing
    /// `origin` along the X or Z axis and fills its interior with `minecraft:nether_portal`.
    pub(crate) async fn try_ignite_nether_portal(&mut self, dim: &str, origin: BlockPos) -> bool {
        if dim != crate::world::DIM_OVERWORLD && dim != crate::world::DIM_THE_NETHER {
            return false;
        }
        for axis in ["x", "z"] {
            if let Some((min_h, max_h, min_y, max_y)) =
                self.find_portal_frame(dim, origin, axis).await
            {
                let table = BlockStateTable::global();
                let Some(portal_state) = table.state_id(
                    "minecraft:nether_portal",
                    &[("axis".to_owned(), axis.to_owned())],
                ) else {
                    continue;
                };
                for h in min_h..=max_h {
                    for y in min_y..=max_y {
                        let p = if axis == "x" {
                            BlockPos::new(h, y, origin.z)
                        } else {
                            BlockPos::new(origin.x, y, h)
                        };
                        self.set_world_block_in(dim, p, portal_state).await;
                    }
                }
                return true;
            }
        }
        false
    }

    async fn find_portal_frame(
        &self,
        dim: &str,
        origin: BlockPos,
        axis: &str,
    ) -> Option<(i32, i32, i32, i32)> {
        let regs = GameRegistries::global();
        let at = |h: i32, y: i32| {
            if axis == "x" {
                BlockPos::new(h, y, origin.z)
            } else {
                BlockPos::new(origin.x, y, h)
            }
        };
        let is_obsidian =
            |st: u32| regs.block_name_from_state(st).as_deref() == Some("minecraft:obsidian");
        let is_interior = |st: u32| {
            st == 0
                || matches!(
                    regs.block_name_from_state(st).as_deref(),
                    Some("minecraft:fire" | "minecraft:nether_portal")
                )
        };

        let start_h = if axis == "x" { origin.x } else { origin.z };
        // Find bottom-most interior y
        let mut min_y = origin.y;
        while min_y > origin.y - 21
            && is_interior(self.get_world_block_in(dim, at(start_h, min_y - 1)).await)
        {
            min_y -= 1;
        }
        if !is_obsidian(self.get_world_block_in(dim, at(start_h, min_y - 1)).await) {
            return None;
        }
        // Find left/right edges at min_y
        let mut min_h = start_h;
        while min_h > start_h - 21
            && is_interior(self.get_world_block_in(dim, at(min_h - 1, min_y)).await)
        {
            min_h -= 1;
        }
        let mut max_h = start_h;
        while max_h < start_h + 21
            && is_interior(self.get_world_block_in(dim, at(max_h + 1, min_y)).await)
        {
            max_h += 1;
        }
        let width = max_h - min_h + 1;
        if !(2..=21).contains(&width) {
            return None;
        }
        // Find top interior y
        let mut max_y = min_y;
        while max_y < min_y + 21
            && is_interior(self.get_world_block_in(dim, at(min_h, max_y + 1)).await)
        {
            max_y += 1;
        }
        let height = max_y - min_y + 1;
        if !(3..=21).contains(&height) {
            return None;
        }
        // Validate obsidian frame on all 4 sides and empty interior.
        for h in min_h..=max_h {
            if !is_obsidian(self.get_world_block_in(dim, at(h, min_y - 1)).await)
                || !is_obsidian(self.get_world_block_in(dim, at(h, max_y + 1)).await)
            {
                return None;
            }
        }
        for y in min_y..=max_y {
            if !is_obsidian(self.get_world_block_in(dim, at(min_h - 1, y)).await)
                || !is_obsidian(self.get_world_block_in(dim, at(max_h + 1, y)).await)
            {
                return None;
            }
            for h in min_h..=max_h {
                if !is_interior(self.get_world_block_in(dim, at(h, y)).await) {
                    return None;
                }
            }
        }
        Some((min_h, max_h, min_y, max_y))
    }

    /// Grows a compact oak/birch/spruce tree at `pos` from a sapling.
    pub(super) async fn grow_simple_tree(&mut self, dim: &str, pos: BlockPos, sapling_name: &str) {
        let regs = GameRegistries::global();
        let wood_prefix = sapling_name
            .strip_prefix("minecraft:")
            .and_then(|s| s.strip_suffix("_sapling"))
            .unwrap_or("oak");
        let log_name = format!("minecraft:{wood_prefix}_log");
        let leaves_name = format!("minecraft:{wood_prefix}_leaves");
        let log_state = regs
            .block_state_id(&log_name)
            .or_else(|| regs.block_state_id("minecraft:oak_log"))
            .unwrap_or(0);
        let leaves_state = regs
            .block_state_id(&leaves_name)
            .or_else(|| regs.block_state_id("minecraft:oak_leaves"))
            .unwrap_or(0);
        if log_state == 0 || leaves_state == 0 {
            return;
        }
        let trunk_h = 4 + (coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z) % 2) as i32;
        for dy in 0..trunk_h {
            self.set_world_block_in(dim, pos.offset(0, dy, 0), log_state)
                .await;
        }
        for dy in (trunk_h - 2)..=trunk_h {
            let radius: i32 = if dy == trunk_h { 1 } else { 2 };
            for dx in -radius..=radius {
                for dz in -radius..=radius {
                    if dx == 0 && dz == 0 && dy < trunk_h {
                        continue;
                    }
                    if radius == 2 && dx.abs() == 2 && dz.abs() == 2 {
                        continue;
                    }
                    let lp = pos.offset(dx, dy, dz);
                    if self.get_world_block_in(dim, lp).await == 0 {
                        self.set_world_block_in(dim, lp, leaves_state).await;
                    }
                }
            }
        }
    }

    /// Checks entities standing on pressure plates each tick and powers them.
    pub(in crate::server::level) async fn tick_pressure_plates(&mut self) {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum TriggerBlock {
            None,
            PressurePlate,
            Tripwire,
        }
        static TRIGGERS: std::sync::OnceLock<Vec<TriggerBlock>> = std::sync::OnceLock::new();
        let triggers = TRIGGERS.get_or_init(|| {
            let regs = GameRegistries::global();
            let mut table = vec![TriggerBlock::None; regs.total_block_states() as usize];
            for block_id in 0..regs.blocks.len() as u32 {
                let Some(ident) = regs.blocks.get_key_by_id(block_id) else {
                    continue;
                };
                let name = ident.to_string();
                let kind = if name.ends_with("_pressure_plate") {
                    TriggerBlock::PressurePlate
                } else if name == "minecraft:tripwire" {
                    TriggerBlock::Tripwire
                } else {
                    continue;
                };
                if let Some((start, count, _)) = regs.block_state_range(&name) {
                    table[start as usize..(start + count) as usize].fill(kind);
                }
            }
            table
        });

        let regs = GameRegistries::global();
        let table = BlockStateTable::global();
        let mut triggered: Vec<(String, BlockPos, u32, TriggerBlock)> = Vec::new();
        let mut checked = 0usize;
        {
            let mut chunk_cache = super::DimChunkCache::new(&self.dimensions, &self.chunks);
            for (ident, tf, act) in self
                .entities
                .query::<(&EntityIdentity, &Transform, &ActivationState)>()
                .iter()
            {
                if !act.active && ident.kind != EntityKind::Player {
                    continue;
                }
                checked += 1;
                let pos = tf.position.block_pos();
                let state = chunk_cache.get_block(&ident.dimension, pos);
                if state == 0 {
                    continue;
                }
                let kind = triggers
                    .get(state as usize)
                    .copied()
                    .unwrap_or(TriggerBlock::None);
                if kind != TriggerBlock::None {
                    triggered.push((ident.dimension.clone(), pos, state, kind));
                }
            }
        }

        self.profile
            .count(crate::server::level::TickPhase::BlockEntities, checked);
        for (dim, pos, state, kind) in triggered {
            let Some(name) = regs.block_name_from_state(state) else {
                continue;
            };
            if kind == TriggerBlock::PressurePlate {
                if !table.has_property(state, "powered", "true") {
                    let mut props = table.properties(state);
                    set_prop(&mut props, "powered", "true".to_owned());
                    if let Some(new_state) = table.state_id(&name, &props) {
                        self.set_world_block_in(&dim, pos, new_state).await;
                    }
                    self.schedule_dim_tick(&dim, pos, TickKind::Block, 20, TickPriority::High);
                }
            } else if kind == TriggerBlock::Tripwire {
                if !table.has_property(state, "powered", "true") {
                    let mut props = table.properties(state);
                    set_prop(&mut props, "powered", "true".to_owned());
                    if let Some(new_state) = table.state_id(&name, &props) {
                        self.set_world_block_in(&dim, pos, new_state).await;
                    }
                    self.schedule_dim_tick(&dim, pos, TickKind::Block, 10, TickPriority::High);
                    // Propagate tripwire activation to connected tripwire_hooks along X/Z.
                    for dir in [
                        Direction::North,
                        Direction::South,
                        Direction::West,
                        Direction::East,
                    ] {
                        let (sx, _, sz) = dir.step();
                        for dist in 1..=40 {
                            let p = pos.offset(sx * dist, 0, sz * dist);
                            let st = self.get_world_block_sync(&dim, p);
                            let Some(bname) = regs.block_name_from_state(st) else {
                                break;
                            };
                            if bname == "minecraft:tripwire" {
                                continue;
                            }
                            if bname == "minecraft:tripwire_hook" {
                                let mut hprops = table.properties(st);
                                set_prop(&mut hprops, "powered", "true".to_owned());
                                set_prop(&mut hprops, "attached", "true".to_owned());
                                if let Some(new_st) = table.state_id(&bname, &hprops) {
                                    self.set_world_block_in(&dim, p, new_st).await;
                                }
                                self.schedule_dim_tick(
                                    &dim,
                                    p,
                                    TickKind::Block,
                                    10,
                                    TickPriority::High,
                                );
                            }
                            break;
                        }
                    }
                }
            }
        }
    }

    /// Return the replacement stack only after the world change succeeds.
    pub(in crate::server::level) async fn use_bucket(
        &mut self,
        entity_id: EntityId,
        dim: &str,
        bucket: &str,
        eye: Vec3,
        dir: Vec3,
        survival: bool,
    ) -> Option<&'static str> {
        let world = self.dimensions.get(dim)?;
        let min_y = world.dimension_type.min_y;
        let max_y = min_y + world.dimension_type.height;
        let reach = if survival { 4.5 } else { 5.0 };
        let end = Vec3::new(
            eye.x + dir.x * reach,
            eye.y + dir.y * reach,
            eye.z + dir.z * reach,
        );
        let empty = bucket == "minecraft:bucket";
        let mut cache = super::ChunkReadCache::new(&world.chunks);
        let (_, pos, face) =
            crate::entity::physics::first_block_face(eye, end, empty, |bp| cache.get_block(bp))?;
        if !super::placement::is_in_world_bounds(pos, min_y, max_y) {
            return None;
        }
        let state = cache.get_block(pos);
        let target = if empty
            || (bucket == "minecraft:water_bucket"
                && super::fluid_redstone::waterloggable(state)
                && !self.with_player(entity_id, |p| p.sneaking).unwrap_or(false))
        {
            pos
        } else {
            pos.relative(face)
        };
        self.apply_bucket(Some(entity_id), dim, bucket, target, face)
            .await
    }

    /// A dispenser supplies its front cell directly. Players first raycast the clicked face.
    pub(super) async fn apply_bucket(
        &mut self,
        player: Option<EntityId>,
        dim: &str,
        bucket: &str,
        target: BlockPos,
        face: Direction,
    ) -> Option<&'static str> {
        let regs = GameRegistries::global();
        let world = self.dimensions.get(dim)?;
        let min_y = world.dimension_type.min_y;
        if !super::placement::is_in_world_bounds(target, min_y, min_y + world.dimension_type.height)
            || world.chunks.get_loaded_sync(target.chunk_pos()).is_none()
        {
            return None;
        }
        let previous_block = self.get_world_block_sync(dim, target);
        if bucket == "minecraft:bucket" {
            let name = regs.block_name_static_from_state(previous_block)?;
            let (new_state, filled) = bucket_pickup(previous_block, name)?;
            self.set_world_block_in(dim, target, new_state).await;
            return Some(filled);
        }
        let fluid = match bucket {
            "minecraft:water_bucket" => "minecraft:water",
            "minecraft:lava_bucket" => "minecraft:lava",
            _ => return None,
        };
        let water = fluid == "minecraft:water";
        let block_state_id = if water && super::fluid_redstone::waterloggable(previous_block) {
            super::fluid_redstone::waterlogged_state(previous_block)?
        } else {
            if !crate::world::placement::can_be_replaced(previous_block, fluid, face, 0.5, false) {
                return None;
            }
            regs.block_state_id(fluid)?
        };
        let mut placed = block_state_id;
        if let Some(entity_id) = player {
            let mut event = crate::api::BlockPlaceEvent {
                entity_id,
                pos: target,
                block_state_id,
                previous_block,
                cancelled: false,
            };
            self.events.dispatch(&mut event);
            if event.cancelled {
                return None;
            }
            placed = event.block_state_id;
        }
        if !(water && placed == block_state_id && self.evaporate_water(dim, target)) {
            self.set_world_block_in(dim, target, placed).await;
        }
        Some("minecraft:bucket")
    }

    pub(super) fn evaporate_water(&self, dim: &str, pos: BlockPos) -> bool {
        if !self
            .dimensions
            .get(dim)
            .is_some_and(|d| d.dimension_type.water_evaporates)
        {
            return false;
        }
        use crate::protocol::packets::{
            ParticleRandomization, encode_level_particles_with_randomization,
        };
        let tables = GameplayTables::global();
        let origin = Vec3::new(pos.x.into(), pos.y.into(), pos.z.into());
        if let Some(id) = tables.sound_event_id("minecraft:block.fire.extinguish") {
            let pitch = 2.6 + (rand::random::<f32>() - rand::random::<f32>()) * 0.8;
            let center = Vec3::new(origin.x + 0.5, origin.y + 0.5, origin.z + 0.5);
            let body = encode_sound(id, 4, center, 0.5, pitch, self.current_tick as i64);
            self.broadcast_within_range_in_dimension(
                dim,
                center,
                -1,
                16. * 16.,
                OutboundPacket::new(ids::PLAY_CB_SOUND, body),
            );
        }
        if let Some(id) = tables.particle_type_id("minecraft:large_smoke") {
            let body = encode_level_particles_with_randomization(
                false,
                false,
                origin,
                [1.; 3],
                0.,
                8,
                id as i32,
                ParticleRandomization::Alternative,
            );
            self.broadcast_within_range_in_dimension(
                dim,
                origin,
                -1,
                32. * 32.,
                OutboundPacket::new(ids::PLAY_CB_LEVEL_PARTICLES, body),
            );
        }
        true
    }

    pub(in crate::server::level) fn replace_bucket_item(
        &mut self,
        entity_id: EntityId,
        slot_idx: usize,
        is_survival: bool,
        filled_item: &str,
    ) {
        if !is_survival {
            return;
        }
        let Some(filled_stack) = ItemStack::from_name(filled_item, 1) else {
            return;
        };
        if let Some(player) = self.entities.player_mut(entity_id) {
            let mut cur = player.inventory.get(slot_idx).clone();
            cur.split(1);
            if cur.is_empty() {
                player.inventory.set(slot_idx, filled_stack);
            } else {
                player.inventory.set(slot_idx, cur);
                let _ = player.inventory.add_item(filled_stack);
            }
        }
        self.sync_inventory(entity_id);
        self.broadcast_player_equipment(entity_id);
    }

    pub(super) fn consume_one_in_slot(
        &mut self,
        entity_id: EntityId,
        slot_idx: usize,
        is_survival: bool,
    ) {
        if !is_survival {
            return;
        }
        if let Some(player) = self.entities.player_mut(entity_id) {
            let mut cur = player.inventory.get(slot_idx).clone();
            cur.split(1);
            player.inventory.set(slot_idx, cur);
        }
        self.sync_inventory(entity_id);
        self.broadcast_player_equipment(entity_id);
    }

    fn play_block_sound(&self, dim: &str, pos: BlockPos, sound_name: &str) {
        if let Some(sound_id) = GameplayTables::global().sound_event_id(sound_name) {
            self.broadcast_chunk_in_dimension(
                dim,
                pos.chunk_pos(),
                OutboundPacket::new(
                    ids::PLAY_CB_SOUND,
                    encode_sound(
                        sound_id,
                        0,
                        Vec3::new(
                            f64::from(pos.x) + 0.5,
                            f64::from(pos.y) + 0.5,
                            f64::from(pos.z) + 0.5,
                        ),
                        1.0,
                        1.0,
                        self.current_tick as i64,
                    ),
                ),
            );
        }
    }
}

pub(super) fn set_prop(props: &mut Vec<(String, String)>, key: &str, value: String) {
    if let Some(entry) = props.iter_mut().find(|(k, _)| k == key) {
        entry.1 = value;
    } else {
        props.push((key.to_owned(), value));
    }
}
