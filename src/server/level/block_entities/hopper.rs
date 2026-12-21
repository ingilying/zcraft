#![allow(
    clippy::collapsible_if,
    clippy::needless_range_loop,
    clippy::manual_is_multiple_of
)]
//! Hopper pull/push item transfer tick logic.

use crate::core::{BlockStateTable, GameRegistries, GameplayTables};
use crate::entity::ItemStack;
use crate::world::block_entity::BlockEntity;

use super::super::ServerLevel;

impl ServerLevel {
    /// Transfers one item every 8 ticks for loaded hoppers (pull from container above,
    /// push into container below).
    pub(in crate::server::level) async fn tick_hoppers(&mut self) {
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
                let chunk = handle.read().expect("chunk lock poisoned");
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
                                self.mark_furnace_active(&dim, target_pos);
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
