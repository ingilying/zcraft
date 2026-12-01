//! Unified `ContainerMenu` click engine (mirroring vanilla `AbstractContainerMenu`)
//! and lightweight adapters for Player Inventory, Chest, 3x3 Crafting Table, and Furnace.
use super::{
    ClickOutcome, Inventory, InventoryClick, ItemStack, armor_stats, container_remainder,
    fuel_burn_ticks,
    inventory::{
        ARMOR_SLOTS, CRAFT_OUT_SLOT, HOTBAR_SLOTS, MAIN_SLOTS, OFFHAND_SLOT, SLOT_COUNT,
        STORAGE_SLOTS,
    },
    match_crafting, match_smelting,
};
use crate::world::{CHEST_SLOTS, FurnaceData};

const PLAYER_STORAGE_LEN: usize = STORAGE_SLOTS.end - STORAGE_SLOTS.start;

pub fn container_slots(
    chest: &[Option<ItemStack>; CHEST_SLOTS],
    inv: &Inventory,
) -> Vec<Option<ItemStack>> {
    let mut slots = Vec::with_capacity(CHEST_SLOTS + PLAYER_STORAGE_LEN);
    slots.extend_from_slice(chest);
    slots.extend_from_slice(inv.storage_slots());
    slots
}

pub fn crafting_table_slots(
    output: Option<ItemStack>,
    grid: &[Option<ItemStack>; 9],
    inv: &Inventory,
) -> Vec<Option<ItemStack>> {
    let mut slots = Vec::with_capacity(1 + 9 + PLAYER_STORAGE_LEN);
    slots.push(output);
    slots.extend_from_slice(grid);
    slots.extend_from_slice(inv.storage_slots());
    slots
}

pub fn furnace_slots(furnace: &FurnaceData, inv: &Inventory) -> Vec<Option<ItemStack>> {
    let mut slots = Vec::with_capacity(3 + PLAYER_STORAGE_LEN);
    slots.extend_from_slice(&furnace.slots());
    slots.extend_from_slice(inv.storage_slots());
    slots
}

/// Unified menu abstraction shared across Player, Chest, Crafting Table, and Furnace windows.
pub trait ContainerMenu {
    fn slot_count(&self) -> usize;
    fn inventory(&self) -> &Inventory;
    fn inventory_mut(&mut self) -> &mut Inventory;
    fn slot(&self, idx: usize) -> Option<ItemStack>;
    fn set_slot(&mut self, idx: usize, stack: Option<ItemStack>);

    /// Whether `stack` may be placed into `idx` (`Slot.mayPlace`).
    fn may_place(&self, idx: usize, _stack: ItemStack) -> bool {
        !self.is_output_slot(idx)
    }

    /// True for crafting/smelting output slots that can only be taken from, never placed into.
    fn is_output_slot(&self, _idx: usize) -> bool {
        false
    }

    /// Whether Mode-6 double-click collect pulls matching stacks from `idx`.
    fn is_collectable(&self, idx: usize) -> bool {
        !self.is_output_slot(idx)
    }

    /// Mode 0 take from an output slot into the cursor.
    fn take_output_into_cursor(&mut self, idx: usize) -> bool {
        let Some(out) = self.slot(idx) else {
            return false;
        };
        if !take_into_cursor(self.inventory_mut(), out) {
            return false;
        }
        self.set_slot(idx, None);
        true
    }

    /// Mode 1 Shift-click on an output slot.
    fn quick_move_output(&mut self, idx: usize) -> bool {
        let Some(mut out) = self.slot(idx) else {
            return false;
        };
        let added = self.inventory_mut().give_stack_raw(out);
        if added == 0 {
            return false;
        }
        out.count -= added;
        self.set_slot(idx, (out.count > 0).then_some(out));
        true
    }

    /// Mode 1 Shift-click on a non-output slot. Returns `true` if any slot changed.
    fn quick_move(&mut self, idx: usize) -> bool;

    /// Hook run after any valid slot mutation (e.g. refresh 2x2 / 3x3 crafting output).
    fn on_slots_changed(&mut self) {}
}

