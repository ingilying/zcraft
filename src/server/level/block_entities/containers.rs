#![allow(
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::needless_range_loop,
    clippy::type_complexity
)]
//! Container menu open/click/close/sync handling (chests, double chests, dispensers,
//! workbenches, furnaces, enchanting, and workstations).

use std::collections::BTreeMap;

use crate::api::{InventoryCloseEvent, InventoryOpenEvent};
use crate::core::{BlockPos, GameRegistries, GameplayTables, Vec3};
use crate::entity::menu::{
    ClickOutcome, OpenMenu, OpenMenuKind, click_menu_slots, consume_crafting_grid,
    move_item_stack_to,
};
use crate::entity::{EntityId, GameMode, ItemStack};
use crate::protocol::packets::{
    encode_container_close, encode_container_set_content, encode_container_set_slot,
    encode_open_screen, encode_set_cursor_item, ids,
};
use crate::world::block_entity::BlockEntity;

use super::super::{OutboundPacket, ServerLevel};

/// Maximum squared distance from block center / villager for `stillValid` (vanilla 8.0 blocks).
const MENU_STILL_VALID_DIST_SQ: f64 = 64.0;

impl ServerLevel {
    pub(in crate::server::level) async fn open_block_menu(
        &mut self,
        entity_id: EntityId,
        pos: BlockPos,
        block_name: &str,
    ) {
        let dim = self.player_dimension(entity_id);
        let mut menu_kind = match block_name {
            "minecraft:crafting_table" => OpenMenuKind::CraftingTable {
                pos,
                grid: std::array::from_fn(|_| ItemStack::empty()),
                result: ItemStack::empty(),
            },
            "minecraft:chest" | "minecraft:trapped_chest" => {
                let (primary_pos, partner) = self.resolve_chest_halves(&dim, pos, block_name).await;
                OpenMenuKind::Chest {
                    pos: primary_pos,
                    double_partner: partner,
                }
            }
            "minecraft:barrel" => OpenMenuKind::Chest {
                pos,
                double_partner: None,
            },
            "minecraft:dispenser" => OpenMenuKind::Dispenser {
                pos,
                is_dropper: false,
            },
            "minecraft:dropper" => OpenMenuKind::Dispenser {
                pos,
                is_dropper: true,
            },
            _ if block_name.ends_with("shulker_box") => OpenMenuKind::Chest {
                pos,
                double_partner: None,
            },
            "minecraft:anvil" | "minecraft:chipped_anvil" | "minecraft:damaged_anvil" => {
                OpenMenuKind::Anvil {
                    pos,
                    slots: [ItemStack::empty(), ItemStack::empty(), ItemStack::empty()],
                    rename_text: String::new(),
                    repair_cost: 0,
                }
            }
            "minecraft:brewing_stand" => OpenMenuKind::BrewingStand { pos },
            "minecraft:stonecutter" => OpenMenuKind::Stonecutter {
                pos,
                slots: [ItemStack::empty(), ItemStack::empty()],
                selected: 0,
            },
            "minecraft:smithing_table" => OpenMenuKind::Smithing {
                pos,
                slots: std::array::from_fn(|_| ItemStack::empty()),
            },
            "minecraft:grindstone" => OpenMenuKind::Grindstone {
                pos,
                slots: [ItemStack::empty(), ItemStack::empty(), ItemStack::empty()],
            },
            "minecraft:ender_chest" => OpenMenuKind::EnderChest { pos },
            "minecraft:beacon" => OpenMenuKind::Beacon {
                pos,
                payment: ItemStack::empty(),
                primary: None,
                secondary: None,
            },
            "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => {
                let (menu_name, recipe_kind) = match block_name {
                    "minecraft:blast_furnace" => ("minecraft:blast_furnace", "minecraft:blasting"),
                    "minecraft:smoker" => ("minecraft:smoker", "minecraft:smoking"),
                    _ => ("minecraft:furnace", "minecraft:smelting"),
                };
                let menu_type_id = GameplayTables::global()
                    .menu_type_id(menu_name)
                    .unwrap_or(14);
                self.mark_furnace_active(&dim, pos);
                OpenMenuKind::Furnace {
                    pos,
                    menu_type_id,
                    recipe_kind,
                }
            }
            "minecraft:enchanting_table" => {
                let seed = (self.current_tick as i32)
                    .wrapping_mul(31)
                    .wrapping_add(pos.x)
                    .wrapping_add(pos.y * 7)
                    .wrapping_add(pos.z * 13);
                OpenMenuKind::Enchanting {
                    pos,
                    lapis_and_item: [ItemStack::empty(), ItemStack::empty()],
                    seed,
                    costs: [0; 3],
                }
            }
            _ => return,
        };

