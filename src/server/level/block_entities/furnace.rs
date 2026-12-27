#![allow(clippy::collapsible_if)]
//! 20 TPS furnace, blast furnace, and smoker fuel/smelting simulation.

use crate::core::{BlockPos, BlockStateTable, GameRegistries, GameplayTables};
use crate::entity::menu::OpenMenuKind;
use crate::entity::{EntityId, EntityIdentity, ItemStack, PlayerState};
use crate::protocol::packets::{encode_container_set_data, encode_container_set_slot, ids};
use crate::world::block_entity::BlockEntity;

/// Toggles only the `lit` property on a furnace-like block state, preserving `facing`.
fn furnace_lit_state(state: u32, is_lit: bool) -> u32 {
    BlockStateTable::global().with_property(state, "lit", if is_lit { "true" } else { "false" })
}

/// Vanilla furnace data slots: 0 fuel ticks left, 1 fuel ticks total, 2 cook ticks spent,
/// 3 cook ticks total.
pub(crate) fn furnace_data_properties(
    burn_time: i32,
    lit_total_time: i32,
    cook_time: i32,
    cooking_total_time: i32,
) -> [(i16, i16); 4] {
    let clamp = |value: i32| value.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    [
        (0, clamp(burn_time)),
        (1, clamp(lit_total_time)),
        (2, clamp(cook_time)),
        (3, clamp(cooking_total_time)),
    ]
}

/// Total cook ticks for a recipe. Blast furnaces and smokers run at 2x speed.
pub(crate) fn furnace_cook_total(recipe_kind: &str, recipe_cooking_time: u32) -> i32 {
    let divisor = match recipe_kind {
        "minecraft:blasting" | "minecraft:smoking" => 2,
        _ => 1,
    };
    let total = recipe_cooking_time.div_ceil(divisor).max(1);
    total.min(i32::MAX as u32) as i32
}

