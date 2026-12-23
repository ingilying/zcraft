#![allow(clippy::collapsible_if, clippy::needless_range_loop)]
//! Enchanting table offers, button clicks, and recipe book placement.

use crate::core::{BlockPos, GameRegistries};
use crate::entity::menu::{OpenMenu, OpenMenuKind};
use crate::entity::{EntityId, ItemStack};
use crate::protocol::packets::{encode_container_set_data, ids};

use super::super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    pub(super) async fn enchanting_costs(&self, dim: &str, pos: BlockPos, _seed: i32) -> [i16; 3] {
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

    pub(super) fn send_enchanting_data(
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

    pub(in crate::server::level) async fn handle_container_button_click(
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
        if menu.container_id != container_id {
            return;
        }
        if matches!(menu.kind, OpenMenuKind::Stonecutter { .. }) {
            let data = self.gameplay_data.clone();
            if let Some(p) = self
                .entities
                .get_mut(&entity_id)
                .and_then(|e| e.player.as_mut())
                && let Some(OpenMenu {
                    kind:
                        OpenMenuKind::Stonecutter {
                            slots, selected, ..
                        },
                    ..
                }) = p.open_menu.as_mut()
            {
                *selected = button_id.max(0);
                slots[1] = if data.recipes.total_count() == 0 {
                    super::workstations::compute_stonecutter_result(&slots[0], *selected)
                } else {
                    super::workstations::compute_stonecutter_result_with(
                        &slots[0],
                        *selected,
                        &data.recipes,
                        &data.tags,
                    )
                };
            }
            self.sync_menu_content(entity_id).await;
            return;
        }
        if !(0..3).contains(&button_id) {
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
        let data = self.gameplay_data.clone();
        let tags = if data.tags.is_empty() {
            crate::world::TagRegistry::global()
        } else {
            &data.tags
        };
        let enchanted = crate::entity::enchant::enchant_item_stack_with(
            &item_stack,
            cost,
            seed,
            button_id,
            crate::world::VanillaRegistries::global(),
            tags,
        );
        if enchanted.components.enchantments.is_empty()
            && enchanted.components.stored_enchantments.is_empty()
        {
            return;
        }
        let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        else {
            return;
        };
        let is_creative = player.game_mode == crate::entity::GameMode::Creative;
        if !is_creative && player.xp_level < i32::from(cost) {
            return;
        }
        // Vanilla / Paper EnchantmentMenu: `cost` is the level requirement; actual level
        // deducted is `button_id + 1` (1, 2, or 3 levels), and creative mode deducts 0.
        if !is_creative {
            player.xp_level = (player.xp_level - (button_id + 1)).max(0);
        }
        let mut lapis_after = lapis_stack;
        if !is_creative {
            for _ in 0..lapis_needed {
                lapis_after.split(1);
            }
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
    pub(in crate::server::level) async fn handle_place_recipe(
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
