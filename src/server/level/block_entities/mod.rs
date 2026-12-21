#![allow(
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::needless_range_loop,
    clippy::manual_is_multiple_of,
    clippy::type_complexity
)]
//! Block-entity backed menus, shared chests, 20 TPS furnaces, hoppers, enchanting, and signs.

mod containers;
mod enchanting;
mod furnace;
mod hopper;
mod sign;
mod workstations;

use crate::api::CraftItemEvent;
use crate::core::{BlockPos, BlockStateTable, GameRegistries};
use crate::entity::menu::OpenMenuKind;
use crate::entity::{EntityId, ItemStack};
use crate::protocol::packets::{encode_block_event, ids};
use crate::world::block_entity::BlockEntity;

use super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    pub(in crate::server::level) async fn read_block_entity(
        &self,
        dim: &str,
        pos: BlockPos,
    ) -> Option<BlockEntity> {
        let chunks = self.chunks_for_dimension(dim);
        let handle = chunks.get_or_load_chunk(pos.chunk_pos()).await.ok()?;
        let chunk = handle.read().expect("chunk lock poisoned");
        chunk.block_entity(pos).cloned()
    }

    pub(in crate::server::level) async fn write_block_entity(
        &self,
        dim: &str,
        pos: BlockPos,
        be: BlockEntity,
    ) {
        let chunks = self.chunks_for_dimension(dim);
        if let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await {
            let mut chunk = handle.write().expect("chunk lock poisoned");
            chunk.set_block_entity(pos, be);
        }
    }

    pub(super) fn player_dimension(&self, entity_id: EntityId) -> String {
        self.entities
            .get(&entity_id)
            .map(|e| e.dimension.clone())
            .unwrap_or_else(|| "minecraft:overworld".to_owned())
    }

    pub(super) fn player_pos(&self, entity_id: EntityId) -> crate::core::Vec3 {
        self.entities
            .get(&entity_id)
            .map(|e| e.transform.position)
            .unwrap_or(crate::server::level::SPAWN_POS)
    }

    fn alloc_container_id(&mut self, entity_id: EntityId) -> i32 {
        let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        else {
            return 0;
        };
        let id = i32::from(player.next_container_id.max(1));
        player.next_container_id = if id >= 100 { 1 } else { (id + 1) as u8 };
        id
    }

    fn player_inventory_slots(&self, entity_id: EntityId) -> (Vec<ItemStack>, ItemStack) {
        let Some(player) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
        else {
            return (vec![ItemStack::empty(); 36], ItemStack::empty());
        };
        let slots = player.inventory.slots();
        let player_slots = slots[9..45].to_vec();
        (player_slots, player.inventory.carried.clone())
    }

    fn write_player_slots(&mut self, entity_id: EntityId, slots: &[ItemStack], carried: ItemStack) {
        let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        else {
            return;
        };
        for (i, stack) in slots.iter().take(36).enumerate() {
            player.inventory.set(9 + i, stack.clone());
        }
        player.inventory.carried = carried;
    }

    fn crafting_result(&self, grid: &[ItemStack], size: usize) -> ItemStack {
        let names: Vec<Option<String>> = grid
            .iter()
            .take(size * size)
            .map(|stack| {
                if stack.is_empty() {
                    None
                } else {
                    GameRegistries::global()
                        .items
                        .get_key_by_id(stack.item_id)
                        .map(ToString::to_string)
                }
            })
            .collect();
        let refs: Vec<Option<&str>> = names.iter().map(|n| n.as_deref()).collect();
        self.gameplay_data
            .recipes
            .match_crafting(size, size, &refs, &self.gameplay_data.tags)
            .unwrap_or_default()
    }

    pub(super) fn recompute_player_crafting(&mut self, entity_id: EntityId) {
        let Some(grid) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .map(|p| {
                vec![
                    p.inventory.get(1).clone(),
                    p.inventory.get(2).clone(),
                    p.inventory.get(3).clone(),
                    p.inventory.get(4).clone(),
                ]
            })
        else {
            return;
        };
        let result = self.crafting_result(&grid, 2);
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            player.inventory.set(0, result);
        }
    }

    pub(super) fn craft_event_allowed(&mut self, entity_id: EntityId, result: &ItemStack) -> bool {
        let mut ev = CraftItemEvent {
            entity_id,
            result: result.clone(),
            cancelled: false,
        };
        self.events.dispatch(&mut ev);
        !ev.cancelled
    }

    async fn viewer_container_ids(&self, dim: &str, pos: BlockPos) -> Vec<(EntityId, i32)> {
        let mut out = Vec::new();
        for (&id, entity) in &self.entities {
            let Some(player) = entity.player.as_ref() else {
                continue;
            };
            let Some(menu) = player.open_menu.as_ref() else {
                continue;
            };
            if entity.dimension != dim {
                continue;
            }
            if let OpenMenuKind::Chest {
                pos: chest_pos,
                double_partner,
            } = &menu.kind
            {
                let matches = *chest_pos == pos || *double_partner == Some(pos);
                if matches {
                    out.push((id, menu.container_id));
                }
            } else if let OpenMenuKind::Furnace { pos: fp, .. } = &menu.kind
                && *fp == pos
            {
                out.push((id, menu.container_id));
            } else if let OpenMenuKind::CraftingTable { pos: cp, .. }
            | OpenMenuKind::Enchanting { pos: cp, .. } = &menu.kind
                && *cp == pos
            {
                out.push((id, menu.container_id));
            }
        }
        out
    }

    async fn chest_viewer_count(&self, dim: &str, pos: BlockPos) -> u8 {
        let mut count = 0u8;
        for (&id, entity) in &self.entities {
            let Some(player) = entity.player.as_ref() else {
                continue;
            };
            let Some(menu) = player.open_menu.as_ref() else {
                continue;
            };
            if entity.dimension != dim {
                continue;
            }
            if let OpenMenuKind::Chest {
                pos: chest_pos,
                double_partner,
            } = &menu.kind
                && (*chest_pos == pos || *double_partner == Some(pos))
            {
                count = count.saturating_add(1);
            }
            let _ = id;
        }
        count
    }

    async fn broadcast_chest_event(&mut self, dim: &str, pos: BlockPos, viewers: u8) {
        let regs = GameRegistries::global();
        let block_id = regs.block_id("minecraft:chest").unwrap_or(0) as i32;
        self.broadcast_chunk_in_dimension(
            dim,
            pos.chunk_pos(),
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_EVENT,
                encode_block_event(pos, 1, viewers, block_id),
            ),
        );
    }

    /// Resolves canonical `(primary_pos, Option<partner_pos>)` for a chest so clicking either
    /// half of a double chest always exposes the same 54-slot order (`right` half = `0..27`,
    /// `left` half = `27..54`), and single / mismatched chests never pair accidentally.
    pub(super) async fn resolve_chest_halves(
        &self,
        dim: &str,
        pos: BlockPos,
        block_name: &str,
    ) -> (BlockPos, Option<BlockPos>) {
        let state = self.get_world_block_in(dim, pos).await;
        let table = BlockStateTable::global();
        let props = table.properties(state);
        let facing = props
            .iter()
            .find(|(k, _)| k == "facing")
            .map(|(_, v)| v.as_str())
            .unwrap_or("north");
        let chest_type = props
            .iter()
            .find(|(k, _)| k == "type")
            .map(|(_, v)| v.as_str())
            .unwrap_or("single");
        if chest_type == "single" {
            return (pos, None);
        }
        let left_dir = match facing {
            "north" => crate::core::Direction::West,
            "south" => crate::core::Direction::East,
            "west" => crate::core::Direction::South,
            _ => crate::core::Direction::North,
        };
        let (partner_dir, expected_partner_type) = if chest_type == "right" {
            (left_dir, "left")
        } else {
            (left_dir.opposite(), "right")
        };
        let partner_pos = pos.relative(partner_dir);
        let partner_state = self.get_world_block_in(dim, partner_pos).await;
        if GameRegistries::global()
            .block_name_from_state(partner_state)
            .as_deref()
            != Some(block_name)
        {
            return (pos, None);
        }
        let p_props = table.properties(partner_state);
        let p_facing = p_props
            .iter()
            .find(|(k, _)| k == "facing")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        let p_type = p_props
            .iter()
            .find(|(k, _)| k == "type")
            .map(|(_, v)| v.as_str())
            .unwrap_or("single");
        if p_facing != facing || p_type != expected_partner_type {
            return (pos, None);
        }
        if chest_type == "right" {
            (pos, Some(partner_pos))
        } else {
            (partner_pos, Some(pos))
        }
    }
}
