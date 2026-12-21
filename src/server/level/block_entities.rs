#![allow(
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::needless_range_loop,
    clippy::manual_is_multiple_of,
    clippy::type_complexity
)]
//! Block-entity backed menus, shared chests, 20 TPS furnaces and signs (Phase 5 Step 6).

use std::collections::BTreeMap;

use crate::api::{CraftItemEvent, InventoryCloseEvent, InventoryOpenEvent};
use crate::core::{BlockPos, BlockStateTable, GameRegistries, GameplayTables};
use crate::entity::menu::{OpenMenu, OpenMenuKind, click_menu_slots, consume_crafting_grid};
use crate::entity::{EntityId, ItemStack};
use crate::protocol::packets::{
    encode_block_entity_data, encode_block_event, encode_container_close,
    encode_container_set_content, encode_container_set_data, encode_container_set_slot,
    encode_open_screen, ids,
};
use crate::world::block_entity::BlockEntity;

use super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    async fn read_block_entity(&self, dim: &str, pos: BlockPos) -> Option<BlockEntity> {
        let chunks = self.chunks_for_dimension(dim);
        let handle = chunks.get_or_load_chunk(pos.chunk_pos()).await.ok()?;
        let chunk = handle.read().await;
        chunk.block_entity(pos).cloned()
    }

    async fn write_block_entity(&self, dim: &str, pos: BlockPos, be: BlockEntity) {
        let chunks = self.chunks_for_dimension(dim);
        if let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await {
            let mut chunk = handle.write().await;
            chunk.set_block_entity(pos, be);
        }
    }

    pub(super) fn player_dimension(&self, entity_id: EntityId) -> String {
        self.entities
            .get(&entity_id)
            .map(|e| e.dimension.clone())
            .unwrap_or_else(|| "minecraft:overworld".to_owned())
    }

    pub(super) fn player_pos(&self, entity_id: EntityId) -> crate::core::Vec3 {
        self.entities
            .get(&entity_id)
            .map(|e| e.transform.position)
            .unwrap_or(crate::server::level::SPAWN_POS)
    }

    fn alloc_container_id(&mut self, entity_id: EntityId) -> i32 {
        let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        else {
            return 0;
        };
        let id = i32::from(player.next_container_id.max(1));
        player.next_container_id = if id >= 100 { 1 } else { (id + 1) as u8 };
        id
    }

    fn player_inventory_slots(&self, entity_id: EntityId) -> (Vec<ItemStack>, ItemStack) {
        let Some(player) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
        else {
            return (vec![ItemStack::empty(); 36], ItemStack::empty());
        };
        let slots = player.inventory.slots();
        let player_slots = slots[9..45].to_vec();
        (player_slots, player.inventory.carried.clone())
    }

    fn write_player_slots(&mut self, entity_id: EntityId, slots: &[ItemStack], carried: ItemStack) {
        let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        else {
            return;
        };
        for (i, stack) in slots.iter().take(36).enumerate() {
            player.inventory.set(9 + i, stack.clone());
        }
        player.inventory.carried = carried;
    }

    fn crafting_result(&self, grid: &[ItemStack], size: usize) -> ItemStack {
        let names: Vec<Option<String>> = grid
            .iter()
            .take(size * size)
            .map(|stack| {
                if stack.is_empty() {
                    None
                } else {
                    GameRegistries::global()
                        .items
                        .get_key_by_id(stack.item_id)
                        .map(ToString::to_string)
                }
            })
            .collect();
        let refs: Vec<Option<&str>> = names.iter().map(|n| n.as_deref()).collect();
        self.gameplay_data
            .recipes
            .match_crafting(size, size, &refs, &self.gameplay_data.tags)
            .unwrap_or_default()
    }

    pub(super) fn recompute_player_crafting(&mut self, entity_id: EntityId) {
        let Some(grid) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .map(|p| {
                vec![
                    p.inventory.get(1).clone(),
                    p.inventory.get(2).clone(),
                    p.inventory.get(3).clone(),
                    p.inventory.get(4).clone(),
                ]
            })
        else {
            return;
        };
        let result = self.crafting_result(&grid, 2);
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            player.inventory.set(0, result);
        }
    }

    pub(super) fn craft_event_allowed(&mut self, entity_id: EntityId, result: &ItemStack) -> bool {
        let mut ev = CraftItemEvent {
            entity_id,
            result: result.clone(),
            cancelled: false,
        };
        self.events.dispatch(&mut ev);
        !ev.cancelled
    }

    async fn viewer_container_ids(&self, dim: &str, pos: BlockPos) -> Vec<(EntityId, i32)> {
        let mut out = Vec::new();
        for (&id, entity) in &self.entities {
            let Some(player) = entity.player.as_ref() else {
                continue;
            };
            let Some(menu) = player.open_menu.as_ref() else {
                continue;
            };
            if entity.dimension != dim {
                continue;
            }
            if let OpenMenuKind::Chest {
                pos: chest_pos,
                double_partner,
            } = &menu.kind
            {
                let matches = *chest_pos == pos || *double_partner == Some(pos);
                if matches {
                    out.push((id, menu.container_id));
                }
            } else if let OpenMenuKind::Furnace { pos: fp, .. } = &menu.kind
                && *fp == pos
            {
                out.push((id, menu.container_id));
            } else if let OpenMenuKind::CraftingTable { pos: cp, .. }
            | OpenMenuKind::Enchanting { pos: cp, .. } = &menu.kind
                && *cp == pos
            {
                out.push((id, menu.container_id));
            }
        }
        out
    }

    async fn chest_viewer_count(&self, dim: &str, pos: BlockPos) -> u8 {
        let mut count = 0u8;
        for (&id, entity) in &self.entities {
            let Some(player) = entity.player.as_ref() else {
                continue;
            };
            let Some(menu) = player.open_menu.as_ref() else {
                continue;
            };
            if entity.dimension != dim {
                continue;
            }
            if let OpenMenuKind::Chest {
                pos: chest_pos,
                double_partner,
            } = &menu.kind
                && (*chest_pos == pos || *double_partner == Some(pos))
            {
                count = count.saturating_add(1);
            }
            let _ = id;
        }
        count
    }

    async fn broadcast_chest_event(&mut self, dim: &str, pos: BlockPos, viewers: u8) {
        let regs = GameRegistries::global();
        let block_id = regs.block_id("minecraft:chest").unwrap_or(0) as i32;
        self.broadcast_chunk_in_dimension(
            dim,
            pos.chunk_pos(),
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_EVENT,
                encode_block_event(pos, 1, viewers, block_id),
            ),
        );
    }

    /// Resolves canonical `(primary_pos, Option<partner_pos>)` for a chest so clicking either
    /// half of a double chest always exposes the same 54-slot order (`right` half = `0..27`,
    /// `left` half = `27..54`), and single / mismatched chests never pair accidentally.
    pub(super) async fn resolve_chest_halves(
        &self,
        dim: &str,
        pos: BlockPos,
        block_name: &str,
    ) -> (BlockPos, Option<BlockPos>) {
        let state = self.get_world_block_in(dim, pos).await;
        let table = BlockStateTable::global();
        let props = table.properties(state);
        let facing = props
            .iter()
            .find(|(k, _)| k == "facing")
            .map(|(_, v)| v.as_str())
            .unwrap_or("north");
        let chest_type = props
            .iter()
            .find(|(k, _)| k == "type")
            .map(|(_, v)| v.as_str())
            .unwrap_or("single");
        if chest_type == "single" {
            return (pos, None);
        }
        let left_dir = match facing {
            "north" => crate::core::Direction::West,
            "south" => crate::core::Direction::East,
            "west" => crate::core::Direction::South,
            _ => crate::core::Direction::North,
        };
        let (partner_dir, expected_partner_type) = if chest_type == "right" {
            (left_dir, "left")
        } else {
            (left_dir.opposite(), "right")
        };
        let partner_pos = pos.relative(partner_dir);
        let partner_state = self.get_world_block_in(dim, partner_pos).await;
        if GameRegistries::global()
            .block_name_from_state(partner_state)
            .as_deref()
            != Some(block_name)
        {
            return (pos, None);
        }
        let p_props = table.properties(partner_state);
        let p_facing = p_props
            .iter()
            .find(|(k, _)| k == "facing")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        let p_type = p_props
            .iter()
            .find(|(k, _)| k == "type")
            .map(|(_, v)| v.as_str())
            .unwrap_or("single");
        if p_facing != facing || p_type != expected_partner_type {
            return (pos, None);
        }
        if chest_type == "right" {
            (pos, Some(partner_pos))
        } else {
            (partner_pos, Some(pos))
        }
    }

    /// Opens the appropriate GUI for a right-clicked interactive block.
    pub(super) async fn open_block_menu(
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
            "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => {
                let (menu_name, recipe_kind) = match block_name {
                    "minecraft:blast_furnace" => ("minecraft:blast_furnace", "minecraft:blasting"),
                    "minecraft:smoker" => ("minecraft:smoker", "minecraft:smoking"),
                    _ => ("minecraft:furnace", "minecraft:smelting"),
                };
                let menu_type_id = GameplayTables::global()
                    .menu_type_id(menu_name)
                    .unwrap_or(14);
                self.active_furnaces.insert((dim.clone(), pos));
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
        };
        Some((container_id, slots, carried))
    }

    pub(super) async fn sync_menu_content(&mut self, entity_id: EntityId) {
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

    pub(super) async fn handle_menu_container_click(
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
                    self.spawn_item_entity_in(&dim, dropped, pos, super::PLAYER_DROP_PICKUP_DELAY);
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
                    self.spawn_item_entity_in(&dim, dropped, pos, super::PLAYER_DROP_PICKUP_DELAY);
                }
                return true;
            }
            OpenMenuKind::Furnace { .. } => {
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
                let dropped = drop;
                self.write_menu_back(entity_id, &menu_snapshot, &slots, carried.clone(), &dim)
                    .await;
                if let OpenMenuKind::Furnace { pos, .. } = menu_snapshot.kind {
                    self.active_furnaces.insert((dim.clone(), pos));
                }
                self.send_menu_slot_updates(&menu_snapshot, &slots, &changed)
                    .await;
                if !dropped.is_empty() {
                    let pos = self.player_pos(entity_id);
                    self.spawn_item_entity_in(&dim, dropped, pos, super::PLAYER_DROP_PICKUP_DELAY);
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
                    self.spawn_item_entity_in(&dim, dropped, pos, super::PLAYER_DROP_PICKUP_DELAY);
                }
                let _ = changed;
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

    pub(super) async fn handle_container_close(&mut self, entity_id: EntityId, container_id: i32) {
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

    pub(super) fn return_menu_items(&mut self, entity_id: EntityId, menu: OpenMenu) {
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
            self.spawn_item_entity_in(&dim, stack, drop_pos, super::PLAYER_DROP_PICKUP_DELAY);
        }
    }

    pub(super) async fn close_block_viewers(&mut self, dim: &str, pos: BlockPos) {
        let viewers = self.viewer_container_ids(dim, pos).await;
        for (viewer_id, container_id) in viewers {
            self.handle_container_close(viewer_id, container_id).await;
        }
    }

    pub(super) async fn handle_sign_update(
        &mut self,
        entity_id: EntityId,
        pos: BlockPos,
        is_front_text: bool,
        lines: [String; 4],
    ) {
        let dim = self.player_dimension(entity_id);
        let chunks = self.chunks_for_dimension(&dim);
        let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return;
        };
        let tag = {
            let mut chunk = handle.write().await;
            if let Some(BlockEntity::Sign {
                front_lines,
                back_lines,
            }) = chunk.block_entity_mut(pos)
            {
                if is_front_text {
                    *front_lines = lines;
                } else {
                    *back_lines = lines;
                }
                Some(chunk.block_entity(pos).map(|be| be.to_nbt(pos)))
            } else {
                None
            }
        };
        if let Some(Some(tag)) = tag {
            let type_id = GameplayTables::global()
                .block_entity_type_id("minecraft:sign")
                .unwrap_or(7);
            if let Ok(body) = encode_block_entity_data(pos, type_id, &tag) {
                self.broadcast_chunk_in_dimension(
                    &dim,
                    pos.chunk_pos(),
                    OutboundPacket::new(ids::PLAY_CB_BLOCK_ENTITY_DATA, body),
                );
            }
        }
    }

    pub(super) async fn send_furnace_data(&self, entity_id: EntityId, pos: BlockPos) {
        let Some(container_id) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| p.open_menu.as_ref())
            .map(|m| m.container_id)
        else {
            return;
        };
        let dim = self.player_dimension(entity_id);
        let Some(BlockEntity::Furnace {
            burn_time,
            cook_time,
            ..
        }) = self.read_block_entity(&dim, pos).await
        else {
            return;
        };
        for (prop, value) in [(0i16, burn_time), (1, 200), (2, cook_time), (3, 200)] {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_CONTAINER_SET_DATA,
                    encode_container_set_data(container_id, prop, value),
                ),
            );
        }
    }

    /// Advances every active furnace by one game tick (20 TPS).
    pub(super) async fn tick_active_furnaces(&mut self) {
        let active: Vec<(String, BlockPos)> = self.active_furnaces.iter().cloned().collect();
        for (dim, pos) in active {
            let Some(mut be) = self.read_block_entity(&dim, pos).await else {
                self.active_furnaces.remove(&(dim.clone(), pos));
                continue;
            };
            let BlockEntity::Furnace {
                mut burn_time,
                mut cook_time,
                mut items,
            } = be
            else {
                self.active_furnaces.remove(&(dim.clone(), pos));
                continue;
            };
            let recipe_kind = self
                .entities
                .values()
                .filter(|e| e.dimension == dim)
                .filter_map(|e| e.player.as_ref()?.open_menu.as_ref())
                .find_map(|m| match &m.kind {
                    OpenMenuKind::Furnace {
                        pos: p,
                        recipe_kind,
                        ..
                    } if *p == pos => Some(*recipe_kind),
                    _ => None,
                })
                .unwrap_or_else(|| {
                    let state = 0;
                    let _ = state;
                    "minecraft:smelting"
                });
            let recipe_kind = if recipe_kind == "minecraft:smelting" {
                // Derive from the block in the world for unopened active furnaces.
                let state = self.get_world_block_in(&dim, pos).await;
                match GameRegistries::global()
                    .block_name_from_state(state)
                    .as_deref()
                {
                    Some("minecraft:blast_furnace") => "minecraft:blasting",
                    Some("minecraft:smoker") => "minecraft:smoking",
                    _ => "minecraft:smelting",
                }
            } else {
                recipe_kind
            };
            let input = items[0].clone();
            let input_name = if input.is_empty() {
                None
            } else {
                GameRegistries::global()
                    .items
                    .get_key_by_id(input.item_id)
                    .map(ToString::to_string)
            };
            let recipe_result = input_name.as_deref().and_then(|name| {
                self.gameplay_data
                    .recipes
                    .match_smelting(recipe_kind, name, &self.gameplay_data.tags)
                    .map(|r| (r.result_item.clone(), r.result_count, r.cooking_time))
            });
            let can_smelt = recipe_result.as_ref().is_some_and(|(result_id, count, _)| {
                let Some(result_stack) = ItemStack::from_name(result_id, *count) else {
                    return false;
                };
                items[2].is_empty()
                    || (items[2].item_id == result_stack.item_id
                        && items[2].count + result_stack.count <= items[2].max_stack_size())
            });
            let was_lit = burn_time > 0;
            if burn_time > 0 {
                burn_time -= 1;
            }
            if burn_time == 0 && can_smelt {
                let fuel_id = items[1].item_id;
                let fuel_ticks = if items[1].is_empty() {
                    0
                } else {
                    GameplayTables::global().item_fuel_ticks(fuel_id)
                };
                if fuel_ticks > 0 {
                    items[1].split(1);
                    burn_time = fuel_ticks.min(i16::MAX as u32) as i16;
                }
            }
            let mut smelted = false;
            if burn_time > 0 && can_smelt {
                cook_time += 1;
                let total = recipe_result
                    .as_ref()
                    .map(|(_, _, cooking)| *cooking as i16)
                    .unwrap_or(200)
                    .max(1);
                if cook_time >= total {
                    if let Some((result_id, count, _)) = &recipe_result
                        && let Some(result_stack) = ItemStack::from_name(result_id, *count)
                    {
                        items[0].split(1);
                        if items[2].is_empty() {
                            items[2] = result_stack;
                        } else {
                            items[2].count = items[2]
                                .count
                                .saturating_add(result_stack.count)
                                .min(items[2].max_stack_size());
                        }
                        cook_time = 0;
                        smelted = true;
                    }
                }
            } else if burn_time <= 0 {
                cook_time = 0;
            }
            let is_lit = burn_time > 0;
            if was_lit != is_lit {
                let state = self.get_world_block_in(&dim, pos).await;
                if let Some(name) = GameRegistries::global().block_name_from_state(state)
                    && let Some(new_state) = BlockStateTable::global().state_id(
                        &name,
                        &[(
                            "lit".to_owned(),
                            if is_lit {
                                "true".to_owned()
                            } else {
                                "false".to_owned()
                            },
                        )],
                    )
                {
                    self.set_world_block_in(&dim, pos, new_state).await;
                }
            }
            be = BlockEntity::Furnace {
                burn_time,
                cook_time,
                items: items.clone(),
            };
            self.write_block_entity(&dim, pos, be).await;
            let viewers = self.viewer_container_ids(&dim, pos).await;
            let smelted_xp = smelted;
            for (viewer_id, container_id) in viewers {
                if smelted_xp {
                    self.add_xp(viewer_id, 1);
                }
                for (prop, value) in [(0i16, burn_time), (1, 200), (2, cook_time), (3, 200)] {
                    self.send_to(
                        viewer_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_CONTAINER_SET_DATA,
                            encode_container_set_data(container_id, prop, value),
                        ),
                    );
                }
                if smelted {
                    let state_id = self
                        .entities
                        .get(&viewer_id)
                        .and_then(|e| e.player.as_ref())
                        .map(|p| p.inventory.state_id_value())
                        .unwrap_or(1);
                    for (slot, stack) in [(0i16, &items[0]), (1, &items[1]), (2, &items[2])] {
                        self.send_to(
                            viewer_id,
                            OutboundPacket::new(
                                ids::PLAY_CB_CONTAINER_SET_SLOT,
                                encode_container_set_slot(container_id, state_id, slot, stack),
                            ),
                        );
                    }
                }
            }
            if burn_time == 0 && !can_smelt && items[0].is_empty() && items[1].is_empty() {
                self.active_furnaces.remove(&(dim, pos));
            }
        }
    }
}