/// Execute one Minecraft container click (Modes 0, 1, 2, 4, 6) against any `ContainerMenu`.
pub fn apply_menu_click<M: ContainerMenu>(menu: &mut M, click: InventoryClick) -> ClickOutcome {
    // Mode 0 click outside window (-999): drop cursor stack (LMB = all, RMB = 1).
    if click.mode == 0 && click.slot == -999 {
        if !matches!(click.button, 0 | 1) {
            return ClickOutcome::REJECTED;
        }
        let Some(car) = menu.inventory().carried() else {
            return ClickOutcome::UNCHANGED;
        };
        let (dropped, rest) = if click.button == 0 {
            (car, None)
        } else {
            car.split_one()
        };
        menu.inventory_mut().set_carried_raw(rest);
        menu.inventory_mut().bump_state_id();
        return ClickOutcome::changed(Some(dropped));
    }

    let Ok(slot) = usize::try_from(click.slot) else {
        return ClickOutcome::REJECTED;
    };
    if slot >= menu.slot_count() {
        return ClickOutcome::REJECTED;
    }

    let mut dropped = None;
    let changed = match click.mode {
        // Mode 0: Pickup / place / merge / split (or take from output slot).
        0 => {
            if !matches!(click.button, 0 | 1) {
                return ClickOutcome::REJECTED;
            }
            if menu.is_output_slot(slot) {
                if !menu.take_output_into_cursor(slot) {
                    return ClickOutcome::REJECTED;
                }
                true
            } else {
                let cur = menu.slot(slot);
                let car = menu.inventory().carried();
                if let Some(c) = car
                    && !menu.may_place(slot, c)
                {
                    return ClickOutcome::REJECTED;
                }
                let (next_slot, next_car) = merge_or_swap(click.button, cur, car);
                let did_change = next_slot != cur || next_car != car;
                if did_change {
                    menu.set_slot(slot, next_slot);
                    menu.inventory_mut().set_carried_raw(next_car);
                }
                did_change
            }
        }
        // Mode 1: Shift-click quick move.
        1 => {
            if !matches!(click.button, 0 | 1) {
                return ClickOutcome::REJECTED;
            }
            if menu.is_output_slot(slot) {
                menu.quick_move_output(slot)
            } else if menu.slot(slot).is_some() {
                menu.quick_move(slot)
            } else {
                false
            }
        }
        // Mode 2: Number-key hotbar (0..=8) or offhand (40) swap.
        2 => {
            let Some(inv_idx) = Inventory::hotbar_button_slot(click.button) else {
                return ClickOutcome::REJECTED;
            };
            if menu.is_output_slot(slot) {
                return ClickOutcome::REJECTED;
            }
            let a = menu.slot(slot);
            let b = menu.inventory().slot(inv_idx);
            if b.is_some_and(|s| !menu.may_place(slot, s))
                || !Inventory::accepts_in_slot(inv_idx, a)
            {
                return ClickOutcome::REJECTED;
            }
            if a != b {
                menu.set_slot(slot, b);
                menu.inventory_mut().set_slot_raw(inv_idx, a);
                true
            } else {
                false
            }
        }
        // Mode 4: Drop key (Q = 0 drops 1, Ctrl+Q = 1 drops full stack).
        4 => {
            if menu.is_output_slot(slot) || !matches!(click.button, 0 | 1) {
                return ClickOutcome::REJECTED;
            }
            if let Some(cur) = menu.slot(slot) {
                let (drop_stack, rest) = if click.button == 0 {
                    cur.split_one()
                } else {
                    (cur, None)
                };
                menu.set_slot(slot, rest);
                dropped = Some(drop_stack);
                true
            } else {
                false
            }
        }
        // Mode 6: Double-click collect matching items into carried stack.
        6 => {
            if click.button != 0 {
                return ClickOutcome::REJECTED;
            }
            if let Some(mut held) = menu.inventory().carried() {
                let mut collected = false;
                for idx in 0..menu.slot_count() {
                    if held.remaining_space() == 0 {
                        break;
                    }
                    if !menu.is_collectable(idx) {
                        continue;
                    }
                    if let Some(mut cur) = menu.slot(idx)
                        && held.merge_from(&mut cur) > 0
                    {
                        menu.set_slot(idx, (cur.count > 0).then_some(cur));
                        collected = true;
                    }
                }
                if collected {
                    menu.inventory_mut().set_carried_raw(Some(held));
                }
                collected
            } else {
                false
            }
        }
        _ => return ClickOutcome::REJECTED,
    };

    if changed {
        menu.on_slots_changed();
        menu.inventory_mut().bump_state_id();
        ClickOutcome::changed(dropped)
    } else {
        ClickOutcome::UNCHANGED
    }
}

