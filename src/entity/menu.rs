#![allow(
    clippy::large_enum_variant,
    clippy::too_many_arguments,
    clippy::collapsible_match,
    clippy::needless_range_loop
)]
//! Container menu sessions (`net.minecraft.world.inventory`) for player 2x2 crafting,
//! crafting tables, chests, dispensers, furnaces, enchanting tables, and workstations.

use crate::core::{BlockPos, GameRegistries, GameplayTables};

use super::ItemStack;
use super::inventory::click_type;

/// Active drag (`QUICK_CRAFT`) session state matching `AbstractContainerMenu`.
#[derive(Debug, Clone, Default)]
pub struct DragState {
    /// `0` = START/IDLE, `1` = CONTINUE, `2` = END.
    pub status: u8,
    /// `0` = Equal (left), `1` = Single (right), `2` = Clone (middle).
    pub drag_type: Option<u8>,
    /// Slot indices collected during the drag.
    pub slots: Vec<usize>,
}

impl DragState {
    pub fn reset(&mut self) {
        self.status = 0;
        self.drag_type = None;
        self.slots.clear();
    }
}

/// Armor slot category for `InventoryMenu` slots `5..=8`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmorSlotKind {
    Helmet,
    Chestplate,
    Leggings,
    Boots,
}

/// Per-slot placement/pickup/stacking policy mirroring `net.minecraft.world.inventory.Slot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotPolicy {
    Any,
    OutputOnly,
    Armor(ArmorSlotKind),
    FurnaceFuel,
    LapisOnly,
    EnchantableSingle,
    BeaconPayment,
    BrewingBottle,
    BrewingFuel,
}

impl SlotPolicy {
    pub fn may_place(&self, stack: &ItemStack) -> bool {
        if stack.is_empty() {
            return true;
        }
        match self {
            Self::Any | Self::EnchantableSingle => true,
            Self::OutputOnly => false,
            Self::Armor(kind) => armor_slot_for_item(stack) == Some(*kind),
            Self::FurnaceFuel => {
                if GameplayTables::global().item_fuel_ticks(stack.item_id) > 0 {
                    return true;
                }
                item_name(stack).as_deref() == Some("minecraft:bucket")
            }
            Self::LapisOnly => item_name(stack).as_deref() == Some("minecraft:lapis_lazuli"),
            Self::BeaconPayment => matches!(
                item_name(stack).as_deref(),
                Some(
                    "minecraft:iron_ingot"
                        | "minecraft:gold_ingot"
                        | "minecraft:emerald"
                        | "minecraft:diamond"
                        | "minecraft:netherite_ingot"
                )
            ),
            Self::BrewingBottle => matches!(
                item_name(stack).as_deref(),
                Some(
                    "minecraft:potion"
                        | "minecraft:splash_potion"
                        | "minecraft:lingering_potion"
                        | "minecraft:glass_bottle"
                )
            ),
            Self::BrewingFuel => item_name(stack).as_deref() == Some("minecraft:blaze_powder"),
        }
    }

    pub fn max_stack_size(&self, stack: &ItemStack) -> u8 {
        match self {
            Self::Armor(_)
            | Self::EnchantableSingle
            | Self::BeaconPayment
            | Self::BrewingBottle => 1,
            _ => stack.max_stack_size(),
        }
    }

    pub fn can_drag_to(&self) -> bool {
        !matches!(self, Self::OutputOnly)
    }

    pub fn can_take_for_pick_all(&self) -> bool {
        !matches!(self, Self::OutputOnly)
    }
}

fn item_name(stack: &ItemStack) -> Option<String> {
    if stack.is_empty() {
        return None;
    }
    GameRegistries::global()
        .items
        .get_key_by_id(stack.item_id)
        .map(ToString::to_string)
}

/// Returns which armor slot (if any) an item can be equipped into.
pub fn armor_slot_for_item(stack: &ItemStack) -> Option<ArmorSlotKind> {
    let name = item_name(stack)?;
    if name.ends_with("_helmet")
        || name == "minecraft:turtle_helmet"
        || name == "minecraft:carved_pumpkin"
        || name.ends_with("_head")
        || name.ends_with("_skull")
    {
        Some(ArmorSlotKind::Helmet)
    } else if name.ends_with("_chestplate") || name == "minecraft:elytra" {
        Some(ArmorSlotKind::Chestplate)
    } else if name.ends_with("_leggings") {
        Some(ArmorSlotKind::Leggings)
    } else if name.ends_with("_boots") {
        Some(ArmorSlotKind::Boots)
    } else {
        None
    }
}

/// Active open menu attached to `PlayerData`.
#[derive(Debug, Clone)]
pub struct OpenMenu {
    pub container_id: i32,
    pub state_id: i32,
    pub drag: DragState,
    pub kind: OpenMenuKind,
}