impl ServerLevel {
    /// Transfers one item every 8 ticks for loaded hoppers (pull from container above,
    /// push into container below).
    pub(super) async fn tick_hoppers(&mut self) {
        if self.current_tick % 8 != 0 {
            return;
        }
        let dims: Vec<String> = self.dimensions.keys().cloned().collect();
        for dim in dims {
            let chunks = self.chunks_for_dimension(&dim);
            let positions = chunks.loaded_positions().await;
            let mut hoppers = Vec::new();
            for pos in positions {
                let Ok(handle) = chunks.get_or_load_chunk(pos).await else {
                    continue;
                };
                let chunk = handle.read().await;
                for (be_pos, be) in chunk.block_entities() {
                    if matches!(be, BlockEntity::Hopper { .. }) {
                        hoppers.push(*be_pos);
                    }
                }
            }
            for pos in hoppers {
                let Some(BlockEntity::Hopper { mut items }) =
                    self.read_block_entity(&dim, pos).await
                else {
                    continue;
                };
                let mut changed = false;
                // 1. Pull one item from the container above (only after verifying capacity!).
                let above_pos = pos.relative(crate::core::Direction::Up);
                if let Some(above) = self.read_block_entity(&dim, above_pos).await {
                    match above {
                        BlockEntity::Chest {
                            items: mut chest_items,
                        } => {
                            let chosen = chest_items
                                .iter()
                                .find(|(_, s)| !s.is_empty() && hopper_can_accept(&items, s))
                                .map(|(&slot, _)| slot);
                            if let Some(slot) = chosen
                                && let Some(stack) = chest_items.get_mut(&slot)
                            {
                                let one = stack.split(1);
                                if stack.is_empty() {
                                    chest_items.remove(&slot);
                                }
                                let rem = hopper_insert(&mut items, one);
                                debug_assert!(rem.is_none());
                                self.write_block_entity(
                                    &dim,
                                    above_pos,
                                    BlockEntity::Chest { items: chest_items },
                                )
                                .await;
                                changed = true;
                            }
                        }
                        BlockEntity::Hopper { items: mut upper } => {
                            if let Some(stack) = upper
                                .iter_mut()
                                .find(|s| !s.is_empty() && hopper_can_accept(&items, s))
                            {
                                let one = stack.split(1);
                                let rem = hopper_insert(&mut items, one);
                                debug_assert!(rem.is_none());
                                self.write_block_entity(
                                    &dim,
                                    above_pos,
                                    BlockEntity::Hopper { items: upper },
                                )
                                .await;
                                changed = true;
                            }
                        }
                        BlockEntity::Furnace {
                            burn_time,
                            cook_time,
                            items: mut f_items,
                        } if !f_items[2].is_empty() && hopper_can_accept(&items, &f_items[2]) => {
                            // Hoppers beneath a furnace extract finished output from slot 2.
                            let one = f_items[2].split(1);
                            let rem = hopper_insert(&mut items, one);
                            debug_assert!(rem.is_none());
                            self.write_block_entity(
                                &dim,
                                above_pos,
                                BlockEntity::Furnace {
                                    burn_time,
                                    cook_time,
                                    items: f_items,
                                },
                            )
                            .await;
                            changed = true;
                        }
                        _ => {}
                    }
                }
                // 2. Push one item along the hopper's `facing` block state property.
                let hopper_state = self.get_world_block_in(&dim, pos).await;
                let out_dir = BlockStateTable::global()
                    .properties(hopper_state)
                    .into_iter()
                    .find(|(k, _)| k == "facing")
                    .map(|(_, v)| match v.as_str() {
                        "north" => crate::core::Direction::North,
                        "south" => crate::core::Direction::South,
                        "west" => crate::core::Direction::West,
                        "east" => crate::core::Direction::East,
                        _ => crate::core::Direction::Down,
                    })
                    .unwrap_or(crate::core::Direction::Down);
                let target_pos = pos.relative(out_dir);
                if let Some(source_slot) = items.iter().position(|s| !s.is_empty())
                    && let Some(below) = self.read_block_entity(&dim, target_pos).await
                {
                    let mut pushed = false;
                    match below {
                        BlockEntity::Chest {
                            items: mut chest_items,
                        } => {
                            let mut map: Vec<ItemStack> = (0..27)
                                .map(|i| chest_items.get(&(i as u8)).cloned().unwrap_or_default())
                                .collect();
                            let probe = items[source_slot].clone();
                            if vec_can_accept(&map, &probe) {
                                let one = items[source_slot].split(1);
                                let ok = insert_into_vec(&mut map, one);
                                debug_assert!(ok);
                                chest_items.clear();
                                for (i, stack) in map.into_iter().enumerate() {
                                    if !stack.is_empty() {
                                        chest_items.insert(i as u8, stack);
                                    }
                                }
                                self.write_block_entity(
                                    &dim,
                                    target_pos,
                                    BlockEntity::Chest { items: chest_items },
                                )
                                .await;
                                pushed = true;
                            }
                        }
                        BlockEntity::Furnace {
                            burn_time,
                            cook_time,
                            items: mut furnace_items,
                        } => {
                            let candidate = items[source_slot].clone();
                            let is_fuel =
                                GameplayTables::global().item_fuel_ticks(candidate.item_id) > 0;
                            let item_name = GameRegistries::global()
                                .items
                                .get_key_by_id(candidate.item_id)
                                .map(ToString::to_string);
                            let furnace_state = self.get_world_block_in(&dim, target_pos).await;
                            let recipe_kind = match GameRegistries::global()
                                .block_name_from_state(furnace_state)
                                .as_deref()
                            {
                                Some("minecraft:blast_furnace") => "minecraft:blasting",
                                Some("minecraft:smoker") => "minecraft:smoking",
                                _ => "minecraft:smelting",
                            };
                            let is_smeltable = item_name.as_deref().is_some_and(|n| {
                                self.gameplay_data
                                    .recipes
                                    .match_smelting(recipe_kind, n, &self.gameplay_data.tags)
                                    .is_some()
                            });
                            // Side hoppers strictly feed fuel slot (1); top hoppers route pure fuel
                            // (`is_fuel && !is_smeltable`) to fuel slot (1) so coal never clogs input (0),
                            // and smeltable/non-fuel items to input slot (0).
                            let dst_slot = if out_dir != crate::core::Direction::Down {
                                if is_fuel { Some(1usize) } else { None }
                            } else if is_fuel && !is_smeltable {
                                Some(1usize)
                            } else {
                                Some(0usize)
                            };
                            if let Some(dst) = dst_slot
                                && (furnace_items[dst].is_empty()
                                    || (furnace_items[dst].can_stack_with(&candidate)
                                        && furnace_items[dst].count
                                            < furnace_items[dst].max_stack_size()))
                            {
                                let one = items[source_slot].split(1);
                                if furnace_items[dst].is_empty() {
                                    furnace_items[dst] = one;
                                } else {
                                    furnace_items[dst].count += 1;
                                }
                                self.write_block_entity(
                                    &dim,
                                    target_pos,
                                    BlockEntity::Furnace {
                                        burn_time,
                                        cook_time,
                                        items: furnace_items,
                                    },
                                )
                                .await;
                                self.active_furnaces.insert((dim.clone(), target_pos));
                                pushed = true;
                            }
                        }
                        BlockEntity::Hopper { items: mut target } => {
                            let probe = items[source_slot].clone();
                            if hopper_can_accept(&target, &probe) {
                                let one = items[source_slot].split(1);
                                let rem = hopper_insert(&mut target, one);
                                debug_assert!(rem.is_none());
                                self.write_block_entity(
                                    &dim,
                                    target_pos,
                                    BlockEntity::Hopper { items: target },
                                )
                                .await;
                                pushed = true;
                            }
                        }
                        _ => {}
                    }
                    if pushed {
                        changed = true;
                    }
                }
                if changed {
                    self.write_block_entity(&dim, pos, BlockEntity::Hopper { items })
                        .await;
                }
            }
        }
    }
}

