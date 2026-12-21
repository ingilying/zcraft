#![allow(
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::needless_range_loop,
    clippy::type_complexity
)]
//! Container menu open/click/close/sync handling (chests, double chests, workbenches, furnaces, enchanting).

use std::collections::BTreeMap;

use crate::api::{InventoryCloseEvent, InventoryOpenEvent};
use crate::core::{BlockPos, GameRegistries, GameplayTables};
use crate::entity::menu::{OpenMenu, OpenMenuKind, click_menu_slots, consume_crafting_grid};
use crate::entity::{EntityId, ItemStack};
use crate::protocol::packets::{
    encode_container_close, encode_container_set_content, encode_container_set_slot,
    encode_open_screen, ids,
};
use crate::world::block_entity::BlockEntity;

use super::super::{OutboundPacket, ServerLevel};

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
            "minecraft:barrel" | "minecraft:dispenser" | "minecraft:dropper" => {
                OpenMenuKind::Chest {
                    pos,
                    double_partner: None,
                }
            }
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
        let menu = OpenMenu {
            container_id,
            kind: menu_kind,
        };
        let menu_type_id = menu.menu_type_id();
        let title = menu.title();
        let is_chest = matches!(menu.kind, OpenMenuKind::Chest { .. });
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            if let Some(previous) = player.open_menu.replace(menu) {
                self.return_menu_items(entity_id, previous);
            }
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
            .map(|p| p.inventory.next_state_id())
            .unwrap_or(1);
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_CONTAINER_SET_CONTENT,
            encode_container_set_content(container_id, state_id, &slots, &carried),
        );
        self.send_to(entity_id, pkt);
    }

    pub(in crate::server::level) async fn handle_menu_container_click(
        &mut self,
        entity_id: EntityId,
        container_id: i32,
        slot: i16,
        button: u8,
        mode: u8,
    ) -> bool {
        let Some(menu_snapshot) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| p.open_menu.clone())
        else {
            return false;
        };
        if menu_snapshot.container_id != container_id {
            return false;
        }
        let Some((_, mut slots, mut carried)) = self.menu_slots(entity_id).await else {
            return false;
        };
        let dim = self.player_dimension(entity_id);
        match &menu_snapshot.kind {
            OpenMenuKind::CraftingTable { .. } => {
                let player_start = 10;
                if slot == 0 {
                    let result = slots[0].clone();
                    if result.is_empty() {
                        return true;
                    }
                    if mode == crate::entity::click_type::QUICK_MOVE {
                        let mut crafted_any = false;
                        for _ in 0..256 {
                            let result = slots[0].clone();
                            if result.is_empty() || !self.craft_event_allowed(entity_id, &result) {
                                break;
                            }
                            // merge result into player section 10..
                            let mut remaining = result.clone();
                            for dst in player_start..slots.len() {
                                if slots[dst].can_stack_with(&remaining) {
                                    let space = slots[dst]
                                        .max_stack_size()
                                        .saturating_sub(slots[dst].count);
                                    let moved = space.min(remaining.count);
                                    slots[dst].count += moved;
                                    remaining.split(moved);
                                    if remaining.is_empty() {
                                        break;
                                    }
                                }
                            }
                            if !remaining.is_empty() {
                                for dst in player_start..slots.len() {
                                    if slots[dst].is_empty() {
                                        slots[dst] = remaining;
                                        remaining = ItemStack::empty();
                                        break;
                                    }
                                }
                            }
                            if !remaining.is_empty() {
                                break;
                            }
                            consume_crafting_grid(&mut slots[1..10]);
                            let grid = slots[1..10].to_vec();
                            slots[0] = self.crafting_result(&grid, 3);
                            crafted_any = true;
                        }
                        if crafted_any {
                            self.write_menu_back(entity_id, &menu_snapshot, &slots, carried, &dim)
                                .await;
                            self.sync_menu_content(entity_id).await;
                            self.broadcast_player_equipment(entity_id);
                        }
                        return true;
                    }
                    if self.craft_event_allowed(entity_id, &result) {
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
                        let grid = slots[1..10].to_vec();
                        slots[0] = self.crafting_result(&grid, 3);
                        self.write_menu_back(entity_id, &menu_snapshot, &slots, carried, &dim)
                            .await;
                        self.sync_menu_content(entity_id).await;
                        self.broadcast_player_equipment(entity_id);
                    }
                    return true;
                }
                let (mut changed, drop) = click_menu_slots(
                    &mut slots,
                    &mut carried,
                    i32::from(slot),
                    button,
                    mode,
                    1,
                    10,
                    player_start,
                    &[0],
                );
                if changed.iter().any(|i| (1..10).contains(i)) {
                    let grid = slots[1..10].to_vec();
                    slots[0] = self.crafting_result(&grid, 3);
                    if !changed.contains(&0) {
                        changed.push(0);
                    }
                }
                let dropped = drop;
                let _ = &changed;
                self.write_menu_back(entity_id, &menu_snapshot, &slots, carried, &dim)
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
                self.broadcast_player_equipment(entity_id);
                return true;
            }
            OpenMenuKind::Chest { .. } => {
                let chest_size = menu_snapshot.chest_slots();
                let (changed, drop) = click_menu_slots(
                    &mut slots,
                    &mut carried,
                    i32::from(slot),
                    button,
                    mode,
                    0,
                    chest_size,
                    chest_size,
                    &[],
                );
                let dropped = drop;
                self.write_menu_back(entity_id, &menu_snapshot, &slots, carried.clone(), &dim)
                    .await;
                // Broadcast changed slots to every viewer of this chest.
                self.send_menu_slot_updates(&menu_snapshot, &slots, &changed)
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
                return true;
            }
            OpenMenuKind::Furnace { .. } => {
                let output_before = slots.get(2).map(|s| s.count).unwrap_or(0);
                let (changed, drop) = click_menu_slots(
                    &mut slots,
                    &mut carried,
                    i32::from(slot),
                    button,
                    mode,
                    0,
                    2,
                    3,
                    &[],
                );
                let output_after = slots.get(2).map(|s| s.count).unwrap_or(0);
                let taken_output = output_before.saturating_sub(output_after);
                let dropped = drop;
                self.write_menu_back(entity_id, &menu_snapshot, &slots, carried.clone(), &dim)
                    .await;
                if let OpenMenuKind::Furnace { pos, .. } = menu_snapshot.kind {
                    self.mark_furnace_active(&dim, pos);
                }
                if taken_output > 0 {
                    let ppos = self.player_pos(entity_id);
                    self.spawn_experience_orbs(&dim, ppos, i32::from(taken_output));
                }
                self.send_menu_slot_updates(&menu_snapshot, &slots, &changed)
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
                return true;
            }
            OpenMenuKind::Enchanting { .. } => {
                let (changed, drop) = click_menu_slots(
                    &mut slots,
                    &mut carried,
                    i32::from(slot),
                    button,
                    mode,
                    0,
                    2,
                    2,
                    &[],
                );
                let dropped = drop;
                self.write_menu_back(entity_id, &menu_snapshot, &slots, carried, &dim)
                    .await;
                self.sync_menu_content(entity_id).await;
                if !dropped.is_empty() {
                    let pos = self.player_pos(entity_id);
                    self.spawn_item_entity_in(
                        &dim,
                        dropped,
                        pos,
                        super::super::PLAYER_DROP_PICKUP_DELAY,
                    );
                }
                let _ = changed;
                return true;
            }
            _ => {
                self.handle_workstation_menu_click(
                    entity_id,
                    &menu_snapshot,
                    slots,
                    carried,
                    slot,
                    button,
                    mode,
                )
                .await;
                self.sync_menu_content(entity_id).await;
                return true;
            }
        }
    }

    async fn write_menu_back(
        &mut self,
        entity_id: EntityId,
        menu: &OpenMenu,
        slots: &[ItemStack],
        carried: ItemStack,
        dim: &str,
    ) {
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

    async fn send_menu_slot_updates(
        &self,
        menu: &OpenMenu,
        slots: &[ItemStack],
        changed: &[usize],
    ) {
        let pos = match &menu.kind {
            OpenMenuKind::Chest { pos, .. } | OpenMenuKind::Furnace { pos, .. } => *pos,
            _ => return,
        };
        let dim = self
            .entities
            .values()
            .find(|e| {
                e.player
                    .as_ref()
                    .and_then(|p| p.open_menu.as_ref())
                    .is_some_and(|m| m.container_id == menu.container_id)
            })
            .map(|e| e.dimension.clone())
            .unwrap_or_else(|| "minecraft:overworld".to_owned());
        let viewers = self.viewer_container_ids(&dim, pos).await;
        // state id is shared per player; use each viewer's current state id.
        for (viewer_id, container_id) in viewers {
            let state_id = self
                .entities
                .get(&viewer_id)
                .and_then(|e| e.player.as_ref())
                .map(|p| p.inventory.state_id_value())
                .unwrap_or(1);
            for &idx in changed {
                if let Some(stack) = slots.get(idx) {
                    let pkt = OutboundPacket::new(
                        ids::PLAY_CB_CONTAINER_SET_SLOT,
                        encode_container_set_slot(container_id, state_id, idx as i16, stack),
                    );
                    self.send_to(viewer_id, pkt);
                }
            }
        }
    }

    pub(in crate::server::level) async fn handle_container_close(
        &mut self,
        entity_id: EntityId,
        container_id: i32,
    ) {
        let Some(menu) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .and_then(|p| {
                if p.open_menu
                    .as_ref()
                    .is_some_and(|m| m.container_id == container_id)
                {
                    p.open_menu.take()
                } else {
                    None
                }
            })
        else {
            return;
        };
        let dim = self.player_dimension(entity_id);
        let close_pos = match &menu.kind {
            OpenMenuKind::Chest { pos, .. } | OpenMenuKind::Furnace { pos, .. } => Some(*pos),
            _ => None,
        };
        self.return_menu_items(entity_id, menu);
        self.sync_inventory(entity_id);
        let mut ev = InventoryCloseEvent {
            entity_id,
            container_id,
        };
        self.events.dispatch(&mut ev);
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_CONTAINER_CLOSE,
                encode_container_close(container_id),
            ),
        );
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
        let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        else {
            return;
        };
        let mut leftovers = Vec::new();
        match menu.kind {
            OpenMenuKind::CraftingTable { grid, .. } => {
                for stack in grid {
                    if stack.is_empty() {
                        continue;
                    }
                    let rem = player.inventory.add_item(stack);
                    if !rem.is_empty() {
                        leftovers.push(rem);
                    }
                }
            }
            OpenMenuKind::Enchanting { lapis_and_item, .. } => {
                for stack in lapis_and_item {
                    if stack.is_empty() {
                        continue;
                    }
                    let rem = player.inventory.add_item(stack);
                    if !rem.is_empty() {
                        leftovers.push(rem);
                    }
                }
            }
            _ => {}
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
        for (viewer_id, container_id) in viewers {
            self.handle_container_close(viewer_id, container_id).await;
        }
    }
}
