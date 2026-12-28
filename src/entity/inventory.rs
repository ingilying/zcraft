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
use super::menu::{
    ArmorSlotKind, DragState, SlotPolicy, apply_container_click, armor_slot_for_item,
    move_item_stack_to,
};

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

/// Per-slot policy table for the 46-slot `InventoryMenu`.
pub fn player_inventory_policies() -> [SlotPolicy; PLAYER_INVENTORY_SLOTS] {
    let mut policies = [SlotPolicy::Any; PLAYER_INVENTORY_SLOTS];
    policies[0] = SlotPolicy::OutputOnly;
    policies[5] = SlotPolicy::Armor(ArmorSlotKind::Helmet);
    policies[6] = SlotPolicy::Armor(ArmorSlotKind::Chestplate);
    policies[7] = SlotPolicy::Armor(ArmorSlotKind::Leggings);
    policies[8] = SlotPolicy::Armor(ArmorSlotKind::Boots);
    policies
}

/// 46-slot player inventory with carried cursor stack, drag session state, and `state_id` counter.
#[derive(Debug, Clone)]
pub struct Inventory {
    slots: [ItemStack; PLAYER_INVENTORY_SLOTS],
    pub carried: ItemStack,
    pub selected_hotbar: u8,
    state_id: i32,
    pub drag: DragState,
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
            state_id: 0,
            drag: DragState::default(),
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

    pub fn get_mut(&mut self, slot: usize) -> Option<&mut ItemStack> {
        self.slots.get_mut(slot)
    }

    pub fn set(&mut self, slot: usize, stack: ItemStack) -> bool {
        if slot >= PLAYER_INVENTORY_SLOTS {
            return false;
        }
        self.slots[slot] = stack;
        true
    }

    /// Swap a held wearable into its armor slot without losing stacked head items.
    pub fn equip_from_hand(&mut self, slot: usize, creative: bool) -> bool {
        let mut held = self.get(slot).clone();
        let Some(kind) = armor_slot_for_item(&held) else {
            return false;
        };
        let target = match kind {
            ArmorSlotKind::Helmet => 5,
            ArmorSlotKind::Chestplate => 6,
            ArmorSlotKind::Leggings => 7,
            ArmorSlotKind::Boots => 8,
        };
        let old = self.get(target).clone();
        if !creative
            && crate::entity::mining::enchantment_level(&old, "minecraft:binding_curse")
                .unwrap_or(0)
                > 0
        {
            return false;
        }
        let equipped = held.split(1);
        if held.is_empty() {
            held = old;
        } else if !old.is_empty() {
            return false;
        }
        self.set(target, equipped);
        self.set(slot, held);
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

    /// Increments and returns `state_id` (`(state_id + 1) & 32767`, matching Paper).
    pub fn next_state_id(&mut self) -> i32 {
        self.state_id = (self.state_id + 1) & 32767;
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
        let policies = player_inventory_policies();
        let outcome = apply_container_click(
            &mut self.slots,
            None,
            &mut self.carried,
            &mut self.drag,
            i32::from(slot_num),
            button,
            mode,
            creative,
            HOTBAR_START,
            Some(OFFHAND_SLOT),
            &policies,
            |slots, policies, idx, changed| {
                // Exact Paper InventoryMenu.quickMoveStack routing:
                let mut rem = std::mem::take(&mut slots[idx]);
                if rem.is_empty() {
                    return;
                }
                let is_shield = crate::core::GameRegistries::global()
                    .items
                    .get_key_by_id(rem.item_id)
                    .is_some_and(|k| k.to_string() == "minecraft:shield");
                let armor_target = armor_slot_for_item(&rem).map(|kind| match kind {
                    ArmorSlotKind::Helmet => 5,
                    ArmorSlotKind::Chestplate => 6,
                    ArmorSlotKind::Leggings => 7,
                    ArmorSlotKind::Boots => 8,
                });

                let moved = if idx == 0 {
                    move_item_stack_to(
                        slots,
                        policies,
                        &mut rem,
                        MAIN_INVENTORY_START,
                        HOTBAR_END,
                        true,
                        changed,
                    )
                } else if (1..9).contains(&idx) {
                    move_item_stack_to(
                        slots,
                        policies,
                        &mut rem,
                        MAIN_INVENTORY_START,
                        HOTBAR_END,
                        false,
                        changed,
                    )
                } else if let Some(armor_idx) = armor_target
                    && slots[armor_idx].is_empty()
                {
                    move_item_stack_to(
                        slots,
                        policies,
                        &mut rem,
                        armor_idx,
                        armor_idx + 1,
                        false,
                        changed,
                    )
                } else if is_shield && slots[OFFHAND_SLOT].is_empty() {
                    move_item_stack_to(
                        slots,
                        policies,
                        &mut rem,
                        OFFHAND_SLOT,
                        OFFHAND_SLOT + 1,
                        false,
                        changed,
                    )
                } else if (MAIN_INVENTORY_START..MAIN_INVENTORY_END).contains(&idx) {
                    move_item_stack_to(
                        slots,
                        policies,
                        &mut rem,
                        HOTBAR_START,
                        HOTBAR_END,
                        false,
                        changed,
                    )
                } else if (HOTBAR_START..HOTBAR_END).contains(&idx) {
                    move_item_stack_to(
                        slots,
                        policies,
                        &mut rem,
                        MAIN_INVENTORY_START,
                        MAIN_INVENTORY_END,
                        false,
                        changed,
                    )
                } else {
                    // Offhand (45) -> 9..45
                    move_item_stack_to(
                        slots,
                        policies,
                        &mut rem,
                        MAIN_INVENTORY_START,
                        HOTBAR_END,
                        false,
                        changed,
                    )
                };

                if moved && !changed.contains(&idx) {
                    changed.push(idx);
                }
                slots[idx] = rem;
            },
        );
        outcome.dropped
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
    fn equip_swaps_with_hand_and_splits_stacked_heads() {
        let mut inv = Inventory::new();
        let boots = ItemStack::from_name("minecraft:diamond_boots", 1).unwrap();
        inv.set(HOTBAR_START, boots.clone());
        assert!(inv.equip_from_hand(HOTBAR_START, false));
        assert_eq!(inv.get(8), &boots);
        inv.set(
            HOTBAR_START,
            ItemStack::from_name("minecraft:iron_boots", 1).unwrap(),
        );
        assert!(inv.equip_from_hand(HOTBAR_START, false));
        assert_eq!(inv.held_item(), &boots);
        inv.set(
            OFFHAND_SLOT,
            ItemStack::from_name("minecraft:carved_pumpkin", 3).unwrap(),
        );
        assert!(inv.equip_from_hand(OFFHAND_SLOT, false));
        assert_eq!(inv.get(OFFHAND_SLOT).count, 2);
        assert_eq!(inv.get(5).count, 1);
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