fn hopper_can_accept(items: &[ItemStack; 5], stack: &ItemStack) -> bool {
    !stack.is_empty()
        && items.iter().any(|slot| {
            slot.is_empty() || (slot.can_stack_with(stack) && slot.count < slot.max_stack_size())
        })
}

fn vec_can_accept(slots: &[ItemStack], stack: &ItemStack) -> bool {
    !stack.is_empty()
        && slots.iter().any(|slot| {
            slot.is_empty() || (slot.can_stack_with(stack) && slot.count < slot.max_stack_size())
        })
}

fn hopper_insert(items: &mut [ItemStack; 5], mut stack: ItemStack) -> Option<ItemStack> {
    if stack.is_empty() {
        return None;
    }
    for slot in items.iter_mut() {
        if slot.can_stack_with(&stack) && slot.count < slot.max_stack_size() {
            slot.count += 1;
            return None;
        }
    }
    for slot in items.iter_mut() {
        if slot.is_empty() {
            *slot = stack.split(1);
            return None;
        }
    }
    Some(stack)
}

fn insert_into_vec(slots: &mut [ItemStack], mut stack: ItemStack) -> bool {
    if stack.is_empty() {
        return false;
    }
    for slot in slots.iter_mut() {
        if slot.can_stack_with(&stack) && slot.count < slot.max_stack_size() {
            slot.count += 1;
            return true;
        }
    }
    for slot in slots.iter_mut() {
        if slot.is_empty() {
            *slot = stack.split(1);
            return true;
        }
    }
    false
}

