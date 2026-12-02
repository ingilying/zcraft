//! Authoritative 46-slot player inventory storage, semantic slot accessors,
//! item insertion/consumption helpers, and armor/hand operations.
use super::{ArmorSlot, Hand, Item, ItemStack, armor_stats};
use std::ops::Range;

pub const SLOT_COUNT: usize = 46;
pub(crate) const CRAFT_OUT_SLOT: usize = 0;
pub(crate) const CRAFT_IN_SLOTS: Range<usize> = 1..5;
pub(crate) const ARMOR_SLOTS: Range<usize> = 5..9;
pub(crate) const MAIN_SLOTS: Range<usize> = 9..36;
pub(crate) const HOTBAR_SLOTS: Range<usize> = 36..45;
/// The 36 general storage slots (`main` 9..36 + `hotbar` 36..45) mirrored into external container menus.
pub(crate) const STORAGE_SLOTS: Range<usize> = 9..45;
pub(crate) const OFFHAND_SLOT: usize = 45;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InventoryClick {
    pub slot: i16,
    pub button: i8,
    pub mode: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickResult {
    Changed,
    Unchanged,
    Rejected,
}

/// Authoritative result of any container or player-inventory click action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClickOutcome {
    pub result: ClickResult,
    pub dropped: Option<ItemStack>,
}

impl ClickOutcome {
    pub const UNCHANGED: Self = Self {
        result: ClickResult::Unchanged,
        dropped: None,
    };

    pub const REJECTED: Self = Self {
        result: ClickResult::Rejected,
        dropped: None,
    };

    pub const fn changed(dropped: Option<ItemStack>) -> Self {
        Self {
            result: ClickResult::Changed,
            dropped,
        }
    }