use super::super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    pub(in crate::server::level) async fn send_furnace_data(
        &self,
        entity_id: EntityId,
        pos: BlockPos,
    ) {
        let Some(container_id) = self
            .with_player(entity_id, |p| p.open_menu.as_ref().map(|m| m.container_id))
            .flatten()
        else {
            return;
        };
        let dim = self.player_dimension(entity_id);
        let Some(BlockEntity::Furnace {
            burn_time,
            cook_time,
            lit_total_time,
            cooking_total_time,
            ..
        }) = self.read_block_entity(&dim, pos).await
        else {
            return;
        };
        for (prop, value) in
            furnace_data_properties(burn_time, lit_total_time, cook_time, cooking_total_time)
        {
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
    pub(in crate::server::level) async fn tick_active_furnaces(&mut self) {
        let active: Vec<(String, BlockPos)> = self
            .dimensions
            .iter()
            .flat_map(|(dim, world)| {
                world
                    .runtime
                    .active_furnaces
                    .iter()
                    .map(move |&pos| (dim.clone(), pos))
            })
            .collect();
        self.profile
            .count(crate::server::level::TickPhase::BlockEntities, active.len());
        for (dim, pos) in active {
            let Some(mut be) = self.read_block_entity(&dim, pos).await else {
                self.unmark_furnace_active(&dim, pos);
                continue;
            };
            let BlockEntity::Furnace {
                id: _,
                mut burn_time,
                mut cook_time,
                mut lit_total_time,
                mut cooking_total_time,
                mut items,
            } = be
            else {
                self.unmark_furnace_active(&dim, pos);
                continue;
            };
            let recipe_kind = self
                .entities
                .query::<(&EntityIdentity, &PlayerState)>()
                .iter()
                .filter(|(ident, _)| ident.dimension == dim)
                .find_map(|(_, p)| match &p.open_menu.as_ref()?.kind {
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
            let block_state = self.get_world_block_in(&dim, pos).await;
            let block_name = GameRegistries::global().block_name_from_state(block_state);
            let id = match block_name.as_deref() {
                Some("minecraft:blast_furnace") => "minecraft:blast_furnace",
                Some("minecraft:smoker") => "minecraft:smoker",
                _ => "minecraft:furnace",
            };
            let recipe_kind = if recipe_kind == "minecraft:smelting" {
                // Derive from the block in the world for unopened active furnaces.
                match block_name.as_deref() {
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
            if burn_time == 0 {
                let fuel_id = items[1].item_id;
                let fuel_ticks = if items[1].is_empty() {
                    0
                } else {
                    GameplayTables::global().item_fuel_ticks(fuel_id)
                };
                if can_smelt && fuel_ticks > 0 {
                    let fuel = items[1].split(1);
                    if items[1].is_empty()
                        && GameRegistries::global()
                            .items
                            .get_key_by_id(fuel.item_id)
                            .is_some_and(|k| k.to_string() == "minecraft:lava_bucket")
                    {
                        items[1] = ItemStack::from_name("minecraft:bucket", 1).expect("bucket");
                    }
                    burn_time = fuel_ticks.min(i32::MAX as u32) as i32;
                    lit_total_time = burn_time;
                } else {
                    lit_total_time = 0;
                    cook_time = 0;
                }
            }
            let mut smelted = false;
            if burn_time > 0 && can_smelt {
                let total = recipe_result
                    .as_ref()
                    .map(|(_, _, cooking)| furnace_cook_total(recipe_kind, *cooking))
                    .unwrap_or(200);
                if cook_time == 0 || cooking_total_time <= 0 {
                    cooking_total_time = total;
                }
                cook_time += 1;
                if cook_time >= cooking_total_time {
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
                        cooking_total_time = total;
                        smelted = true;
                    }
                }
            } else {
                cook_time = 0;
                if burn_time <= 0 {
                    cooking_total_time = 0;
                }
            }
            let is_lit = burn_time > 0;
            if was_lit != is_lit {
                let state = self.get_world_block_in(&dim, pos).await;
                let new_state = furnace_lit_state(state, is_lit);
                if new_state != state {
                    self.set_world_block_in(&dim, pos, new_state).await;
                }
            }
            be = BlockEntity::Furnace {
                id,
                burn_time,
                cook_time,
                lit_total_time,
                cooking_total_time,
                items: items.clone(),
            };
            self.write_block_entity(&dim, pos, be).await;
            let viewers = self.viewer_container_ids(&dim, pos).await;
            let smelted_xp = smelted;
            for (viewer_id, container_id) in viewers {
                if smelted_xp {
                    self.add_xp(viewer_id, 1);
                }
                for (prop, value) in furnace_data_properties(
                    burn_time,
                    lit_total_time,
                    cook_time,
                    cooking_total_time,
                ) {
                    self.send_to(
                        viewer_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_CONTAINER_SET_DATA,
                            encode_container_set_data(container_id, prop, value),
                        ),
                    );
                }
                if smelted {
                    for (slot, stack) in [(0i16, &items[0]), (1, &items[1]), (2, &items[2])] {
                        let state_id = self
                            .entities
                            .player_mut(viewer_id)
                            .and_then(|p| p.open_menu.as_mut())
                            .map(|m| m.next_state_id())
                            .unwrap_or(1);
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
                self.unmark_furnace_active(&dim, pos);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn furnace_data_slots_reflect_real_totals() {
        assert_eq!(
            furnace_data_properties(1599, 1600, 12, 200),
            [(0, 1599), (1, 1600), (2, 12), (3, 200)]
        );
        assert_eq!(
            furnace_data_properties(19999, 20000, 0, 0),
            [(0, 19999), (1, 20000), (2, 0), (3, 0)]
        );
        assert_eq!(
            furnace_data_properties(99, 100, 1, 100),
            [(0, 99), (1, 100), (2, 1), (3, 100)]
        );
    }

    #[test]
    fn cooking_totals_match_furnace_speed() {
        assert_eq!(furnace_cook_total("minecraft:smelting", 200), 200);
        assert_eq!(furnace_cook_total("minecraft:blasting", 200), 100);
        assert_eq!(furnace_cook_total("minecraft:smoking", 200), 100);
    }

    #[test]
    fn lit_toggle_preserves_furnace_facing() {
        let table = BlockStateTable::global();
        for block in [
            "minecraft:furnace",
            "minecraft:blast_furnace",
            "minecraft:smoker",
        ] {
            let state = table
                .state_id_from_str_pairs(block, &[("facing", "east"), ("lit", "false")])
                .expect("furnace-like state");
            let lit = furnace_lit_state(state, true);
            assert_eq!(table.get_property(lit, "facing"), Some("east"));
            assert_eq!(table.get_property(lit, "lit"), Some("true"));
            let unlit = furnace_lit_state(lit, false);
            assert_eq!(table.get_property(unlit, "facing"), Some("east"));
            assert_eq!(table.get_property(unlit, "lit"), Some("false"));
        }
    }
}