impl ServerLevel {
    async fn enchanting_costs(&self, dim: &str, pos: BlockPos, _seed: i32) -> [i16; 3] {
        let mut bookshelves = 0u32;
        for dx in -2..=2 {
            for dz in -2..=2 {
                if dx == 0 && dz == 0 {
                    continue;
                }
                for dy in 0..=1 {
                    let p = pos.offset(dx, dy, dz);
                    let state = self.get_world_block_in(dim, p).await;
                    if GameRegistries::global()
                        .block_name_from_state(state)
                        .as_deref()
                        == Some("minecraft:bookshelf")
                    {
                        bookshelves += 1;
                    }
                }
            }
        }
        let bookshelves = bookshelves.min(15);
        let max_cost = (1 + bookshelves * 2).min(30) as i16;
        // With 15 bookshelves the third (highest) option reaches 30 levels.
        let top = max_cost;
        let mid = ((top * 3) / 4).max(1).min(top);
        let low = (top / 2).max(1).min(top);
        [low, mid, top]
    }

    fn send_enchanting_data(
        &self,
        entity_id: EntityId,
        container_id: i32,
        costs: [i16; 3],
        seed: i32,
    ) {
        for (prop, value) in [(0i16, costs[0]), (1, costs[1]), (2, costs[2])] {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_CONTAINER_SET_DATA,
                    encode_container_set_data(container_id, prop, value),
                ),
            );
        }
        // Properties 3..=9 carry the deterministic enchanting clues/seed.
        for prop in 3i16..=9 {
            let value = if prop == 3 { (seed & 0x7FFF) as i16 } else { 0 };
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_CONTAINER_SET_DATA,
                    encode_container_set_data(container_id, prop, value),
                ),
            );
        }
    }

    pub(super) async fn handle_container_button_click(
        &mut self,
        entity_id: EntityId,
        container_id: i32,
        button_id: i32,
    ) {
        let Some(menu) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| p.open_menu.clone())
        else {
            return;
        };
        if menu.container_id != container_id || !(0..3).contains(&button_id) {
            return;
        }
        let OpenMenuKind::Enchanting {
            pos,
            lapis_and_item,
            seed,
            costs,
        } = menu.kind
        else {
            return;
        };
        let slot = button_id as usize;
        let cost = costs[slot];
        let lapis_needed = (slot + 1) as u8;
        let item_stack = lapis_and_item[0].clone();
        let lapis_stack = lapis_and_item[1].clone();
        if item_stack.is_empty() || lapis_stack.is_empty() {
            return;
        }
        let lapis_name = GameRegistries::global()
            .items
            .get_key_by_id(lapis_stack.item_id)
            .map(ToString::to_string)
            .unwrap_or_default();
        if lapis_name != "minecraft:lapis_lazuli" || lapis_stack.count < lapis_needed {
            return;
        }
        let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        else {
            return;
        };
        if player.xp_level < i32::from(cost) {
            return;
        }
        player.xp_level -= i32::from(cost);
        let enchants = crate::entity::enchant::enchant_item(&item_stack, cost, seed, button_id);
        let mut enchanted = item_stack;
        enchanted.components.enchantments = enchants;
        let mut lapis_after = lapis_stack;
        for _ in 0..lapis_needed {
            lapis_after.split(1);
        }
        let new_seed = seed
            .wrapping_mul(31)
            .wrapping_add(self.current_tick as i32)
            .wrapping_add(button_id + 1);
        let new_costs = self
            .enchanting_costs(&self.player_dimension(entity_id), pos, new_seed)
            .await;
        if let Some(p) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            && let Some(OpenMenu {
                kind:
                    OpenMenuKind::Enchanting {
                        lapis_and_item,
                        seed,
                        costs,
                        ..
                    },
                ..
            }) = p.open_menu.as_mut()
        {
            lapis_and_item[0] = enchanted;
            lapis_and_item[1] = lapis_after;
            *seed = new_seed;
            *costs = new_costs;
        }
        self.sync_menu_content(entity_id).await;
        let seed_now = new_seed;
        self.send_enchanting_data(entity_id, container_id, new_costs, seed_now);
        let (progress, level, total) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .map(|p| (p.xp_progress, p.xp_level, p.total_xp))
            .unwrap_or((0.0, 0, 0));
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_SET_EXPERIENCE,
                crate::protocol::packets::encode_set_experience(progress, level, total),
            ),
        );
        self.broadcast_player_equipment(entity_id);
    }
}