/// Vanilla two-pass `moveItemStackTo`: first merge into compatible existing stacks,
/// then place remainder into empty slots within `targets`.
fn move_stack_to_slots<M, I>(menu: &mut M, src: usize, targets: I) -> bool
where
    M: ContainerMenu + ?Sized,
    I: IntoIterator<Item = usize> + Clone,
{
    let Some(mut moving) = menu.slot(src) else {
        return false;
    };
    let initial = moving.count;

    // Pass 1: merge into existing compatible stacks.
    for target in targets.clone() {
        if moving.count == 0 {
            break;
        }
        if target == src || !menu.may_place(target, moving) {
            continue;
        }
        if let Some(mut existing) = menu.slot(target)
            && existing.merge_from(&mut moving) > 0
        {
            menu.set_slot(target, Some(existing));
        }
    }

    // Pass 2: fill empty slots.
    if moving.count > 0 {
        for target in targets {
            if moving.count == 0 {
                break;
            }
            if target == src || !menu.may_place(target, moving) {
                continue;
            }
            if menu.slot(target).is_none() {
                menu.set_slot(target, Some(moving));
                moving.count = 0;
                break;
            }
        }
    }

    if moving.count == initial {
        return false;
    }
    menu.set_slot(src, (moving.count > 0).then_some(moving));
    true
}

fn take_into_cursor(inv: &mut Inventory, output: ItemStack) -> bool {
    match inv.carried() {
        None => {
            inv.set_carried_raw(Some(output));
            true
        }
        Some(mut held)
            if held.can_stack_with(output) && held.remaining_space() >= output.count =>
        {
            held.count += output.count;
            inv.set_carried_raw(Some(held));
            true
        }
        _ => false,
    }
}

fn merge_or_swap(
    button: i8,
    current: Option<ItemStack>,
    carried: Option<ItemStack>,
) -> (Option<ItemStack>, Option<ItemStack>) {
    match (button, current, carried) {
        (0, Some(mut cur), Some(mut car)) if cur.can_stack_with(car) && cur.remaining_space() > 0 => {
            cur.merge_from(&mut car);
            (Some(cur), (car.count > 0).then_some(car))
        }
        (0, cur, car) => (car, cur),
        (1, Some(cur), None) => {
            let (taken, rest) = cur.split(cur.count.div_ceil(2));
            (rest, taken)
        }
        (1, None, Some(car)) => {
            let (one, rest) = car.split_one();
            (Some(one), rest)
        }
        (1, Some(mut cur), Some(car)) if cur.can_stack_with(car) && cur.remaining_space() > 0 => {
            let (_, rest) = car.split_one();
            cur.count += 1;
            (Some(cur), rest)
        }
        (1, cur, car) => (car, cur),
        _ => (current, carried),
    }
}

// ============================================================================
// Concrete ContainerMenu adapters (Player, Chest, Crafting Table, Furnace)
// ============================================================================

struct PlayerMenu<'a>(&'a mut Inventory);