/// Kind-specific container state.
#[derive(Debug, Clone)]
pub enum OpenMenuKind {
    CraftingTable {
        pos: BlockPos,
        grid: [ItemStack; 9],
        result: ItemStack,
    },
    Chest {
        pos: BlockPos,
        double_partner: Option<BlockPos>,
    },
    Dispenser {
        pos: BlockPos,
        is_dropper: bool,
    },
    Furnace {
        pos: BlockPos,
        menu_type_id: u32,
        recipe_kind: &'static str,
    },
    Enchanting {
        pos: BlockPos,
        lapis_and_item: [ItemStack; 2],
        seed: i32,
        costs: [i16; 3],
    },
    Anvil {
        pos: BlockPos,
        slots: [ItemStack; 3],
        rename_text: String,
        repair_cost: i16,
    },
    BrewingStand {
        pos: BlockPos,
    },
    Stonecutter {
        pos: BlockPos,
        slots: [ItemStack; 2],
        selected: i32,
    },
    Smithing {
        pos: BlockPos,
        slots: [ItemStack; 4],
    },
    Grindstone {
        pos: BlockPos,
        slots: [ItemStack; 3],
    },
    EnderChest {
        pos: BlockPos,
    },
    Beacon {
        pos: BlockPos,
        payment: ItemStack,
        primary: Option<i32>,
        secondary: Option<i32>,
    },
    Merchant {
        villager_id: i32,
        slots: [ItemStack; 3],
        selected_trade: usize,
    },
}

impl OpenMenu {
    pub fn new(container_id: i32, kind: OpenMenuKind) -> Self {
        Self {
            container_id,
            state_id: 0,
            drag: DragState::default(),
            kind,
        }
    }

    pub fn container_id(&self) -> i32 {
        self.container_id
    }

    pub fn state_id_value(&self) -> i32 {
        self.state_id
    }

    /// Increments and returns this menu's `state_id` (`(state_id + 1) & 32767`, matching Paper).
    pub fn next_state_id(&mut self) -> i32 {
        self.state_id = (self.state_id + 1) & 32767;
        self.state_id
    }

    pub fn menu_type_id(&self) -> u32 {
        match &self.kind {
            OpenMenuKind::CraftingTable { .. } => GameplayTables::global()
                .menu_type_id("minecraft:crafting")
                .unwrap_or(12),
            OpenMenuKind::Chest { double_partner, .. } => {
                let name = if double_partner.is_some() {
                    "minecraft:generic_9x6"
                } else {
                    "minecraft:generic_9x3"
                };
                GameplayTables::global().menu_type_id(name).unwrap_or(2)
            }
            OpenMenuKind::Dispenser { .. } => GameplayTables::global()
                .menu_type_id("minecraft:generic_3x3")
                .unwrap_or(6),
            OpenMenuKind::Furnace { menu_type_id, .. } => *menu_type_id,
            OpenMenuKind::Enchanting { .. } => GameplayTables::global()
                .menu_type_id("minecraft:enchantment")
                .unwrap_or(13),
            OpenMenuKind::Anvil { .. } => GameplayTables::global()
                .menu_type_id("minecraft:anvil")
                .unwrap_or(8),
            OpenMenuKind::BrewingStand { .. } => GameplayTables::global()
                .menu_type_id("minecraft:brewing_stand")
                .unwrap_or(11),
            OpenMenuKind::Stonecutter { .. } => GameplayTables::global()
                .menu_type_id("minecraft:stonecutter")
                .unwrap_or(24),
            OpenMenuKind::Smithing { .. } => GameplayTables::global()
                .menu_type_id("minecraft:smithing")
                .unwrap_or(22),
            OpenMenuKind::Grindstone { .. } => GameplayTables::global()
                .menu_type_id("minecraft:grindstone")
                .unwrap_or(15),
            OpenMenuKind::EnderChest { .. } => GameplayTables::global()
                .menu_type_id("minecraft:generic_9x3")
                .unwrap_or(2),
            OpenMenuKind::Beacon { .. } => GameplayTables::global()
                .menu_type_id("minecraft:beacon")
                .unwrap_or(9),
            OpenMenuKind::Merchant { .. } => GameplayTables::global()
                .menu_type_id("minecraft:merchant")
                .unwrap_or(19),
        }
    }

