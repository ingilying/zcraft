//! 46-slot player inventory (`net.minecraft.world.inventory.InventoryMenu` layout).
//!
//! Slot indices:
//! - `0`:      Crafting output
//! - `1..=4`:  2x2 crafting grid
//! - `5..=8`:  Armor (helmet, chestplate, leggings, boots)
//! - `9..=35`: Main inventory (27 slots)
//! - `36..=44`: Hotbar (9 slots)
//! - `45`:     Offhand

use super::item::ItemStack;

pub const PLAYER_INVENTORY_SLOTS: usize = 46;
pub const MAIN_INVENTORY_START: usize = 9;
pub const MAIN_INVENTORY_END: usize = 36;
pub const HOTBAR_START: usize = 36;
pub const HOTBAR_END: usize = 45;
pub const OFFHAND_SLOT: usize = 45;

/// Player container click types (`net.minecraft.world.inventory.ContainerInput`).
pub mod click_type {
    pub const PICKUP: u8 = 0;
    pub const QUICK_MOVE: u8 = 1;
    pub const SWAP: u8 = 2;
    pub const CLONE: u8 = 3;
    pub const THROW: u8 = 4;
    pub const QUICK_CRAFT: u8 = 5;
    pub const PICKUP_ALL: u8 = 6;
}

/// Returns the crafting remainder item name for container-bearing ingredients
/// (e.g. `minecraft:milk_bucket` -> `minecraft:bucket`).
pub fn crafting_remainder(item_name: &str) -> Option<&'static str> {
    match item_name {
        "minecraft:milk_bucket"
        | "minecraft:water_bucket"
        | "minecraft:lava_bucket"
        | "minecraft:powder_snow_bucket" => Some("minecraft:bucket"),
        "minecraft:honey_bottle" | "minecraft:dragon_breath" => Some("minecraft:glass_bottle"),
        "minecraft:mushroom_stew" | "minecraft:beetroot_soup" | "minecraft:rabbit_stew" => {
            Some("minecraft:bowl")
        }
        _ => None,
    }
}

/// 46-slot player inventory with carried cursor stack, drag session state, and `state_id` counter.
#[derive(Debug, Clone)]
pub struct Inventory {
    slots: [ItemStack; PLAYER_INVENTORY_SLOTS],
    pub carried: ItemStack,
    pub selected_hotbar: u8,
    state_id: i32,
    drag_mode: Option<u8>,
    drag_slots: Vec<usize>,
}

impl Default for Inventory {
    fn default() -> Self {
        Self::new()
    }
}