impl ServerLevel {
    /// Handles `ServerboundPlaceRecipePacket` recipe-book auto-fill for 2x2 and 3x3 grids.
    pub(super) async fn handle_place_recipe(
        &mut self,
        entity_id: EntityId,
        container_id: i32,
        recipe_display_id: i32,
        _use_max_items: bool,
    ) {
        let menu = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| p.open_menu.clone());
        let grid_size = if container_id == 0 {
            2usize
        } else {
            match menu.as_ref().map(|m| &m.kind) {
                Some(OpenMenuKind::CraftingTable { .. })
                    if menu
                        .as_ref()
                        .is_some_and(|m| m.container_id == container_id) =>
                {
                    3
                }
                _ => return,
            }
        };
        let tags = &self.gameplay_data.tags;
        let shaped = self.gameplay_data.recipes.shaped_recipes();
        let shapeless = self.gameplay_data.recipes.shapeless_recipes();
        let total = shaped.len() + shapeless.len();
        if total == 0 {
            return;
        }

        // Snapshot player inventory (slots 9..44) as an item-id name pool.
        let Some(player) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
        else {
            return;
        };
        let original: Vec<ItemStack> = player.inventory.slots()[9..45].to_vec();
        let regs = GameRegistries::global();
        let try_fill = |pattern: &[(usize, crate::world::Ingredient)],
                        clone: &[ItemStack]|
         -> Option<(Vec<ItemStack>, Vec<(usize, ItemStack)>)> {
            let mut pool: Vec<ItemStack> = clone.to_vec();
            let mut filled = Vec::new();
            for &(cell, ref ingredient) in pattern {
                let mut found = None;
                for (idx, stack) in pool.iter_mut().enumerate() {
                    if stack.is_empty() {
                        continue;
                    }
                    if let Some(name) = regs.items.get_key_by_id(stack.item_id)
                        && ingredient.matches(&name.to_string(), tags)
                    {
                        found = Some((idx, stack.item_id));
                        break;
                    }
                }
                let (idx, item_id) = found?;
                let stack = &mut pool[idx];
                let one = stack.split(1);
                let _ = item_id;
                filled.push((cell, one));
            }
            // All ingredients were found and removed from `pool`.
            Some((pool, filled))
        };

