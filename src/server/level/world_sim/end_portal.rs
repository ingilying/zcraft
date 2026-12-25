use crate::core::{BlockPos, GameRegistries, Vec3};
use crate::entity::{
    EntityId, EntityIdentity, GameMode, ItemStack, OFFHAND_SLOT, PlayerState, Transform,
};
use crate::protocol::packets::{encode_level_event, ids};
use crate::world::end_portal::{fill_frame, match_ring};
use crate::world::noise::coord_hash;

use super::super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    pub(super) async fn try_fill_end_portal_frame(
        &mut self,
        entity_id: EntityId,
        hand: i32,
        dim: &str,
        pos: BlockPos,
    ) -> bool {
        let Some(portal) = GameRegistries::global().block_state_id("minecraft:end_portal") else {
            return false;
        };
        if fill_frame(self.get_world_block_sync(dim, pos)).is_none() {
            return false;
        }
        let chunks = self.chunks_for_dimension(dim);
        // The ring can extend four blocks across a chunk boundary from the clicked frame.
        for cx in (pos.x - 4).div_euclid(16)..=(pos.x + 4).div_euclid(16) {
            for cz in (pos.z - 4).div_euclid(16)..=(pos.z + 4).div_euclid(16) {
                if chunks
                    .get_or_load_chunk(crate::core::ChunkPos::new(cx, cz))
                    .await
                    .is_err()
                {
                    return false;
                }
            }
        }
        // The level processes player actions serially. Re-read the frame and hand after loading
        // the chunks so only the first successful interaction can consume an eye.
        let Some(filled) = fill_frame(self.get_world_block_sync(dim, pos)) else {
            return false;
        };
        let Some((ident, tf, player)) = self
            .entities
            .query_one_mut::<(&EntityIdentity, &Transform, &mut PlayerState)>(entity_id)
            .filter(|(ident, _, _)| ident.dimension == dim)
        else {
            return false;
        };
        let _ = ident;
        let slot = match hand {
            0 => player.inventory.selected_slot_index(),
            1 => OFFHAND_SLOT,
            _ => return false,
        };
        let reach = if player.game_mode == GameMode::Creative {
            5.0
        } else {
            4.5
        };
        let mut eye = tf.position;
        eye.y += if player.sneaking { 1.27 } else { 1.62 };
        let distance = |point: f64, block: i32| {
            let start = f64::from(block);
            point - point.clamp(start, start + 1.0)
        };
        if distance(eye.x, pos.x).powi(2)
            + distance(eye.y, pos.y).powi(2)
            + distance(eye.z, pos.z).powi(2)
            > reach * reach
        {
            return false;
        }
        let mut stack = player.inventory.get(slot).clone();
        if stack.is_empty()
            || GameRegistries::global()
                .items
                .get_key_by_id(stack.item_id)
                .is_none_or(|key| key.to_string() != "minecraft:ender_eye")
        {
            return false;
        }
        if player.game_mode == GameMode::Survival {
            stack.split(1);
            player.inventory.set(slot, stack);
        }
        self.set_world_block_in(dim, pos, filled).await;
        self.sync_inventory(entity_id);
        self.broadcast_player_equipment(entity_id);
        self.broadcast_chunk_in_dimension(
            dim,
            pos.chunk_pos(),
            OutboundPacket::new(
                ids::PLAY_CB_LEVEL_EVENT,
                encode_level_event(1503, pos, 0, false),
            ),
        );

        if let Some(interior) = match_ring(pos, |frame| self.get_world_block_sync(dim, frame)) {
            for dx in 0..3 {
                for dz in 0..3 {
                    let target = interior.offset(dx, 0, dz);
                    self.clear_end_portal_interior(dim, target).await;
                    self.set_world_block_in(dim, target, portal).await;
                }
            }
            self.broadcast_in_dimension(
                dim,
                OutboundPacket::new(
                    ids::PLAY_CB_LEVEL_EVENT,
                    encode_level_event(1038, interior.offset(1, 0, 1), 0, true),
                ),
            );
        }
        true
    }

    async fn clear_end_portal_interior(&mut self, dim: &str, pos: BlockPos) {
        let state = self.get_world_block_sync(dim, pos);
        let Some(name) = GameRegistries::global().block_name_from_state(state) else {
            return;
        };
        if matches!(
            name.as_str(),
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
        ) {
            return;
        }
        let seed = coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z);
        let mut drops = self.gameplay_data.loot_tables.roll_block_drop_with_tool(
            &name,
            &ItemStack::default(),
            seed,
        );
        if let Some(block_entity) = self.read_block_entity(dim, pos).await {
            self.close_block_viewers(dim, pos).await;
            drops.extend(
                block_entity
                    .into_item_contents()
                    .into_iter()
                    .filter(|item| !item.is_empty()),
            );
        }
        let center = Vec3::new(
            f64::from(pos.x) + 0.5,
            f64::from(pos.y) + 0.5,
            f64::from(pos.z) + 0.5,
        );
        for stack in drops {
            self.spawn_item_entity_in(dim, stack, center, 10);
        }
        self.broadcast_chunk_in_dimension(
            dim,
            pos.chunk_pos(),
            OutboundPacket::new(
                ids::PLAY_CB_LEVEL_EVENT,
                encode_level_event(2001, pos, state as i32, false),
            ),
        );
    }
}