    pub fn title(&self) -> &'static str {
        match &self.kind {
            OpenMenuKind::CraftingTable { .. } => "Crafting",
            OpenMenuKind::Chest {
                double_partner: Some(_),
                ..
            } => "Large Chest",
            OpenMenuKind::Chest { .. } => "Chest",
            OpenMenuKind::Dispenser { is_dropper, .. } => {
                if *is_dropper {
                    "Dropper"
                } else {
                    "Dispenser"
                }
            }
            OpenMenuKind::Furnace { recipe_kind, .. } => match *recipe_kind {
                "minecraft:blasting" => "Blast Furnace",
                "minecraft:smoking" => "Smoker",
                _ => "Furnace",
            },
            OpenMenuKind::Enchanting { .. } => "Enchant",
            OpenMenuKind::Anvil { .. } => "Repair & Name",
            OpenMenuKind::BrewingStand { .. } => "Brewing Stand",
            OpenMenuKind::Stonecutter { .. } => "Stonecutter",
            OpenMenuKind::Smithing { .. } => "Upgrade Gear",
            OpenMenuKind::Grindstone { .. } => "Repair & Disenchant",
            OpenMenuKind::EnderChest { .. } => "Ender Chest",
            OpenMenuKind::Beacon { .. } => "Beacon",
            OpenMenuKind::Merchant { .. } => "Villager",
        }
    }

    pub fn chest_slots(&self) -> usize {
        match &self.kind {
            OpenMenuKind::Chest { double_partner, .. } => {
                if double_partner.is_some() {
                    54
                } else {
                    27
                }
            }
            OpenMenuKind::Dispenser { .. } => 9,
            _ => 0,
        }
    }

    /// Number of container-owned slots before the 36-slot player inventory section.
    pub fn container_slot_count(&self) -> usize {
        match &self.kind {
            OpenMenuKind::CraftingTable { .. } => 10,
            OpenMenuKind::Chest { .. } => self.chest_slots(),
            OpenMenuKind::Dispenser { .. } => 9,
            OpenMenuKind::Furnace { .. } => 3,
            OpenMenuKind::Enchanting { .. } => 2,
            OpenMenuKind::Anvil { .. } => 3,
            OpenMenuKind::BrewingStand { .. } => 5,
            OpenMenuKind::Stonecutter { .. } => 2,
            OpenMenuKind::Smithing { .. } => 4,
            OpenMenuKind::Grindstone { .. } => 3,
            OpenMenuKind::EnderChest { .. } => 27,
            OpenMenuKind::Beacon { .. } => 1,
            OpenMenuKind::Merchant { .. } => 3,
        }
    }

    /// Total number of slots exposed to the client in container slot order.
    pub fn slot_count(&self) -> usize {
        self.container_slot_count() + 36
    }

    /// Per-slot policies for all slots in this menu.
    pub fn slot_policies(&self) -> Vec<SlotPolicy> {
        let mut policies = vec![SlotPolicy::Any; self.slot_count()];
        match &self.kind {
            OpenMenuKind::CraftingTable { .. } => {
                policies[0] = SlotPolicy::OutputOnly;
            }
            OpenMenuKind::Furnace { .. } => {
                policies[1] = SlotPolicy::FurnaceFuel;
                policies[2] = SlotPolicy::OutputOnly;
            }
            OpenMenuKind::Enchanting { .. } => {
                policies[0] = SlotPolicy::EnchantableSingle;
                policies[1] = SlotPolicy::LapisOnly;
            }
            OpenMenuKind::Anvil { .. }
            | OpenMenuKind::Grindstone { .. }
            | OpenMenuKind::Merchant { .. } => {
                policies[2] = SlotPolicy::OutputOnly;
            }
            OpenMenuKind::BrewingStand { .. } => {
                policies[0] = SlotPolicy::BrewingBottle;
                policies[1] = SlotPolicy::BrewingBottle;
                policies[2] = SlotPolicy::BrewingBottle;
                policies[4] = SlotPolicy::BrewingFuel;
            }
            OpenMenuKind::Stonecutter { .. } => {
                policies[1] = SlotPolicy::OutputOnly;
            }
            OpenMenuKind::Smithing { .. } => {
                policies[3] = SlotPolicy::OutputOnly;
            }
            OpenMenuKind::Beacon { .. } => {
                policies[0] = SlotPolicy::BeaconPayment;
            }
            OpenMenuKind::Chest { .. }
            | OpenMenuKind::Dispenser { .. }
            | OpenMenuKind::EnderChest { .. } => {}
        }
        policies
    }

    /// Primary world block position for block-anchored menus.
    pub fn block_pos(&self) -> Option<BlockPos> {
        match &self.kind {
            OpenMenuKind::CraftingTable { pos, .. }
            | OpenMenuKind::Chest { pos, .. }
            | OpenMenuKind::Dispenser { pos, .. }
            | OpenMenuKind::Furnace { pos, .. }
            | OpenMenuKind::Enchanting { pos, .. }
            | OpenMenuKind::Anvil { pos, .. }
            | OpenMenuKind::BrewingStand { pos }
            | OpenMenuKind::Stonecutter { pos, .. }
            | OpenMenuKind::Smithing { pos, .. }
            | OpenMenuKind::Grindstone { pos, .. }
            | OpenMenuKind::EnderChest { pos }
            | OpenMenuKind::Beacon { pos, .. } => Some(*pos),
            OpenMenuKind::Merchant { .. } => None,
        }
    }

    /// Menus that store slots in a world block entity rather than the menu itself.
    pub fn is_block_backed(&self) -> bool {
        matches!(
            self.kind,
            OpenMenuKind::Chest { .. }
                | OpenMenuKind::Dispenser { .. }
                | OpenMenuKind::Furnace { .. }
                | OpenMenuKind::BrewingStand { .. }
        )
    }
}

/// Result of applying a single container click action.
#[derive(Debug, Clone)]
pub struct ClickOutcome {
    pub changed: Vec<usize>,
    pub dropped: ItemStack,
    pub offhand_changed: bool,
}

impl ClickOutcome {
    pub fn empty() -> Self {
        Self {
            changed: Vec::new(),
            dropped: ItemStack::empty(),
            offhand_changed: false,
        }
    }

    fn mark_changed(&mut self, idx: usize) {
        if !self.changed.contains(&idx) {
            self.changed.push(idx);
        }
    }
}