impl ContainerMenu for PlayerMenu<'_> {
    fn slot_count(&self) -> usize {
        SLOT_COUNT
    }

    fn inventory(&self) -> &Inventory {
        self.0
    }

    fn inventory_mut(&mut self) -> &mut Inventory {
        self.0
    }

    fn slot(&self, idx: usize) -> Option<ItemStack> {
        self.0.slot(idx)
    }

    fn set_slot(&mut self, idx: usize, stack: Option<ItemStack>) {
        self.0.set_slot_raw(idx, stack);
    }

    fn may_place(&self, idx: usize, stack: ItemStack) -> bool {
        !self.is_output_slot(idx) && Inventory::accepts_in_slot(idx, Some(stack))
    }

    fn is_output_slot(&self, idx: usize) -> bool {
        idx == CRAFT_OUT_SLOT
    }

    fn is_collectable(&self, idx: usize) -> bool {
        MAIN_SLOTS.contains(&idx) || HOTBAR_SLOTS.contains(&idx) || idx == OFFHAND_SLOT
    }

    fn take_output_into_cursor(&mut self, _idx: usize) -> bool {
        let Some(result) = self.0.slot(CRAFT_OUT_SLOT) else {
            return false;
        };
        if !take_into_cursor(self.0, result) {
            return false;
        }
        self.0.consume_crafting_inputs();
        true
    }

    fn quick_move_output(&mut self, _idx: usize) -> bool {
        let mut crafted = false;
        for _ in 0..64 {
            let Some(result) = self.0.slot(CRAFT_OUT_SLOT) else {
                break;
            };
            if !self.0.can_fit_full_stack(result) {
                break;
            }
            self.0.give_stack_raw(result);
            self.0.consume_crafting_inputs();
            crafted = true;
        }
        crafted
    }

    fn quick_move(&mut self, idx: usize) -> bool {
        let Some(stack) = self.slot(idx) else {
            return false;
        };
        // Shift-clicking an armor piece in main/hotbar equips it into its empty armor slot.
        if !ARMOR_SLOTS.contains(&idx)
            && stack.count == 1
            && let Some(stats) = armor_stats(stack.item)
        {
            let armor_idx = stats.slot.inventory_index();
            if self.slot(armor_idx).is_none() {
                self.set_slot(armor_idx, Some(stack));
                self.set_slot(idx, None);
                return true;
            }
        }
        let targets = if ARMOR_SLOTS.contains(&idx) {
            STORAGE_SLOTS
        } else if MAIN_SLOTS.contains(&idx) {
            HOTBAR_SLOTS
        } else {
            MAIN_SLOTS
        };
        move_stack_to_slots(self, idx, targets)
    }

    fn on_slots_changed(&mut self) {
        self.0.refresh_crafting_result();
    }
}

pub(crate) fn apply_player_click(inv: &mut Inventory, click: InventoryClick) -> ClickOutcome {
    apply_menu_click(&mut PlayerMenu(inv), click)
}

struct ChestMenu<'a> {
    chest: &'a mut [Option<ItemStack>; CHEST_SLOTS],
    inv: &'a mut Inventory,
}

impl ContainerMenu for ChestMenu<'_> {
    fn slot_count(&self) -> usize {
        CHEST_SLOTS + PLAYER_STORAGE_LEN
    }

    fn inventory(&self) -> &Inventory {
        self.inv
    }

    fn inventory_mut(&mut self) -> &mut Inventory {
        self.inv
    }

    fn slot(&self, idx: usize) -> Option<ItemStack> {
        if idx < CHEST_SLOTS {
            self.chest[idx]
        } else {
            self.inv.slot(STORAGE_SLOTS.start + (idx - CHEST_SLOTS))
        }
    }

    fn set_slot(&mut self, idx: usize, stack: Option<ItemStack>) {
        if idx < CHEST_SLOTS {
            self.chest[idx] = stack;
        } else {
            self.inv
                .set_slot_raw(STORAGE_SLOTS.start + (idx - CHEST_SLOTS), stack);
        }
    }

    fn quick_move(&mut self, idx: usize) -> bool {
        if idx < CHEST_SLOTS {
            move_stack_to_slots(self, idx, (CHEST_SLOTS..self.slot_count()).rev())
        } else {
            move_stack_to_slots(self, idx, 0..CHEST_SLOTS)
        }
    }
}

pub fn apply_chest_click(
    chest: &mut [Option<ItemStack>; CHEST_SLOTS],
    inv: &mut Inventory,
    click: InventoryClick,
) -> ClickOutcome {
    apply_menu_click(&mut ChestMenu { chest, inv }, click)
}

struct CraftingTableMenu<'a> {
    grid: &'a mut [Option<ItemStack>; 9],
    output: &'a mut Option<ItemStack>,
    inv: &'a mut Inventory,
}

impl CraftingTableMenu<'_> {
    fn consume_inputs(&mut self) {
        for cell in self.grid.iter_mut() {
            if let Some(mut s) = *cell {
                if s.count > 1 {
                    s.count -= 1;
                    *cell = Some(s);
                } else {
                    *cell = container_remainder(s.item);
                }
            }
        }
        *self.output = match_crafting(3, 3, self.grid);
    }
}

