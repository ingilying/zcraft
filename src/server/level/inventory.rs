//! Inventory slots, creative mode edits, container clicks, item drops, and `ItemEntity` pickup.

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use uuid::Uuid;

use crate::api::{EntityPickupItemEvent, PlayerDropItemEvent};
use crate::core::{Aabb, GameRegistries, Vec3};
use crate::entity::physics::{ITEM_GRAVITY, VERTICAL_DRAG, resolve_aabb_movement};
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, EntityKind, GameMode, ItemBundle,
    ItemEntityData, ItemStack, LivingStats, PlayerState, Transform, Velocity,
};
use crate::protocol::packets::{
    encode_container_set_content, encode_container_set_slot, encode_take_item_entity, ids,
};
use crate::world::{BlockLightTable, DIM_OVERWORLD};

use super::{ITEM_DESPAWN_AGE, OutboundPacket, PLAYER_DROP_PICKUP_DELAY, ServerLevel};

impl ServerLevel {
    pub(super) fn sync_inventory(&mut self, entity_id: EntityId) {
        let Some(player) = self.entities.player_mut(entity_id) else {
            return;
        };
        let state_id = player.inventory.next_state_id();
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_CONTAINER_SET_CONTENT,
            encode_container_set_content(
                0,
                state_id,
                player.inventory.slots(),
                &player.inventory.carried,
            ),
        );
        self.send_to(entity_id, pkt);
    }

    pub(super) fn handle_select_slot(&mut self, entity_id: EntityId, slot: u8) {
        if let Some(player) = self.entities.player_mut(entity_id) {
            let slot = slot.min(8);
            if player.inventory.selected_hotbar == slot {
                return;
            }
            player.inventory.selected_hotbar = slot;
            player.ticks_since_last_attack = 0;
            self.cancel_player_actions(entity_id);
        }
        self.broadcast_player_equipment(entity_id);
    }

    pub(super) fn handle_set_creative_slot(
        &mut self,
        entity_id: EntityId,
        slot: i16,
        stack: ItemStack,
    ) {
        let Some((ident, tf, player)) =
            self.entities
                .query_one_mut::<(&EntityIdentity, &Transform, &mut PlayerState)>(entity_id)
        else {
            return;
        };
        let pos = tf.position;
        let dim = ident.dimension.clone();
        if player.game_mode != GameMode::Creative {
            return;
        }
        if slot == -1 {
            if !stack.is_empty() {
                self.spawn_item_entity_in(&dim, stack, pos, PLAYER_DROP_PICKUP_DELAY);
            }
            return;
        }
        if slot >= 0 && player.inventory.set(slot as usize, stack.clone()) {
            let state_id = player.inventory.next_state_id();
            let pkt = OutboundPacket::new(
                ids::PLAY_CB_CONTAINER_SET_SLOT,
                encode_container_set_slot(0, state_id, slot, &stack),
            );
            self.send_to(entity_id, pkt);
            self.broadcast_player_equipment(entity_id);
            if (5..=8).contains(&slot) {
                self.sync_player_attributes(entity_id);
            }
        }
    }

    pub(super) async fn handle_container_click(
        &mut self,
        entity_id: EntityId,
        container_id: i32,
        client_state_id: i32,
        slot: i16,
        button: u8,
        mode: u8,
    ) {
        let (is_spectator_or_dead, inv_state_id, menu_state_id) = {
            let mut q = self
                .entities
                .query_one::<(Option<&LivingStats>, &PlayerState)>(entity_id);
            let Ok((living, player)) = q.get() else {
                return;
            };
            let dead = living.is_some_and(|l| l.dead || l.health <= 0.0);
            (
                dead || player.game_mode == GameMode::Spectator,
                player.inventory.state_id_value(),
                player.open_menu.as_ref().map(|m| m.state_id_value()),
            )
        };

        if is_spectator_or_dead {
            if container_id == 0 {
                self.sync_inventory(entity_id);
            } else {
                self.sync_menu_content(entity_id).await;
            }
            return;
        }

        if container_id != 0 {
            if !self.is_menu_still_valid(entity_id).await {
                self.force_close_container(entity_id).await;
                return;
            }
            let state_desynced = menu_state_id.is_some_and(|sid| sid != client_state_id);
            let handled = self
                .handle_menu_container_click(
                    entity_id,
                    container_id,
                    slot,
                    button,
                    mode,
                    state_desynced,
                )
                .await;
            if !handled && state_desynced {
                self.sync_menu_content(entity_id).await;
            }
            return;
        }

        let _state_desynced = client_state_id != inv_state_id;
        self.recompute_player_crafting(entity_id);
        let pos = self
            .entities
            .position(entity_id)
            .unwrap_or(crate::core::Vec3::ZERO);

        if slot == 0 {
            // Reset any active drag before handling result slot (Paper L498-499).
            let had_drag = self
                .entities
                .player_mut(entity_id)
                .map(|p| {
                    let active = p.inventory.drag.status != 0;
                    if active {
                        p.inventory.drag.reset();
                    }
                    active
                })
                .unwrap_or(false);
            if !had_drag {
                if mode == crate::entity::click_type::QUICK_MOVE {
                    for _ in 0..64 {
                        let result = self
                            .with_player(entity_id, |p| p.inventory.get(0).clone())
                            .unwrap_or_default();
                        if result.is_empty() || !self.craft_event_allowed(entity_id, &result) {
                            break;
                        }
                        let added = if let Some(player) = self.entities.player_mut(entity_id) {
                            let mut trial = player.inventory.clone();
                            let rem = trial.add_item(result);
                            if rem.is_empty() {
                                player.inventory = trial;
                                consume_player_2x2_grid(&mut player.inventory);
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if !added {
                            break;
                        }
                        self.recompute_player_crafting(entity_id);
                    }
                } else if mode == crate::entity::click_type::PICKUP && (button == 0 || button == 1)
                {
                    let result = self
                        .with_player(entity_id, |p| p.inventory.get(0).clone())
                        .unwrap_or_default();
                    if !result.is_empty() && self.craft_event_allowed(entity_id, &result) {
                        if let Some(player) = self.entities.player_mut(entity_id) {
                            let can_take = player.inventory.carried.is_empty()
                                || (player.inventory.carried.can_stack_with(&result)
                                    && player.inventory.carried.count + result.count
                                        <= player.inventory.carried.max_stack_size());
                            if can_take {
                                if player.inventory.carried.is_empty() {
                                    player.inventory.carried = result;
                                } else {
                                    player.inventory.carried.count += result.count;
                                }
                                consume_player_2x2_grid(&mut player.inventory);
                            }
                        }
                        self.recompute_player_crafting(entity_id);
                    }
                } else if mode == crate::entity::click_type::SWAP && (button <= 8 || button == 40) {
                    let result = self
                        .with_player(entity_id, |p| p.inventory.get(0).clone())
                        .unwrap_or_default();
                    let target_idx = if button == 40 {
                        crate::entity::OFFHAND_SLOT
                    } else {
                        crate::entity::HOTBAR_START + usize::from(button)
                    };
                    let target_empty = self
                        .with_player(entity_id, |p| p.inventory.get(target_idx).is_empty())
                        .unwrap_or(false);
                    if !result.is_empty()
                        && target_empty
                        && self.craft_event_allowed(entity_id, &result)
                    {
                        if let Some(player) = self.entities.player_mut(entity_id) {
                            player.inventory.set(target_idx, result);
                            consume_player_2x2_grid(&mut player.inventory);
                        }
                        self.recompute_player_crafting(entity_id);
                    }
                } else if mode == crate::entity::click_type::THROW {
                    let (result, carried_empty) = self
                        .with_player(entity_id, |p| {
                            (p.inventory.get(0).clone(), p.inventory.carried.is_empty())
                        })
                        .unwrap_or_default();
                    if carried_empty
                        && !result.is_empty()
                        && self.craft_event_allowed(entity_id, &result)
                    {
                        if let Some(player) = self.entities.player_mut(entity_id) {
                            consume_player_2x2_grid(&mut player.inventory);
                        }
                        self.recompute_player_crafting(entity_id);
                        let dim = self.entity_dimension(entity_id).to_owned();
                        self.spawn_item_entity_in(&dim, result, pos, PLAYER_DROP_PICKUP_DELAY);
                    }
                }
            }
        } else {
            let mut dropped = ItemStack::empty();
            if let Some(player) = self.entities.player_mut(entity_id) {
                let creative = player.game_mode == GameMode::Creative;
                dropped = player
                    .inventory
                    .click_slot_with_creative(slot, button, mode, creative);
            }
            self.recompute_player_crafting(entity_id);
            if !dropped.is_empty() {
                let dim = self.entity_dimension(entity_id).to_owned();
                self.spawn_item_entity_in(&dim, dropped, pos, PLAYER_DROP_PICKUP_DELAY);
            }
        }

        // Sync full player inventory + update equipment & armor attributes.
        self.sync_inventory(entity_id);
        self.broadcast_player_equipment(entity_id);
        self.sync_player_attributes(entity_id);
    }

    pub(super) fn handle_drop_item(&mut self, entity_id: EntityId, all: bool) {
        let (pos, dropped, slot_idx) = {
            let Some((tf, player)) = self
                .entities
                .query_one_mut::<(&Transform, &mut PlayerState)>(entity_id)
            else {
                return;
            };
            let pos = tf.position;
            let slot_idx = player.inventory.selected_slot_index();
            let dropped = player.inventory.drop_selected(all);
            (pos, dropped, slot_idx)
        };

        if dropped.is_empty() {
            return;
        }

        let mut ev = PlayerDropItemEvent {
            entity_id,
            stack: dropped,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        if ev.cancelled {
            if let Some(player) = self.entities.player_mut(entity_id) {
                player.inventory.add_item(ev.stack);
                let state_id = player.inventory.next_state_id();
                let updated = player.inventory.get(slot_idx).clone();
                let pkt = OutboundPacket::new(
                    ids::PLAY_CB_CONTAINER_SET_SLOT,
                    encode_container_set_slot(0, state_id, slot_idx as i16, &updated),
                );
                self.send_to(entity_id, pkt);
            }
            return;
        }

        if let Some(player) = self.entities.player_mut(entity_id) {
            let state_id = player.inventory.next_state_id();
            let updated = player.inventory.get(slot_idx).clone();
            let pkt = OutboundPacket::new(
                ids::PLAY_CB_CONTAINER_SET_SLOT,
                encode_container_set_slot(0, state_id, slot_idx as i16, &updated),
            );
            self.send_to(entity_id, pkt);
        }

        let dim = self.entity_dimension(entity_id).to_owned();
        self.spawn_item_entity_in(&dim, ev.stack, pos, PLAYER_DROP_PICKUP_DELAY);
    }

    /// Spawns a dropped `ItemEntity` in the Overworld (`DIM_OVERWORLD`).
    pub fn spawn_item_entity(
        &mut self,
        stack: ItemStack,
        position: Vec3,
        pickup_delay_ticks: u16,
    ) -> Option<EntityId> {
        self.spawn_item_entity_in(DIM_OVERWORLD, stack, position, pickup_delay_ticks)
    }

    /// Spawns a dropped `ItemEntity` in `dim_id` and broadcasts `AddEntity` + `SetEntityData`
    /// only to players in `dim_id`. Returns `None` when the target chunk hit `max_entities_per_chunk`.
    pub fn spawn_item_entity_in(
        &mut self,
        dim_id: &str,
        stack: ItemStack,
        position: Vec3,
        pickup_delay_ticks: u16,
    ) -> Option<EntityId> {
        if !self.can_spawn_at(dim_id, position) {
            return None;
        }
        let id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
        let uuid = Uuid::new_v4();
        let entity_type_id = GameRegistries::global().item_entity_type_id();
        self.entities.spawn_bundle(
            id,
            uuid,
            ItemBundle {
                identity: EntityIdentity {
                    id,
                    uuid,
                    entity_type_id,
                    kind: EntityKind::Item,
                    dimension: dim_id.to_owned(),
                },
                transform: Transform::new(position, 0.0, 0.0, true),
                velocity: Velocity::ZERO,
                collider: Collider::new(0.125, 0.25),
                activation: ActivationState::default(),
                item: ItemEntityData {
                    stack,
                    pickup_delay_ticks,
                    age_ticks: 0,
                },
            },
        );
        // Register in O(1) via SpatialEntityTracker so observers receive exactly one AddEntity +
        // SetEntityData bundle and won't get a duplicate AddEntity at tick-end flush.
        self.track_spawned_entity(dim_id, id);
        Some(id)
    }

    /// Advances dropped item physics & timers, despawns expired items, and performs vanilla AABB pickup.
    pub(super) fn tick_item_entities(&mut self) {
        let mut removed_broadcasts: Vec<(String, EntityId)> = Vec::new();
        let mut pickup_candidates = Vec::new();

        // Collect living, non-spectator players with their vanilla pickup bounding box
        // (player AABB inflated by (1.0, 0.5, 1.0)).
        let mut players = super::systems::PlayerGroups::<Vec<(EntityId, Aabb)>>::default();
        for (ident, tf, col, _, _) in self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                Option<&LivingStats>,
                &PlayerState,
            )>()
            .iter()
            .filter(|(_, _, _, living, p)| {
                p.game_mode != GameMode::Spectator && living.is_none_or(|l| l.health > 0.0)
            })
        {
            let b = col.bounding_box(tf.position);
            let pickup_box = Aabb::new(
                b.min_x - 1.0,
                b.min_y - 0.5,
                b.min_z - 1.0,
                b.max_x + 1.0,
                b.max_y + 0.5,
                b.max_z + 1.0,
            );
            players
                .group_mut(&ident.dimension)
                .push((ident.id, pickup_box));
        }

        let light_table = BlockLightTable::global();

        {
            let dimensions = &self.dimensions;
            let fallback_chunks = &self.chunks;
            let mut chunk_cache = super::world_sim::DimChunkCache::new(dimensions, fallback_chunks);
            let (world, cmd, pending_despawns) = self.entities.split_mut();

            for (handle, (ident, tf, velocity, col, act, item_data)) in world.query_mut::<(
                hecs::Entity,
                (
                    &EntityIdentity,
                    &mut Transform,
                    &mut Velocity,
                    &Collider,
                    &ActivationState,
                    &mut ItemEntityData,
                ),
            )>() {
                if !act.active {
                    continue;
                }
                let dim = &ident.dimension;
                let old_pos = tf.position;
                self.profile
                    .count(crate::server::level::TickPhase::Items, 1);

                let old_on_ground = tf.on_ground;
                let aabb = col.bounding_box(old_pos);

                // Step vanilla ItemEntity physics: gravity -> AABB collision -> air/ground drag.
                let mut vel = velocity.0;
                vel.y -= ITEM_GRAVITY;
                let cache = chunk_cache.for_dim(dim);
                let res = resolve_aabb_movement(aabb, vel, |bp| {
                    light_table.is_solid(cache.get_block(bp))
                });
                let new_pos = Vec3::new(
                    old_pos.x + res.delta.x,
                    old_pos.y + res.delta.y,
                    old_pos.z + res.delta.z,
                );
                if res.vertical_collision {
                    vel.y = 0.0;
                }
                if (res.delta.x - vel.x).abs() > 1e-9 {
                    vel.x = 0.0;
                }
                if (res.delta.z - vel.z).abs() > 1e-9 {
                    vel.z = 0.0;
                }
                let horiz_drag = if res.on_ground { 0.588 } else { 0.98 };
                vel.x *= horiz_drag;
                vel.z *= horiz_drag;
                vel.y *= VERTICAL_DRAG;
                if vel.x.abs() < 1e-4 {
                    vel.x = 0.0;
                }
                if vel.y.abs() < 1e-4 {
                    vel.y = 0.0;
                }
                if vel.z.abs() < 1e-4 {
                    vel.z = 0.0;
                }

                let min_y = dimensions
                    .get(dim)
                    .map(|d| d.dimension_type.min_y)
                    .unwrap_or(-64);

                if new_pos.distance_squared(old_pos) > 1e-10 || res.on_ground != old_on_ground {
                    tf.position = new_pos;
                    tf.on_ground = res.on_ground;
                    tf.dirty = true;
                }
                velocity.0 = vel;
                let item_aabb = col.bounding_box(tf.position);

                item_data.age_ticks += 1;
                if item_data.age_ticks >= ITEM_DESPAWN_AGE || new_pos.y < f64::from(min_y - 64) {
                    cmd.despawn(handle);
                    pending_despawns.push(ident.id);
                    removed_broadcasts.push((dim.clone(), ident.id));
                    continue;
                }
                if item_data.pickup_delay_ticks > 0 {
                    item_data.pickup_delay_ticks -= 1;
                    continue;
                }
                if let Some(&(collector_id, _)) = players
                    .get(dim)
                    .into_iter()
                    .flatten()
                    .find(|(_, p_box)| p_box.intersects(&item_aabb))
                {
                    pickup_candidates.push((
                        ident.id,
                        dim.clone(),
                        collector_id,
                        item_data.stack.clone(),
                    ));
                }
            }
        }
        self.entities.flush_commands();

        for (item_id, item_dim, collector_id, stack) in pickup_candidates {
            let mut ev = EntityPickupItemEvent {
                collector_id,
                item_entity_id: item_id,
                stack,
                cancelled: false,
            };
            self.events.dispatch(&mut ev);
            if ev.cancelled {
                continue;
            }

            let original_count = ev.stack.count;
            let leftover = if let Some(player) = self.entities.player_mut(collector_id) {
                let rem = player.inventory.add_item(ev.stack);
                let state_id = player.inventory.next_state_id();
                let sync_pkt = OutboundPacket::new(
                    ids::PLAY_CB_CONTAINER_SET_CONTENT,
                    encode_container_set_content(
                        0,
                        state_id,
                        player.inventory.slots(),
                        &player.inventory.carried,
                    ),
                );
                self.send_to(collector_id, sync_pkt);
                rem
            } else {
                continue;
            };

            let picked = original_count.saturating_sub(leftover.count);
            if picked > 0 {
                self.broadcast_to_observers(
                    &item_dim,
                    collector_id,
                    true,
                    OutboundPacket::new(
                        ids::PLAY_CB_TAKE_ITEM_ENTITY,
                        encode_take_item_entity(item_id, collector_id, i32::from(picked)),
                    ),
                );
            }

            if leftover.is_empty() {
                self.entities.queue_despawn(item_id);
                removed_broadcasts.push((item_dim, item_id));
            } else if let Some(item_data) =
                self.entities.query_one_mut::<&mut ItemEntityData>(item_id)
            {
                item_data.stack = leftover;
            }
        }
        self.entities.flush_commands();

        if !removed_broadcasts.is_empty() {
            let mut removed_by_dim: HashMap<String, Vec<EntityId>> = HashMap::new();
            for (dim, id) in removed_broadcasts {
                removed_by_dim.entry(dim).or_default().push(id);
            }
            for (dim, ids_to_remove) in removed_by_dim {
                self.untrack_and_notify_removed(&dim, &ids_to_remove);
            }
        }
    }

    /// Sends a single slot update for the player's offhand slot (`container_id = 0, slot = 45`)
    /// when swapped from inside an external menu (Paper `sendOffHandSlotChange`).
    pub(super) fn send_offhand_slot(&mut self, entity_id: EntityId) {
        let Some(player) = self.entities.player_mut(entity_id) else {
            return;
        };
        let state_id = player.inventory.next_state_id();
        let offhand = player.inventory.get(crate::entity::OFFHAND_SLOT).clone();
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_CONTAINER_SET_SLOT,
            encode_container_set_slot(0, state_id, crate::entity::OFFHAND_SLOT as i16, &offhand),
        );
        self.send_to(entity_id, pkt);
        self.broadcast_player_equipment(entity_id);
    }
}

fn consume_player_2x2_grid(inv: &mut crate::entity::Inventory) {
    for cell in 1..=4 {
        let mut stack = inv.get(cell).clone();
        let rem_item = (!stack.is_empty())
            .then(|| {
                crate::core::GameRegistries::global()
                    .items
                    .get_key_by_id(stack.item_id)
                    .map(ToString::to_string)
            })
            .flatten()
            .and_then(|n| crate::entity::inventory::crafting_remainder(&n));
        stack.split(1);
        if let Some(rem_name) = rem_item
            && let Some(rem_stack) = ItemStack::from_name(rem_name, 1)
        {
            if stack.is_empty() {
                stack = rem_stack;
            } else {
                let _ = inv.add_item(rem_stack);
            }
        }
        inv.set(cell, stack);
    }
}