/// Moves `stack` into `slots[start..end]` (backwards when `backwards == true`),
/// respecting `SlotPolicy::may_place` and `SlotPolicy::max_stack_size`.
/// Returns `true` if any items were moved.
pub fn move_item_stack_to(
    slots: &mut [ItemStack],
    policies: &[SlotPolicy],
    stack: &mut ItemStack,
    start: usize,
    end: usize,
    backwards: bool,
    changed: &mut Vec<usize>,
) -> bool {
    if stack.is_empty() || start >= end || end > slots.len() {
        return false;
    }
    let mut anything_changed = false;

    // Pass 1: merge into existing compatible stacks.
    if stack.max_stack_size() > 1 {
        let mut idx = if backwards { end - 1 } else { start };
        loop {
            if stack.is_empty() {
                break;
            }
            let policy = policies.get(idx).copied().unwrap_or(SlotPolicy::Any);
            if !slots[idx].is_empty() && slots[idx].can_stack_with(stack) && policy.may_place(stack)
            {
                let max_stack = slots[idx]
                    .max_stack_size()
                    .min(policy.max_stack_size(&slots[idx]));
                let space = max_stack.saturating_sub(slots[idx].count);
                let moved = space.min(stack.count);
                if moved > 0 {
                    slots[idx].count += moved;
                    stack.split(moved);
                    if !changed.contains(&idx) {
                        changed.push(idx);
                    }
                    anything_changed = true;
                }
            }
            if backwards {
                if idx == start {
                    break;
                }
                idx -= 1;
            } else {
                idx += 1;
                if idx >= end {
                    break;
                }
            }
        }
    }

    // Pass 2: place into empty slots.
    if !stack.is_empty() {
        let mut idx = if backwards { end - 1 } else { start };
        loop {
            if stack.is_empty() {
                break;
            }
            let policy = policies.get(idx).copied().unwrap_or(SlotPolicy::Any);
            if slots[idx].is_empty() && policy.may_place(stack) {
                let max_stack = stack.max_stack_size().min(policy.max_stack_size(stack));
                let take = stack.count.min(max_stack);
                if take > 0 {
                    slots[idx] = stack.split(take);
                    if !changed.contains(&idx) {
                        changed.push(idx);
                    }
                    anything_changed = true;
                    break;
                }
            }
            if backwards {
                if idx == start {
                    break;
                }
                idx -= 1;
            } else {
                idx += 1;
                if idx >= end {
                    break;
                }
            }
        }
    }

    anything_changed
}

fn can_item_quick_replace(slot_item: &ItemStack, carried: &ItemStack) -> bool {
    if slot_item.is_empty() {
        return true;
    }
    slot_item.can_stack_with(carried) && slot_item.count <= carried.max_stack_size()
}

