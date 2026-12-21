#![allow(
    clippy::collapsible_if,
    clippy::too_many_arguments,
    clippy::if_same_then_else
)]
//! Context-aware block placement, bucket/door/lever interaction, and place events.

use crate::api::BlockPlaceEvent;
use crate::core::{BlockPos, Direction, GameRegistries};
use crate::entity::{EntityId, GameMode};
use crate::protocol::packets::{encode_block_changed_ack, encode_block_update, ids};

use super::super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    pub(in crate::server::level) async fn handle_place_block(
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
}
