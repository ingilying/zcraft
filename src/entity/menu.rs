#![allow(
    clippy::large_enum_variant,
    clippy::too_many_arguments,
    clippy::collapsible_match,
    clippy::needless_range_loop
)]
//! Container menu sessions (`net.minecraft.world.inventory`) for player 2x2 crafting,
//! crafting tables, chests, furnaces, enchanting tables and signs (Phase 5 Steps 5-6/10).

use crate::core::BlockPos;

use super::ItemStack;

/// Active open menu attached to `PlayerData`.
#[derive(Debug, Clone)]
pub struct OpenMenu {
    pub container_id: i32,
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
    pub fn container_id(&self) -> i32 {
        self.container_id
    }

    pub fn menu_type_id(&self) -> u32 {
        match &self.kind {
            OpenMenuKind::CraftingTable { .. } => crate::core::GameplayTables::global()
                .menu_type_id("minecraft:crafting")
                .unwrap_or(12),
            OpenMenuKind::Chest { double_partner, .. } => {
                let name = if double_partner.is_some() {
                    "minecraft:generic_9x6"
                } else {
                    "minecraft:generic_9x3"
                };
                crate::core::GameplayTables::global()
                    .menu_type_id(name)
                    .unwrap_or(2)
            }
            OpenMenuKind::Furnace { menu_type_id, .. } => *menu_type_id,
            OpenMenuKind::Enchanting { .. } => crate::core::GameplayTables::global()
                .menu_type_id("minecraft:enchantment")
                .unwrap_or(13),
            OpenMenuKind::Anvil { .. } => crate::core::GameplayTables::global()
                .menu_type_id("minecraft:anvil")
                .unwrap_or(8),
            OpenMenuKind::BrewingStand { .. } => crate::core::GameplayTables::global()
                .menu_type_id("minecraft:brewing_stand")
                .unwrap_or(11),
            OpenMenuKind::Stonecutter { .. } => crate::core::GameplayTables::global()
                .menu_type_id("minecraft:stonecutter")
                .unwrap_or(24),
            OpenMenuKind::Smithing { .. } => crate::core::GameplayTables::global()
                .menu_type_id("minecraft:smithing")
                .unwrap_or(22),
            OpenMenuKind::Grindstone { .. } => crate::core::GameplayTables::global()
                .menu_type_id("minecraft:grindstone")
                .unwrap_or(15),
            OpenMenuKind::EnderChest { .. } => crate::core::GameplayTables::global()
                .menu_type_id("minecraft:generic_9x3")
                .unwrap_or(2),
            OpenMenuKind::Beacon { .. } => crate::core::GameplayTables::global()
                .menu_type_id("minecraft:beacon")
                .unwrap_or(9),
            OpenMenuKind::Merchant { .. } => crate::core::GameplayTables::global()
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
            _ => 0,
        }
    }

    /// Total number of slots exposed to the client in container slot order.
    pub fn slot_count(&self) -> usize {
        match &self.kind {
            OpenMenuKind::CraftingTable { .. } => 46, // 1 output + 9 grid + 36 player
            OpenMenuKind::Chest { .. } => self.chest_slots() + 36,
            OpenMenuKind::Furnace { .. } => 39, // input + fuel + output + 36 player
            OpenMenuKind::Enchanting { .. } => 38, // item + lapis + 36 player
            OpenMenuKind::Anvil { .. } => 39,   // left + right + out + 36 player
            OpenMenuKind::BrewingStand { .. } => 41, // 3 bottles + ing + fuel + 36 player
            OpenMenuKind::Stonecutter { .. } => 38, // input + out + 36 player
            OpenMenuKind::Smithing { .. } => 40, // template + base + add + out + 36 player
            OpenMenuKind::Grindstone { .. } => 39, // top + bot + out + 36 player
            OpenMenuKind::EnderChest { .. } => 63, // 27 + 36 player
            OpenMenuKind::Beacon { .. } => 37,  // payment + 36 player
            OpenMenuKind::Merchant { .. } => 39, // payA + payB + out + 36 player
        }
    }

    /// Menus that store slots in a world block entity rather than the menu itself.
    pub fn is_block_backed(&self) -> bool {
        matches!(
            self.kind,
            OpenMenuKind::Chest { .. }
                | OpenMenuKind::Furnace { .. }
                | OpenMenuKind::BrewingStand { .. }
        )
    }
}