/// Unified container click & drag state machine mirroring `AbstractContainerMenu::doClick`.
///
/// - `slots`: flattened menu slots (`0..player_start` container slots, `player_start..` player slots).
/// - `offhand`: optional mutable reference to player's offhand slot when `slots` does not include
///   slot 45 (i.e. all external menus `container_id != 0`).
/// - `hotbar_start`: index within `slots` where hotbar slot 0 begins (`player_start + 27` for
///   external menus, `36` for `InventoryMenu`).
/// - `offhand_slot_idx`: index within `slots` of offhand if included (`Some(45)` for `InventoryMenu`,
///   `None` for external menus).
pub fn apply_container_click<F>(
    slots: &mut [ItemStack],
    offhand: Option<&mut ItemStack>,
    carried: &mut ItemStack,
    drag: &mut DragState,
    slot_idx: i32,
    button: u8,
    mode: u8,
    creative: bool,
    hotbar_start: usize,
    offhand_slot_idx: Option<usize>,
    policies: &[SlotPolicy],
    mut quick_move: F,
) -> ClickOutcome
where
    F: FnMut(&mut [ItemStack], &[SlotPolicy], usize, &mut Vec<usize>),
{
    let mut outcome = ClickOutcome::empty();

    // 1. QUICK_CRAFT drag state machine (Paper AbstractContainerMenu.java L398-497)
    if mode == click_type::QUICK_CRAFT {
        let expected_status = drag.status;
        drag.status = button & 3;
        if ((expected_status != 1 || drag.status != 2) && expected_status != drag.status)
            || carried.is_empty()
        {
            drag.reset();
        } else if drag.status == 0 {
            let dtype = (button >> 2) & 3;
            let valid = dtype == 0 || dtype == 1 || (dtype == 2 && creative);
            if valid {
                drag.drag_type = Some(dtype);
                drag.status = 1;
                drag.slots.clear();
            } else {
                drag.reset();
            }
        } else if drag.status == 1 {
            if slot_idx >= 0 && (slot_idx as usize) < slots.len() {
                let idx = slot_idx as usize;
                let policy = policies.get(idx).copied().unwrap_or(SlotPolicy::Any);
                let dtype = drag.drag_type.unwrap_or(0);
                if !drag.slots.contains(&idx)
                    && can_item_quick_replace(&slots[idx], carried)
                    && policy.may_place(carried)
                    && policy.can_drag_to()
                    && (dtype == 2 || usize::from(carried.count) > drag.slots.len())
                {
                    drag.slots.push(idx);
                }
            }
        } else if drag.status == 2 {
            if !drag.slots.is_empty() {
                if drag.slots.len() == 1 {
                    let single_slot = drag.slots[0] as i32;
                    let dtype = drag.drag_type.unwrap_or(0);
                    drag.reset();
                    return apply_container_click(
                        slots,
                        offhand,
                        carried,
                        drag,
                        single_slot,
                        dtype,
                        click_type::PICKUP,
                        creative,
                        hotbar_start,
                        offhand_slot_idx,
                        policies,
                        quick_move,
                    );
                }

                let source = carried.clone();
                if !source.is_empty() {
                    let dtype = drag.drag_type.unwrap_or(0);
                    let slot_count = drag.slots.len();
                    let mut remaining = carried.count;
                    let drag_slots = std::mem::take(&mut drag.slots);

                    for idx in drag_slots {
                        let policy = policies.get(idx).copied().unwrap_or(SlotPolicy::Any);
                        if can_item_quick_replace(&slots[idx], carried)
                            && policy.may_place(carried)
                            && policy.can_drag_to()
                            && (dtype == 2 || usize::from(carried.count) >= slot_count)
                        {
                            let existing = if slots[idx].is_empty() {
                                0
                            } else {
                                slots[idx].count
                            };
                            let max_size =
                                source.max_stack_size().min(policy.max_stack_size(&source));
                            let place_count = match dtype {
                                0 => (usize::from(source.count) / slot_count) as u8,
                                1 => 1,
                                2 if creative => source.max_stack_size(),
                                _ => 0,
                            };
                            let new_count = existing.saturating_add(place_count).min(max_size);
                            let delta = new_count.saturating_sub(existing);
                            if delta > 0 {
                                if dtype != 2 {
                                    remaining = remaining.saturating_sub(delta);
                                }
                                let mut placed = source.clone();
                                placed.count = new_count;
                                slots[idx] = placed;
                                outcome.mark_changed(idx);
                            }
                        }
                    }

                    if dtype != 2 {
                        if remaining == 0 {
                            *carried = ItemStack::empty();
                        } else {
                            carried.count = remaining;
                        }
                    }
                }
            }
            drag.reset();
        } else {
            drag.reset();
        }
        return outcome;
    }

    // Non-QUICK_CRAFT click while drag is active resets drag and aborts (Paper L498-499).
    if drag.status != 0 {
        drag.reset();
        return outcome;
    }

    // 2. Outside-window drop (-999)
    if slot_idx == -999 {
        if (mode == click_type::PICKUP || mode == click_type::QUICK_MOVE)
            && (button == 0 || button == 1)
            && !carried.is_empty()
        {
            outcome.dropped = if button == 0 {
                std::mem::take(carried)
            } else {
                carried.split(1)
            };
        }
        return outcome;
    }

    if slot_idx < 0 || (slot_idx as usize) >= slots.len() {
        return outcome;
    }
    let idx = slot_idx as usize;
    let policy = policies.get(idx).copied().unwrap_or(SlotPolicy::Any);

    match mode {
        click_type::PICKUP if button == 0 || button == 1 => {
            let primary = button == 0;
            if slots[idx].is_empty() {
                if !carried.is_empty() && policy.may_place(carried) {
                    let amount = if primary { carried.count } else { 1 };
                    let max_size = carried.max_stack_size().min(policy.max_stack_size(carried));
                    let take = amount.min(max_size).min(carried.count);
                    if take > 0 {
                        slots[idx] = carried.split(take);
                        outcome.mark_changed(idx);
                    }
                }
            } else if carried.is_empty() {
                let amount = if primary {
                    slots[idx].count
                } else {
                    slots[idx].count.div_ceil(2)
                };
                *carried = slots[idx].split(amount);
                outcome.mark_changed(idx);
            } else if policy.may_place(carried) {
                if slots[idx].can_stack_with(carried) {
                    let amount = if primary { carried.count } else { 1 };
                    let max_size = slots[idx]
                        .max_stack_size()
                        .min(policy.max_stack_size(&slots[idx]));
                    let space = max_size.saturating_sub(slots[idx].count);
                    let moved = amount.min(space).min(carried.count);
                    if moved > 0 {
                        slots[idx].count += moved;
                        carried.split(moved);
                        outcome.mark_changed(idx);
                    }
                } else if carried.count <= policy.max_stack_size(carried) {
                    std::mem::swap(&mut slots[idx], carried);
                    outcome.mark_changed(idx);
                }
            } else if slots[idx].can_stack_with(carried) {
                // Output slot: stack output into carried cursor if it fits (Paper L552-558)
                let space = carried.max_stack_size().saturating_sub(carried.count);
                if slots[idx].count <= space {
                    let taken = std::mem::take(&mut slots[idx]);
                    carried.count += taken.count;
                    outcome.mark_changed(idx);
                }
            }
        }
        click_type::QUICK_MOVE if button == 0 || button == 1 => {
            if !slots[idx].is_empty() {
                quick_move(slots, policies, idx, &mut outcome.changed);
            }
        }
        click_type::SWAP if button <= 8 || button == 40 => {
            if button <= 8 {
                let hotbar_idx = hotbar_start + usize::from(button);
                if hotbar_idx < slots.len() && hotbar_idx != idx {
                    let source_empty = slots[hotbar_idx].is_empty();
                    let target_empty = slots[idx].is_empty();
                    if !source_empty || !target_empty {
                        if source_empty {
                            slots[hotbar_idx] = std::mem::take(&mut slots[idx]);
                            outcome.mark_changed(idx);
                            outcome.mark_changed(hotbar_idx);
                        } else if target_empty {
                            if policy.may_place(&slots[hotbar_idx]) {
                                let max_size = policy.max_stack_size(&slots[hotbar_idx]);
                                if slots[hotbar_idx].count > max_size {
                                    slots[idx] = slots[hotbar_idx].split(max_size);
                                } else {
                                    slots[idx] = std::mem::take(&mut slots[hotbar_idx]);
                                }
                                outcome.mark_changed(idx);
                                outcome.mark_changed(hotbar_idx);
                            }
                        } else if policy.may_place(&slots[hotbar_idx]) {
                            let max_size = policy.max_stack_size(&slots[hotbar_idx]);
                            if slots[hotbar_idx].count <= max_size {
                                slots.swap(idx, hotbar_idx);
                                outcome.mark_changed(idx);
                                outcome.mark_changed(hotbar_idx);
                            }
                        }
                    }
                }
            } else if button == 40 {
                // Swap with offhand
                if let Some(off_idx) = offhand_slot_idx {
                    if off_idx < slots.len() && off_idx != idx {
                        let source_empty = slots[off_idx].is_empty();
                        let target_empty = slots[idx].is_empty();
                        if !source_empty || !target_empty {
                            if source_empty {
                                slots[off_idx] = std::mem::take(&mut slots[idx]);
                                outcome.mark_changed(idx);
                                outcome.mark_changed(off_idx);
                                outcome.offhand_changed = true;
                            } else if target_empty {
                                if policy.may_place(&slots[off_idx]) {
                                    let max_size = policy.max_stack_size(&slots[off_idx]);
                                    if slots[off_idx].count > max_size {
                                        slots[idx] = slots[off_idx].split(max_size);
                                    } else {
                                        slots[idx] = std::mem::take(&mut slots[off_idx]);
                                    }
                                    outcome.mark_changed(idx);
                                    outcome.mark_changed(off_idx);
                                    outcome.offhand_changed = true;
                                }
                            } else if policy.may_place(&slots[off_idx]) {
                                let max_size = policy.max_stack_size(&slots[off_idx]);
                                if slots[off_idx].count <= max_size {
                                    slots.swap(idx, off_idx);
                                    outcome.mark_changed(idx);
                                    outcome.mark_changed(off_idx);
                                    outcome.offhand_changed = true;
                                }
                            }
                        }
                    }
                } else if let Some(off_stack) = offhand {
                    let source_empty = off_stack.is_empty();
                    let target_empty = slots[idx].is_empty();
                    if !source_empty || !target_empty {
                        if source_empty {
                            *off_stack = std::mem::take(&mut slots[idx]);
                            outcome.mark_changed(idx);
                            outcome.offhand_changed = true;
                        } else if target_empty {
                            if policy.may_place(off_stack) {
                                let max_size = policy.max_stack_size(off_stack);
                                if off_stack.count > max_size {
                                    slots[idx] = off_stack.split(max_size);
                                } else {
                                    slots[idx] = std::mem::take(off_stack);
                                }
                                outcome.mark_changed(idx);
                                outcome.offhand_changed = true;
                            }
                        } else if policy.may_place(off_stack) {
                            let max_size = policy.max_stack_size(off_stack);
                            if off_stack.count <= max_size {
                                std::mem::swap(&mut slots[idx], off_stack);
                                outcome.mark_changed(idx);
                                outcome.offhand_changed = true;
                            }
                        }
                    }
                }
            }
        }
        click_type::CLONE => {
            if creative && carried.is_empty() && !slots[idx].is_empty() {
                let mut copy = slots[idx].clone();
                copy.count = copy.max_stack_size();
                *carried = copy;
            }
        }
        click_type::THROW => {
            if carried.is_empty() && !slots[idx].is_empty() {
                outcome.dropped = if button == 0 {
                    slots[idx].split(1)
                } else {
                    std::mem::take(&mut slots[idx])
                };
                outcome.mark_changed(idx);
            }
        }
        click_type::PICKUP_ALL => {
            // Paper AbstractContainerMenu.java L621-644:
            // Two-pass gather (non-full stacks first, then full stacks), respecting button direction.
            if !carried.is_empty()
                && carried.count < carried.max_stack_size()
                && slots[idx].is_empty()
            {
                let max_stack = carried.max_stack_size();
                let forward = button == 0;
                for pass in 0..2 {
                    let mut scan = if forward { 0 } else { slots.len() - 1 };
                    loop {
                        if carried.count >= max_stack {
                            break;
                        }
                        let target_policy = policies.get(scan).copied().unwrap_or(SlotPolicy::Any);
                        if !slots[scan].is_empty()
                            && target_policy.can_take_for_pick_all()
                            && slots[scan].can_stack_with(carried)
                            && (pass != 0 || slots[scan].count != slots[scan].max_stack_size())
                        {
                            let need = max_stack.saturating_sub(carried.count);
                            let take = need.min(slots[scan].count);
                            if take > 0 {
                                slots[scan].split(take);
                                carried.count += take;
                                outcome.mark_changed(scan);
                            }
                        }
                        if forward {
                            scan += 1;
                            if scan >= slots.len() {
                                break;
                            }
                        } else {
                            if scan == 0 {
                                break;
                            }
                            scan -= 1;
                        }
                    }
                }
            }
        }
        _ => {}
    }

    outcome
}

