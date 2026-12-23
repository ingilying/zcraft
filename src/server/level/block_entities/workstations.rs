#![allow(clippy::collapsible_if, clippy::too_many_arguments)]
//! Workstations & storage blocks (Phase 8 Step 9):
//! - Anvil (renaming, durability repair, enchantment merging, repair cost, 12% damage)
//! - Brewing Stand (20 TPS brewing timer, blaze powder fuel, vanilla potion recipes)
//! - Stonecutter (direct stonecutting recipes & button selection)
//! - Smithing Table (netherite upgrade preserving enchantments/custom name)
//! - Grindstone (repair + disenchant returning XP)
//! - Ender Chest (player-owned 27-slot cross-chest storage)
//! - Beacon (pyramid validation + periodic area status effects)
//! - Composter (filling levels 0..=8 -> bone meal)

use crate::core::{BlockPos, BlockStateTable, GameRegistries, Vec3};
use crate::entity::menu::{
    DragState, OpenMenuKind, SlotPolicy, click_menu_slots, move_item_stack_to,
};
use crate::entity::{EntityId, GameMode, ItemStack};
use crate::protocol::packets::{encode_container_set_data, ids};
use crate::world::block_entity::BlockEntity;
use crate::world::noise::coord_hash;

use super::super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    /// Handles `ServerboundRenameItem (49)` while an Anvil menu is open.
    pub(in crate::server::level) async fn handle_rename_item(
        &mut self,
        entity_id: EntityId,
        name: String,
    ) {
        let mut container_id = None;
        let mut cost = 0i16;
        if let Some(OpenMenuKind::Anvil {
            slots,
            rename_text,
            repair_cost,
            ..
        }) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .and_then(|p| p.open_menu.as_mut())
            .map(|m| {
                container_id = Some(m.container_id);
                &mut m.kind
            })
        {
            *rename_text = name;
            let (out, c) = compute_anvil_result(&slots[0], &slots[1], rename_text);
            slots[2] = out;
            *repair_cost = c;
            cost = c;
        }
        if let Some(cid) = container_id {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_CONTAINER_SET_DATA,
                    encode_container_set_data(cid, 0, cost),
                ),
            );
            self.sync_menu_content(entity_id).await;
        }
    }

    /// Handles `ServerboundSetBeacon (53)` while a Beacon menu is open.
    pub(in crate::server::level) async fn handle_set_beacon(
        &mut self,
        entity_id: EntityId,
        primary: Option<i32>,
        secondary: Option<i32>,
    ) {
        let beacon_pos = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .and_then(|p| p.open_menu.as_mut())
            .and_then(|m| match &mut m.kind {
                OpenMenuKind::Beacon {
                    pos,
                    payment,
                    primary: mp,
                    secondary: ms,
                } => {
                    if !payment.is_empty() {
                        payment.split(1);
                        *mp = primary;
                        *ms = secondary;
                        Some(*pos)
                    } else {
                        None
                    }
                }
                _ => None,
            });
        if let Some(pos) = beacon_pos {
            let dim = self.player_dimension(entity_id);
            self.write_block_entity(
                &dim,
                pos,
                BlockEntity::Beacon {
                    primary_effect: primary,
                    secondary_effect: secondary,
                },
            )
            .await;
            self.sync_menu_content(entity_id).await;
        }
    }

    /// Handles clicks inside the Phase 8 workstation menus (`Anvil`, `BrewingStand`,
    /// `Stonecutter`, `Smithing`, `Grindstone`, `EnderChest`, `Beacon`, `Merchant`).
    /// Returns `(dropped_stack, offhand_changed)`.
    pub(super) async fn handle_workstation_menu_click(
        &mut self,
        entity_id: EntityId,
        menu_snapshot: &crate::entity::menu::OpenMenu,
        mut slots: Vec<ItemStack>,
        mut carried: ItemStack,
        mut offhand: ItemStack,
        mut drag: DragState,
        policies: &[SlotPolicy],
        slot: i16,
        button: u8,
        mode: u8,
        is_creative: bool,
    ) -> (ItemStack, bool) {
        let dim = self.player_dimension(entity_id);
        let container_id = menu_snapshot.container_id;
        let mut dropped = ItemStack::empty();
        let mut offhand_changed = false;

        match &menu_snapshot.kind {
            OpenMenuKind::Anvil {
                pos,
                rename_text,
                repair_cost,
                ..
            } => {
                let pos = *pos;
                let rename = rename_text.clone();
                let cost = *repair_cost;
                if slot == 2 && !slots[2].is_empty() {
                    if drag.status != 0 {
                        drag.reset();
                    } else {
                        let xp_level = self
                            .entities
                            .get(&entity_id)
                            .and_then(|e| e.player.as_ref())
                            .map(|p| p.xp_level)
                            .unwrap_or(0);
                        let can_afford = is_creative || (cost <= 39 && xp_level >= i32::from(cost));
                        if can_afford {
                            let mut taken = false;
                            let result = slots[2].clone();
                            if mode == crate::entity::click_type::QUICK_MOVE {
                                let mut rem = result;
                                let mut dummy = Vec::new();
                                let mut trial = slots.clone();
                                move_item_stack_to(
                                    &mut trial,
                                    policies,
                                    &mut rem,
                                    3,
                                    slots.len(),
                                    true,
                                    &mut dummy,
                                );
                                if rem.is_empty() {
                                    slots = trial;
                                    slots[2] = ItemStack::empty();
                                    taken = true;
                                }
                            } else if mode == crate::entity::click_type::SWAP
                                && (button <= 8 || button == 40)
                            {
                                if button == 40 {
                                    if offhand.is_empty() {
                                        offhand = std::mem::take(&mut slots[2]);
                                        offhand_changed = true;
                                        taken = true;
                                    }
                                } else {
                                    let hotbar_idx = 3 + 27 + usize::from(button);
                                    if hotbar_idx < slots.len() && slots[hotbar_idx].is_empty() {
                                        slots[hotbar_idx] = std::mem::take(&mut slots[2]);
                                        taken = true;
                                    }
                                }
                            } else if mode == crate::entity::click_type::THROW {
                                if carried.is_empty() {
                                    dropped = std::mem::take(&mut slots[2]);
                                    taken = true;
                                }
                            } else if mode == crate::entity::click_type::PICKUP
                                && (button == 0 || button == 1)
                            {
                                if carried.is_empty() {
                                    carried = std::mem::take(&mut slots[2]);
                                    taken = true;
                                } else if carried.can_stack_with(&result)
                                    && carried.count + result.count <= carried.max_stack_size()
                                {
                                    carried.count += result.count;
                                    slots[2] = ItemStack::empty();
                                    taken = true;
                                }
                            }
                            if taken {
                                slots[0] = ItemStack::empty();
                                if !slots[1].is_empty() {
                                    slots[1].split(1);
                                }
                                if !is_creative && cost > 0 {
                                    let xp_pkt = if let Some(p) = self
                                        .entities
                                        .get_mut(&entity_id)
                                        .and_then(|e| e.player.as_mut())
                                    {
                                        p.xp_level = (p.xp_level - i32::from(cost)).max(0);
                                        Some(crate::protocol::packets::encode_set_experience(
                                            p.xp_progress,
                                            p.xp_level,
                                            p.total_xp,
                                        ))
                                    } else {
                                        None
                                    };
                                    if let Some(body) = xp_pkt {
                                        self.send_to(
                                            entity_id,
                                            OutboundPacket::new(ids::PLAY_CB_SET_EXPERIENCE, body),
                                        );
                                    }
                                }
                                // 12% chance to damage anvil on use
                                if !is_creative
                                    && coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z)
                                        .is_multiple_of(8)
                                {
                                    self.damage_anvil_block(&dim, pos).await;
                                }
                            }
                        }
                    }
                } else {
                    let outcome = click_menu_slots(
                        &mut slots,
                        Some(&mut offhand),
                        &mut carried,
                        &mut drag,
                        i32::from(slot),
                        button,
                        mode,
                        is_creative,
                        0,
                        2,
                        3,
                        policies,
                    );
                    dropped = outcome.dropped;
                    offhand_changed = outcome.offhand_changed;
                }
                let (out, new_cost) = compute_anvil_result(&slots[0], &slots[1], &rename);
                slots[2] = out;
                if let Some(m) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                    .and_then(|p| p.open_menu.as_mut())
                {
                    m.drag = drag;
                    if let OpenMenuKind::Anvil {
                        slots: ms,
                        repair_cost: rc,
                        ..
                    } = &mut m.kind
                    {
                        ms[0] = slots[0].clone();
                        ms[1] = slots[1].clone();
                        ms[2] = slots[2].clone();
                        *rc = new_cost;
                    }
                }
                if let Some(p) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                {
                    p.inventory.set(crate::entity::OFFHAND_SLOT, offhand);
                }
                self.write_player_slots(entity_id, &slots[3..39], carried);
                self.send_to(
                    entity_id,
                    OutboundPacket::new(
                        ids::PLAY_CB_CONTAINER_SET_DATA,
                        encode_container_set_data(container_id, 0, new_cost),
                    ),
                );
            }
            OpenMenuKind::BrewingStand { pos } => {
                let pos = *pos;
                let outcome = click_menu_slots(
                    &mut slots,
                    Some(&mut offhand),
                    &mut carried,
                    &mut drag,
                    i32::from(slot),
                    button,
                    mode,
                    is_creative,
                    0,
                    5,
                    5,
                    policies,
                );
                dropped = outcome.dropped;
                offhand_changed = outcome.offhand_changed;
                let (mut brew_time, mut fuel) =
                    if let Some(BlockEntity::BrewingStand {
                        brew_time, fuel, ..
                    }) = self.read_block_entity(&dim, pos).await
                    {
                        (brew_time, fuel)
                    } else {
                        (0, 0)
                    };
                let mut items: [ItemStack; 5] = std::array::from_fn(|i| slots[i].clone());
                // Refuel immediately if fuel == 0 and blaze_powder in slot 4
                if fuel == 0 && is_item_named(&items[4], "minecraft:blaze_powder") {
                    items[4].split(1);
                    fuel = 20;
                    slots[4] = items[4].clone();
                }
                if brew_time == 0 && fuel > 0 && can_brew(&items) {
                    brew_time = 400;
                    fuel = fuel.saturating_sub(1);
                }
                self.write_block_entity(
                    &dim,
                    pos,
                    BlockEntity::BrewingStand {
                        brew_time,
                        fuel,
                        items,
                    },
                )
                .await;
                if let Some(p) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                {
                    if let Some(m) = p.open_menu.as_mut() {
                        m.drag = drag;
                    }
                    p.inventory.set(crate::entity::OFFHAND_SLOT, offhand);
                }
                self.write_player_slots(entity_id, &slots[5..41], carried);
                self.send_to(
                    entity_id,
                    OutboundPacket::new(
                        ids::PLAY_CB_CONTAINER_SET_DATA,
                        encode_container_set_data(container_id, 0, brew_time),
                    ),
                );
                self.send_to(
                    entity_id,
                    OutboundPacket::new(
                        ids::PLAY_CB_CONTAINER_SET_DATA,
                        encode_container_set_data(container_id, 1, i16::from(fuel)),
                    ),
                );
            }
            OpenMenuKind::Stonecutter { selected, .. } => {
                let selected = *selected;
                if slot == 1 && !slots[1].is_empty() {
                    if drag.status != 0 {
                        drag.reset();
                    } else if mode == crate::entity::click_type::QUICK_MOVE {
                        for _ in 0..64 {
                            let result = slots[1].clone();
                            if result.is_empty() || slots[0].is_empty() {
                                break;
                            }
                            let mut rem = result;
                            let mut dummy = Vec::new();
                            let mut trial = slots.clone();
                            move_item_stack_to(
                                &mut trial,
                                policies,
                                &mut rem,
                                2,
                                slots.len(),
                                true,
                                &mut dummy,
                            );
                            if !rem.is_empty() {
                                break;
                            }
                            slots = trial;
                            slots[0].split(1);
                            slots[1] = compute_stonecutter_result(&slots[0], selected);
                        }
                    } else if mode == crate::entity::click_type::SWAP
                        && (button <= 8 || button == 40)
                    {
                        if button == 40 {
                            if offhand.is_empty() {
                                offhand = std::mem::take(&mut slots[1]);
                                offhand_changed = true;
                                slots[0].split(1);
                            }
                        } else {
                            let hotbar_idx = 2 + 27 + usize::from(button);
                            if hotbar_idx < slots.len() && slots[hotbar_idx].is_empty() {
                                slots[hotbar_idx] = std::mem::take(&mut slots[1]);
                                slots[0].split(1);
                            }
                        }
                    } else if mode == crate::entity::click_type::THROW {
                        if carried.is_empty() {
                            dropped = std::mem::take(&mut slots[1]);
                            slots[0].split(1);
                        }
                    } else if mode == crate::entity::click_type::PICKUP
                        && (button == 0 || button == 1)
                    {
                        let result = slots[1].clone();
                        if carried.is_empty() {
                            carried = std::mem::take(&mut slots[1]);
                            slots[0].split(1);
                        } else if carried.can_stack_with(&result)
                            && carried.count + result.count <= carried.max_stack_size()
                        {
                            carried.count += result.count;
                            slots[1] = ItemStack::empty();
                            slots[0].split(1);
                        }
                    }
                } else {
                    let outcome = click_menu_slots(
                        &mut slots,
                        Some(&mut offhand),
                        &mut carried,
                        &mut drag,
                        i32::from(slot),
                        button,
                        mode,
                        is_creative,
                        0,
                        1,
                        2,
                        policies,
                    );
                    dropped = outcome.dropped;
                    offhand_changed = outcome.offhand_changed;
                }
                slots[1] = compute_stonecutter_result(&slots[0], selected);
                if let Some(p) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                {
                    if let Some(m) = p.open_menu.as_mut() {
                        m.drag = drag;
                        if let OpenMenuKind::Stonecutter { slots: ms, .. } = &mut m.kind {
                            ms[0] = slots[0].clone();
                            ms[1] = slots[1].clone();
                        }
                    }
                    p.inventory.set(crate::entity::OFFHAND_SLOT, offhand);
                }
                self.write_player_slots(entity_id, &slots[2..38], carried);
            }
            OpenMenuKind::Smithing { .. } => {
                if slot == 3 && !slots[3].is_empty() {
                    if drag.status != 0 {
                        drag.reset();
                    } else if mode == crate::entity::click_type::QUICK_MOVE {
                        for _ in 0..64 {
                            let result = slots[3].clone();
                            if result.is_empty() {
                                break;
                            }
                            let mut rem = result;
                            let mut dummy = Vec::new();
                            let mut trial = slots.clone();
                            move_item_stack_to(
                                &mut trial,
                                policies,
                                &mut rem,
                                4,
                                slots.len(),
                                true,
                                &mut dummy,
                            );
                            if !rem.is_empty() {
                                break;
                            }
                            slots = trial;
                            slots[0].split(1);
                            slots[1].split(1);
                            slots[2].split(1);
                            slots[3] = compute_smithing_result(&slots[0], &slots[1], &slots[2]);
                        }
                    } else if mode == crate::entity::click_type::SWAP
                        && (button <= 8 || button == 40)
                    {
                        if button == 40 {
                            if offhand.is_empty() {
                                offhand = std::mem::take(&mut slots[3]);
                                offhand_changed = true;
                                slots[0].split(1);
                                slots[1].split(1);
                                slots[2].split(1);
                            }
                        } else {
                            let hotbar_idx = 4 + 27 + usize::from(button);
                            if hotbar_idx < slots.len() && slots[hotbar_idx].is_empty() {
                                slots[hotbar_idx] = std::mem::take(&mut slots[3]);
                                slots[0].split(1);
                                slots[1].split(1);
                                slots[2].split(1);
                            }
                        }
                    } else if mode == crate::entity::click_type::THROW {
                        if carried.is_empty() {
                            dropped = std::mem::take(&mut slots[3]);
                            slots[0].split(1);
                            slots[1].split(1);
                            slots[2].split(1);
                        }
                    } else if mode == crate::entity::click_type::PICKUP
                        && (button == 0 || button == 1)
                    {
                        let result = slots[3].clone();
                        if carried.is_empty() {
                            carried = std::mem::take(&mut slots[3]);
                            slots[0].split(1);
                            slots[1].split(1);
                            slots[2].split(1);
                        } else if carried.can_stack_with(&result)
                            && carried.count + result.count <= carried.max_stack_size()
                        {
                            carried.count += result.count;
                            slots[3] = ItemStack::empty();
                            slots[0].split(1);
                            slots[1].split(1);
                            slots[2].split(1);
                        }
                    }
                } else {
                    let outcome = click_menu_slots(
                        &mut slots,
                        Some(&mut offhand),
                        &mut carried,
                        &mut drag,
                        i32::from(slot),
                        button,
                        mode,
                        is_creative,
                        0,
                        3,
                        4,
                        policies,
                    );
                    dropped = outcome.dropped;
                    offhand_changed = outcome.offhand_changed;
                }
                slots[3] = compute_smithing_result(&slots[0], &slots[1], &slots[2]);
                if let Some(p) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                {
                    if let Some(m) = p.open_menu.as_mut() {
                        m.drag = drag;
                        if let OpenMenuKind::Smithing { slots: ms, .. } = &mut m.kind {
                            ms.clone_from_slice(&slots[..4]);
                        }
                    }
                    p.inventory.set(crate::entity::OFFHAND_SLOT, offhand);
                }
                self.write_player_slots(entity_id, &slots[4..40], carried);
            }
            OpenMenuKind::Grindstone { .. } => {
                let mut xp_reward = 0i32;
                if slot == 2 && !slots[2].is_empty() {
                    if drag.status != 0 {
                        drag.reset();
                    } else {
                        let mut taken = false;
                        let result = slots[2].clone();
                        if mode == crate::entity::click_type::QUICK_MOVE {
                            let mut rem = result;
                            let mut dummy = Vec::new();
                            let mut trial = slots.clone();
                            move_item_stack_to(
                                &mut trial,
                                policies,
                                &mut rem,
                                3,
                                slots.len(),
                                true,
                                &mut dummy,
                            );
                            if rem.is_empty() {
                                slots = trial;
                                slots[2] = ItemStack::empty();
                                taken = true;
                            }
                        } else if mode == crate::entity::click_type::SWAP
                            && (button <= 8 || button == 40)
                        {
                            if button == 40 {
                                if offhand.is_empty() {
                                    offhand = std::mem::take(&mut slots[2]);
                                    offhand_changed = true;
                                    taken = true;
                                }
                            } else {
                                let hotbar_idx = 3 + 27 + usize::from(button);
                                if hotbar_idx < slots.len() && slots[hotbar_idx].is_empty() {
                                    slots[hotbar_idx] = std::mem::take(&mut slots[2]);
                                    taken = true;
                                }
                            }
                        } else if mode == crate::entity::click_type::THROW {
                            if carried.is_empty() {
                                dropped = std::mem::take(&mut slots[2]);
                                taken = true;
                            }
                        } else if mode == crate::entity::click_type::PICKUP
                            && (button == 0 || button == 1)
                        {
                            if carried.is_empty() {
                                carried = std::mem::take(&mut slots[2]);
                                taken = true;
                            } else if carried.can_stack_with(&result)
                                && carried.count + result.count <= carried.max_stack_size()
                            {
                                carried.count += result.count;
                                slots[2] = ItemStack::empty();
                                taken = true;
                            }
                        }
                        if taken {
                            xp_reward = grindstone_xp(&slots[0]) + grindstone_xp(&slots[1]);
                            slots[0] = ItemStack::empty();
                            slots[1] = ItemStack::empty();
                        }
                    }
                } else {
                    let outcome = click_menu_slots(
                        &mut slots,
                        Some(&mut offhand),
                        &mut carried,
                        &mut drag,
                        i32::from(slot),
                        button,
                        mode,
                        is_creative,
                        0,
                        2,
                        3,
                        policies,
                    );
                    dropped = outcome.dropped;
                    offhand_changed = outcome.offhand_changed;
                }
                slots[2] = compute_grindstone_result(&slots[0], &slots[1]);
                if let Some(p) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                {
                    if let Some(m) = p.open_menu.as_mut() {
                        m.drag = drag;
                        if let OpenMenuKind::Grindstone { slots: ms, .. } = &mut m.kind {
                            ms[0] = slots[0].clone();
                            ms[1] = slots[1].clone();
                            ms[2] = slots[2].clone();
                        }
                    }
                    p.inventory.set(crate::entity::OFFHAND_SLOT, offhand);
                }
                self.write_player_slots(entity_id, &slots[3..39], carried);
                if xp_reward > 0 {
                    let ppos = self.player_pos(entity_id);
                    self.spawn_experience_orbs(&dim, ppos, xp_reward);
                }
            }
            OpenMenuKind::EnderChest { .. } => {
                let outcome = click_menu_slots(
                    &mut slots,
                    Some(&mut offhand),
                    &mut carried,
                    &mut drag,
                    i32::from(slot),
                    button,
                    mode,
                    is_creative,
                    0,
                    27,
                    27,
                    policies,
                );
                dropped = outcome.dropped;
                offhand_changed = outcome.offhand_changed;
                if let Some(p) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                {
                    if let Some(m) = p.open_menu.as_mut() {
                        m.drag = drag;
                    }
                    p.ender_items.clone_from_slice(&slots[..27]);
                    p.inventory.set(crate::entity::OFFHAND_SLOT, offhand);
                }
                self.write_player_slots(entity_id, &slots[27..63], carried);
            }
            OpenMenuKind::Beacon { .. } => {
                let outcome = click_menu_slots(
                    &mut slots,
                    Some(&mut offhand),
                    &mut carried,
                    &mut drag,
                    i32::from(slot),
                    button,
                    mode,
                    is_creative,
                    0,
                    1,
                    1,
                    policies,
                );
                dropped = outcome.dropped;
                offhand_changed = outcome.offhand_changed;
                if let Some(p) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                {
                    if let Some(m) = p.open_menu.as_mut() {
                        m.drag = drag;
                        if let OpenMenuKind::Beacon { payment, .. } = &mut m.kind {
                            *payment = slots[0].clone();
                        }
                    }
                    p.inventory.set(crate::entity::OFFHAND_SLOT, offhand);
                }
                self.write_player_slots(entity_id, &slots[1..37], carried);
            }
            OpenMenuKind::Merchant {
                villager_id,
                selected_trade,
                ..
            } => {
                let vid = *villager_id;
                let trade_idx = *selected_trade;
                let (d, oh) = self.handle_merchant_click(
                    entity_id,
                    vid,
                    trade_idx,
                    &mut slots,
                    &mut carried,
                    &mut offhand,
                    &mut drag,
                    policies,
                    slot,
                    button,
                    mode,
                    is_creative,
                );
                dropped = d;
                offhand_changed = oh;
            }
            _ => {}
        }

        (dropped, offhand_changed)
    }

    /// Ticks active brewing stands across loaded chunks (every tick) and beacons (every 80 ticks).
    pub(in crate::server::level) async fn tick_workstations(&mut self) {
        let dims: Vec<String> = self.dimensions.keys().cloned().collect();
        let do_beacon = self.current_tick.is_multiple_of(80);
        let mut completed_brews: Vec<(String, BlockPos, BlockEntity)> = Vec::new();
        let mut beacon_pulses: Vec<(String, BlockPos, Option<i32>, Option<i32>)> = Vec::new();

        for dim in dims {
            let chunks = self.chunks_for_dimension(&dim);
            for cpos in chunks.loaded_positions_sync() {
                let Some(handle) = chunks.get_loaded_sync(cpos) else {
                    continue;
                };
                let guard = handle.read().expect("chunk lock poisoned");
                for (&bpos, be) in guard.block_entities() {
                    match be {
                        BlockEntity::BrewingStand {
                            brew_time,
                            fuel,
                            items,
                        } if *brew_time > 0 => {
                            let mut next_time = *brew_time - 1;
                            let mut next_items = items.clone();
                            let next_fuel = *fuel;
                            if next_time == 0 && can_brew(&next_items) {
                                apply_brew(&mut next_items);
                            } else if !can_brew(&next_items) {
                                next_time = 0;
                            }
                            completed_brews.push((
                                dim.clone(),
                                bpos,
                                BlockEntity::BrewingStand {
                                    brew_time: next_time,
                                    fuel: next_fuel,
                                    items: next_items,
                                },
                            ));
                        }
                        BlockEntity::Beacon {
                            primary_effect,
                            secondary_effect,
                        } if do_beacon && primary_effect.is_some() => {
                            beacon_pulses.push((
                                dim.clone(),
                                bpos,
                                *primary_effect,
                                *secondary_effect,
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }

        for (dim, bpos, be) in completed_brews {
            self.write_block_entity(&dim, bpos, be).await;
        }

        for (dim, bpos, primary, secondary) in beacon_pulses {
            let layers = self.count_beacon_pyramid_layers(&dim, bpos);
            if layers == 0 {
                continue;
            }
            let range = f64::from(10 + layers * 10);
            let range_sq = range * range;
            let origin = Vec3::new(
                f64::from(bpos.x) + 0.5,
                f64::from(bpos.y) + 0.5,
                f64::from(bpos.z) + 0.5,
            );
            let targets: Vec<EntityId> = self
                .entities
                .values()
                .filter(|e| {
                    e.player.is_some()
                        && e.dimension == dim
                        && e.transform.position.distance_squared(origin) <= range_sq
                })
                .map(|e| e.id)
                .collect();
            let duration = (9 + layers * 2) * 20;
            let tables = crate::core::GameplayTables::global();
            for pid in targets {
                if let Some(eff_id) = primary
                    && eff_id >= 0
                    && let Some(eff_name) = tables.mob_effect_name(eff_id as u32)
                {
                    let amp = if layers >= 4 && secondary == primary {
                        1
                    } else {
                        0
                    };
                    self.apply_effect(pid, eff_name, amp, duration);
                }
                if layers >= 4
                    && let Some(sec_id) = secondary
                    && secondary != primary
                    && sec_id >= 0
                    && let Some(sec_name) = tables.mob_effect_name(sec_id as u32)
                {
                    self.apply_effect(pid, sec_name, 0, duration);
                }
            }
        }
    }

    fn count_beacon_pyramid_layers(&self, dim: &str, pos: BlockPos) -> i32 {
        let regs = GameRegistries::global();
        let mut layers = 0;
        for layer in 1..=4 {
            let y = pos.y - layer;
            let mut valid = true;
            'check: for dx in -layer..=layer {
                for dz in -layer..=layer {
                    let st =
                        self.get_world_block_sync(dim, BlockPos::new(pos.x + dx, y, pos.z + dz));
                    let ok = regs.block_name_from_state(st).is_some_and(|n| {
                        matches!(
                            n.as_str(),
                            "minecraft:iron_block"
                                | "minecraft:gold_block"
                                | "minecraft:emerald_block"
                                | "minecraft:diamond_block"
                                | "minecraft:netherite_block"
                        )
                    });
                    if !ok {
                        valid = false;
                        break 'check;
                    }
                }
            }
            if valid {
                layers = layer;
            } else {
                break;
            }
        }
        layers
    }

    async fn damage_anvil_block(&mut self, dim: &str, pos: BlockPos) {
        let st = self.get_world_block_in(dim, pos).await;
        let Some(name) = GameRegistries::global().block_name_from_state(st) else {
            return;
        };
        let next = match name.as_str() {
            "minecraft:anvil" => Some("minecraft:chipped_anvil"),
            "minecraft:chipped_anvil" => Some("minecraft:damaged_anvil"),
            "minecraft:damaged_anvil" => None,
            _ => return,
        };
        if let Some(next_name) = next {
            let props = BlockStateTable::global().properties(st);
            let new_st = BlockStateTable::global()
                .state_id(next_name, &props)
                .or_else(|| GameRegistries::global().block_state_id(next_name))
                .unwrap_or(0);
            self.set_world_block_in(dim, pos, new_st).await;
        } else {
            self.set_world_block_in(dim, pos, 0).await;
        }
    }

    /// Handles right-clicking a `minecraft:composter` (levels 0..=7 -> 8 -> drops bone meal).
    pub(in crate::server::level) async fn handle_composter_interact(
        &mut self,
        entity_id: EntityId,
        hand: i32,
        dim: &str,
        pos: BlockPos,
        state: u32,
    ) -> bool {
        let table = BlockStateTable::global();
        let mut props = table.properties(state);
        let level = props
            .iter()
            .find(|(k, _)| k == "level")
            .and_then(|(_, v)| v.parse::<u32>().ok())
            .unwrap_or(0);
        if level >= 8 {
            if let Some(entry) = props.iter_mut().find(|(k, _)| k == "level") {
                entry.1 = "0".to_owned();
            }
            if let Some(new_st) = table.state_id("minecraft:composter", &props) {
                self.set_world_block_in(dim, pos, new_st).await;
            }
            if let Some(bm) = ItemStack::from_name("minecraft:bone_meal", 1) {
                self.spawn_item_entity_in(
                    dim,
                    bm,
                    Vec3::new(
                        f64::from(pos.x) + 0.5,
                        f64::from(pos.y) + 1.0,
                        f64::from(pos.z) + 0.5,
                    ),
                    10,
                );
            }
            return true;
        }
        let slot = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .map(|p| {
                if hand == 1 {
                    crate::entity::OFFHAND_SLOT
                } else {
                    p.inventory.selected_slot_index()
                }
            })
            .unwrap_or(0);
        let held_name = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .map(|p| p.inventory.get(slot).item_id)
            .and_then(|id| GameRegistries::global().items.get_key_by_id(id))
            .map(ToString::to_string)
            .unwrap_or_default();
        let compostable = matches!(
            held_name.as_str(),
            "minecraft:wheat_seeds"
                | "minecraft:wheat"
                | "minecraft:apple"
                | "minecraft:carrot"
                | "minecraft:potato"
                | "minecraft:beetroot"
                | "minecraft:bread"
                | "minecraft:cake"
                | "minecraft:pumpkin"
                | "minecraft:melon_slice"
                | "minecraft:sugar_cane"
        ) || held_name.ends_with("_sapling")
            || held_name.ends_with("_leaves");
        if compostable && level < 7 {
            let next = (level + 1).min(8);
            let final_lvl = if next == 7 { 8 } else { next };
            if let Some(entry) = props.iter_mut().find(|(k, _)| k == "level") {
                entry.1 = final_lvl.to_string();
            }
            if let Some(new_st) = table.state_id("minecraft:composter", &props) {
                self.set_world_block_in(dim, pos, new_st).await;
            }
            if let Some(p) = self
                .entities
                .get_mut(&entity_id)
                .and_then(|e| e.player.as_mut())
                && p.game_mode == GameMode::Survival
            {
                let mut s = p.inventory.get(slot).clone();
                s.split(1);
                p.inventory.set(slot, s);
            }
            self.sync_inventory(entity_id);
            return true;
        }
        false
    }
}

/// Computes Anvil `(output_stack, xp_level_cost)`.
pub fn compute_anvil_result(
    left: &ItemStack,
    right: &ItemStack,
    rename_text: &str,
) -> (ItemStack, i16) {
    if left.is_empty() {
        return (ItemStack::empty(), 0);
    }
    let mut out = left.clone();
    let mut cost: i32 =
        left.components.repair_cost.unwrap_or(0) + right.components.repair_cost.unwrap_or(0);
    let mut changed = false;

    if !right.is_empty() {
        // Enchanted book or same-item combination
        let right_is_book = is_item_named(right, "minecraft:enchanted_book");
        if right_is_book || right.item_id == left.item_id {
            // Merge enchantments (from either enchantments or stored_enchantments)
            let incoming = if right_is_book && !right.components.stored_enchantments.is_empty() {
                &right.components.stored_enchantments
            } else {
                &right.components.enchantments
            };
            for &(eid, rlvl) in incoming {
                if let Some(existing) = out
                    .components
                    .enchantments
                    .iter_mut()
                    .find(|(id, _)| *id == eid)
                {
                    if existing.1 == rlvl {
                        existing.1 = (existing.1 + 1).min(5);
                    } else {
                        existing.1 = existing.1.max(rlvl);
                    }
                    cost += i32::from(existing.1);
                    changed = true;
                } else {
                    out.components.enchantments.push((eid, rlvl));
                    cost += i32::from(rlvl);
                    changed = true;
                }
            }
            // Repair durability if same item
            if right.item_id == left.item_id
                && let Some(max_dmg) = left.components.max_damage.or_else(|| left.max_damage())
                && max_dmg > 0
            {
                let l_dmg = left.components.damage.unwrap_or(0);
                let r_rem = max_dmg - right.components.damage.unwrap_or(0);
                if l_dmg > 0 {
                    let repaired = (l_dmg - r_rem - max_dmg / 8).max(0);
                    out.components.damage = Some(repaired);
                    cost += 2;
                    changed = true;
                }
            }
        }
    }

    let trimmed = rename_text.trim();
    if !trimmed.is_empty() && out.components.custom_name.as_deref() != Some(trimmed) {
        out.components.custom_name = Some(trimmed.to_owned());
        cost += 1;
        changed = true;
    }

    if !changed {
        return (ItemStack::empty(), 0);
    }
    let next_prior = out.components.repair_cost.unwrap_or(0).saturating_mul(2) + 1;
    out.components.repair_cost = Some(next_prior);
    (out, cost.clamp(1, 40) as i16)
}

fn is_item_named(stack: &ItemStack, target: &str) -> bool {
    !stack.is_empty()
        && GameRegistries::global()
            .items
            .get_key_by_id(stack.item_id)
            .is_some_and(|k| k.to_string() == target)
}

/// Checks if a brewing stand's ingredient + 3 bottle slots have at least one valid recipe.
pub fn can_brew(items: &[ItemStack; 5]) -> bool {
    if items[3].is_empty() {
        return false;
    }
    let Some(ing_name) = GameRegistries::global()
        .items
        .get_key_by_id(items[3].item_id)
        .map(ToString::to_string)
    else {
        return false;
    };
    (0..3).any(|i| brew_bottle_result(&items[i], &ing_name).is_some())
}

/// Applies brewing ingredient to all matching bottles and consumes 1 ingredient.
pub fn apply_brew(items: &mut [ItemStack; 5]) {
    let Some(ing_name) = GameRegistries::global()
        .items
        .get_key_by_id(items[3].item_id)
        .map(ToString::to_string)
    else {
        return;
    };
    for i in 0..3 {
        if let Some(result) = brew_bottle_result(&items[i], &ing_name) {
            items[i] = result;
        }
    }
    items[3].split(1);
}

fn brew_bottle_result(bottle: &ItemStack, ingredient: &str) -> Option<ItemStack> {
    if bottle.is_empty() {
        return None;
    }
    let bname = GameRegistries::global()
        .items
        .get_key_by_id(bottle.item_id)?
        .to_string();
    if !matches!(
        bname.as_str(),
        "minecraft:potion" | "minecraft:splash_potion" | "minecraft:lingering_potion"
    ) {
        return None;
    }
    let cur_potion = bottle
        .components
        .potion_id
        .as_deref()
        .unwrap_or("minecraft:water");

    // Gunpowder -> splash_potion, dragon_breath -> lingering_potion
    if ingredient == "minecraft:gunpowder" && bname == "minecraft:potion" {
        let mut out = ItemStack::from_name("minecraft:splash_potion", 1)?;
        out.components.potion_id = bottle.components.potion_id.clone();
        return Some(out);
    }
    if ingredient == "minecraft:dragon_breath" && bname == "minecraft:splash_potion" {
        let mut out = ItemStack::from_name("minecraft:lingering_potion", 1)?;
        out.components.potion_id = bottle.components.potion_id.clone();
        return Some(out);
    }

    let next_potion = match (cur_potion, ingredient) {
        ("minecraft:water", "minecraft:nether_wart") => "minecraft:awkward",
        ("minecraft:awkward", "minecraft:sugar") => "minecraft:swiftness",
        ("minecraft:awkward", "minecraft:blaze_powder") => "minecraft:strength",
        ("minecraft:awkward", "minecraft:glistering_melon_slice") => "minecraft:healing",
        ("minecraft:awkward", "minecraft:magma_cream") => "minecraft:fire_resistance",
        ("minecraft:awkward", "minecraft:pufferfish") => "minecraft:water_breathing",
        ("minecraft:awkward", "minecraft:golden_carrot") => "minecraft:night_vision",
        ("minecraft:awkward", "minecraft:ghast_tear") => "minecraft:regeneration",
        ("minecraft:awkward", "minecraft:spider_eye") => "minecraft:poison",
        ("minecraft:swiftness", "minecraft:redstone") => "minecraft:long_swiftness",
        ("minecraft:swiftness", "minecraft:glowstone_dust") => "minecraft:strong_swiftness",
        ("minecraft:strength", "minecraft:redstone") => "minecraft:long_strength",
        ("minecraft:strength", "minecraft:glowstone_dust") => "minecraft:strong_strength",
        ("minecraft:healing", "minecraft:glowstone_dust") => "minecraft:strong_healing",
        ("minecraft:fire_resistance", "minecraft:redstone") => "minecraft:long_fire_resistance",
        ("minecraft:water_breathing", "minecraft:redstone") => "minecraft:long_water_breathing",
        ("minecraft:night_vision", "minecraft:redstone") => "minecraft:long_night_vision",
        ("minecraft:regeneration", "minecraft:redstone") => "minecraft:long_regeneration",
        ("minecraft:regeneration", "minecraft:glowstone_dust") => "minecraft:strong_regeneration",
        _ => return None,
    };
    let mut out = bottle.clone();
    out.components.potion_id = Some(next_potion.to_owned());
    Some(out)
}

/// Computes stonecutter output for `input` and selected recipe index (`0 = slab x2`, `1 = stairs`, `2 = wall`).
pub fn compute_stonecutter_result(input: &ItemStack, selected: i32) -> ItemStack {
    if input.is_empty() {
        return ItemStack::empty();
    }
    let Some(name) = GameRegistries::global()
        .items
        .get_key_by_id(input.item_id)
        .map(ToString::to_string)
    else {
        return ItemStack::empty();
    };
    let base = name.strip_prefix("minecraft:").unwrap_or(&name);
    let candidates = [
        (format!("minecraft:{base}_slab"), 2u8),
        (format!("minecraft:{base}_stairs"), 1u8),
        (format!("minecraft:{base}_wall"), 1u8),
    ];
    let idx = (selected.max(0) as usize) % candidates.len();
    let (out_name, count) = &candidates[idx];
    ItemStack::from_name(out_name, *count).unwrap_or_default()
}

/// Computes Smithing Table output (Netherite upgrade or Armor Trim preserving components).
pub fn compute_smithing_result(
    template: &ItemStack,
    base: &ItemStack,
    addition: &ItemStack,
) -> ItemStack {
    if template.is_empty() || base.is_empty() || addition.is_empty() {
        return ItemStack::empty();
    }
    let regs = GameRegistries::global();
    let Some(template_name) = regs
        .items
        .get_key_by_id(template.item_id)
        .map(ToString::to_string)
    else {
        return ItemStack::empty();
    };
    let Some(base_name) = regs
        .items
        .get_key_by_id(base.item_id)
        .map(ToString::to_string)
    else {
        return ItemStack::empty();
    };
    let Some(add_name) = regs
        .items
        .get_key_by_id(addition.item_id)
        .map(ToString::to_string)
    else {
        return ItemStack::empty();
    };

    // 1. Netherite upgrade (`smithing_transform`)
    if template_name == "minecraft:netherite_upgrade_smithing_template"
        && add_name == "minecraft:netherite_ingot"
        && let Some(suffix) = base_name.strip_prefix("minecraft:diamond_")
    {
        let upgraded_name = format!("minecraft:netherite_{suffix}");
        if let Some(mut out) = ItemStack::from_name(&upgraded_name, 1) {
            out.components = base.components.clone();
            return out;
        }
    }

    // 2. Armor trim (`smithing_trim`)
    let is_armor = base_name.ends_with("_helmet")
        || base_name.ends_with("_chestplate")
        || base_name.ends_with("_leggings")
        || base_name.ends_with("_boots");
    if template_name.ends_with("_armor_trim_smithing_template") && is_armor {
        let mut out = base.clone();
        let mut custom = out.components.custom_data.clone().unwrap_or_default();
        custom.insert("trim_pattern", crate::nbt::NbtTag::String(template_name));
        custom.insert("trim_material", crate::nbt::NbtTag::String(add_name));
        out.components.custom_data = Some(custom);
        return out;
    }

    ItemStack::empty()
}

/// Computes Grindstone output (combines durability and strips non-curse enchantments).
pub fn compute_grindstone_result(top: &ItemStack, bottom: &ItemStack) -> ItemStack {
    if top.is_empty() && bottom.is_empty() {
        return ItemStack::empty();
    }
    let mut out = if !top.is_empty() && !bottom.is_empty() {
        if top.item_id != bottom.item_id {
            return ItemStack::empty();
        }
        let mut combined = top.clone();
        if let Some(max_dmg) = top.components.max_damage.or_else(|| top.max_damage())
            && max_dmg > 0
        {
            let rem1 = max_dmg - top.components.damage.unwrap_or(0);
            let rem2 = max_dmg - bottom.components.damage.unwrap_or(0);
            let bonus = max_dmg / 20;
            let total_rem = (rem1 + rem2 + bonus).min(max_dmg);
            combined.components.damage = Some((max_dmg - total_rem).max(0));
        }
        combined
    } else if !top.is_empty() {
        top.clone()
    } else {
        bottom.clone()
    };
    // Preserve curse enchantments (binding_curse, vanishing_curse) per vanilla.
    let tables = crate::core::GameplayTables::global();
    out.components.enchantments.retain(|&(eid, _)| {
        tables
            .enchantment_name(u32::from(eid))
            .is_some_and(|n| n.contains("curse"))
    });
    out.components.repair_cost = None;
    out
}

fn grindstone_xp(stack: &ItemStack) -> i32 {
    if stack.is_empty() {
        return 0;
    }
    stack
        .components
        .enchantments
        .iter()
        .map(|(_, lvl)| i32::from(*lvl) * 2)
        .sum()
}
