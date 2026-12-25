#![allow(clippy::collapsible_if)]
//! 20 TPS furnace, blast furnace, and smoker fuel/smelting simulation.

use crate::core::{BlockPos, BlockStateTable, GameRegistries, GameplayTables};
use crate::entity::menu::OpenMenuKind;
use crate::entity::{EntityId, EntityIdentity, ItemStack, PlayerState};
use crate::protocol::packets::{encode_container_set_data, encode_container_set_slot, ids};
use crate::world::block_entity::BlockEntity;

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
            ..
        }) = self.read_block_entity(&dim, pos).await
        else {
            return;
        };
        for (prop, value) in [(0i16, burn_time), (1, 200), (2, cook_time), (3, 200)] {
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
                mut burn_time,
                mut cook_time,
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
            let recipe_kind = if recipe_kind == "minecraft:smelting" {
                // Derive from the block in the world for unopened active furnaces.
                let state = self.get_world_block_in(&dim, pos).await;
                match GameRegistries::global()
                    .block_name_from_state(state)
                    .as_deref()
                {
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
            if burn_time == 0 && can_smelt {
                let fuel_id = items[1].item_id;
                let fuel_ticks = if items[1].is_empty() {
                    0
                } else {
                    GameplayTables::global().item_fuel_ticks(fuel_id)
                };
                if fuel_ticks > 0 {
                    items[1].split(1);
                    burn_time = fuel_ticks.min(i16::MAX as u32) as i16;
                }
            }
            let mut smelted = false;
            if burn_time > 0 && can_smelt {
                cook_time += 1;
                let total = recipe_result
                    .as_ref()
                    .map(|(_, _, cooking)| *cooking as i16)
                    .unwrap_or(200)
                    .max(1);
                if cook_time >= total {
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
                        smelted = true;
                    }
                }
            } else if burn_time <= 0 {
                cook_time = 0;
            }
            let is_lit = burn_time > 0;
            if was_lit != is_lit {
                let state = self.get_world_block_in(&dim, pos).await;
                if let Some(name) = GameRegistries::global().block_name_from_state(state)
                    && let Some(new_state) = BlockStateTable::global().state_id(
                        &name,
                        &[(
                            "lit".to_owned(),
                            if is_lit {
                                "true".to_owned()
                            } else {
                                "false".to_owned()
                            },
                        )],
                    )
                {
                    self.set_world_block_in(&dim, pos, new_state).await;
                }
            }
            be = BlockEntity::Furnace {
                burn_time,
                cook_time,
                items: items.clone(),
            };
            self.write_block_entity(&dim, pos, be).await;
            let viewers = self.viewer_container_ids(&dim, pos).await;
            let smelted_xp = smelted;
            for (viewer_id, container_id) in viewers {
                if smelted_xp {
                    self.add_xp(viewer_id, 1);
                }
                for (prop, value) in [(0i16, burn_time), (1, 200), (2, cook_time), (3, 200)] {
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