/// Applies a container click to an external menu's flattened slot vector using the unified
/// Paper-aligned state machine (`PICKUP`, `QUICK_MOVE`, `SWAP` incl. offhand, `CLONE`, `THROW`,
/// `QUICK_CRAFT`, `PICKUP_ALL`).
pub fn click_menu_slots(
    slots: &mut [ItemStack],
    offhand: Option<&mut ItemStack>,
    carried: &mut ItemStack,
    drag: &mut DragState,
    slot_idx: i32,
    button: u8,
    mode: u8,
    creative: bool,
    container_start: usize,
    container_end: usize,
    player_start: usize,
    policies: &[SlotPolicy],
) -> ClickOutcome {
    apply_container_click(
        slots,
        offhand,
        carried,
        drag,
        slot_idx,
        button,
        mode,
        creative,
        player_start + 27,
        None,
        policies,
        |slots, policies, idx, changed| {
            let mut rem = std::mem::take(&mut slots[idx]);
            if rem.is_empty() {
                return;
            }
            let moved = if idx < player_start {
                // Container -> player inventory: backwards (hotbar right-to-left first, Paper parity)
                move_item_stack_to(
                    slots,
                    policies,
                    &mut rem,
                    player_start,
                    slots.len(),
                    true,
                    changed,
                )
            } else {
                // Player inventory -> container: forwards
                move_item_stack_to(
                    slots,
                    policies,
                    &mut rem,
                    container_start,
                    container_end,
                    false,
                    changed,
                )
            };
            if moved && !changed.contains(&idx) {
                changed.push(idx);
            }
            slots[idx] = rem;
        },
    )
}