        let build_pattern =
            |kind: usize, index: usize| -> Option<Vec<(usize, crate::world::Ingredient)>> {
                if kind == 0 {
                    let recipe = shaped.get(index)?;
                    if recipe.width > grid_size || recipe.height > grid_size {
                        return None;
                    }
                    let mut pattern = Vec::new();
                    for y in 0..recipe.height {
                        for x in 0..recipe.width {
                            if let Some(Some(ing)) = recipe.pattern.get(y * recipe.width + x) {
                                pattern.push((y * grid_size + x, ing.clone()));
                            }
                        }
                    }
                    Some(pattern)
                } else {
                    let recipe = shapeless.get(index)?;
                    if recipe.ingredients.len() > grid_size * grid_size {
                        return None;
                    }
                    Some(
                        recipe
                            .ingredients
                            .iter()
                            .enumerate()
                            .map(|(i, ing)| (i, ing.clone()))
                            .collect(),
                    )
                }
            };

        let mut chosen: Option<(Vec<ItemStack>, Vec<(usize, ItemStack)>)> = None;
        // Try the requested display index first, then scan all recipes.
        let mut candidates: Vec<(usize, usize)> = Vec::new();
        let display = recipe_display_id.max(0) as usize;
        if display < shaped.len() {
            candidates.push((0, display));
        } else if display < total {
            candidates.push((1, display - shaped.len()));
        }
        for i in 0..shaped.len() {
            candidates.push((0, i));
        }
        for i in 0..shapeless.len() {
            candidates.push((1, i));
        }
        for (kind, index) in candidates {
            let Some(pattern) = build_pattern(kind, index) else {
                continue;
            };
            if let Some(result) = try_fill(&pattern, &original) {
                chosen = Some(result);
                break;
            }
        }
        let Some((new_pool, filled)) = chosen else {
            return;
        };

