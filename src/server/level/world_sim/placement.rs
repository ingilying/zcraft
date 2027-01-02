#![allow(
    clippy::collapsible_if,
    clippy::too_many_arguments,
    clippy::if_same_then_else
)]
//! Context-aware block placement, bucket/door/lever interaction, and place events.

use crate::api::BlockPlaceEvent;
use crate::core::{BlockPos, Direction, GameRegistries};
use crate::entity::{
    Collider, EntityId, EntityIdentity, GameMode, LivingStats, PlayerState, Transform,
    entity_blocks_building,
};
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
        defer_bucket: bool,
        sequence: i32,
    ) {
        if !matches!(hand, 0 | 1)
            || !click_x.is_finite()
            || !click_y.is_finite()
            || !click_z.is_finite()
        {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    encode_block_changed_ack(sequence),
                ),
            );
            return;
        }
        let dim = self.entity_dimension(entity_id).to_owned();
        let (min_y, max_y) = self
            .dimensions
            .get(&dim)
            .map(|d| {
                (
                    d.dimension_type.min_y,
                    d.dimension_type.min_y + d.dimension_type.height,
                )
            })
            .unwrap_or((-64, 320));
        let (sneaking, game_mode, is_dead) = {
            let mut q = self
                .entities
                .query_one::<(Option<&LivingStats>, Option<&PlayerState>)>(entity_id);
            q.get()
                .ok()
                .map(|(living, player)| {
                    let dead = living.is_some_and(|l| l.dead);
                    let (sneak, gm) = player
                        .map(|p| (p.sneaking, p.game_mode))
                        .unwrap_or((false, GameMode::Survival));
                    (sneak, gm, dead)
                })
                .unwrap_or((false, GameMode::Survival, false))
        };
        if is_dead || !is_in_world_bounds(pos, min_y, max_y) {
            self.reject_block_placement(
                entity_id, hand, &dim, pos, None, None, min_y, max_y, sequence,
            )
            .await;
            return;
        }
        if self.with_player(entity_id, |p| {
            let slot = if hand == 1 {
                crate::entity::OFFHAND_SLOT
            } else {
                p.inventory.selected_slot_index()
            };
            super::super::systems::cooldown::is_item_on_cooldown(p, p.inventory.get(slot))
        }) == Some(true)
        {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    encode_block_changed_ack(sequence),
                ),
            );
            return;
        }
        if !sneaking {
            let clicked = self.get_world_block_in(&dim, pos).await;
            if let Some(name) = GameRegistries::global().block_name_from_state(clicked) {
                if name == "minecraft:jukebox"
                    && game_mode != GameMode::Spectator
                    && self.use_jukebox(entity_id, hand, &dim, pos, clicked).await
                {
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                }
                if name == "minecraft:dragon_egg" {
                    self.teleport_dragon_egg(&dim, pos, clicked).await;
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                }
                let is_container_menu = matches!(
                    name.as_str(),
                    "minecraft:crafting_table"
                        | "minecraft:chest"
                        | "minecraft:trapped_chest"
                        | "minecraft:barrel"
                        | "minecraft:dispenser"
                        | "minecraft:dropper"
                        | "minecraft:furnace"
                        | "minecraft:blast_furnace"
                        | "minecraft:smoker"
                        | "minecraft:enchanting_table"
                        | "minecraft:anvil"
                        | "minecraft:chipped_anvil"
                        | "minecraft:damaged_anvil"
                        | "minecraft:brewing_stand"
                        | "minecraft:stonecutter"
                        | "minecraft:smithing_table"
                        | "minecraft:grindstone"
                        | "minecraft:ender_chest"
                        | "minecraft:beacon"
                ) || name.ends_with("shulker_box")
                    || crate::core::TagRegistry::global()
                        .has_block_tag("minecraft:copper_chests", &name);
                if game_mode == GameMode::Spectator {
                    if is_container_menu {
                        self.open_block_menu(entity_id, pos, &name).await;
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
                    self.try_interact_block(&dim, pos, clicked, &name).await;
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                }
                if name.ends_with("_bed") {
                    if dim != crate::world::DIM_OVERWORLD {
                        self.set_world_block_in(&dim, pos, 0).await;
                        let center = crate::core::Vec3::new(
                            f64::from(pos.x) + 0.5,
                            f64::from(pos.y) + 0.5,
                            f64::from(pos.z) + 0.5,
                        );
                        self.trigger_explosion(&dim, Some(entity_id), center, 5.0, true)
                            .await;
                    } else {
                        let yaw = self
                            .entities
                            .transform(entity_id)
                            .map(|tf| tf.yaw)
                            .unwrap_or(0.0);
                        if let Some(p) = self.entities.player_mut(entity_id) {
                            p.respawn_point = Some((dim.clone(), pos, yaw));
                        }
                        if let Ok(body) =
                            crate::protocol::packets::encode_system_chat("Respawn point set", false)
                        {
                            self.send_to(
                                entity_id,
                                OutboundPacket::new(ids::PLAY_CB_SYSTEM_CHAT, body),
                            );
                        }
                        let tod = self.day_time.rem_euclid(24000);
                        let can_sleep =
                            (12541..=23458).contains(&tod) || self.level_data.thundering;
                        if can_sleep {
                            if let Some(p) = self.entities.player_mut(entity_id) {
                                p.sleeping_pos = Some(pos);
                                p.sleep_ticks = 0;
                                p.time_since_rest = 0;
                            }
                            if let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
                                entity_id,
                                &[
                                    (
                                        crate::protocol::entity_data::DATA_SLEEPING_POS,
                                        crate::protocol::entity_data::EntityDataValue::OptionalBlockPos(
                                            Some(pos),
                                        ),
                                    ),
                                    (
                                        crate::protocol::entity_data::DATA_POSE,
                                        crate::protocol::entity_data::EntityDataValue::Pose(
                                            crate::protocol::entity_data::POSE_SLEEPING,
                                        ),
                                    ),
                                ],
                            ) {
                                self.broadcast_to_observers(
                                    &dim,
                                    entity_id,
                                    true,
                                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                                );
                            }
                        }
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
                if name == "minecraft:respawn_anchor" {
                    let table = crate::core::BlockStateTable::global();
                    let props = table.properties(clicked);
                    let charges = props
                        .iter()
                        .find(|(k, _)| k == "charges")
                        .and_then(|(_, v)| v.parse::<u32>().ok())
                        .unwrap_or(0);
                    let held_slot = self.with_player(entity_id, |p| {
                        if hand == 1 {
                            crate::entity::OFFHAND_SLOT
                        } else {
                            p.inventory.selected_slot_index()
                        }
                    });
                    let holding_glowstone = held_slot
                        .and_then(|slot| {
                            self.with_player(entity_id, |p| p.inventory.get(slot).item_id)
                        })
                        .and_then(|id| GameRegistries::global().items.get_key_by_id(id))
                        .is_some_and(|k| k.to_string() == "minecraft:glowstone");

                    if holding_glowstone && charges < 4 {
                        let next = charges + 1;
                        if let Some(new_state) =
                            table.state_id(&name, &[("charges".to_owned(), next.to_string())])
                        {
                            self.set_world_block_in(&dim, pos, new_state).await;
                        }
                        if let Some(slot) = held_slot
                            && let Some(p) = self.entities.player_mut(entity_id)
                            && p.game_mode == GameMode::Survival
                        {
                            let mut s = p.inventory.get(slot).clone();
                            s.split(1);
                            p.inventory.set(slot, s);
                        }
                        self.sync_inventory(entity_id);
                    } else if charges > 0 {
                        if dim != crate::world::DIM_THE_NETHER {
                            self.set_world_block_in(&dim, pos, 0).await;
                            let center = crate::core::Vec3::new(
                                f64::from(pos.x) + 0.5,
                                f64::from(pos.y) + 0.5,
                                f64::from(pos.z) + 0.5,
                            );
                            self.trigger_explosion(&dim, Some(entity_id), center, 5.0, true)
                                .await;
                        } else {
                            let yaw = self
                                .entities
                                .transform(entity_id)
                                .map(|tf| tf.yaw)
                                .unwrap_or(0.0);
                            if let Some(p) = self.entities.player_mut(entity_id) {
                                p.respawn_point = Some((dim.clone(), pos, yaw));
                            }
                            if let Ok(body) = crate::protocol::packets::encode_system_chat(
                                "Respawn point set",
                                false,
                            ) {
                                self.send_to(
                                    entity_id,
                                    OutboundPacket::new(ids::PLAY_CB_SYSTEM_CHAT, body),
                                );
                            }
                        }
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
                if name == "minecraft:composter"
                    && self
                        .handle_composter_interact(entity_id, hand, &dim, pos, clicked)
                        .await
                {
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
                        | "minecraft:barrel"
                        | "minecraft:dispenser"
                        | "minecraft:dropper"
                        | "minecraft:furnace"
                        | "minecraft:blast_furnace"
                        | "minecraft:smoker"
                        | "minecraft:enchanting_table"
                        | "minecraft:anvil"
                        | "minecraft:chipped_anvil"
                        | "minecraft:damaged_anvil"
                        | "minecraft:brewing_stand"
                        | "minecraft:stonecutter"
                        | "minecraft:smithing_table"
                        | "minecraft:grindstone"
                        | "minecraft:ender_chest"
                        | "minecraft:beacon"
                ) || name.ends_with("shulker_box")
                    || crate::core::TagRegistry::global()
                        .has_block_tag("minecraft:copper_chests", &name)
                {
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
                if self.try_interact_block(&dim, pos, clicked, &name).await {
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
        if matches!(game_mode, GameMode::Spectator | GameMode::Adventure) {
            self.reject_block_placement(
                entity_id,
                hand,
                &dim,
                pos,
                Some(pos.relative(direction)),
                None,
                min_y,
                max_y,
                sequence,
            )
            .await;
            return;
        }
        let Some((held_slot, held_stack)) = self.with_player(entity_id, |p| {
            let slot = if hand == 1 {
                crate::entity::OFFHAND_SLOT
            } else {
                p.inventory.selected_slot_index()
            };
            (slot, p.inventory.get(slot).clone())
        }) else {
            return;
        };
        let held_name = if held_stack.is_empty() {
            String::new()
        } else {
            GameRegistries::global()
                .items
                .get_key_by_id(held_stack.item_id)
                .map(ToString::to_string)
                .unwrap_or_default()
        };
        let clicked_for_tool = self.get_world_block_in(&dim, pos).await;
        let clicked_for_tool_name = GameRegistries::global()
            .block_name_from_state(clicked_for_tool)
            .unwrap_or_else(|| "minecraft:air".to_owned());
        if !sneaking
            && clicked_for_tool_name == "minecraft:water_cauldron"
            && let Some(cleaned) = super::bucket::washed_item(&held_name, &held_stack)
            && let Some(next) = Self::lower_cauldron(clicked_for_tool)
        {
            self.set_world_block_in(&dim, pos, next).await;
            // Dye is removed in place. Banners and boxes produce a separate stack in creative.
            let consume = game_mode == GameMode::Survival
                || held_stack.components().dyed_color.is_some()
                    && cleaned.components().dyed_color.is_none();
            self.exchange_bucket(entity_id, held_slot, cleaned, consume);
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    encode_block_changed_ack(sequence),
                ),
            );
            return;
        }
        if !sneaking
            && clicked_for_tool_name.ends_with("cauldron")
            && let Some((next, output)) = super::bucket::cauldron_exchange(
                clicked_for_tool,
                &clicked_for_tool_name,
                &held_name,
                &held_stack,
            )
        {
            use crate::entity::physics::{Liquid, fluid_cell};
            let blocked = matches!(
                held_name.as_str(),
                "minecraft:lava_bucket" | "minecraft:powder_snow_bucket"
            ) && fluid_cell(self.get_world_block_sync(&dim, pos.offset(0, 1, 0)))
                .is_some_and(|c| c.kind == Liquid::Water);
            if !blocked {
                self.set_world_block_in(&dim, pos, next).await;
                let consume = game_mode == GameMode::Survival;
                if consume
                    || self.with_player(entity_id, |p| {
                        !p.inventory
                            .slots()
                            .iter()
                            .any(|s| s.can_stack_with(&output))
                    }) == Some(true)
                {
                    self.exchange_bucket(entity_id, held_slot, output, consume);
                }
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
        // BucketItem implements use, not useOn. Let block interactions above
        // run first, then acknowledge without swapping the stack under UseItem.
        if let Some(bucket) = super::Bucket::from_item(&held_name, &held_stack)
            && (defer_bucket || matches!(bucket, super::Bucket::Mob(..)))
        {
            if !defer_bucket
                && let Some(result) = self
                    .apply_bucket(
                        Some(entity_id),
                        &dim,
                        bucket,
                        pos.relative(direction),
                        direction,
                    )
                    .await
            {
                self.replace_bucket_item(
                    entity_id,
                    held_slot,
                    game_mode == GameMode::Survival,
                    result,
                );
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
        if let Some(kind) = crate::entity::MobKind::from_spawn_egg(&held_name) {
            let collision = crate::world::placement::block_collision_aabb(
                &clicked_for_tool_name,
                clicked_for_tool,
                pos,
            );
            let target = if collision.is_some() {
                pos.relative(direction)
            } else {
                pos
            };
            let mut spawn = crate::core::Vec3::new(
                target.x as f64 + 0.5,
                target.y as f64,
                target.z as f64 + 0.5,
            );
            if direction == Direction::Up
                && let Some(shape) = collision
            {
                spawn.y = shape.max_y;
            }
            let in_reach = self.entity_position(entity_id).is_some_and(|mut eye| {
                eye.y += self
                    .with_player(entity_id, |p| p.eye_height())
                    .unwrap_or(1.62);
                let closest = crate::core::Vec3::new(
                    eye.x.clamp(pos.x as f64, pos.x as f64 + 1.),
                    eye.y.clamp(pos.y as f64, pos.y as f64 + 1.),
                    eye.z.clamp(pos.z as f64, pos.z as f64 + 1.),
                );
                let reach = if game_mode == GameMode::Creative {
                    6.0
                } else {
                    5.5
                };
                eye.distance_squared(closest) < reach * reach
            });
            if in_reach
                && is_in_world_bounds(target, min_y, max_y)
                && self.spawn_mob_finalized_in(&dim, kind, spawn).is_some()
            {
                if let Some(slot) = self.with_player(entity_id, |p| {
                    if hand == 1 {
                        crate::entity::OFFHAND_SLOT
                    } else {
                        p.inventory.selected_slot_index()
                    }
                }) {
                    self.consume_one_in_slot(entity_id, slot, game_mode == GameMode::Survival);
                }
            } else {
                self.sync_inventory(entity_id);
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
        if held_name == "minecraft:ender_eye"
            && clicked_for_tool_name == crate::world::end_portal::FRAME
            && self
                .try_fill_end_portal_frame(entity_id, hand, &dim, pos)
                .await
        {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    encode_block_changed_ack(sequence),
                ),
            );
            return;
        }
        if !held_name.is_empty()
            && self
                .try_tool_or_item_block_action(
                    entity_id,
                    hand,
                    &dim,
                    pos,
                    direction,
                    clicked_for_tool,
                    &clicked_for_tool_name,
                    &held_name,
                )
                .await
        {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    encode_block_changed_ack(sequence),
                ),
            );
            return;
        }
        let bucket_fluid = match held_name.as_str() {
            "minecraft:water_bucket" => Some("minecraft:water"),
            "minecraft:lava_bucket" => Some("minecraft:lava"),
            "minecraft:powder_snow_bucket" => Some("minecraft:powder_snow"),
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
        let clicked_replaceable = crate::world::placement::can_be_replaced(
            clicked_state,
            &block_name,
            direction,
            click_y,
            true,
        );
        let clicked_slab_merge = crate::world::placement::is_slab_merge(
            clicked_state,
            &block_name,
            direction,
            click_y,
            true,
        );
        let target = if clicked_replaceable {
            pos
        } else {
            pos.relative(direction)
        };
        if !is_in_world_bounds(target, min_y, max_y) {
            self.reject_block_placement(
                entity_id,
                hand,
                &dim,
                pos,
                Some(target),
                None,
                min_y,
                max_y,
                sequence,
            )
            .await;
            return;
        }
        let target_existing = self.get_world_block_in(&dim, target).await;
        // `BlockPlaceContext.canPlace()`: if not replacing the clicked block itself, the adjacent
        // target block MUST be replaceable (air, fluid, grass, matching slab merge, etc.).
        if !clicked_replaceable
            && !crate::world::placement::can_be_replaced(
                target_existing,
                &block_name,
                direction,
                click_y,
                false,
            )
        {
            self.reject_block_placement(
                entity_id,
                hand,
                &dim,
                pos,
                Some(target),
                None,
                min_y,
                max_y,
                sequence,
            )
            .await;
            return;
        }
        let target_slab_merge = !clicked_replaceable
            && crate::world::placement::is_slab_merge(
                target_existing,
                &block_name,
                direction,
                click_y,
                false,
            );
        let merge_double = clicked_slab_merge || target_slab_merge;
        let in_water = GameRegistries::global()
            .block_name_from_state(target_existing)
            .is_some_and(|n| n == "minecraft:water");
        let player_yaw = self
            .entities
            .transform(entity_id)
            .map(|tf| tf.yaw)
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
        if block_name == "minecraft:pointed_dripstone" {
            for dir in [Direction::Up, Direction::Down] {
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
            target_state: target_existing,
            neighbor_states: &neighbors,
        };
        let mut effective_block_name = block_name.clone();
        let mut resolved = crate::world::placement::resolve_placement_state(&ctx);

        // `StandingAndWallBlockItem.getPlacementState`: try wall variant when clicking a side face.
        if bucket_fluid.is_none()
            && let Some((wall_name, wall_state)) =
                crate::world::placement::wall_variant_for_face(&block_name, direction)
            && crate::world::placement::can_survive(wall_name, wall_state, target, |p| {
                self.get_world_block_sync(&dim, p)
            })
        {
            effective_block_name = wall_name.to_owned();
            resolved = wall_state;
        }

        // `SnowLayerBlock.getStateForPlacement`: stack snow layers up to 8.
        if effective_block_name == "minecraft:snow"
            && GameRegistries::global()
                .block_name_from_state(target_existing)
                .as_deref()
                == Some("minecraft:snow")
        {
            let table = crate::core::BlockStateTable::global();
            let props = table.properties(target_existing);
            let layers = props
                .iter()
                .find(|(k, _)| k == "layers")
                .and_then(|(_, v)| v.parse::<u32>().ok())
                .unwrap_or(1);
            let next_layers = (layers + 1).min(8);
            if let Some(stacked) = table.state_id(
                "minecraft:snow",
                &[("layers".to_owned(), next_layers.to_string())],
            ) {
                resolved = stacked;
            }
        }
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
            crate::world::placement::companion_offset(&effective_block_name, player_yaw, direction)
                .map(|(dx, dy, dz)| target.offset(dx, dy, dz));
        let companion_state = if let Some(cpos) = companion_pos {
            if !is_in_world_bounds(cpos, min_y, max_y) {
                None
            } else {
                let existing = self.get_world_block_in(&dim, cpos).await;
                if !crate::world::placement::is_replaceable_for_companion(existing) {
                    None
                } else {
                    let table = crate::core::BlockStateTable::global();
                    let mut props = table.properties(resolved);
                    if effective_block_name.ends_with("_door") {
                        if let Some(slot) = props.iter_mut().find(|(k, _)| k == "half") {
                            slot.1 = "lower".to_owned();
                        } else {
                            props.push(("half".to_owned(), "lower".to_owned()));
                        }
                    } else if effective_block_name.ends_with("_bed") {
                        if let Some(slot) = props.iter_mut().find(|(k, _)| k == "part") {
                            slot.1 = "foot".to_owned();
                        } else {
                            props.push(("part".to_owned(), "foot".to_owned()));
                        }
                    }
                    let primary = table
                        .state_id(&effective_block_name, &props)
                        .unwrap_or(resolved);
                    let mut cprops = props.clone();
                    if effective_block_name.ends_with("_door") {
                        if let Some(slot) = cprops.iter_mut().find(|(k, _)| k == "half") {
                            slot.1 = "upper".to_owned();
                        }
                    } else if effective_block_name.ends_with("_bed") {
                        if let Some(slot) = cprops.iter_mut().find(|(k, _)| k == "part") {
                            slot.1 = "head".to_owned();
                        }
                    }
                    let comp = table
                        .state_id(&effective_block_name, &cprops)
                        .unwrap_or(primary);
                    Some((primary, comp))
                }
            }
        } else {
            None
        };
        let block_state_id = companion_state
            .map(|(primary, _)| primary)
            .unwrap_or(resolved);

        // `BlockItem.canPlace`: validate `canSurvive` and entity collision (`checkEntityCollision`),
        // plus companion block availability and collision.
        let companion_invalid = companion_pos.is_some() && companion_state.is_none();
        let can_survive = bucket_fluid.is_some()
            || crate::world::placement::can_survive(
                &effective_block_name,
                block_state_id,
                target,
                |p| self.get_world_block_sync(&dim, p),
            );
        let unobstructed =
            self.is_placement_unobstructed(&dim, &effective_block_name, block_state_id, target)
                && match (companion_pos, companion_state) {
                    (Some(cpos), Some((_, comp))) => {
                        self.is_placement_unobstructed(&dim, &effective_block_name, comp, cpos)
                    }
                    _ => true,
                };

        if companion_invalid || !can_survive || !unobstructed {
            self.reject_block_placement(
                entity_id,
                hand,
                &dim,
                pos,
                Some(target),
                companion_pos,
                min_y,
                max_y,
                sequence,
            )
            .await;
            return;
        }

        let mut ev = BlockPlaceEvent {
            entity_id,
            pos: target,
            block_state_id,
            previous_block,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        if ev.cancelled {
            self.reject_block_placement(
                entity_id,
                hand,
                &dim,
                pos,
                Some(target),
                companion_pos,
                min_y,
                max_y,
                sequence,
            )
            .await;
            return;
        } else {
            self.set_world_block_in(&dim, target, ev.block_state_id)
                .await;
            if let Some((nb_pos, nb_state)) = chest_partner_update {
                self.set_world_block_in(&dim, nb_pos, nb_state).await;
            }
            if let (Some(cpos), Some((_, comp))) = (companion_pos, companion_state) {
                self.set_world_block_in(&dim, cpos, comp).await;
            }
            if block_name.ends_with("shulker_box")
                && let Some(custom) = self
                    .with_player(entity_id, |p| {
                        let idx = if hand == 1 {
                            crate::entity::OFFHAND_SLOT
                        } else {
                            p.inventory.selected_slot_index()
                        };
                        p.inventory.get(idx).components().custom_data.clone()
                    })
                    .flatten()
                && let Some(list) = custom.get_list("zcraft_container")
            {
                let mut items = std::collections::BTreeMap::new();
                for entry in list {
                    if let crate::nbt::NbtTag::Compound(c) = entry
                        && let Some(slot) = c.get_byte("Slot")
                        && let Ok(slot) = u8::try_from(slot)
                        && let Some(st) = crate::entity::ItemStack::from_nbt(c)
                    {
                        items.insert(slot, st);
                    }
                }
                if !items.is_empty() {
                    self.write_block_entity(
                        &dim,
                        target,
                        crate::world::BlockEntity::Chest { items },
                    )
                    .await;
                }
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
                .with_player(entity_id, |p| p.game_mode == GameMode::Survival)
                .unwrap_or(false);
            if survival && let Some(player) = self.entities.player_mut(entity_id) {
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

    /// Checks `Level.checkEntityCollision` / `CollisionGetter.isUnobstructed` for placing
    /// `block_name` (`state_id`) at `pos`.
    fn is_placement_unobstructed(
        &self,
        dim: &str,
        block_name: &str,
        state_id: u32,
        pos: BlockPos,
    ) -> bool {
        let Some(block_aabb) =
            crate::world::placement::block_collision_aabb(block_name, state_id, pos)
        else {
            return true;
        };
        for (ident, tf, col, living, player) in self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                Option<&LivingStats>,
                Option<&PlayerState>,
            )>()
            .iter()
        {
            if ident.dimension != dim {
                continue;
            }
            if !entity_blocks_building(ident.kind, living, player) {
                continue;
            }
            if crate::world::placement::aabbs_intersect_strict(
                block_aabb,
                col.bounding_box(tf.position),
            ) {
                return false;
            }
        }
        true
    }

    /// Reverts client-predicted block placement by sending authoritative `BlockUpdate` packets,
    /// resyncing the player's held slot, and acknowledging `sequence`.
    async fn reject_block_placement(
        &mut self,
        entity_id: EntityId,
        hand: i32,
        dim: &str,
        pos: BlockPos,
        target: Option<BlockPos>,
        companion_pos: Option<BlockPos>,
        min_y: i32,
        max_y: i32,
        sequence: i32,
    ) {
        if is_in_world_bounds(pos, min_y, max_y) {
            let state = self.get_world_block_in(dim, pos).await;
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_UPDATE,
                    encode_block_update(pos, state as i32),
                ),
            );
        }
        if let Some(tpos) = target
            && tpos != pos
            && is_in_world_bounds(tpos, min_y, max_y)
        {
            let state = self.get_world_block_in(dim, tpos).await;
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_UPDATE,
                    encode_block_update(tpos, state as i32),
                ),
            );
        }
        if let Some(cpos) = companion_pos
            && cpos != pos
            && Some(cpos) != target
            && is_in_world_bounds(cpos, min_y, max_y)
        {
            let state = self.get_world_block_in(dim, cpos).await;
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_UPDATE,
                    encode_block_update(cpos, state as i32),
                ),
            );
        }
        if let Some(player) = self.entities.player_mut(entity_id) {
            let idx = if hand == 1 {
                crate::entity::OFFHAND_SLOT
            } else {
                player.inventory.selected_slot_index()
            };
            let stack = player.inventory.get(idx).clone();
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

pub(super) fn is_in_world_bounds(pos: BlockPos, min_y: i32, max_y: i32) -> bool {
    const MAX_HORIZ: i32 = 30_000_000;
    pos.y >= min_y
        && pos.y < max_y
        && pos.x >= -MAX_HORIZ
        && pos.x < MAX_HORIZ
        && pos.z >= -MAX_HORIZ
        && pos.z < MAX_HORIZ
}