/// Furnace-specific quick-move (`AbstractFurnaceMenu::quickMoveStack`) preserving generic slot
/// click state machine for everything else.
pub fn click_furnace_menu_slots<F>(
    slots: &mut [ItemStack],
    offhand: Option<&mut ItemStack>,
    carried: &mut ItemStack,
    drag: &mut DragState,
    slot_idx: i32,
    button: u8,
    mode: u8,
    creative: bool,
    policies: &[SlotPolicy],
    is_smeltable: F,
) -> ClickOutcome
where
    F: Fn(&ItemStack) -> bool,
{
    apply_container_click(
        slots,
        offhand,
        carried,
        drag,
        slot_idx,
        button,
        mode,
        creative,
        30,
        None,
        policies,
        |slots, policies, idx, changed| {
            let mut rem = std::mem::take(&mut slots[idx]);
            if rem.is_empty() {
                return;
            }
            let moved = if idx == 2 {
                move_item_stack_to(slots, policies, &mut rem, 3, 39, true, changed)
            } else if idx == 0 || idx == 1 {
                move_item_stack_to(slots, policies, &mut rem, 3, 39, false, changed)
            } else if is_smeltable(&rem) {
                move_item_stack_to(slots, policies, &mut rem, 0, 1, false, changed)
            } else if is_fuel(&rem) {
                move_item_stack_to(slots, policies, &mut rem, 1, 2, false, changed)
            } else if (3..30).contains(&idx) {
                move_item_stack_to(slots, policies, &mut rem, 30, 39, false, changed)
            } else if (30..39).contains(&idx) {
                move_item_stack_to(slots, policies, &mut rem, 3, 30, false, changed)
            } else {
                false
            };
            if moved && !changed.contains(&idx) {
                changed.push(idx);
            }
            slots[idx] = rem;
        },
    )
}

fn is_fuel(stack: &ItemStack) -> bool {
    !stack.is_empty() && GameplayTables::global().item_fuel_ticks(stack.item_id) > 0
}