impl Inventory {
    pub fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| ItemStack::empty()),
            carried: ItemStack::empty(),
            selected_hotbar: 0,
            state_id: 1,
            drag_mode: None,
            drag_slots: Vec::new(),
        }
    }

    /// Creates an inventory pre-populated with basic building blocks in the hotbar.
    pub fn with_default_hotbar() -> Self {
        let mut inv = Self::new();
        for (idx, name) in [
            "minecraft:stone",
            "minecraft:grass_block",
            "minecraft:dirt",
            "minecraft:cobblestone",
            "minecraft:bedrock",
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(stack) = ItemStack::from_name(name, 64) {
                inv.slots[HOTBAR_START + idx] = stack;
            }
        }
        inv
    }

    pub fn slots(&self) -> &[ItemStack; PLAYER_INVENTORY_SLOTS] {
        &self.slots
    }

    pub fn get(&self, slot: usize) -> &ItemStack {
        &self.slots[slot]
    }

    pub fn set(&mut self, slot: usize, stack: ItemStack) -> bool {
        if slot >= PLAYER_INVENTORY_SLOTS {
            return false;
        }
        self.slots[slot] = stack;
        true
    }

    pub fn selected_slot_index(&self) -> usize {
        HOTBAR_START + usize::from(self.selected_hotbar.min(8))
    }

    pub fn held_item(&self) -> &ItemStack {
        &self.slots[self.selected_slot_index()]
    }

    pub fn held_block_state(&self) -> Option<u32> {
        self.held_item().as_block_state_id()
    }

    pub fn next_state_id(&mut self) -> i32 {
        self.state_id = self.state_id.wrapping_add(1).max(1);
        self.state_id
    }

    pub fn state_id_value(&self) -> i32 {
        self.state_id
    }

    /// Inserts `incoming` into hotbar/main inventory (stacking onto existing stacks first),
    /// returning any leftover items that did not fit.
    pub fn add_item(&mut self, mut incoming: ItemStack) -> ItemStack {
        if incoming.is_empty() {
            return ItemStack::empty();
        }

        // 1. Merge into existing compatible stacks (hotbar first, then main inventory)
        for slot in (HOTBAR_START..HOTBAR_END).chain(MAIN_INVENTORY_START..MAIN_INVENTORY_END) {
            if self.slots[slot].can_stack_with(&incoming) {
                let space = self.slots[slot]
                    .max_stack_size()
                    .saturating_sub(self.slots[slot].count);
                let move_count = space.min(incoming.count);
                if move_count > 0 {
                    self.slots[slot].count += move_count;
                    incoming.count -= move_count;
                    if incoming.count == 0 {
                        return ItemStack::empty();
                    }
                }
            }
        }

        // 2. Place into first empty slot (hotbar first, then main inventory)
        for slot in (HOTBAR_START..HOTBAR_END).chain(MAIN_INVENTORY_START..MAIN_INVENTORY_END) {
            if self.slots[slot].is_empty() {
                self.slots[slot] = incoming;
                return ItemStack::empty();
            }
        }

        incoming
    }

    /// Removes 1 item (or the entire stack when `all == true`) from the selected hotbar slot.
    pub fn drop_selected(&mut self, all: bool) -> ItemStack {
        let idx = self.selected_slot_index();
        if self.slots[idx].is_empty() {
            return ItemStack::empty();
        }
        if all {
            std::mem::take(&mut self.slots[idx])
        } else {
            self.slots[idx].split(1)
        }
    }

    /// Applies a player inventory click (`PICKUP`, `QUICK_MOVE`, `SWAP`, `CLONE`, `THROW`,
    /// `QUICK_CRAFT`, `PICKUP_ALL`), returning any item stack dropped into the world.
    pub fn click_slot(&mut self, slot_num: i16, button: u8, mode: u8) -> ItemStack {
        self.click_slot_with_creative(slot_num, button, mode, false)
    }

    /// Applies a player inventory click with explicit creative-mode flag for `CLONE` / middle-drag.
    pub fn click_slot_with_creative(
        &mut self,
        slot_num: i16,
        button: u8,
        mode: u8,
        creative: bool,
    ) -> ItemStack {
        if mode == click_type::QUICK_CRAFT {
            let phase = button % 4;
            let drag_type = button / 4; // 0 = Equal (left), 1 = Single (right), 2 = Clone (middle)
            match phase {
                0 => {
                    self.drag_mode = Some(drag_type);
                    self.drag_slots.clear();
                }
                1 => {
                    if self.drag_mode.is_some()
                        && slot_num >= 0
                        && (slot_num as usize) < PLAYER_INVENTORY_SLOTS
                    {
                        let idx = slot_num as usize;
                        if !self.drag_slots.contains(&idx)
                            && (self.slots[idx].is_empty()
                                || self.slots[idx].can_stack_with(&self.carried))
                        {
                            self.drag_slots.push(idx);
                        }
                    }
                }
                2 => {
                    if let Some(dtype) = self.drag_mode.take()
                        && !self.carried.is_empty()
                        && !self.drag_slots.is_empty()
                    {
                        let slots = std::mem::take(&mut self.drag_slots);
                        match dtype {
                            0 => {
                                // Left drag: split evenly across slots
                                let per_slot = (self.carried.count as usize / slots.len()) as u8;
                                if per_slot > 0 {
                                    for idx in slots {
                                        if self.carried.is_empty() {
                                            break;
                                        }
                                        let target = &mut self.slots[idx];
                                        if target.is_empty() {
                                            let take = per_slot
                                                .min(self.carried.count)
                                                .min(self.carried.max_stack_size());
                                            *target = self.carried.split(take);
                                        } else if target.can_stack_with(&self.carried) {
                                            let space = target
                                                .max_stack_size()
                                                .saturating_sub(target.count);
                                            let take = per_slot.min(space).min(self.carried.count);
                                            target.count += take;
                                            self.carried.split(take);
                                        }
                                    }
                                }
                            }
                            1 => {
                                // Right drag: place 1 in each slot
                                for idx in slots {
                                    if self.carried.is_empty() {
                                        break;
                                    }
                                    let target = &mut self.slots[idx];
                                    if target.is_empty() {
                                        *target = self.carried.split(1);
                                    } else if target.can_stack_with(&self.carried)
                                        && target.count < target.max_stack_size()
                                    {
                                        target.count += 1;
                                        self.carried.split(1);
                                    }
                                }
                            }
                            2 if creative => {
                                // Middle drag (Creative): full stack copy into each slot
                                let max_stack = self.carried.max_stack_size();
                                for idx in slots {
                                    if self.slots[idx].is_empty() {
                                        let mut copy = self.carried.clone();
                                        copy.count = max_stack;
                                        self.slots[idx] = copy;
                                    }
                                }
                            }
                            _ => {}
                        }
                    } else {
                        self.drag_slots.clear();
                    }
                }
                _ => {
                    self.drag_mode = None;
                    self.drag_slots.clear();
                }
            }
            return ItemStack::empty();
        }

        if slot_num < 0 || (slot_num as usize) >= PLAYER_INVENTORY_SLOTS {
            // Clicking outside window (-999) drops carried cursor stack
            if slot_num == -999 && mode == click_type::PICKUP && !self.carried.is_empty() {
                return if button == 0 {
                    std::mem::take(&mut self.carried)
                } else {
                    self.carried.split(1)
                };
            }
            return ItemStack::empty();
        }

        let idx = slot_num as usize;
        match mode {
            click_type::CLONE => {
                if creative && self.carried.is_empty() && !self.slots[idx].is_empty() {
                    let mut copy = self.slots[idx].clone();
                    copy.count = copy.max_stack_size();
                    self.carried = copy;
                }
                ItemStack::empty()
            }
            click_type::PICKUP_ALL => {
                if !self.carried.is_empty() && self.carried.count < self.carried.max_stack_size() {
                    let max_stack = self.carried.max_stack_size();
                    for scan in MAIN_INVENTORY_START..HOTBAR_END {
                        if self.carried.count >= max_stack {
                            break;
                        }
                        if self.slots[scan].can_stack_with(&self.carried) {
                            let need = max_stack - self.carried.count;
                            let take = need.min(self.slots[scan].count);
                            self.slots[scan].split(take);
                            self.carried.count += take;
                        }
                    }
                }
                ItemStack::empty()
            }
            click_type::PICKUP => {
                if button == 0 {
                    // Left click: stack or swap with cursor
                    if self.slots[idx].can_stack_with(&self.carried) {
                        let space = self.slots[idx]
                            .max_stack_size()
                            .saturating_sub(self.slots[idx].count);
                        let moved = space.min(self.carried.count);
                        self.slots[idx].count += moved;
                        self.carried.split(moved);
                    } else {
                        std::mem::swap(&mut self.slots[idx], &mut self.carried);
                    }
                } else if button == 1 {
                    // Right click: place 1 if carrying, or pick up half
                    if self.carried.is_empty() {
                        let half = self.slots[idx].count.div_ceil(2);
                        self.carried = self.slots[idx].split(half);
                    } else if self.slots[idx].is_empty() {
                        self.slots[idx] = self.carried.split(1);
                    } else if self.slots[idx].can_stack_with(&self.carried)
                        && self.slots[idx].count < self.slots[idx].max_stack_size()
                    {
                        self.slots[idx].count += 1;
                        self.carried.split(1);
                    }
                }
                ItemStack::empty()
            }
            click_type::SWAP => {
                if button <= 8 {
                    let hotbar_idx = HOTBAR_START + usize::from(button);
                    self.slots.swap(idx, hotbar_idx);
                } else if button == 40 {
                    self.slots.swap(idx, OFFHAND_SLOT);
                }
                ItemStack::empty()
            }
            click_type::QUICK_MOVE => {
                let stack = std::mem::take(&mut self.slots[idx]);
                if stack.is_empty() {
                    return ItemStack::empty();
                }
                let target_range = if (HOTBAR_START..HOTBAR_END).contains(&idx) {
                    MAIN_INVENTORY_START..MAIN_INVENTORY_END
                } else {
                    HOTBAR_START..HOTBAR_END
                };
                let mut rem = stack;
                for dst in target_range.clone() {
                    if self.slots[dst].can_stack_with(&rem) {
                        let moved = self.slots[dst]
                            .max_stack_size()
                            .saturating_sub(self.slots[dst].count)
                            .min(rem.count);
                        self.slots[dst].count += moved;
                        rem.split(moved);
                        if rem.is_empty() {
                            return ItemStack::empty();
                        }
                    }
                }
                for dst in target_range {
                    if self.slots[dst].is_empty() {
                        self.slots[dst] = rem;
                        return ItemStack::empty();
                    }
                }
                self.slots[idx] = rem;
                ItemStack::empty()
            }
            click_type::THROW => {
                if button == 0 {
                    self.slots[idx].split(1)
                } else {
                    std::mem::take(&mut self.slots[idx])
                }
            }
            _ => ItemStack::empty(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_item_stacks_and_overflows_cleanly() {
        let mut inv = Inventory::new();
        let stone = ItemStack::from_name("minecraft:stone", 50).unwrap();
        assert!(inv.add_item(stone.clone()).is_empty());
        assert_eq!(inv.get(HOTBAR_START).count, 50);

        assert!(inv.add_item(stone).is_empty());
        assert_eq!(inv.get(HOTBAR_START).count, 64);
        assert_eq!(inv.get(HOTBAR_START + 1).count, 36);
    }

    #[test]
    fn click_pickup_swap_and_throw() {
        let mut inv = Inventory::with_default_hotbar();
        // Right-click picks up half of 64 stone (32)
        inv.click_slot(HOTBAR_START as i16, 1, click_type::PICKUP);
        assert_eq!(inv.carried.count, 32);
        assert_eq!(inv.get(HOTBAR_START).count, 32);

        // Left-click puts 32 into main slot 9
        inv.click_slot(9, 0, click_type::PICKUP);
        assert!(inv.carried.is_empty());
        assert_eq!(inv.get(9).count, 32);

        // Swap slot 9 with hotbar slot 8
        inv.click_slot(9, 8, click_type::SWAP);
        assert!(inv.get(9).is_empty());
        assert_eq!(inv.get(HOTBAR_START + 8).count, 32);

        // Throw 1 item from hotbar slot 8
        let dropped = inv.click_slot((HOTBAR_START + 8) as i16, 0, click_type::THROW);
        assert_eq!(dropped.count, 1);
        assert_eq!(inv.get(HOTBAR_START + 8).count, 31);
    }
}