        if let OpenMenuKind::Enchanting {
            pos: ep,
            seed,
            costs,
            ..
        } = &mut menu_kind
        {
            *costs = self.enchanting_costs(&dim, *ep, *seed).await;
            let _ = seed;
        }
        let container_id = self.alloc_container_id(entity_id);
        let mut open_ev = InventoryOpenEvent {
            entity_id,
            container_id,
            cancelled: false,
        };
        self.events.dispatch(&mut open_ev);
        if open_ev.cancelled {
            return;
        }
        // Close any previously open menu cleanly before opening the new one (Paper openMenu).
        let had_previous = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .is_some_and(|p| p.open_menu.is_some());
        if had_previous {
            self.close_open_menu_inner(entity_id, false).await;
        }

        let menu = OpenMenu::new(container_id, menu_kind);
        let menu_type_id = menu.menu_type_id();
        let title = menu.title();
        let is_chest = matches!(menu.kind, OpenMenuKind::Chest { .. });
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            player.open_menu = Some(menu);
        }
        if let Ok(body) = encode_open_screen(container_id, menu_type_id, title) {
            self.send_to(
                entity_id,
                OutboundPacket::new(ids::PLAY_CB_OPEN_SCREEN, body),
            );
        }
        self.sync_menu_content(entity_id).await;
        if is_chest {
            let count = self.chest_viewer_count(&dim, pos).await;
            self.broadcast_chest_event(&dim, pos, count).await;
        }
        if let Some(player) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            && let Some(menu) = &player.open_menu
        {
            match &menu.kind {
                OpenMenuKind::Furnace { pos: fp, .. } => {
                    let fp = *fp;
                    self.send_furnace_data(entity_id, fp).await;
                }
                OpenMenuKind::Enchanting { costs, seed, .. } => {
                    let costs = *costs;
                    let seed = *seed;
                    self.send_enchanting_data(entity_id, container_id, costs, seed);
                }
                _ => {}
            }
        }
    }

    async fn menu_slots(&self, entity_id: EntityId) -> Option<(i32, Vec<ItemStack>, ItemStack)> {
        let player = self.entities.get(&entity_id)?.player.as_ref()?;
        let menu = player.open_menu.as_ref()?;
        let dim = self.player_dimension(entity_id);
        let container_id = menu.container_id;
        let (player_slots, carried) = self.player_inventory_slots(entity_id);
        let slots = match &menu.kind {
            OpenMenuKind::CraftingTable { grid, result, .. } => {
                let mut slots = Vec::with_capacity(46);
                slots.push(result.clone());
                slots.extend(grid.iter().cloned());
                slots.extend(player_slots);
                slots
            }
            OpenMenuKind::Chest {
                pos,
                double_partner,
            } => {
                let mut slots = Vec::with_capacity(menu.slot_count());
                let chest_size = menu.chest_slots();
                slots.resize(chest_size, ItemStack::empty());
                if let Some(BlockEntity::Chest { items }) = self.read_block_entity(&dim, *pos).await
                {
                    for (slot, stack) in items {
                        if (slot as usize) < 27.min(chest_size) {
                            slots[slot as usize] = stack;
                        }
                    }
                }
                if let Some(partner) = double_partner
                    && let Some(BlockEntity::Chest { items }) =
                        self.read_block_entity(&dim, *partner).await
                {
                    for (slot, stack) in items {
                        let idx = 27 + slot as usize;
                        if idx < chest_size {
                            slots[idx] = stack;
                        }
                    }
                }
                slots.extend(player_slots);
                slots
            }
            OpenMenuKind::Dispenser { pos, .. } => {
                let mut slots = vec![ItemStack::empty(); 9];
                if let Some(BlockEntity::Chest { items }) = self.read_block_entity(&dim, *pos).await
                {
                    for (slot, stack) in items {
                        if (slot as usize) < 9 {
                            slots[slot as usize] = stack;
                        }
                    }
                }
                slots.extend(player_slots);
                slots
            }
            OpenMenuKind::Furnace { pos, .. } => {
                let mut slots = vec![ItemStack::empty(); 3];
                if let Some(BlockEntity::Furnace { items, .. }) =
                    self.read_block_entity(&dim, *pos).await
                {
                    slots[0] = items[0].clone();
                    slots[1] = items[1].clone();
                    slots[2] = items[2].clone();
                }
                slots.extend(player_slots);
                slots
            }
            OpenMenuKind::Enchanting { lapis_and_item, .. } => {
                let mut slots = vec![lapis_and_item[0].clone(), lapis_and_item[1].clone()];
                slots.extend(player_slots);
                slots
            }
            OpenMenuKind::Anvil { slots: ms, .. } | OpenMenuKind::Grindstone { slots: ms, .. } => {
                let mut slots = ms.to_vec();
                slots.extend(player_slots);
                slots
            }
            OpenMenuKind::BrewingStand { pos } => {
                let mut slots = vec![ItemStack::empty(); 5];
                if let Some(BlockEntity::BrewingStand { items, .. }) =
                    self.read_block_entity(&dim, *pos).await
                {
                    slots[..5].clone_from_slice(&items);
                }
                slots.extend(player_slots);
                slots
            }
            OpenMenuKind::Stonecutter { slots: ms, .. } => {
                let mut slots = ms.to_vec();
                slots.extend(player_slots);
                slots
            }
            OpenMenuKind::Smithing { slots: ms, .. } => {
                let mut slots = ms.to_vec();
                slots.extend(player_slots);
                slots
            }
            OpenMenuKind::EnderChest { .. } => {
                let mut slots = player.ender_items.to_vec();
                slots.extend(player_slots);
                slots
            }
            OpenMenuKind::Beacon { payment, .. } => {
                let mut slots = vec![payment.clone()];
                slots.extend(player_slots);
                slots
            }
            OpenMenuKind::Merchant { slots: ms, .. } => {
                let mut slots = ms.to_vec();
                slots.extend(player_slots);
                slots
            }
        };
        Some((container_id, slots, carried))
    }

    pub(in crate::server::level) async fn sync_menu_content(&mut self, entity_id: EntityId) {
        let Some((container_id, slots, carried)) = self.menu_slots(entity_id).await else {
            return;
        };
        let state_id = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .and_then(|p| p.open_menu.as_mut())
            .map(|m| m.next_state_id())
            .unwrap_or(1);
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_CONTAINER_SET_CONTENT,
            encode_container_set_content(container_id, state_id, &slots, &carried),
        );
        self.send_to(entity_id, pkt);
    }

    /// Checks whether the player's currently open menu is still valid (Paper `stillValid`).
    pub(in crate::server::level) async fn is_menu_still_valid(&self, entity_id: EntityId) -> bool {
        let Some(entity) = self.entities.get(&entity_id) else {
            return false;
        };
        if entity
            .living
            .as_ref()
            .is_some_and(|l| l.dead || l.health <= 0.0)
        {
            return false;
        }
        let Some(player) = entity.player.as_ref() else {
            return false;
        };
        if player.game_mode == GameMode::Spectator {
            return false;
        }
        let Some(menu) = player.open_menu.as_ref() else {
            return false;
        };
        let ppos = entity.transform.position;
        let dim = &entity.dimension;

        if let OpenMenuKind::Merchant { villager_id, .. } = menu.kind {
            let Some(villager) = self.entities.get(&villager_id) else {
                return false;
            };
            if villager.dimension != *dim
                || villager
                    .living
                    .as_ref()
                    .is_some_and(|l| l.dead || l.health <= 0.0)
            {
                return false;
            }
            return ppos.distance_squared(villager.transform.position) <= MENU_STILL_VALID_DIST_SQ;
        }

        let Some(pos) = menu.block_pos() else {
            return true;
        };
        let center = Vec3::new(
            f64::from(pos.x) + 0.5,
            f64::from(pos.y) + 0.5,
            f64::from(pos.z) + 0.5,
        );
        if ppos.distance_squared(center) > MENU_STILL_VALID_DIST_SQ {
            return false;
        }
        let state = self.get_world_block_in(dim, pos).await;
        let Some(block_name) = GameRegistries::global().block_name_from_state(state) else {
            return false;
        };
        match &menu.kind {
            OpenMenuKind::CraftingTable { .. } => block_name == "minecraft:crafting_table",
            OpenMenuKind::Chest { .. } => {
                matches!(
                    block_name.as_str(),
                    "minecraft:chest" | "minecraft:trapped_chest" | "minecraft:barrel"
                ) || block_name.ends_with("shulker_box")
            }
            OpenMenuKind::Dispenser { is_dropper, .. } => {
                if *is_dropper {
                    block_name == "minecraft:dropper"
                } else {
                    block_name == "minecraft:dispenser"
                }
            }
            OpenMenuKind::Furnace { .. } => matches!(
                block_name.as_str(),
                "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker"
            ),
            OpenMenuKind::Enchanting { .. } => block_name == "minecraft:enchanting_table",
            OpenMenuKind::Anvil { .. } => matches!(
                block_name.as_str(),
                "minecraft:anvil" | "minecraft:chipped_anvil" | "minecraft:damaged_anvil"
            ),
            OpenMenuKind::BrewingStand { .. } => block_name == "minecraft:brewing_stand",
            OpenMenuKind::Stonecutter { .. } => block_name == "minecraft:stonecutter",
            OpenMenuKind::Smithing { .. } => block_name == "minecraft:smithing_table",
            OpenMenuKind::Grindstone { .. } => block_name == "minecraft:grindstone",
            OpenMenuKind::EnderChest { .. } => block_name == "minecraft:ender_chest",
            OpenMenuKind::Beacon { .. } => block_name == "minecraft:beacon",
            OpenMenuKind::Merchant { .. } => true,
        }
    }

    /// Periodic per-tick `stillValid` check for all players with open menus (Paper `ServerPlayer.tick`).
    pub(in crate::server::level) async fn tick_open_menus(&mut self) {
        let open_players: Vec<EntityId> = self
            .entities
            .values()
            .filter(|e| e.player.as_ref().is_some_and(|p| p.open_menu.is_some()))
            .map(|e| e.id)
            .collect();
        for pid in open_players {
            if !self.is_menu_still_valid(pid).await {
                self.force_close_container(pid).await;
            }
        }
    }

    pub(in crate::server::level) async fn handle_menu_container_click(
        &mut self,
        entity_id: EntityId,
        container_id: i32,
        slot: i16,
        button: u8,
        mode: u8,
        state_desynced: bool,
    ) -> bool {
        let Some((menu_snapshot, creative, mut offhand)) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| {
                let m = p.open_menu.clone()?;
                Some((
                    m,
                    p.game_mode == GameMode::Creative,
                    p.inventory.get(crate::entity::OFFHAND_SLOT).clone(),
                ))
            })
        else {
            return false;
        };
        if menu_snapshot.container_id != container_id {
            return false;
        }
        let Some((_, mut slots, mut carried)) = self.menu_slots(entity_id).await else {
            return false;
        };
        let mut drag = menu_snapshot.drag.clone();
        let policies = menu_snapshot.slot_policies();
        let dim = self.player_dimension(entity_id);

        match &menu_snapshot.kind {
            OpenMenuKind::CraftingTable { .. } => {
                let player_start = 10;
                if slot == 0 {
                    if drag.status != 0 {
                        drag.reset();
                        self.store_menu_drag(entity_id, drag);
                        self.sync_menu_content(entity_id).await;
                        return true;
                    }
                    let result = slots[0].clone();
                    if result.is_empty() {
                        if state_desynced {
                            self.sync_menu_content(entity_id).await;
                        }
                        return true;
                    }
                    let mut dropped = ItemStack::empty();
                    let mut offhand_changed = false;
                    if mode == crate::entity::click_type::QUICK_MOVE {
                        let mut crafted_any = false;
                        for _ in 0..256 {
                            let result = slots[0].clone();
                            if result.is_empty() || !self.craft_event_allowed(entity_id, &result) {
                                break;
                            }
                            let mut remaining = result.clone();
                            let mut dummy_changed = Vec::new();
                            let mut trial_slots = slots.clone();
                            move_item_stack_to(
                                &mut trial_slots,
                                &policies,
                                &mut remaining,
                                player_start,
                                slots.len(),
                                true,
                                &mut dummy_changed,
                            );
                            if !remaining.is_empty() {
                                break;
                            }
                            slots = trial_slots;
                            consume_crafting_grid(&mut slots[1..10]);
                            let grid = slots[1..10].to_vec();
                            slots[0] = self.crafting_result(&grid, 3);
                            crafted_any = true;
                        }
                        if crafted_any {
                            self.write_menu_back(
                                entity_id,
                                &menu_snapshot,
                                &slots,
                                carried,
                                offhand,
                                drag,
                                &dim,
                            )
                            .await;
                            self.sync_menu_content(entity_id).await;
                            self.broadcast_player_equipment(entity_id);
                        } else if state_desynced {
                            self.sync_menu_content(entity_id).await;
                        }
                        return true;
                    } else if mode == crate::entity::click_type::SWAP
                        && (button <= 8 || button == 40)
                    {
                        if self.craft_event_allowed(entity_id, &result) {
                            if button == 40 {
                                if offhand.is_empty() {
                                    offhand = result;
                                    offhand_changed = true;
                                    consume_crafting_grid(&mut slots[1..10]);
                                }
                            } else {
                                let hotbar_idx = player_start + 27 + usize::from(button);
                                if hotbar_idx < slots.len() && slots[hotbar_idx].is_empty() {
                                    slots[hotbar_idx] = result;
                                    consume_crafting_grid(&mut slots[1..10]);
                                }
                            }
                        }
                    } else if mode == crate::entity::click_type::THROW {
                        if carried.is_empty() && self.craft_event_allowed(entity_id, &result) {
                            dropped = result;
                            consume_crafting_grid(&mut slots[1..10]);
                        }
                    } else if mode == crate::entity::click_type::PICKUP
                        && (button == 0 || button == 1)
                        && self.craft_event_allowed(entity_id, &result)
                    {
                        let can_take = carried.is_empty()
                            || (carried.can_stack_with(&result)
                                && carried.count + result.count <= carried.max_stack_size());
                        if can_take {
                            if carried.is_empty() {
                                carried = result.clone();
                            } else {
                                carried.count += result.count;
                            }
                            consume_crafting_grid(&mut slots[1..10]);
                        }
                    }
                    let grid = slots[1..10].to_vec();
                    slots[0] = self.crafting_result(&grid, 3);
                    self.write_menu_back(
                        entity_id,
                        &menu_snapshot,
                        &slots,
                        carried,
                        offhand,
                        drag,
                        &dim,
                    )
                    .await;
                    if !dropped.is_empty() {
                        let pos = self.player_pos(entity_id);
                        self.spawn_item_entity_in(
                            &dim,
                            dropped,
                            pos,
                            super::super::PLAYER_DROP_PICKUP_DELAY,
                        );
                    }
                    self.sync_menu_content(entity_id).await;
                    if offhand_changed {
                        self.send_offhand_slot(entity_id);
                    }
                    self.broadcast_player_equipment(entity_id);
                    return true;
                }
                let outcome = click_menu_slots(
                    &mut slots,
                    Some(&mut offhand),
                    &mut carried,
                    &mut drag,
                    i32::from(slot),
                    button,
                    mode,
                    creative,
                    1,
                    10,
                    player_start,
                    &policies,
                );
                if outcome.changed.iter().any(|i| (1..10).contains(i)) {
                    let grid = slots[1..10].to_vec();
                    slots[0] = self.crafting_result(&grid, 3);
                }
                self.write_menu_back(
                    entity_id,
                    &menu_snapshot,
                    &slots,
                    carried,
                    offhand,
                    drag,
                    &dim,
                )
                .await;
                if !outcome.dropped.is_empty() {
                    let pos = self.player_pos(entity_id);
                    self.spawn_item_entity_in(
                        &dim,
                        outcome.dropped,
                        pos,
                        super::super::PLAYER_DROP_PICKUP_DELAY,
                    );
                }
                self.sync_menu_content(entity_id).await;
                if outcome.offhand_changed {
                    self.send_offhand_slot(entity_id);
                }
                self.broadcast_player_equipment(entity_id);
                return true;
            }
            OpenMenuKind::Chest { .. } | OpenMenuKind::Dispenser { .. } => {
                let container_size = menu_snapshot.container_slot_count();
                let outcome = click_menu_slots(
                    &mut slots,
                    Some(&mut offhand),
                    &mut carried,
                    &mut drag,
                    i32::from(slot),
                    button,
                    mode,
                    creative,
                    0,
                    container_size,
                    container_size,
                    &policies,
                );
                self.write_menu_back(
                    entity_id,
                    &menu_snapshot,
                    &slots,
                    carried.clone(),
                    offhand,
                    drag,
                    &dim,
                )
                .await;
                self.sync_block_menu_after_click(
                    entity_id,
                    &menu_snapshot,
                    &slots,
                    &carried,
                    &outcome,
                    state_desynced,
                )
                .await;
                if !outcome.dropped.is_empty() {
                    let pos = self.player_pos(entity_id);
                    self.spawn_item_entity_in(
                        &dim,
                        outcome.dropped,
                        pos,
                        super::super::PLAYER_DROP_PICKUP_DELAY,
                    );
                }
                return true;
            }
            OpenMenuKind::Furnace { .. } => {
                let output_before = slots.get(2).map(|s| s.count).unwrap_or(0);
                let outcome = click_menu_slots(
                    &mut slots,
                    Some(&mut offhand),
                    &mut carried,
                    &mut drag,
                    i32::from(slot),
                    button,
                    mode,
                    creative,
                    0,
                    2,
                    3,
                    &policies,
                );
                let output_after = slots.get(2).map(|s| s.count).unwrap_or(0);
                let taken_output = output_before.saturating_sub(output_after);
                self.write_menu_back(
                    entity_id,
                    &menu_snapshot,
                    &slots,
                    carried.clone(),
                    offhand,
                    drag,
                    &dim,
                )
                .await;
                if let OpenMenuKind::Furnace { pos, .. } = menu_snapshot.kind {
                    self.mark_furnace_active(&dim, pos);
                }
                if taken_output > 0 {
                    let ppos = self.player_pos(entity_id);
                    self.spawn_experience_orbs(&dim, ppos, i32::from(taken_output));
                }
                self.sync_block_menu_after_click(
                    entity_id,
                    &menu_snapshot,
                    &slots,
                    &carried,
                    &outcome,
                    state_desynced,
                )
                .await;
                if !outcome.dropped.is_empty() {
                    let pos = self.player_pos(entity_id);
                    self.spawn_item_entity_in(
                        &dim,
                        outcome.dropped,
                        pos,
                        super::super::PLAYER_DROP_PICKUP_DELAY,
                    );
                }
                return true;
            }
            OpenMenuKind::Enchanting { pos, seed, .. } => {
                let pos = *pos;
                let seed = *seed;
                let outcome = click_menu_slots(
                    &mut slots,
                    Some(&mut offhand),
                    &mut carried,
                    &mut drag,
                    i32::from(slot),
                    button,
                    mode,
                    creative,
                    0,
                    2,
                    2,
                    &policies,
                );
                self.write_menu_back(
                    entity_id,
                    &menu_snapshot,
                    &slots,
                    carried,
                    offhand,
                    drag,
                    &dim,
                )
                .await;
                if outcome.changed.iter().any(|&i| i == 0 || i == 1) {
                    let costs = if slots[0].is_empty() {
                        [0; 3]
                    } else {
                        self.enchanting_costs(&dim, pos, seed).await
                    };
                    if let Some(OpenMenuKind::Enchanting { costs: c, .. }) = self
                        .entities
                        .get_mut(&entity_id)
                        .and_then(|e| e.player.as_mut())
                        .and_then(|p| p.open_menu.as_mut())
                        .map(|m| &mut m.kind)
                    {
                        *c = costs;
                    }
                    self.send_enchanting_data(entity_id, container_id, costs, seed);
                }
                self.sync_menu_content(entity_id).await;
                if outcome.offhand_changed {
                    self.send_offhand_slot(entity_id);
                }
                if !outcome.dropped.is_empty() {
                    let pos = self.player_pos(entity_id);
                    self.spawn_item_entity_in(
                        &dim,
                        outcome.dropped,
                        pos,
                        super::super::PLAYER_DROP_PICKUP_DELAY,
                    );
                }
                return true;
            }
            _ => {
                let (dropped, offhand_changed) = self
                    .handle_workstation_menu_click(
                        entity_id,
                        &menu_snapshot,
                        slots,
                        carried,
                        offhand,
                        drag,
                        &policies,
                        slot,
                        button,
                        mode,
                        creative,
                    )
                    .await;
                self.sync_menu_content(entity_id).await;
                if offhand_changed {
                    self.send_offhand_slot(entity_id);
                }
                if !dropped.is_empty() {
                    let pos = self.player_pos(entity_id);
                    self.spawn_item_entity_in(
                        &dim,
                        dropped,
                        pos,
                        super::super::PLAYER_DROP_PICKUP_DELAY,
                    );
                }
                return true;
            }
        }
    }

    fn store_menu_drag(&mut self, entity_id: EntityId, drag: crate::entity::menu::DragState) {
        if let Some(menu) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .and_then(|p| p.open_menu.as_mut())
        {
            menu.drag = drag;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_menu_back(
        &mut self,
        entity_id: EntityId,
        menu: &OpenMenu,
        slots: &[ItemStack],
        carried: ItemStack,
        offhand: ItemStack,
        drag: crate::entity::menu::DragState,
        dim: &str,
    ) {
        self.store_menu_drag(entity_id, drag);
        if let Some(p) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            p.inventory.set(crate::entity::OFFHAND_SLOT, offhand);
        }

        match &menu.kind {
            OpenMenuKind::CraftingTable { .. } => {
                let mut grid: [ItemStack; 9] = std::array::from_fn(|_| ItemStack::empty());
                for (i, cell) in grid.iter_mut().enumerate() {
                    *cell = slots[1 + i].clone();
                }
                if let Some(p) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                    && let Some(OpenMenu {
                        kind:
                            OpenMenuKind::CraftingTable {
                                grid: g, result, ..
                            },
                        ..
                    }) = p.open_menu.as_mut()
                {
                    *g = grid;
                    *result = slots[0].clone();
                }
                self.write_player_slots(entity_id, &slots[10..46], carried);
            }
            OpenMenuKind::Chest {
                pos,
                double_partner,
            } => {
                let chest_size = menu.chest_slots();
                let mut items1 = BTreeMap::new();
                for i in 0..27.min(chest_size) {
                    if !slots[i].is_empty() {
                        items1.insert(i as u8, slots[i].clone());
                    }
                }
                self.write_block_entity(dim, *pos, BlockEntity::Chest { items: items1 })
                    .await;
                if let Some(partner) = double_partner {
                    let mut items2 = BTreeMap::new();
                    for i in 27..chest_size {
                        if !slots[i].is_empty() {
                            items2.insert((i - 27) as u8, slots[i].clone());
                        }
                    }
                    self.write_block_entity(dim, *partner, BlockEntity::Chest { items: items2 })
                        .await;
                }
                self.write_player_slots(entity_id, &slots[chest_size..chest_size + 36], carried);
            }
            OpenMenuKind::Dispenser { pos, .. } => {
                let mut items = BTreeMap::new();
                for i in 0..9 {
                    if !slots[i].is_empty() {
                        items.insert(i as u8, slots[i].clone());
                    }
                }
                self.write_block_entity(dim, *pos, BlockEntity::Chest { items })
                    .await;
                self.write_player_slots(entity_id, &slots[9..45], carried);
            }
            OpenMenuKind::Furnace { pos, .. } => {
                let mut items = [ItemStack::empty(), ItemStack::empty(), ItemStack::empty()];
                for (i, item) in items.iter_mut().enumerate() {
                    *item = slots[i].clone();
                }
                let existing = self.read_block_entity(dim, *pos).await;
                let be = match existing {
                    Some(BlockEntity::Furnace {
                        burn_time,
                        cook_time,
                        ..
                    }) => BlockEntity::Furnace {
                        burn_time,
                        cook_time,
                        items,
                    },
                    _ => BlockEntity::Furnace {
                        burn_time: 0,
                        cook_time: 0,
                        items,
                    },
                };
                self.write_block_entity(dim, *pos, be).await;
                self.write_player_slots(entity_id, &slots[3..39], carried);
            }
            OpenMenuKind::Enchanting { .. } => {
                let items = [slots[0].clone(), slots[1].clone()];
                if let Some(p) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                    && let Some(OpenMenu {
                        kind: OpenMenuKind::Enchanting { lapis_and_item, .. },
                        ..
                    }) = p.open_menu.as_mut()
                {
                    *lapis_and_item = items;
                }
                self.write_player_slots(entity_id, &slots[2..38], carried);
            }
            _ => {}
        }
    }

    /// Synchronizes block-backed menus (`Chest`, `Dispenser`, `Furnace`) after a click:
    /// - Clicking player receives either full `ContainerSetContent` (if `state_desynced`) or
    ///   incremented `ContainerSetSlot` for all changed slots + `SetCursorItem` for `carried`.
    /// - Other viewers of the same block ONLY receive `ContainerSetSlot` for container-owned
    ///   slots (`idx < container_slot_count`), each using their own menu's incremented `state_id`.
    async fn sync_block_menu_after_click(
        &mut self,
        actor_id: EntityId,
        menu: &OpenMenu,
        slots: &[ItemStack],
        carried: &ItemStack,
        outcome: &ClickOutcome,
        state_desynced: bool,
    ) {
        let container_slots = menu.container_slot_count();

        // 1. Sync clicking player
        if state_desynced {
            self.sync_menu_content(actor_id).await;
        } else {
            for &idx in &outcome.changed {
                if let Some(stack) = slots.get(idx) {
                    let state_id = self
                        .entities
                        .get_mut(&actor_id)
                        .and_then(|e| e.player.as_mut())
                        .and_then(|p| p.open_menu.as_mut())
                        .map(|m| m.next_state_id())
                        .unwrap_or(1);
                    let pkt = OutboundPacket::new(
                        ids::PLAY_CB_CONTAINER_SET_SLOT,
                        encode_container_set_slot(menu.container_id, state_id, idx as i16, stack),
                    );
                    self.send_to(actor_id, pkt);
                }
            }
            self.send_to(
                actor_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_CURSOR_ITEM,
                    encode_set_cursor_item(carried),
                ),
            );
        }
        if outcome.offhand_changed {
            self.send_offhand_slot(actor_id);
        }

        // 2. Sync OTHER viewers ONLY for container-owned slots (never leak actor's inventory!)
        let Some(pos) = menu.block_pos() else {
            return;
        };
        let dim = self.player_dimension(actor_id);
        let viewers = self.viewer_container_ids(&dim, pos).await;
        for (viewer_id, container_id) in viewers {
            if viewer_id == actor_id {
                continue;
            }
            for &idx in &outcome.changed {
                if idx >= container_slots {
                    continue;
                }
                if let Some(stack) = slots.get(idx) {
                    let state_id = self
                        .entities
                        .get_mut(&viewer_id)
                        .and_then(|e| e.player.as_mut())
                        .and_then(|p| p.open_menu.as_mut())
                        .map(|m| m.next_state_id())
                        .unwrap_or(1);
                    let pkt = OutboundPacket::new(
                        ids::PLAY_CB_CONTAINER_SET_SLOT,
                        encode_container_set_slot(container_id, state_id, idx as i16, stack),
                    );
                    self.send_to(viewer_id, pkt);
                }
            }
        }
    }

    /// Handles client-initiated `ServerboundContainerClosePacket`.
    /// Does NOT echo `ClientboundContainerClosePacket` back (matches Paper `doCloseContainer`).
    pub(in crate::server::level) async fn handle_container_close(
        &mut self,
        entity_id: EntityId,
        container_id: i32,
    ) {
        if container_id == 0 {
            self.close_player_inventory(entity_id);
            return;
        }
        let matches = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| p.open_menu.as_ref())
            .is_some_and(|m| m.container_id == container_id);
        if matches {
            self.close_open_menu_inner(entity_id, false).await;
        }
    }

    /// Server-initiated forced close (`ClientboundContainerClosePacket` + item return).
    /// Matches Paper `ServerPlayer.closeContainer()`.
    pub(in crate::server::level) async fn force_close_container(&mut self, entity_id: EntityId) {
        let has_open_menu = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .is_some_and(|p| p.open_menu.is_some());
        if has_open_menu {
            self.close_open_menu_inner(entity_id, true).await;
        } else {
            self.close_player_inventory(entity_id);
        }
    }

    fn close_player_inventory(&mut self, entity_id: EntityId) {
        let mut leftovers = Vec::new();
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            player.inventory.drag.reset();
            let carried = std::mem::take(&mut player.inventory.carried);
            if !carried.is_empty() {
                let rem = player.inventory.add_item(carried);
                if !rem.is_empty() {
                    leftovers.push(rem);
                }
            }
            // Clear 2x2 crafting output (slot 0) and return crafting grid (slots 1..=4).
            player.inventory.set(0, ItemStack::empty());
            for cell in 1..=4 {
                let stack = player.inventory.get(cell).clone();
                if !stack.is_empty() {
                    player.inventory.set(cell, ItemStack::empty());
                    let rem = player.inventory.add_item(stack);
                    if !rem.is_empty() {
                        leftovers.push(rem);
                    }
                }
            }
        }
        let drop_pos = self.player_pos(entity_id);
        let dim = self.player_dimension(entity_id);
        for stack in leftovers {
            self.spawn_item_entity_in(
                &dim,
                stack,
                drop_pos,
                super::super::PLAYER_DROP_PICKUP_DELAY,
            );
        }
        self.sync_inventory(entity_id);
    }

    async fn close_open_menu_inner(&mut self, entity_id: EntityId, send_close_packet: bool) {
        let Some(menu) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .and_then(|p| p.open_menu.take())
        else {
            return;
        };
        let container_id = menu.container_id;
        let dim = self.player_dimension(entity_id);
        let close_pos = match &menu.kind {
            OpenMenuKind::Chest { pos, .. } => Some(*pos),
            _ => None,
        };
        self.return_menu_items(entity_id, menu);
        self.sync_inventory(entity_id);
        let mut ev = InventoryCloseEvent {
            entity_id,
            container_id,
        };
        self.events.dispatch(&mut ev);
        if send_close_packet {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_CONTAINER_CLOSE,
                    encode_container_close(container_id),
                ),
            );
        }
        if let Some(pos) = close_pos {
            let count = self.chest_viewer_count(&dim, pos).await;
            let state = self.get_world_block_in(&dim, pos).await;
            let name = GameRegistries::global().block_name_from_state(state);
            if matches!(
                name.as_deref(),
                Some("minecraft:chest" | "minecraft:trapped_chest")
            ) {
                self.broadcast_chest_event(&dim, pos, count).await;
            }
        }
    }

    pub(in crate::server::level) fn return_menu_items(
        &mut self,
        entity_id: EntityId,
        menu: OpenMenu,
    ) {
        let mut to_return = Vec::new();
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            player.inventory.drag.reset();
            // Always return carried cursor item first (Paper AbstractContainerMenu.removed / SPIGOT-4556).
            let carried = std::mem::take(&mut player.inventory.carried);
            if !carried.is_empty() {
                to_return.push(carried);
            }
        } else {
            return;
        }

        match menu.kind {
            OpenMenuKind::CraftingTable { grid, .. } => {
                to_return.extend(grid.into_iter().filter(|s| !s.is_empty()));
            }
            OpenMenuKind::Enchanting { lapis_and_item, .. } => {
                to_return.extend(lapis_and_item.into_iter().filter(|s| !s.is_empty()));
            }
            OpenMenuKind::Anvil { slots, .. }
            | OpenMenuKind::Grindstone { slots, .. }
            | OpenMenuKind::Merchant { slots, .. } => {
                // Input slots 0..2 only (slot 2 is virtual output).
                for stack in slots.into_iter().take(2) {
                    if !stack.is_empty() {
                        to_return.push(stack);
                    }
                }
            }
            OpenMenuKind::Stonecutter { slots, .. } => {
                if !slots[0].is_empty() {
                    to_return.push(slots[0].clone());
                }
            }
            OpenMenuKind::Smithing { slots, .. } => {
                for stack in slots.into_iter().take(3) {
                    if !stack.is_empty() {
                        to_return.push(stack);
                    }
                }
            }
            OpenMenuKind::Beacon { payment, .. } => {
                if !payment.is_empty() {
                    to_return.push(payment);
                }
            }
            OpenMenuKind::Chest { .. }
            | OpenMenuKind::Dispenser { .. }
            | OpenMenuKind::Furnace { .. }
            | OpenMenuKind::BrewingStand { .. }
            | OpenMenuKind::EnderChest { .. } => {}
        }

        let mut leftovers = Vec::new();
        let is_dead = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.living.as_ref())
            .is_some_and(|l| l.dead || l.health <= 0.0);

        if is_dead {
            leftovers = to_return;
        } else if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            for stack in to_return {
                let rem = player.inventory.add_item(stack);
                if !rem.is_empty() {
                    leftovers.push(rem);
                }
            }
        }

        let drop_pos = self.player_pos(entity_id);
        let dim = self.player_dimension(entity_id);
        for stack in leftovers {
            self.spawn_item_entity_in(
                &dim,
                stack,
                drop_pos,
                super::super::PLAYER_DROP_PICKUP_DELAY,
            );
        }
    }

    pub(in crate::server::level) async fn close_block_viewers(&mut self, dim: &str, pos: BlockPos) {
        let viewers = self.viewer_container_ids(dim, pos).await;
        for (viewer_id, _container_id) in viewers {
            self.force_close_container(viewer_id).await;
        }
    }
}