        if grid_size == 3 {
            let mut grid_vec = vec![ItemStack::empty(); 9];
            for (cell, stack) in &filled {
                if *cell < 9 {
                    grid_vec[*cell] = stack.clone();
                }
            }
            let result = self.crafting_result(&grid_vec, 3);
            let mut pool = new_pool;
            if let Some(player) = self
                .entities
                .get_mut(&entity_id)
                .and_then(|e| e.player.as_mut())
            {
                let mut old_grid: Vec<ItemStack> = Vec::new();
                if let Some(OpenMenu {
                    kind: OpenMenuKind::CraftingTable { grid, .. },
                    ..
                }) = player.open_menu.as_mut()
                {
                    for cell in grid.iter_mut() {
                        if !cell.is_empty() {
                            old_grid.push(std::mem::take(cell));
                        }
                    }
                }
                for stack in old_grid {
                    let rem = player.inventory.add_item(stack);
                    if !rem.is_empty() {
                        pool.push(rem);
                    }
                }
                for (i, stack) in pool.iter().take(36).enumerate() {
                    player.inventory.set(9 + i, stack.clone());
                }
                if let Some(OpenMenu {
                    kind:
                        OpenMenuKind::CraftingTable {
                            grid, result: r, ..
                        },
                    ..
                }) = player.open_menu.as_mut()
                {
                    for (cell, stack) in filled {
                        if cell < 9 {
                            grid[cell] = stack;
                        }
                    }
                    *r = result;
                }
            }
            self.sync_menu_content(entity_id).await;
        } else {
            // Player 2x2 grid lives in inventory slots 1..=4.
            let mut pool = new_pool;
            if let Some(player) = self
                .entities
                .get_mut(&entity_id)
                .and_then(|e| e.player.as_mut())
            {
                let old_grid: Vec<ItemStack> = (1..=4)
                    .map(|slot| player.inventory.get(slot).clone())
                    .collect();
                for stack in old_grid {
                    if !stack.is_empty() {
                        let rem = player.inventory.add_item(stack);
                        if !rem.is_empty() {
                            pool.push(rem);
                        }
                    }
                }
                for i in 0..4 {
                    player.inventory.set(1 + i, ItemStack::empty());
                }
                for (i, stack) in pool.iter().take(36).enumerate() {
                    player.inventory.set(9 + i, stack.clone());
                }
                for (cell, stack) in filled {
                    if cell < 4 {
                        player.inventory.set(1 + cell, stack);
                    }
                }
            }
            self.recompute_player_crafting(entity_id);
            self.sync_inventory(entity_id);
        }
        self.broadcast_player_equipment(entity_id);
    }
}