/// Consumes one item from every non-empty crafting grid slot.
pub fn consume_crafting_grid(grid: &mut [ItemStack]) {
    let regs = GameRegistries::global();
    for cell in grid.iter_mut() {
        if !cell.is_empty() {
            let rem = regs
                .items
                .get_key_by_id(cell.item_id)
                .map(ToString::to_string)
                .and_then(|n| crate::entity::inventory::crafting_remainder(&n));
            cell.split(1);
            if cell.is_empty()
                && let Some(rem_name) = rem
                && let Some(rem_stack) = ItemStack::from_name(rem_name, 1)
            {
                *cell = rem_stack;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::inventory::Inventory;

    #[test]
    fn quick_craft_single_slot_fallback_and_non_drag_reset() {
        let mut inv = Inventory::new();
        inv.carried = ItemStack::from_name("minecraft:stone", 5).unwrap();
        // Drag over a single slot -> Paper falls back to normal PICKUP(slot, dtype)
        inv.click_slot(-999, 0, click_type::QUICK_CRAFT);
        inv.click_slot(9, 1, click_type::QUICK_CRAFT);
        inv.click_slot(-999, 2, click_type::QUICK_CRAFT);
        assert_eq!(inv.get(9).count, 5);
        assert!(inv.carried.is_empty());

        // Start drag, then interrupt with non-QUICK_CRAFT click -> drag resets and click is aborted
        inv.carried = ItemStack::from_name("minecraft:dirt", 4).unwrap();
        inv.click_slot(-999, 0, click_type::QUICK_CRAFT);
        inv.click_slot(10, 1, click_type::QUICK_CRAFT);
        assert_eq!(inv.drag.status, 1);
        inv.click_slot(10, 0, click_type::PICKUP);
        assert_eq!(inv.drag.status, 0);
        assert!(inv.get(10).is_empty());
        assert_eq!(inv.carried.count, 4);
    }

    #[test]
    fn slot_policies_enforce_armor_and_furnace_output() {
        let mut inv = Inventory::new();
        inv.carried = ItemStack::from_name("minecraft:stone", 16).unwrap();
        // Stone cannot be placed in helmet slot (5)
        inv.click_slot(5, 0, click_type::PICKUP);
        assert!(inv.get(5).is_empty());
        assert_eq!(inv.carried.count, 16);

        // Helmet can be placed in helmet slot (5)
        inv.carried = ItemStack::from_name("minecraft:diamond_helmet", 1).unwrap();
        inv.click_slot(5, 0, click_type::PICKUP);
        assert_eq!(inv.get(5).count, 1);
        assert!(inv.carried.is_empty());

        // Furnace output slot (2) blocks placing items
        let menu = OpenMenu::new(
            1,
            OpenMenuKind::Furnace {
                pos: BlockPos::new(0, 0, 0),
                menu_type_id: 14,
                recipe_kind: "minecraft:smelting",
            },
        );
        let policies = menu.slot_policies();
        let mut slots = vec![ItemStack::empty(); menu.slot_count()];
        let mut carried = ItemStack::from_name("minecraft:iron_ingot", 4).unwrap();
        let mut drag = DragState::default();
        let _ = click_menu_slots(
            &mut slots,
            None,
            &mut carried,
            &mut drag,
            2,
            0,
            click_type::PICKUP,
            false,
            0,
            2,
            3,
            &policies,
        );
        assert!(slots[2].is_empty());
        assert_eq!(carried.count, 4);
    }

    #[test]
    fn pickup_all_prefers_non_full_stacks_before_full_stacks() {
        let mut inv = Inventory::new();
        inv.set(9, ItemStack::from_name("minecraft:stone", 64).unwrap());
        inv.set(10, ItemStack::from_name("minecraft:stone", 10).unwrap());
        inv.carried = ItemStack::from_name("minecraft:stone", 60).unwrap();
        // Click empty slot 11 with PICKUP_ALL -> must take 4 from non-full slot 10, leaving slot 9 untouched!
        inv.click_slot(11, 0, click_type::PICKUP_ALL);
        assert_eq!(inv.carried.count, 64);
        assert_eq!(inv.get(9).count, 64);
        assert_eq!(inv.get(10).count, 6);
    }

    #[test]
    fn external_container_quick_move_backwards_and_offhand_swap() {
        let menu = OpenMenu::new(
            1,
            OpenMenuKind::Dispenser {
                pos: BlockPos::new(0, 0, 0),
                is_dropper: false,
            },
        );
        assert_eq!(menu.container_slot_count(), 9);
        assert_eq!(menu.slot_count(), 45);

        let policies = menu.slot_policies();
        let mut slots = vec![ItemStack::empty(); menu.slot_count()];
        slots[0] = ItemStack::from_name("minecraft:arrow", 16).unwrap();
        let mut offhand = ItemStack::from_name("minecraft:shield", 1).unwrap();
        let mut carried = ItemStack::empty();
        let mut drag = DragState::default();

        // Shift-click from dispenser slot 0 -> fills hotbar right-to-left (slot 44 = last hotbar slot)
        let _ = click_menu_slots(
            &mut slots,
            Some(&mut offhand),
            &mut carried,
            &mut drag,
            0,
            0,
            click_type::QUICK_MOVE,
            false,
            0,
            9,
            9,
            &policies,
        );
        assert!(slots[0].is_empty());
        assert_eq!(slots[44].count, 16);

        // Press F (SWAP button 40) on slot 44 -> swaps arrows with offhand shield
        let outcome = click_menu_slots(
            &mut slots,
            Some(&mut offhand),
            &mut carried,
            &mut drag,
            44,
            40,
            click_type::SWAP,
            false,
            0,
            9,
            9,
            &policies,
        );
        assert!(outcome.offhand_changed);
        assert_eq!(offhand.count, 16);
        assert_eq!(slots[44].count, 1);
    }
    #[test]
    fn furnace_quick_move_routes_smeltable_and_fuel_like_paper() {
        let menu = OpenMenu::new(
            1,
            OpenMenuKind::Furnace {
                pos: BlockPos::new(0, 0, 0),
                menu_type_id: 14,
                recipe_kind: "minecraft:smelting",
            },
        );
        let policies = menu.slot_policies();
        let mut slots = vec![ItemStack::empty(); menu.slot_count()];
        let mut carried = ItemStack::empty();
        let mut drag = DragState::default();
        let smeltable =
            |stack: &ItemStack| item_name(stack).as_deref() == Some("minecraft:raw_iron");

        // Player main inventory coal -> fuel slot 1, never input slot 0.
        slots[3] = ItemStack::from_name("minecraft:coal", 8).unwrap();
        let _ = click_furnace_menu_slots(
            &mut slots,
            None,
            &mut carried,
            &mut drag,
            3,
            0,
            click_type::QUICK_MOVE,
            false,
            &policies,
            smeltable,
        );
        assert!(slots[0].is_empty());
        assert_eq!(slots[1].count, 8);

        // Player main inventory raw iron -> input slot 0.
        slots[4] = ItemStack::from_name("minecraft:raw_iron", 5).unwrap();
        let _ = click_furnace_menu_slots(
            &mut slots,
            None,
            &mut carried,
            &mut drag,
            4,
            0,
            click_type::QUICK_MOVE,
            false,
            &policies,
            smeltable,
        );
        assert_eq!(slots[0].count, 5);
        assert!(slots[4].is_empty());

        // Container slots 0 and 1 shift-click back into player inventory.
        let _ = click_furnace_menu_slots(
            &mut slots,
            None,
            &mut carried,
            &mut drag,
            0,
            0,
            click_type::QUICK_MOVE,
            false,
            &policies,
            smeltable,
        );
        assert!(slots[0].is_empty());
        let _ = click_furnace_menu_slots(
            &mut slots,
            None,
            &mut carried,
            &mut drag,
            1,
            0,
            click_type::QUICK_MOVE,
            false,
            &policies,
            smeltable,
        );
        assert!(slots[1].is_empty());
        assert!(slots[3..39].iter().any(|s| !s.is_empty()));

        // Output slot shift-click also moves into player inventory.
        slots[2] = ItemStack::from_name("minecraft:iron_ingot", 3).unwrap();
        let _ = click_furnace_menu_slots(
            &mut slots,
            None,
            &mut carried,
            &mut drag,
            2,
            0,
            click_type::QUICK_MOVE,
            false,
            &policies,
            smeltable,
        );
        assert!(slots[2].is_empty());

        // Manual placement rules unchanged: fuel may still be placed directly in input slot 0.
        let mut carried_manual = ItemStack::from_name("minecraft:coal", 1).unwrap();
        let _ = click_furnace_menu_slots(
            &mut slots,
            None,
            &mut carried_manual,
            &mut drag,
            0,
            0,
            click_type::PICKUP,
            false,
            &policies,
            smeltable,
        );
        assert_eq!(slots[0].count, 1);
        assert!(carried_manual.is_empty());
    }
}