impl ContainerMenu for CraftingTableMenu<'_> {
    fn slot_count(&self) -> usize {
        1 + 9 + PLAYER_STORAGE_LEN
    }

    fn inventory(&self) -> &Inventory {
        self.inv
    }

    fn inventory_mut(&mut self) -> &mut Inventory {
        self.inv
    }

    fn slot(&self, idx: usize) -> Option<ItemStack> {
        match idx {
            0 => *self.output,
            1..=9 => self.grid[idx - 1],
            _ => self.inv.slot(STORAGE_SLOTS.start + (idx - 10)),
        }
    }

    fn set_slot(&mut self, idx: usize, stack: Option<ItemStack>) {
        match idx {
            0 => *self.output = stack,
            1..=9 => self.grid[idx - 1] = stack,
            _ => self
                .inv
                .set_slot_raw(STORAGE_SLOTS.start + (idx - 10), stack),
        }
    }

    fn is_output_slot(&self, idx: usize) -> bool {
        idx == 0
    }

    fn take_output_into_cursor(&mut self, _idx: usize) -> bool {
        let Some(res) = *self.output else {
            return false;
        };
        if !take_into_cursor(self.inv, res) {
            return false;
        }
        self.consume_inputs();
        true
    }

    fn quick_move_output(&mut self, _idx: usize) -> bool {
        let mut crafted = false;
        for _ in 0..64 {
            let Some(res) = *self.output else {
                break;
            };
            if !self.inv.can_fit_full_stack(res) {
                break;
            }
            self.inv.give_stack_raw(res);
            self.consume_inputs();
            crafted = true;
        }
        crafted
    }

    fn quick_move(&mut self, idx: usize) -> bool {
        if (1..=9).contains(&idx) {
            let Some(mut moving) = self.slot(idx) else {
                return false;
            };
            let added = self.inv.give_stack_raw(moving);
            if added == 0 {
                return false;
            }
            moving.count -= added;
            self.set_slot(idx, (moving.count > 0).then_some(moving));
            true
        } else if idx < 37 {
            move_stack_to_slots(self, idx, 37..46)
        } else {
            move_stack_to_slots(self, idx, 10..37)
        }
    }

    fn on_slots_changed(&mut self) {
        *self.output = match_crafting(3, 3, self.grid);
    }
}

pub fn apply_crafting_table_click(
    grid: &mut [Option<ItemStack>; 9],
    output: &mut Option<ItemStack>,
    inv: &mut Inventory,
    click: InventoryClick,
) -> ClickOutcome {
    apply_menu_click(&mut CraftingTableMenu { grid, output, inv }, click)
}

struct FurnaceMenu<'a> {
    furnace: &'a mut FurnaceData,
    inv: &'a mut Inventory,
}

impl ContainerMenu for FurnaceMenu<'_> {
    fn slot_count(&self) -> usize {
        3 + PLAYER_STORAGE_LEN
    }

    fn inventory(&self) -> &Inventory {
        self.inv
    }

    fn inventory_mut(&mut self) -> &mut Inventory {
        self.inv
    }

    fn slot(&self, idx: usize) -> Option<ItemStack> {
        match idx {
            0 => self.furnace.input,
            1 => self.furnace.fuel,
            2 => self.furnace.output,
            _ => self.inv.slot(STORAGE_SLOTS.start + (idx - 3)),
        }
    }

    fn set_slot(&mut self, idx: usize, stack: Option<ItemStack>) {
        match idx {
            0 => self.furnace.input = stack,
            1 => self.furnace.fuel = stack,
            2 => self.furnace.output = stack,
            _ => self
                .inv
                .set_slot_raw(STORAGE_SLOTS.start + (idx - 3), stack),
        }
    }

    fn may_place(&self, idx: usize, stack: ItemStack) -> bool {
        match idx {
            1 => fuel_burn_ticks(stack.item).is_some() || stack.item.name() == "minecraft:bucket",
            2 => false,
            _ => true,
        }
    }

    fn is_output_slot(&self, idx: usize) -> bool {
        idx == 2
    }

    fn quick_move(&mut self, idx: usize) -> bool {
        let Some(mut moving) = self.slot(idx) else {
            return false;
        };
        if idx < 3 {
            let added = self.inv.give_stack_raw(moving);
            if added == 0 {
                return false;
            }
            moving.count -= added;
            self.set_slot(idx, (moving.count > 0).then_some(moving));
            true
        } else if match_smelting(Some(moving)).is_some() {
            move_stack_to_slots(self, idx, 0..1)
        } else if fuel_burn_ticks(moving.item).is_some() {
            move_stack_to_slots(self, idx, 1..2)
        } else {
            false
        }
    }
}