use super::inventory::click_type;

/// Applies a container click to a flattened slot vector and returns the changed slot indices
/// plus any stack dropped into the world. `player_start..` is the 36-slot player section
/// (main inventory followed by hotbar); `container_start..container_end` are menu-owned slots.
pub fn click_menu_slots(
    slots: &mut [ItemStack],
    carried: &mut ItemStack,
    slot_idx: i32,
    button: u8,
    mode: u8,
    container_start: usize,
    container_end: usize,
    player_start: usize,
    blocked: &[usize],
) -> (Vec<usize>, ItemStack) {
    let mut changed = Vec::new();
    if slot_idx == -999 {
        return if mode == click_type::PICKUP && !carried.is_empty() {
            let dropped = if button == 0 {
                std::mem::take(carried)
            } else {
                carried.split(1)
            };
            (changed, dropped)
        } else {
            (changed, ItemStack::empty())
        };
    }
    if slot_idx < 0 || slot_idx as usize >= slots.len() {
        return (changed, ItemStack::empty());
    }
    let idx = slot_idx as usize;
    let blocked_slot = blocked.contains(&idx);
    let mut dropped = ItemStack::empty();

    match mode {
        click_type::PICKUP if !blocked_slot => {
            if button == 0 {
                if slots[idx].can_stack_with(carried) {
                    let space = slots[idx].max_stack_size().saturating_sub(slots[idx].count);
                    let moved = space.min(carried.count);
                    if moved > 0 {
                        slots[idx].count += moved;
                        carried.split(moved);
                        changed.push(idx);
                    }
                } else {
                    std::mem::swap(&mut slots[idx], carried);
                    changed.push(idx);
                }
            } else if button == 1 {
                if carried.is_empty() {
                    if !slots[idx].is_empty() {
                        let half = slots[idx].count.div_ceil(2);
                        *carried = slots[idx].split(half);
                        changed.push(idx);
                    }
                } else if slots[idx].is_empty() {
                    slots[idx] = carried.split(1);
                    changed.push(idx);
                } else if slots[idx].can_stack_with(carried)
                    && slots[idx].count < slots[idx].max_stack_size()
                {
                    slots[idx].count += 1;
                    carried.split(1);
                    changed.push(idx);
                }
            }
        }
        click_type::SWAP if !blocked_slot => {
            if button <= 8 {
                let target = player_start + 27 + usize::from(button);
                if target < slots.len() && target != idx {
                    slots.swap(idx, target);
                    changed.push(idx);
                    changed.push(target);
                }
            }
        }
        click_type::QUICK_MOVE => {
            if slots[idx].is_empty() {
                return (changed, dropped);
            }
            let (target_start, target_end) = if idx < player_start {
                (player_start, slots.len())
            } else {
                (container_start, container_end)
            };
            let mut rem = std::mem::take(&mut slots[idx]);
            changed.push(idx);
            for dst in target_start..target_end {
                if blocked.contains(&dst) || dst == idx {
                    continue;
                }
                if slots[dst].can_stack_with(&rem) {
                    let space = slots[dst].max_stack_size().saturating_sub(slots[dst].count);
                    let moved = space.min(rem.count);
                    if moved > 0 {
                        slots[dst].count += moved;
                        rem.split(moved);
                        if !changed.contains(&dst) {
                            changed.push(dst);
                        }
                        if rem.is_empty() {
                            return (changed, dropped);
                        }
                    }
                }
            }
            for dst in target_start..target_end {
                if blocked.contains(&dst) || dst == idx {
                    continue;
                }
                if slots[dst].is_empty() {
                    slots[dst] = rem;
                    if !changed.contains(&dst) {
                        changed.push(dst);
                    }
                    return (changed, dropped);
                }
            }
            slots[idx] = rem;
        }
        click_type::THROW if !blocked_slot => {
            if !slots[idx].is_empty() {
                dropped = if button == 0 {
                    slots[idx].split(1)
                } else {
                    std::mem::take(&mut slots[idx])
                };
                changed.push(idx);
            }
        }
        _ => {}
    }

    (changed, dropped)
}

/// Consumes one item from every non-empty crafting grid slot.
pub fn consume_crafting_grid(grid: &mut [ItemStack]) {
    let regs = crate::core::GameRegistries::global();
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