    pub const fn is_changed(self) -> bool {
        matches!(self.result, ClickResult::Changed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inventory {
    slots: [Option<ItemStack>; SLOT_COUNT],
    carried: Option<ItemStack>,
    selected: u8,
    state_id: i32,
}

impl Default for Inventory {
    fn default() -> Self {
        Self {
            slots: [None; SLOT_COUNT],
            carried: None,
            selected: 0,
            state_id: 0,
        }
    }
}

impl Inventory {
    pub fn from_persisted(slots: [Option<ItemStack>; SLOT_COUNT], selected: u8) -> Self {
        Self {
            slots,
            carried: None,
            selected: selected.min(8),
            state_id: 0,
        }
    }

    pub fn slots(&self) -> &[Option<ItemStack>; SLOT_COUNT] {
        &self.slots
    }

    /// The 36 main + hotbar slots (`9..45`) appended to external container menus.
    pub fn storage_slots(&self) -> &[Option<ItemStack>] {
        &self.slots[STORAGE_SLOTS]
    }

    pub fn slot(&self, slot: usize) -> Option<ItemStack> {
        self.slots.get(slot).copied().flatten()
    }

    pub fn carried(&self) -> Option<ItemStack> {
        self.carried
    }

    pub fn set_slot(&mut self, slot: usize, item: Option<ItemStack>) {
        if slot < SLOT_COUNT {
            self.slots[slot] = item;
            self.bump_state_id();
        }
    }

    pub fn set_carried(&mut self, item: Option<ItemStack>) {
        self.carried = item;
        self.bump_state_id();
    }

    pub(crate) fn set_slot_raw(&mut self, slot: usize, item: Option<ItemStack>) {
        if slot < SLOT_COUNT {
            self.slots[slot] = item;
        }
    }

    pub(crate) fn set_carried_raw(&mut self, item: Option<ItemStack>) {
        self.carried = item;
    }

    pub(crate) fn bump_state_id(&mut self) {
        self.state_id = if self.state_id == i32::MAX {
            0
        } else {
            self.state_id + 1
        };
    }

    pub fn state_id(&self) -> i32 {
        self.state_id
    }

    pub fn selected(&self) -> u8 {
        self.selected
    }

    pub fn select(&mut self, slot: u8) {
        debug_assert!(slot < 9);
        self.selected = slot;
    }

    /// Resolve a player-menu slot index for the active main hand or offhand.
    pub fn hand_slot(&self, hand: Hand) -> usize {
        match hand {
            Hand::Main => Self::hotbar_slot(self.selected),
            Hand::Off => OFFHAND_SLOT,
        }
    }

    /// Resolve a hotbar index (`0..=8`) to its 46-slot player-menu index (`36..=44`).
    pub const fn hotbar_slot(index: u8) -> usize {
        HOTBAR_SLOTS.start + index as usize
    }

    /// Map a Mode-2 click button (`0..=8` hotbar, `40` offhand) to its player-menu slot index.
    pub const fn hotbar_button_slot(button: i8) -> Option<usize> {
        match button {
            0..=8 => Some(HOTBAR_SLOTS.start + button as usize),
            40 => Some(OFFHAND_SLOT),
            _ => None,
        }
    }

    pub fn hand(&self, hand: Hand) -> Option<ItemStack> {
        self.slots[self.hand_slot(hand)]
    }

    pub fn armor(&self, slot: ArmorSlot) -> Option<ItemStack> {
        self.slots[slot.inventory_index()]
    }

    pub fn offhand(&self) -> Option<ItemStack> {
        self.slots[OFFHAND_SLOT]
    }

    /// Equipped armor stacks in `[feet, legs, chest, head]` order (matching `EquipmentSlot` 2..=5).
    pub fn armor_equipment(&self) -> [Option<ItemStack>; 4] {
        [
            self.armor(ArmorSlot::Feet),
            self.armor(ArmorSlot::Legs),
            self.armor(ArmorSlot::Chest),
            self.armor(ArmorSlot::Head),
        ]
    }

    /// Sum worn armor `(total_defense, total_toughness, total_knockback_resistance)`.
    pub fn armor_totals(&self) -> (f32, f32, f32) {
        let mut defense = 0.0;
        let mut toughness = 0.0;
        let mut kb_res = 0.0;
        for slot in ArmorSlot::ALL {
            if let Some(stack) = self.armor(slot)
                && let Some(stats) = armor_stats(stack.item)
                && stats.slot == slot
            {
                defense += stats.defense;
                toughness += stats.toughness;
                kb_res += stats.knockback_resistance;
            }
        }
        (defense, toughness, kb_res)
    }

    /// Apply `durability_damage` to every damageable armor piece currently worn.
    /// Returns `(any_changed, any_broken)`.
    pub fn damage_armor(&mut self, durability_damage: u32) -> (bool, bool) {
        if durability_damage == 0 {
            return (false, false);
        }
        let mut any_changed = false;
        let mut any_broken = false;
        for slot in ArmorSlot::ALL {
            let idx = slot.inventory_index();
            let Some(mut stack) = self.slots[idx] else {
                continue;
            };
            if stack.definition().max_damage == 0
                || !armor_stats(stack.item).is_some_and(|s| s.damage_on_hurt)
            {
                continue;
            }
            if stack.damage_by(durability_damage) {
                self.slots[idx] = None;
                any_broken = true;
            } else {
                self.slots[idx] = Some(stack);
            }
            any_changed = true;
        }
        if any_changed {
            self.bump_state_id();
        }
        (any_changed, any_broken)
    }

    /// Right-click equip/swap an armor item from `hand` into its corresponding `ArmorSlot`.
    /// Returns `true` if the item was equipped/swapped.
    pub fn equip_armor_from_hand(&mut self, hand: Hand, target: ArmorSlot) -> bool {
        let hand_slot = self.hand_slot(hand);
        let Some(in_hand) = self.slots[hand_slot] else {
            return false;
        };
        if in_hand.count != 1 || !armor_stats(in_hand.item).is_some_and(|s| s.slot == target) {
            return false;
        }
        self.slots.swap(hand_slot, target.inventory_index());
        self.bump_state_id();
        true
    }

    /// Whether `stack` is allowed in player-menu `slot` (enforces `ArmorSlot` constraints).
    pub fn accepts_in_slot(slot: usize, stack: Option<ItemStack>) -> bool {
        let Some(armor_slot) = ArmorSlot::from_inventory_index(slot) else {
            return true;
        };
        match stack {
            None => true,
            Some(s) => armor_stats(s.item).is_some_and(|stats| stats.slot == armor_slot),
        }
    }

    /// Remove 1 item (or the full stack when `all` is true) from `hand`, returning what was taken.
    pub fn take_hand(&mut self, hand: Hand, all: bool) -> Option<ItemStack> {
        let slot = self.hand_slot(hand);
        let stack = self.slots[slot]?;
        let taken = if all || stack.count == 1 {
            self.slots[slot] = None;
            stack
        } else {
            let (one, rest) = stack.split_one();
            self.slots[slot] = rest;
            one
        };
        self.bump_state_id();
        Some(taken)
    }

    pub fn drop_hand(&mut self, hand: Hand, all: bool) -> ClickResult {
        if self.take_hand(hand, all).is_some() {
            ClickResult::Changed
        } else {
            ClickResult::Unchanged
        }
    }

    /// Consume 1 item from `hand` and replace it with `replacement` (for buckets, bottles, etc.).
    /// If the hand held a stack of >1, decrements the stack and inserts `replacement` into the
    /// inventory, returning `Some(replacement)` only if the inventory was completely full.
    pub fn replace_hand_one(&mut self, hand: Hand, replacement: ItemStack) -> Option<ItemStack> {
        let slot = self.hand_slot(hand);
        let mut stack = self.slots[slot]?;
        if stack.count <= 1 {
            self.slots[slot] = Some(replacement);
            self.bump_state_id();
            None
        } else {
            stack.count -= 1;
            self.slots[slot] = Some(stack);
            let added = self.give_stack_raw(replacement);
            self.bump_state_id();
            if added < replacement.count {
                ItemStack::with_damage(
                    replacement.item,
                    replacement.count - added,
                    replacement.damage,
                )
            } else {
                None
            }
        }
    }

    pub fn damage_hand(&mut self, hand: Hand, amount: u32) -> ClickResult {
        let slot = self.hand_slot(hand);
        let Some(mut stack) = self.slots[slot] else {
            return ClickResult::Unchanged;
        };
        if stack.definition().max_damage == 0 || amount == 0 {
            return ClickResult::Unchanged;
        }
        if stack.damage_by(amount) {
            self.slots[slot] = None;
        } else {
            self.slots[slot] = Some(stack);
        }
        self.bump_state_id();
        ClickResult::Changed
    }

    /// Take and clear the cursor-carried item stack, if any.
    pub fn take_carried(&mut self) -> Option<ItemStack> {
        let carried = self.carried.take()?;
        self.bump_state_id();
        Some(carried)
    }

    /// Drain all non-empty items (crafting grid, armor, main, hotbar, offhand, carried) for death drops.
    pub fn drain_all(&mut self) -> Vec<ItemStack> {
        let mut out = Vec::new();
        self.slots[CRAFT_OUT_SLOT] = None;
        for slot in self.slots[1..].iter_mut() {
            if let Some(stack) = slot.take() {
                out.push(stack);
            }
        }
        if let Some(carried) = self.carried.take() {
            out.push(carried);
        }
        if !out.is_empty() {
            self.bump_state_id();
        }
        out
    }

    /// Drain the 2x2 inventory crafting grid (slots 1..=4) and clear output slot 0.
    pub fn drain_crafting_grid(&mut self) -> Vec<ItemStack> {
        let mut out = Vec::new();
        for slot in &mut self.slots[CRAFT_IN_SLOTS] {
            if let Some(stack) = slot.take() {
                out.push(stack);
            }
        }
        self.slots[CRAFT_OUT_SLOT] = None;
        if !out.is_empty() {
            self.bump_state_id();
        }
        out
    }

    pub(crate) fn refresh_crafting_result(&mut self) {
        self.slots[CRAFT_OUT_SLOT] = crate::game::match_crafting(2, 2, &self.slots[CRAFT_IN_SLOTS]);
    }

    pub(crate) fn consume_crafting_inputs(&mut self) {
        for slot in &mut self.slots[CRAFT_IN_SLOTS] {
            if let Some(mut stack) = *slot {
                if stack.count > 1 {
                    stack.count -= 1;
                    *slot = Some(stack);
                } else {
                    *slot = crate::game::container_remainder(stack.item);
                }
            }
        }
        self.refresh_crafting_result();
    }

    pub(crate) fn can_fit_full_stack(&self, stack: ItemStack) -> bool {
        let mut remaining = stack.count;
        for slot in HOTBAR_SLOTS.chain(MAIN_SLOTS) {
            if remaining == 0 {
                return true;
            }
            match self.slots[slot] {
                None => return true,
                Some(existing) if existing.can_stack_with(stack) => {
                    remaining = remaining.saturating_sub(existing.remaining_space());
                }
                _ => {}
            }
        }
        remaining == 0
    }

    /// Insert `stack` into hotbar then main inventory without bumping `state_id`.
    pub(crate) fn give_stack_raw(&mut self, mut stack: ItemStack) -> u8 {
        let initial = stack.count;
        if stack.max_stack() == 0 || initial == 0 {
            return 0;
        }
        for slot in HOTBAR_SLOTS.chain(MAIN_SLOTS) {
            if stack.count == 0 {
                break;
            }
            if let Some(mut existing) = self.slots[slot]
                && existing.merge_from(&mut stack) > 0
            {
                self.slots[slot] = Some(existing);
            }
        }
        for slot in HOTBAR_SLOTS.chain(MAIN_SLOTS) {
            if stack.count == 0 {
                break;
            }
            if self.slots[slot].is_none() {
                let (placed, rest) = stack.split(stack.max_stack());
                self.slots[slot] = placed;
                match rest {
                    Some(r) => stack = r,
                    None => {
                        stack.count = 0;
                        break;
                    }
                }
            }
        }
        initial - stack.count
    }

    /// Insert an `ItemStack` preserving its `damage` component into hotbar then main inventory.
    /// Returns the number of items actually inserted (`0..=stack.count`).
    pub fn give_stack(&mut self, stack: ItemStack) -> u8 {
        let added = self.give_stack_raw(stack);
        if added > 0 {
            self.bump_state_id();
        }
        added
    }

    /// Add up to `count` undamaged items into hotbar then main inventory.
    /// Returns the number of items actually inserted.
    pub fn give(&mut self, item: Item, count: u32) -> u32 {
        let max_stack = u32::from(item.definition().max_stack);
        if max_stack == 0 || count == 0 {
            return 0;
        }
        let mut remaining = count;
        while remaining > 0 {
            let chunk = remaining.min(max_stack) as u8;
            let Some(stack) = ItemStack::new(item, chunk) else {
                break;
            };
            let added = u32::from(self.give_stack_raw(stack));
            remaining -= added;
            if added < u32::from(chunk) {
                break;
            }
        }
        let total_added = count - remaining;
        if total_added > 0 {
            self.bump_state_id();
        }
        total_added
    }

    pub fn swap_hands(&mut self) -> ClickResult {
        let main = self.hand_slot(Hand::Main);
        if self.slots[main] == self.slots[OFFHAND_SLOT] {
            return ClickResult::Unchanged;
        }
        self.slots.swap(main, OFFHAND_SLOT);
        self.bump_state_id();
        ClickResult::Changed
    }

    pub fn set_creative(&mut self, slot: i16, stack: Option<ItemStack>) -> ClickResult {
        let Ok(slot) = usize::try_from(slot) else {
            return ClickResult::Rejected;
        };
        if !Self::is_editable_slot(slot) {
            return ClickResult::Rejected;
        }
        if self.slots[slot] == stack {
            return ClickResult::Unchanged;
        }
        self.slots[slot] = stack;
        self.bump_state_id();
        ClickResult::Changed
    }

    /// Apply a player-inventory window click through the unified `ContainerMenu` click engine.
    pub fn click(&mut self, click: InventoryClick) -> ClickOutcome {
        super::containers::apply_player_click(self, click)
    }

    fn is_editable_slot(slot: usize) -> bool {
        CRAFT_IN_SLOTS.contains(&slot)
            || ARMOR_SLOTS.contains(&slot)
            || MAIN_SLOTS.contains(&slot)
            || HOTBAR_SLOTS.contains(&slot)
            || slot == OFFHAND_SLOT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authoritative_clicks_move_split_merge_and_reject() {
        let mut i = Inventory::default();
        assert!(i.slots().iter().all(Option::is_none));
        let stone = Item::by_name("stone").unwrap();
        i.set_slot(36, ItemStack::new(stone, 64));
        assert_eq!(
            i.click(InventoryClick {
                slot: 36,
                button: 1,
                mode: 0
            })
            .result,
            ClickResult::Changed
        );
        assert_eq!(i.carried.unwrap().count, 32);
        assert_eq!(
            i.click(InventoryClick {
                slot: 9,
                button: 1,
                mode: 0
            })
            .result,
            ClickResult::Changed
        );
        assert_eq!(i.slots[9].unwrap().count, 1);
        assert_eq!(
            i.click(InventoryClick {
                slot: 9,
                button: 0,
                mode: 0
            })
            .result,
            ClickResult::Changed
        );
        assert_eq!(i.slots[9].unwrap().count, 32);
        let before = i.clone();
        assert_eq!(
            i.click(InventoryClick {
                slot: 0,
                button: 0,
                mode: 0
            })
            .result,
            ClickResult::Rejected
        );
        assert_eq!(i, before);
        let glass = Item::by_name("glass").unwrap();
        assert_eq!(
            i.set_creative(45, ItemStack::new(glass, 2)),
            ClickResult::Changed
        );
        assert_eq!(i.hand(Hand::Off).unwrap().count, 2);
        assert_eq!(i.swap_hands(), ClickResult::Changed);
        assert_eq!(i.hand(Hand::Main).unwrap().item, glass);
        assert_eq!(i.drop_hand(Hand::Main, false), ClickResult::Changed);
        assert_eq!(i.hand(Hand::Main).unwrap().count, 1);

        let pickaxe = Item::by_name("wooden_pickaxe").unwrap();
        assert_eq!(
            i.set_creative(9, ItemStack::with_damage(pickaxe, 1, 10)),
            ClickResult::Changed
        );
        assert_eq!(
            i.click(InventoryClick {
                slot: 9,
                button: 1,
                mode: 0
            })
            .result,
            ClickResult::Changed
        );
        assert_eq!(i.carried.unwrap().damage, 10);
        assert_eq!(
            i.click(InventoryClick {
                slot: 10,
                button: 1,
                mode: 0
            })
            .result,
            ClickResult::Changed
        );
        assert_eq!(i.slots[10].unwrap().damage, 10);

        // Mode 4 drop returns the exact dropped item stack directly.
        let drop_out = i.click(InventoryClick {
            slot: 10,
            button: 0,
            mode: 4,
        });
        assert_eq!(drop_out.result, ClickResult::Changed);
        assert_eq!(drop_out.dropped, ItemStack::with_damage(pickaxe, 1, 10));
        assert!(i.slot(10).is_none());
    }
}
