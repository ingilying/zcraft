#![allow(
    clippy::collapsible_if,
    clippy::manual_is_multiple_of,
    clippy::too_many_arguments,
    clippy::if_same_then_else
)]
//! Block breaking/placing, scheduled fluid/redstone ticks, and block entity sync for `ServerLevel`.

use std::collections::HashMap;

use crate::api::{BlockBreakEvent, BlockPlaceEvent};
use crate::core::{BlockPos, Direction, GameRegistries, Vec3};
use crate::entity::{EntityId, GameMode};
use crate::protocol::packets::{encode_block_changed_ack, encode_block_update, ids};
use crate::world::noise::coord_hash;
use crate::world::{
    BlockEntity, BlockLightTable, Chunk, DIM_OVERWORLD, TagRegistry, TickKind, TickPriority,
    evaluate_redstone_power,
};

use super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    pub(super) async fn handle_break_block(
        &mut self,
        entity_id: EntityId,
        action: i32,
        pos: BlockPos,
        sequence: i32,
    ) {
        use crate::entity::mining::{MiningSession, calc_destroy_progress, session_progress};
        let dim = self.entity_dimension(entity_id).to_owned();
        let previous_block = self.get_world_block_in(&dim, pos).await;
        let (game_mode, on_ground, player_pos, tool, sneaking, haste, fatigue) = match self
            .entities
            .get(&entity_id)
        {
            Some(entity) => {
                let Some(player) = entity.player.as_ref() else {
                    return;
                };
                (
                    player.game_mode,
                    entity.transform.on_ground,
                    entity.transform.position,
                    player.inventory.held_item().clone(),
                    player.sneaking,
                    crate::entity::effect_amplifier(&player.effects, "minecraft:haste")
                        .unwrap_or(-1)
                        + 1,
                    crate::entity::effect_amplifier(&player.effects, "minecraft:mining_fatigue")
                        .unwrap_or(-1)
                        + 1,
                )
            }
            None => return,
        };
        let _ = sneaking;

        match action {
            crate::protocol::packets::ServerboundPlayerAction::START_DESTROY_BLOCK => {
                // START_DESTROY_BLOCK
                if previous_block == 0 {
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                }
                if game_mode != GameMode::Survival {
                    self.break_block_now(entity_id, &dim, pos, previous_block, tool.clone(), false)
                        .await;
                } else {
                    let block_name = GameRegistries::global()
                        .block_name_from_state(previous_block)
                        .unwrap_or_default();
                    let underwater = self.is_underwater(&dim, player_pos).await;
                    let has_aqua =
                        crate::entity::mining::enchantment_level(&tool, "minecraft:aqua_affinity")
                            .is_some_and(|l| l > 0);
                    let progress = calc_destroy_progress(
                        previous_block,
                        &block_name,
                        &tool,
                        on_ground,
                        underwater,
                        has_aqua,
                        haste.max(0) as u8,
                        fatigue.max(0) as u8,
                    );
                    if progress.delta_per_tick >= 1.0 {
                        self.break_block_now(
                            entity_id,
                            &dim,
                            pos,
                            previous_block,
                            tool.clone(),
                            true,
                        )
                        .await;
                    } else if progress.delta_per_tick <= 0.0 {
                        self.send_to(
                            entity_id,
                            OutboundPacket::new(
                                ids::PLAY_CB_BLOCK_UPDATE,
                                encode_block_update(pos, previous_block as i32),
                            ),
                        );
                    } else {
                        let stage = 0u8;
                        if let Some(player) = self
                            .entities
                            .get_mut(&entity_id)
                            .and_then(|e| e.player.as_mut())
                        {
                            player.mining = Some(MiningSession {
                                pos,
                                start_tick: self.current_tick,
                                delta: progress.delta_per_tick,
                                last_stage: stage,
                                block_state: previous_block,
                            });
                        }
                        self.broadcast_destruction(&dim, pos, entity_id, stage);
                    }
                }
            }
            crate::protocol::packets::ServerboundPlayerAction::CHANGE_DESTROY_DIRECTION => {
                // Keep active mining session alive while acknowledging the sequence below.
            }
            crate::protocol::packets::ServerboundPlayerAction::ABORT_DESTROY_BLOCK => {
                // ABORT_DESTROY_BLOCK
                let mut had_session = false;
                if let Some(player) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                    && player.mining.as_ref().is_some_and(|m| m.pos == pos)
                {
                    player.mining = None;
                    had_session = true;
                }
                if had_session {
                    self.broadcast_destruction(&dim, pos, entity_id, 255);
                }
            }
            crate::protocol::packets::ServerboundPlayerAction::STOP_DESTROY_BLOCK => {
                // STOP_DESTROY_BLOCK
                let session = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                    .and_then(|p| p.mining.take());
                let Some(session) = session else {
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                };
                if session.pos != pos {
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                }
                let progress = session_progress(&session, self.current_tick);
                self.broadcast_destruction(&dim, pos, entity_id, 255);
                if progress >= 0.7 {
                    self.break_block_now(entity_id, &dim, pos, previous_block, tool.clone(), true)
                        .await;
                } else {
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_UPDATE,
                            encode_block_update(pos, previous_block as i32),
                        ),
                    );
                }
            }
            _ => {}
        }

        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_CHANGED_ACK,
                encode_block_changed_ack(sequence),
            ),
        );
    }

    async fn is_underwater(&self, dim: &str, pos: Vec3) -> bool {
        let block_pos = BlockPos::new(
            pos.x.floor() as i32,
            (pos.y + 1.62).floor() as i32,
            pos.z.floor() as i32,
        );
        let state = self.get_world_block_in(dim, block_pos).await;
        GameRegistries::global()
            .block_name_from_state(state)
            .is_some_and(|name| name.contains("water"))
    }

    fn broadcast_destruction(&self, dim: &str, pos: BlockPos, breaker_id: EntityId, stage: u8) {
        self.broadcast_chunk_in_dimension(
            dim,
            pos.chunk_pos(),
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_DESTRUCTION,
                crate::protocol::packets::encode_block_destruction(breaker_id, pos, stage),
            ),
        );
    }

    pub(super) fn tick_player_mining(&mut self) {
        use crate::entity::mining::{crack_stage, session_progress};
        let mut updates = Vec::new();
        for entity in self.entities.values_mut() {
            let Some(player) = entity.player.as_mut() else {
                continue;
            };
            let Some(session) = player.mining.as_mut() else {
                continue;
            };
            let progress = session_progress(session, self.current_tick);
            let stage = crack_stage(progress);
            if stage != session.last_stage {
                session.last_stage = stage;
                updates.push((entity.dimension.clone(), session.pos, entity.id, stage));
            }
        }
        for (dim, pos, breaker, stage) in updates {
            self.broadcast_destruction(&dim, pos, breaker, stage);
        }
    }

    async fn break_block_now(
        &mut self,
        entity_id: EntityId,
        dim: &str,
        pos: BlockPos,
        previous_block: u32,
        tool: crate::entity::ItemStack,
        survival: bool,
    ) {
        let mut ev = BlockBreakEvent {
            entity_id,
            pos,
            previous_block,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);
        if ev.cancelled {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_UPDATE,
                    encode_block_update(pos, previous_block as i32),
                ),
            );
            return;
        }
        let previous_name = GameRegistries::global().block_name_from_state(previous_block);
        let removed_be = if previous_name.as_deref().is_some_and(|n| {
            n.ends_with("sign")
                || n.contains("chest")
                || n.contains("furnace")
                || n == "minecraft:smoker"
                || n == "minecraft:hopper"
        }) {
            let chunks = self.chunks_for_dimension(dim);
            if let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await {
                let chunk = handle.read().await;
                chunk.block_entity(pos).cloned()
            } else {
                None
            }
        } else {
            None
        };
        if let Some(name) = previous_name.as_deref()
            && (name.ends_with("sign")
                || name.contains("chest")
                || name.contains("furnace")
                || name == "minecraft:smoker"
                || name == "minecraft:crafting_table"
                || name == "minecraft:enchanting_table")
        {
            self.close_block_viewers(dim, pos).await;
        }
        let mut chest_partner_reset = None;
        if let Some(name) = previous_name.as_deref()
            && matches!(name, "minecraft:chest" | "minecraft:trapped_chest")
        {
            let (primary, partner) = self.resolve_chest_halves(dim, pos, name).await;
            let other = if primary == pos {
                partner
            } else {
                Some(primary)
            };
            if let Some(other_pos) = other {
                self.close_block_viewers(dim, other_pos).await;
                let other_state = self.get_world_block_in(dim, other_pos).await;
                let table = crate::core::BlockStateTable::global();
                let facing = table
                    .properties(other_state)
                    .into_iter()
                    .find(|(k, _)| k == "facing")
                    .map(|(_, v)| v)
                    .unwrap_or_else(|| "north".to_owned());
                if let Some(single_state) = table.state_id(
                    name,
                    &[
                        ("type".to_owned(), "single".to_owned()),
                        ("facing".to_owned(), facing),
                    ],
                ) {
                    chest_partner_reset = Some((other_pos, single_state));
                }
            }
        }
        let mut companion_break = None;
        if let Some(name) = previous_name.as_deref() {
            if name.ends_with("_door") {
                let state = self.get_world_block_in(dim, pos).await;
                let props = crate::core::BlockStateTable::global().properties(state);
                let half = props
                    .iter()
                    .find(|(k, _)| k == "half")
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("lower");
                companion_break = Some(if half == "lower" {
                    pos.offset(0, 1, 0)
                } else {
                    pos.offset(0, -1, 0)
                });
            } else if name.ends_with("_bed") {
                let state = self.get_world_block_in(dim, pos).await;
                let props = crate::core::BlockStateTable::global().properties(state);
                let part = props
                    .iter()
                    .find(|(k, _)| k == "part")
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("foot");
                let facing = props
                    .iter()
                    .find(|(k, _)| k == "facing")
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("north");
                let (dx, dz) = match facing {
                    "north" => (0, -1),
                    "south" => (0, 1),
                    "west" => (-1, 0),
                    _ => (1, 0),
                };
                let (dx, dz) = if part == "foot" { (dx, dz) } else { (-dx, -dz) };
                companion_break = Some(pos.offset(dx, 0, dz));
            }
        }
        self.set_world_block_in(dim, pos, 0).await;
        if let Some((other_pos, single_state)) = chest_partner_reset {
            self.set_world_block_in(dim, other_pos, single_state).await;
        }
        if let Some(cpos) = companion_break
            && let Some(cname) = GameRegistries::global()
                .block_name_from_state(self.get_world_block_in(dim, cpos).await)
            && (cname.ends_with("_door") || cname.ends_with("_bed"))
        {
            self.set_world_block_in(dim, cpos, 0).await;
        }
        let drop_pos = Vec3::new(
            f64::from(pos.x) + 0.5,
            f64::from(pos.y) + 0.5,
            f64::from(pos.z) + 0.5,
        );
        if let Some(be) = removed_be {
            let stacks: Vec<crate::entity::ItemStack> = match be {
                BlockEntity::Chest { items } => items.into_values().collect(),
                BlockEntity::Furnace { items, .. } => items.to_vec(),
                BlockEntity::Sign { .. } => Vec::new(),
                BlockEntity::Hopper { items } => items.to_vec(),
            };
            for stack in stacks {
                if !stack.is_empty() {
                    self.spawn_item_entity_in(dim, stack, drop_pos, 10);
                }
            }
        }
        if previous_name
            .as_deref()
            .is_some_and(|n| n.contains("furnace") || n == "minecraft:smoker")
        {
            self.active_furnaces.remove(&(dim.to_owned(), pos));
        }
        self.broadcast_chunk_in_dimension(
            dim,
            pos.chunk_pos(),
            OutboundPacket::new(
                ids::PLAY_CB_LEVEL_EVENT,
                crate::protocol::packets::encode_level_event(
                    2001,
                    pos,
                    previous_block as i32,
                    false,
                ),
            ),
        );

        if survival && previous_block != 0 {
            if let Some(block_name) = GameRegistries::global().block_name_from_state(previous_block)
            {
                let seed = coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z);
                let can_harvest =
                    crate::entity::mining::can_harvest_block(previous_block, &block_name, &tool);
                if can_harvest {
                    let drops = self.gameplay_data.loot_tables.roll_block_drop_with_tool(
                        &block_name,
                        &tool,
                        seed,
                    );
                    for stack in drops {
                        self.spawn_item_entity_in(dim, stack, drop_pos, 10);
                    }
                    if block_name.contains("_ore") || block_name.contains("ancient_debris") {
                        self.add_xp(entity_id, 1);
                    }
                }
            }
            self.damage_held_tool(entity_id, &tool, pos, previous_block);
        }
    }

    fn damage_held_tool(
        &mut self,
        entity_id: EntityId,
        tool: &crate::entity::ItemStack,
        pos: BlockPos,
        broken_block_state: u32,
    ) {
        if tool.is_empty() {
            return;
        }
        let tables = crate::core::GameplayTables::global();
        // Zero-hardness blocks (grass, torches, flowers, redstone) never consume tool durability,
        // and non-tool items (bows, shields, armor) have `item_damage_per_block == 0`.
        if tables.block_destroy_speed(broken_block_state) <= 0.0 {
            return;
        }
        let max_damage = tool
            .components
            .max_damage
            .map(|d| d.max(0) as u32)
            .unwrap_or_else(|| u32::from(tables.item_max_damage(tool.item_id)));
        if max_damage == 0 || tool.components.unbreakable {
            return;
        }
        let amount = u32::from(tables.item_damage_per_block(tool.item_id));
        if amount == 0 {
            return;
        }
        if let Some(unbreaking) =
            crate::entity::mining::enchantment_level(tool, "minecraft:unbreaking")
            && unbreaking > 0
        {
            let roll = coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z);
            if roll % (u64::from(unbreaking) + 1) != 0 {
                return;
            }
        }
        let old_damage = tool.components.damage.unwrap_or(0).max(0) as u32;
        let new_damage = old_damage.saturating_add(amount);
        let (slot_idx, broken, mut updated) = {
            let Some(entity) = self.entities.get_mut(&entity_id) else {
                return;
            };
            let Some(player) = entity.player.as_mut() else {
                return;
            };
            let idx = player.inventory.selected_slot_index();
            let mut stack = player.inventory.get(idx).clone();
            if stack.is_empty() {
                return;
            }
            let broken = new_damage >= max_damage;
            if broken {
                stack = crate::entity::ItemStack::empty();
            } else {
                stack.components.damage = Some(new_damage as i32);
            }
            player.inventory.set(idx, stack.clone());
            (idx, broken, stack)
        };
        let state_id = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .map(|p| p.inventory.next_state_id())
            .unwrap_or(1);
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_CONTAINER_SET_SLOT,
                crate::protocol::packets::encode_container_set_slot(
                    0,
                    state_id,
                    slot_idx as i16,
                    &updated,
                ),
            ),
        );
        let _ = &mut updated;
        if broken {
            if let Some(sound_id) = tables.sound_event_id("minecraft:entity.item.break") {
                self.send_to(
                    entity_id,
                    OutboundPacket::new(
                        ids::PLAY_CB_SOUND,
                        crate::protocol::packets::encode_sound(
                            sound_id,
                            0,
                            Vec3::new(
                                f64::from(pos.x) + 0.5,
                                f64::from(pos.y) + 0.5,
                                f64::from(pos.z) + 0.5,
                            ),
                            1.0,
                            1.0,
                            0,
                        ),
                    ),
                );
            }
        }
        self.broadcast_player_equipment(entity_id);
    }

    pub(super) async fn handle_place_block(
        &mut self,
        entity_id: EntityId,
        hand: i32,
        pos: BlockPos,
        direction: Direction,
        click_x: f32,
        click_y: f32,
        click_z: f32,
        inside: bool,
        sequence: i32,
    ) {
        let _ = (hand, click_x, click_y, click_z, inside);
        let dim = self.entity_dimension(entity_id).to_owned();
        let sneaking = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .is_some_and(|p| p.sneaking);
        if !sneaking {
            let clicked = self.get_world_block_in(&dim, pos).await;
            if let Some(name) = GameRegistries::global().block_name_from_state(clicked) {
                if name == "minecraft:repeater" {
                    let table = crate::core::BlockStateTable::global();
                    let props = table.properties(clicked);
                    let delay = props
                        .iter()
                        .find(|(k, _)| k == "delay")
                        .and_then(|(_, v)| v.parse::<u32>().ok())
                        .unwrap_or(1);
                    let next_delay = if delay >= 4 { 1 } else { delay + 1 };
                    if let Some(new_state) =
                        table.state_id(&name, &[("delay".to_owned(), next_delay.to_string())])
                    {
                        self.set_world_block_in(&dim, pos, new_state).await;
                    }
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                }
                if name == "minecraft:lever" {
                    let table = crate::core::BlockStateTable::global();
                    let props = table.properties(clicked);
                    let powered = props.iter().any(|(k, v)| k == "powered" && v == "true");
                    if let Some(new_state) =
                        table.state_id(&name, &[("powered".to_owned(), (!powered).to_string())])
                    {
                        self.set_world_block_in(&dim, pos, new_state).await;
                    }
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                }
                if name.ends_with("sign") {
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_OPEN_SIGN_EDITOR,
                            crate::protocol::packets::encode_open_sign_editor(pos, true),
                        ),
                    );
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                }
                if matches!(
                    name.as_str(),
                    "minecraft:crafting_table"
                        | "minecraft:chest"
                        | "minecraft:trapped_chest"
                        | "minecraft:furnace"
                        | "minecraft:blast_furnace"
                        | "minecraft:smoker"
                        | "minecraft:enchanting_table"
                ) {
                    self.open_block_menu(entity_id, pos, &name).await;
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                }
            }
        }
        let held_stack = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .map(|p| {
                if hand == 1 {
                    p.inventory.get(crate::entity::OFFHAND_SLOT).clone()
                } else {
                    p.inventory.held_item().clone()
                }
            })
            .unwrap_or_default();
        let held_name = if held_stack.is_empty() {
            String::new()
        } else {
            GameRegistries::global()
                .items
                .get_key_by_id(held_stack.item_id)
                .map(ToString::to_string)
                .unwrap_or_default()
        };
        let bucket_fluid = match held_name.as_str() {
            "minecraft:water_bucket" => Some("minecraft:water"),
            "minecraft:lava_bucket" => Some("minecraft:lava"),
            _ => None,
        };
        let Some(default_state) = bucket_fluid
            .and_then(|name| GameRegistries::global().block_state_id(name))
            .or_else(|| held_stack.as_block_state_id())
        else {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    encode_block_changed_ack(sequence),
                ),
            );
            return;
        };
        let block_name = GameRegistries::global()
            .block_name_from_state(default_state)
            .unwrap_or_else(|| "minecraft:air".to_owned());
        let clicked_state = self.get_world_block_in(&dim, pos).await;
        let clicked_name = GameRegistries::global().block_name_from_state(clicked_state);
        let clicked_replaceable = matches!(
            clicked_name.as_deref(),
            Some(
                "minecraft:air"
                    | "minecraft:water"
                    | "minecraft:lava"
                    | "minecraft:short_grass"
                    | "minecraft:tall_grass"
            )
        );
        let mut merge_double = false;
        let target = if clicked_replaceable {
            pos
        } else if clicked_name.as_deref() == Some(block_name.as_str())
            && block_name.ends_with("_slab")
        {
            let props = crate::core::BlockStateTable::global().properties(clicked_state);
            let is_double = props.iter().any(|(k, v)| k == "type" && v == "double");
            if !is_double {
                merge_double = true;
                pos
            } else {
                pos.relative(direction)
            }
        } else {
            pos.relative(direction)
        };
        let target_existing = self.get_world_block_in(&dim, target).await;
        let in_water = GameRegistries::global()
            .block_name_from_state(target_existing)
            .is_some_and(|n| n == "minecraft:water");
        let player_yaw = self
            .entities
            .get(&entity_id)
            .map(|e| e.transform.yaw)
            .unwrap_or(0.0);
        let mut neighbors = Vec::new();
        if block_name.contains("stairs") {
            for dir in [
                Direction::North,
                Direction::South,
                Direction::East,
                Direction::West,
            ] {
                neighbors.push((
                    dir,
                    self.get_world_block_in(&dim, target.relative(dir)).await,
                ));
            }
        }
        let ctx = crate::world::placement::BlockPlacementContext {
            block_name: &block_name,
            default_state,
            clicked_face: direction,
            click_y,
            player_yaw,
            in_water,
            merge_double,
            replace_clicked: clicked_replaceable,
            target_state: 0,
            neighbor_states: &neighbors,
        };
        let mut resolved = crate::world::placement::resolve_placement_state(&ctx);
        let mut chest_partner_update: Option<(BlockPos, u32)> = None;
        if matches!(
            block_name.as_str(),
            "minecraft:chest" | "minecraft:trapped_chest"
        ) {
            let table = crate::core::BlockStateTable::global();
            let our_props = table.properties(resolved);
            let facing = our_props
                .iter()
                .find(|(k, _)| k == "facing")
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| "north".to_owned());
            let our_type = our_props
                .iter()
                .find(|(k, _)| k == "type")
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| "single".to_owned());
            if our_type == "single" {
                for dir in [
                    Direction::North,
                    Direction::South,
                    Direction::East,
                    Direction::West,
                ] {
                    let nb_pos = target.relative(dir);
                    let nb_state = self.get_world_block_in(&dim, nb_pos).await;
                    let Some(nb_name) = GameRegistries::global().block_name_from_state(nb_state)
                    else {
                        continue;
                    };
                    if nb_name != block_name {
                        continue;
                    }
                    let nb_props = table.properties(nb_state);
                    let nb_facing = nb_props
                        .iter()
                        .find(|(k, _)| k == "facing")
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default();
                    let nb_type = nb_props
                        .iter()
                        .find(|(k, _)| k == "type")
                        .map(|(_, v)| v.clone())
                        .unwrap_or_else(|| "single".to_owned());
                    if nb_facing != facing || nb_type != "single" {
                        continue;
                    }
                    let left_dir = match facing.as_str() {
                        "north" => Direction::West,
                        "south" => Direction::East,
                        "west" => Direction::South,
                        _ => Direction::North,
                    };
                    let (new_type, nb_type_new) = if dir == left_dir {
                        ("right", "left")
                    } else {
                        ("left", "right")
                    };
                    if let Some(state) = table.state_id(
                        &block_name,
                        &[
                            ("type".to_owned(), new_type.to_owned()),
                            ("facing".to_owned(), facing.clone()),
                        ],
                    ) {
                        resolved = state;
                    }
                    if let Some(nb_new) = table.state_id(
                        &nb_name,
                        &[
                            ("type".to_owned(), nb_type_new.to_owned()),
                            ("facing".to_owned(), facing.clone()),
                        ],
                    ) {
                        chest_partner_update = Some((nb_pos, nb_new));
                    }
                    break;
                }
            }
        }
        let previous_block = self.get_world_block_in(&dim, target).await;

        // Door / bed two-block placement validation.
        let companion_pos =
            crate::world::placement::companion_offset(&block_name, player_yaw, direction)
                .map(|(dx, dy, dz)| target.offset(dx, dy, dz));
        let companion_state = if let Some(cpos) = companion_pos {
            let existing = self.get_world_block_in(&dim, cpos).await;
            let existing_name = GameRegistries::global().block_name_from_state(existing);
            if !matches!(
                existing_name.as_deref(),
                Some("minecraft:air" | "minecraft:water")
            ) {
                None
            } else {
                let table = crate::core::BlockStateTable::global();
                let mut props = table.properties(resolved);
                if block_name.ends_with("_door") {
                    if let Some(slot) = props.iter_mut().find(|(k, _)| k == "half") {
                        slot.1 = "lower".to_owned();
                    } else {
                        props.push(("half".to_owned(), "lower".to_owned()));
                    }
                } else if block_name.ends_with("_bed") {
                    if let Some(slot) = props.iter_mut().find(|(k, _)| k == "part") {
                        slot.1 = "foot".to_owned();
                    } else {
                        props.push(("part".to_owned(), "foot".to_owned()));
                    }
                }
                let primary = table.state_id(&block_name, &props).unwrap_or(resolved);
                let mut cprops = props.clone();
                if block_name.ends_with("_door") {
                    if let Some(slot) = cprops.iter_mut().find(|(k, _)| k == "half") {
                        slot.1 = "upper".to_owned();
                    }
                } else if block_name.ends_with("_bed") {
                    if let Some(slot) = cprops.iter_mut().find(|(k, _)| k == "part") {
                        slot.1 = "head".to_owned();
                    }
                }
                let comp = table.state_id(&block_name, &cprops).unwrap_or(primary);
                Some((primary, comp))
            }
        } else {
            None
        };
        let block_state_id = companion_state
            .map(|(primary, _)| primary)
            .unwrap_or(resolved);

        let mut ev = BlockPlaceEvent {
            entity_id,
            pos: target,
            block_state_id,
            previous_block,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        if ev.cancelled || companion_pos.is_some() && companion_state.is_none() {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_UPDATE,
                    encode_block_update(target, previous_block as i32),
                ),
            );
        } else {
            self.set_world_block_in(&dim, target, ev.block_state_id)
                .await;
            if let Some((nb_pos, nb_state)) = chest_partner_update {
                self.set_world_block_in(&dim, nb_pos, nb_state).await;
            }
            if let (Some(cpos), Some((_, comp))) = (companion_pos, companion_state) {
                self.set_world_block_in(&dim, cpos, comp).await;
            }
            if block_name.ends_with("sign") {
                self.send_to(
                    entity_id,
                    OutboundPacket::new(
                        ids::PLAY_CB_OPEN_SIGN_EDITOR,
                        crate::protocol::packets::encode_open_sign_editor(target, true),
                    ),
                );
            }
            // Consume one item in survival (returning an empty bucket when pouring fluids).
            let survival = self
                .entities
                .get(&entity_id)
                .and_then(|e| e.player.as_ref())
                .is_some_and(|p| p.game_mode == GameMode::Survival);
            if survival
                && let Some(player) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
            {
                let idx = if hand == 1 {
                    crate::entity::OFFHAND_SLOT
                } else {
                    player.inventory.selected_slot_index()
                };
                let mut stack = player.inventory.get(idx).clone();
                stack.split(1);
                if bucket_fluid.is_some()
                    && let Some(empty_bucket) =
                        crate::entity::ItemStack::from_name("minecraft:bucket", 1)
                {
                    if stack.is_empty() {
                        stack = empty_bucket;
                    } else {
                        let _ = player.inventory.add_item(empty_bucket);
                    }
                }
                player.inventory.set(idx, stack.clone());
                let state_id = player.inventory.next_state_id();
                self.send_to(
                    entity_id,
                    OutboundPacket::new(
                        ids::PLAY_CB_CONTAINER_SET_SLOT,
                        crate::protocol::packets::encode_container_set_slot(
                            0, state_id, idx as i16, &stack,
                        ),
                    ),
                );
                self.broadcast_player_equipment(entity_id);
            }
        }

        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_CHANGED_ACK,
                encode_block_changed_ack(sequence),
            ),
        );
    }

    pub async fn get_world_block(&self, pos: BlockPos) -> u32 {
        self.get_world_block_in(DIM_OVERWORLD, pos).await
    }

    pub async fn get_world_block_in(&self, dim_id: &str, pos: BlockPos) -> u32 {
        let chunks = self.chunks_for_dimension(dim_id);
        let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return 0;
        };
        let (lx, _, lz) = pos.section_local();
        handle
            .read()
            .await
            .get_block(usize::from(lx), pos.y, usize::from(lz))
    }

    pub async fn set_world_block(&mut self, pos: BlockPos, block_state_id: u32) {
        self.set_world_block_in(DIM_OVERWORLD, pos, block_state_id)
            .await;
    }

    pub async fn set_world_block_in(&mut self, dim_id: &str, pos: BlockPos, block_state_id: u32) {
        if dim_id == "minecraft:the_nether"
            && GameRegistries::global()
                .block_name_from_state(block_state_id)
                .as_deref()
                == Some("minecraft:water")
        {
            self.broadcast_chunk_in_dimension(
                dim_id,
                pos.chunk_pos(),
                OutboundPacket::new(
                    ids::PLAY_CB_LEVEL_EVENT,
                    crate::protocol::packets::encode_level_event(
                        2001,
                        pos,
                        block_state_id as i32,
                        false,
                    ),
                ),
            );
            return;
        }
        let chunks = self.chunks_for_dimension(dim_id);
        let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return;
        };
        let (lx, _, lz) = pos.section_local();
        let previous = {
            let mut chunk = handle.write().await;
            let res = chunk.set_block(usize::from(lx), pos.y, usize::from(lz), block_state_id);
            if res.is_some() {
                sync_block_entity_for_block(
                    &mut chunk,
                    pos,
                    block_state_id,
                    &self.gameplay_data.tags,
                );
            }
            res
        };

        let Some(previous_block) = previous else {
            return;
        };
        if let Some(name) = GameRegistries::global().block_name_from_state(block_state_id)
            && matches!(
                name.as_str(),
                "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker"
            )
        {
            self.active_furnaces.insert((dim_id.to_owned(), pos));
        }

        // Only players that have the chunk loaded need the update; this also keeps hidden
        // Anti-Xray blocks from leaking to clients that never received the chunk.
        self.broadcast_chunk_in_dimension(
            dim_id,
            pos.chunk_pos(),
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_UPDATE,
                encode_block_update(pos, block_state_id as i32),
            ),
        );

        // Block light: re-propagate around the change and push updated sections.
        if BlockLightTable::global().has_different_light_properties(previous_block, block_state_id)
        {
            for (chunk_pos, body) in chunks.relight_around(pos.chunk_pos()).await {
                self.broadcast_chunk_in_dimension(
                    dim_id,
                    chunk_pos,
                    OutboundPacket::new(ids::PLAY_CB_LIGHT_UPDATE, body),
                );
            }
        }

        // Anti-Xray: reveal hidden blocks next to a newly opened position.
        if let Some(engine) = chunks.anti_xray().cloned()
            && engine.should_reveal(previous_block, block_state_id, pos)
        {
            for reveal in engine.reveal_positions(pos) {
                let state = self.get_world_block_in(dim_id, reveal).await;
                if engine.is_obfuscated(state) {
                    self.broadcast_chunk_in_dimension(
                        dim_id,
                        reveal.chunk_pos(),
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_UPDATE,
                            encode_block_update(reveal, state as i32),
                        ),
                    );
                }
            }
        }

        self.schedule_neighbor_updates(dim_id, pos, block_state_id)
            .await;
    }

    async fn schedule_neighbor_updates(&mut self, dim: &str, pos: BlockPos, block_state_id: u32) {
        let delay = self.fluid_delay_in(dim, block_state_id);
        if let Some(delay) = delay {
            self.ticks.entry(dim.to_owned()).or_default().schedule(
                pos,
                TickKind::Fluid,
                self.current_tick,
                delay,
                TickPriority::Normal,
            );
        } else if block_state_id == 0 {
            for dir in Direction::ALL {
                let nb = pos.relative(dir);
                let nb_id = self.get_world_block_in(dim, nb).await;
                if let Some(delay) = self.fluid_delay_in(dim, nb_id) {
                    self.ticks.entry(dim.to_owned()).or_default().schedule(
                        nb,
                        TickKind::Fluid,
                        self.current_tick,
                        delay,
                        TickPriority::Normal,
                    );
                }
            }
        }

        if self.sim_blocks.is_redstone_component(block_state_id) || block_state_id == 0 {
            self.ticks.entry(dim.to_owned()).or_default().schedule(
                pos,
                TickKind::Redstone,
                self.current_tick,
                1,
                TickPriority::High,
            );
            for dir in Direction::ALL {
                let nb = pos.relative(dir);
                let nb_id = self.get_world_block_in(dim, nb).await;
                if self.sim_blocks.is_redstone_component(nb_id) {
                    self.ticks.entry(dim.to_owned()).or_default().schedule(
                        nb,
                        TickKind::Redstone,
                        self.current_tick,
                        1,
                        TickPriority::High,
                    );
                }
            }
        }
    }

    fn fluid_delay_in(&self, dim: &str, state_id: u32) -> Option<u64> {
        let name = GameRegistries::global().block_name_from_state(state_id)?;
        match name.as_str() {
            "minecraft:water" => Some(crate::world::WATER_TICK_DELAY),
            "minecraft:lava" => Some(if dim == "minecraft:the_nether" {
                10
            } else {
                crate::world::LAVA_TICK_DELAY
            }),
            _ => None,
        }
    }

    pub(super) async fn process_scheduled_ticks(&mut self) {
        let dims: Vec<String> = self.ticks.keys().cloned().collect();
        for dim in dims {
            let due = self
                .ticks
                .get_mut(&dim)
                .map(|t| t.drain_due(self.current_tick, 256))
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
                    self.ticks.entry(dim.to_owned()).or_default().schedule(
                        pos,
                        TickKind::Block,
                        self.current_tick,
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

fn sync_block_entity_for_block(
    chunk: &mut Chunk,
    pos: BlockPos,
    block_state_id: u32,
    tags: &TagRegistry,
) {
    let regs = GameRegistries::global();
    let Some(name) = regs.block_name_from_state(block_state_id) else {
        chunk.remove_block_entity(pos);
        return;
    };
    let is_sign = if tags.block_tag_count() > 0 {
        tags.has_block_tag("minecraft:all_signs", &name)
    } else {
        name.ends_with("_sign")
    };
    match name.as_str() {
        "minecraft:chest" | "minecraft:trapped_chest" => {
            if !matches!(chunk.block_entity(pos), Some(BlockEntity::Chest { .. })) {
                chunk.set_block_entity(pos, BlockEntity::new_chest());
            }
        }
        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => {
            if !matches!(chunk.block_entity(pos), Some(BlockEntity::Furnace { .. })) {
                chunk.set_block_entity(pos, BlockEntity::new_furnace());
            }
        }
        "minecraft:hopper" => {
            if !matches!(chunk.block_entity(pos), Some(BlockEntity::Hopper { .. })) {
                chunk.set_block_entity(pos, BlockEntity::new_hopper());
            }
        }
        _ if is_sign => {
            if !matches!(chunk.block_entity(pos), Some(BlockEntity::Sign { .. })) {
                chunk.set_block_entity(pos, BlockEntity::new_sign());
            }
        }
        _ => {
            chunk.remove_block_entity(pos);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicI32;

    use tokio::sync::{mpsc, watch};
    use uuid::Uuid;

    use super::*;
    use crate::core::ChunkPos;
    use crate::protocol::PacketReader;
    use crate::server::tick::TickMetrics;
    use crate::world::{AntiXrayConfig, AntiXrayEngine, ChunkManager, SuperflatGenerator};

    #[tokio::test]
    async fn block_change_pushes_light_update_and_reveals_hidden_ore() {
        let regs = GameRegistries::global();
        let stone = regs.block_state_id("minecraft:stone").unwrap();
        let ore = regs.block_state_id("minecraft:diamond_ore").unwrap();
        let torch = regs.block_state_id("minecraft:torch").unwrap();

        let engine = AntiXrayEngine::new(
            &AntiXrayConfig {
                enabled: true,
                ..Default::default()
            },
            DIM_OVERWORLD,
        );
        let chunks = Arc::new(
            ChunkManager::in_memory(Arc::new(SuperflatGenerator::default())).with_anti_xray(engine),
        );
        let (shutdown_tx, _) = watch::channel(false);
        let (mut level, _handle) = ServerLevel::new(
            Arc::clone(&chunks),
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(1)),
            shutdown_tx,
        );

        let (tx, mut rx) = mpsc::unbounded_channel();
        level.handle_player_join(1, Uuid::new_v4(), "tester".to_owned(), Vec::new(), 4, tx);
        while rx.try_recv().is_ok() {}

        // Torch above the floor and an ore buried inside the stone floor at (5, -50, 5)
        let torch_pos = BlockPos::new(0, -48, 0);
        let ore_pos = BlockPos::new(5, -50, 5);
        let cover_pos = BlockPos::new(5, -49, 5);
        level
            .set_world_block_in(DIM_OVERWORLD, torch_pos, torch)
            .await;
        level.set_world_block_in(DIM_OVERWORLD, ore_pos, ore).await;
        assert_eq!(
            level.get_world_block_in(DIM_OVERWORLD, cover_pos).await,
            stone
        );

        // Establish the client light baseline, then drop stale packets
        chunks.encode_chunk_cached(ChunkPos::ZERO).await.unwrap();
        while rx.try_recv().is_ok() {}

        // Removing the stone cover opens the buried ore and changes block light
        level.set_world_block_in(DIM_OVERWORLD, cover_pos, 0).await;

        let mut packets = Vec::new();
        while let Ok(pkt) = rx.try_recv() {
            packets.push(pkt);
        }

        let block_updates: Vec<(BlockPos, i32)> = packets
            .iter()
            .filter(|p| p.id == ids::PLAY_CB_BLOCK_UPDATE)
            .map(|p| {
                let mut r = PacketReader::new(&p.body);
                (r.read_block_pos().unwrap(), r.read_varint().unwrap())
            })
            .collect();
        assert!(block_updates.contains(&(cover_pos, 0)));
        assert!(
            block_updates.contains(&(ore_pos, ore as i32)),
            "buried ore must be revealed: {block_updates:?}"
        );
        assert!(
            packets.iter().any(|p| p.id == ids::PLAY_CB_LIGHT_UPDATE),
            "block light changed, a light update must be sent"
        );
    }
}
