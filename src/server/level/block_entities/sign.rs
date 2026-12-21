#![allow(clippy::collapsible_if)]
//! Sign block-entity text updates and synchronization.

use crate::core::{BlockPos, GameplayTables};
use crate::entity::EntityId;
use crate::protocol::packets::{encode_block_entity_data, ids};
use crate::world::block_entity::BlockEntity;

use super::super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    pub(in crate::server::level) async fn handle_sign_update(
        &mut self,
        entity_id: EntityId,
        pos: BlockPos,
        is_front_text: bool,
        lines: [String; 4],
    ) {
        let dim = self.player_dimension(entity_id);
        let chunks = self.chunks_for_dimension(&dim);
        let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return;
        };
        let tag = {
            let mut chunk = handle.write().expect("chunk lock poisoned");
            if let Some(BlockEntity::Sign {
                front_lines,
                back_lines,
            }) = chunk.block_entity_mut(pos)
            {
                if is_front_text {
                    *front_lines = lines;
                } else {
                    *back_lines = lines;
                }
                Some(chunk.block_entity(pos).map(|be| be.to_nbt(pos)))
            } else {
                None
            }
        };
        if let Some(Some(tag)) = tag {
            let type_id = GameplayTables::global()
                .block_entity_type_id("minecraft:sign")
                .unwrap_or(7);
            if let Ok(body) = encode_block_entity_data(pos, type_id, &tag) {
                self.broadcast_chunk_in_dimension(
                    &dim,
                    pos.chunk_pos(),
                    OutboundPacket::new(ids::PLAY_CB_BLOCK_ENTITY_DATA, body),
                );
            }
        }
    }
}