pub fn apply_furnace_click(
    furnace: &mut FurnaceData,
    inv: &mut Inventory,
    click: InventoryClick,
) -> ClickOutcome {
    apply_menu_click(&mut FurnaceMenu { furnace, inv }, click)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{ClickResult, Item};

    #[test]
    fn unified_menu_handles_chest_crafting_and_furnace_modes() {
        let stone = Item::by_name("stone").unwrap();
        let oak_log = Item::by_name("oak_log").unwrap();
        let coal = Item::by_name("coal").unwrap();

        // 1. Chest: Shift-click transfers, Mode 6 collects, Mode 4 drops, single state_id bump.
        let mut chest = [None; CHEST_SLOTS];
        let mut inv = Inventory::default();
        chest[0] = ItemStack::new(stone, 10);
        inv.set_slot(36, ItemStack::new(stone, 5));
        let before_state = inv.state_id();

        let out = apply_chest_click(
            &mut chest,
            &mut inv,
            InventoryClick {
                slot: 0,
                button: 0,
                mode: 1,
            },
        );
        assert_eq!(out.result, ClickResult::Changed);
        assert!(chest[0].is_none());
        assert_eq!(inv.slot(36).unwrap().count, 15);
        assert_eq!(inv.state_id(), before_state + 1);

        // Mode 4 drop from chest slot returns exact dropped stack.
        chest[1] = ItemStack::new(stone, 4);
        let drop_one = apply_chest_click(
            &mut chest,
            &mut inv,
            InventoryClick {
                slot: 1,
                button: 0,
                mode: 4,
            },
        );
        assert_eq!(drop_one.result, ClickResult::Changed);
        assert_eq!(drop_one.dropped, ItemStack::new(stone, 1));
        assert_eq!(chest[1].unwrap().count, 3);

        // 2. Crafting table: Mode 6 double-click collects across grid + player storage,
        // and recipe refreshes automatically on slot edits.
        let mut grid = [None; 9];
        let mut output = None;
        grid[0] = ItemStack::new(oak_log, 2);
        let mut inv2 = Inventory::default();
        inv2.set_slot(36, ItemStack::new(oak_log, 3));
        inv2.set_carried(ItemStack::new(oak_log, 1));
        let collect = apply_crafting_table_click(
            &mut grid,
            &mut output,
            &mut inv2,
            InventoryClick {
                slot: 1,
                button: 0,
                mode: 6,
            },
        );
        assert_eq!(collect.result, ClickResult::Changed);
        assert_eq!(inv2.carried().unwrap().count, 6);
        assert!(grid[0].is_none());
        assert!(output.is_none());

        // 3. Furnace: fuel slot rejects non-fuel in both Mode 0 and Mode 2, accepts coal.
        let mut furnace = FurnaceData::default();
        let mut inv3 = Inventory::default();
        inv3.set_slot(36, ItemStack::new(stone, 4));
        inv3.set_slot(37, ItemStack::new(coal, 2));
        assert_eq!(
            apply_furnace_click(
                &mut furnace,
                &mut inv3,
                InventoryClick {
                    slot: 1,
                    button: 0,
                    mode: 2,
                },
            )
            .result,
            ClickResult::Rejected
        );
        assert!(furnace.fuel.is_none());

        assert_eq!(
            apply_furnace_click(
                &mut furnace,
                &mut inv3,
                InventoryClick {
                    slot: 1,
                    button: 1,
                    mode: 2,
                },
            )
            .result,
            ClickResult::Changed
        );
        assert_eq!(furnace.fuel, ItemStack::new(coal, 2));
        assert!(inv3.slot(37).is_none());
    }
}
