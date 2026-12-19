//! Block breaking/placing, scheduled fluid/redstone ticks, and block entity sync for `ServerLevel`.

use std::collections::HashMap;

use crate::api::{BlockBreakEvent, BlockPlaceEvent};
use crate::core::{BlockPos, Direction, GameRegistries, Vec3};
use crate::entity::{EntityId, GameMode};
use crate::protocol::packets::{encode_block_changed_ack, encode_block_update, ids};
use crate::world::noise::coord_hash;
use crate::world::{
    BlockEntity, Chunk, DIM_OVERWORLD, TagRegistry, TickKind, TickPriority, evaluate_redstone_power,
};

use super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    pub(super) async fn handle_break_block(
        &mut self,
        entity_id: EntityId,
        pos: BlockPos,
        sequence: i32,
    ) {
        let dim = self.entity_dimension(entity_id).to_owned();
        let previous_block = self.get_world_block_in(&dim, pos).await;
        let mut ev = BlockBreakEvent {
            entity_id,
            pos,
            previous_block,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        if ev.cancelled {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_UPDATE,
                    encode_block_update(pos, previous_block as i32),
                ),
            );
        } else {
            self.set_world_block_in(&dim, pos, 0).await;
            let is_survival = self
                .entities
                .get(&entity_id)
                .and_then(|e| e.player.as_ref())
                .is_some_and(|p| p.game_mode == GameMode::Survival);
            if is_survival
                && previous_block != 0
                && let Some(block_name) =
                    GameRegistries::global().block_name_from_state(previous_block)
            {
                let seed = coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z);
                let drops = self
                    .gameplay_data
                    .loot_tables
                    .roll_block_drop(&block_name, seed);
                let drop_pos = Vec3::new(
                    f64::from(pos.x) + 0.5,
                    f64::from(pos.y) + 0.5,
                    f64::from(pos.z) + 0.5,
                );
                for stack in drops {
                    self.spawn_item_entity(stack, drop_pos, 10);
                }
            }
        }

        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_CHANGED_ACK,
                encode_block_changed_ack(sequence),
            ),
        );
    }

    pub(super) async fn handle_place_block(
        &mut self,
        entity_id: EntityId,
        pos: BlockPos,
        direction: Direction,
        sequence: i32,
    ) {
        let target = pos.relative(direction);
        let Some(block_state_id) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| p.inventory.held_block_state())
        else {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    encode_block_changed_ack(sequence),
                ),
            );
            return;
        };
        let dim = self.entity_dimension(entity_id).to_owned();
        let previous_block = self.get_world_block_in(&dim, target).await;

        let mut ev = BlockPlaceEvent {
            entity_id,
            pos: target,
            block_state_id,
            previous_block,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);

        if ev.cancelled {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_UPDATE,
                    encode_block_update(target, previous_block as i32),
                ),
            );
        } else {
            self.set_world_block_in(&dim, target, ev.block_state_id)
                .await;
        }

        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_CHANGED_ACK,
                encode_block_changed_ack(sequence),
            ),
        );
    }

    pub async fn get_world_block(&self, pos: BlockPos) -> u32 {
        self.get_world_block_in(DIM_OVERWORLD, pos).await
    }

    pub async fn get_world_block_in(&self, dim_id: &str, pos: BlockPos) -> u32 {
        let chunks = self.chunks_for_dimension(dim_id);
        let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return 0;
        };
        let (lx, _, lz) = pos.section_local();
        handle
            .read()
            .await
            .get_block(usize::from(lx), pos.y, usize::from(lz))
    }

    pub async fn set_world_block(&mut self, pos: BlockPos, block_state_id: u32) {
        self.set_world_block_in(DIM_OVERWORLD, pos, block_state_id)
            .await;
    }

    pub async fn set_world_block_in(&mut self, dim_id: &str, pos: BlockPos, block_state_id: u32) {
        let chunks = self.chunks_for_dimension(dim_id);
        let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return;
        };
        let (lx, _, lz) = pos.section_local();
        let changed = {
            let mut chunk = handle.write().await;
            let res = chunk.set_block(usize::from(lx), pos.y, usize::from(lz), block_state_id);
            if res.is_some() {
                sync_block_entity_for_block(
                    &mut chunk,
                    pos,
                    block_state_id,
                    &self.gameplay_data.tags,
                );
            }
            res.is_some()
        };

        if changed {
            self.broadcast_in_dimension(
                dim_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_UPDATE,
                    encode_block_update(pos, block_state_id as i32),
                ),
            );
            if dim_id == DIM_OVERWORLD {
                self.schedule_neighbor_updates(pos, block_state_id).await;
            }
        }
    }

    async fn schedule_neighbor_updates(&mut self, pos: BlockPos, block_state_id: u32) {
        if let Some(delay) = self.sim_blocks.fluid_delay(block_state_id) {
            self.ticks.schedule(
                pos,
                TickKind::Fluid,
                self.current_tick,
                delay,
                TickPriority::Normal,
            );
        } else if block_state_id == 0 {
            for dir in Direction::ALL {
                let nb = pos.relative(dir);
                let nb_id = self.get_world_block(nb).await;
                if let Some(delay) = self.sim_blocks.fluid_delay(nb_id) {
                    self.ticks.schedule(
                        nb,
                        TickKind::Fluid,
                        self.current_tick,
                        delay,
                        TickPriority::Normal,
                    );
                }
            }
        }

        if self.sim_blocks.is_redstone_component(block_state_id) || block_state_id == 0 {
            self.ticks.schedule(
                pos,
                TickKind::Redstone,
                self.current_tick,
                1,
                TickPriority::High,
            );
            for dir in Direction::ALL {
                let nb = pos.relative(dir);
                let nb_id = self.get_world_block(nb).await;
                if self.sim_blocks.is_redstone_component(nb_id) {
                    self.ticks.schedule(
                        nb,
                        TickKind::Redstone,
                        self.current_tick,
                        1,
                        TickPriority::High,
                    );
                }
            }
        }
    }

    pub(super) async fn process_scheduled_ticks(&mut self) {
        let due = self.ticks.drain_due(self.current_tick, 256);
        for tick in due {
            match tick.kind {
                TickKind::Fluid => {
                    let cur_id = self.get_world_block(tick.pos).await;
                    if self.sim_blocks.fluid_delay(cur_id).is_none() {
                        continue;
                    }
                    let below = tick.pos.relative(Direction::Down);
                    if self.get_world_block(below).await == 0 {
                        self.set_world_block(below, cur_id).await;
                    } else {
                        for dir in [
                            Direction::North,
                            Direction::South,
                            Direction::West,
                            Direction::East,
                        ] {
                            let next = tick.pos.relative(dir);
                            if self.get_world_block(next).await == 0 {
                                self.set_world_block(next, cur_id).await;
                            }
                        }
                    }
                }
                TickKind::Redstone | TickKind::Block => {}
            }
        }
    }

    /// Evaluates redstone signal strength (`0..=15`) at `pos` using the currently loaded chunks.
    pub async fn redstone_power_at(&self, pos: BlockPos) -> u8 {
        let mut cache = HashMap::new();
        for dx in -15..=15 {
            for dz in -15..=15 {
                let p = pos.offset(dx, 0, dz);
                let b = self.get_world_block(p).await;
                if b != 0 {
                    cache.insert(p, b);
                }
            }
        }
        evaluate_redstone_power(&self.sim_blocks, pos, |p| {
            cache.get(&p).copied().unwrap_or(0)
        })
    }
}

fn sync_block_entity_for_block(
    chunk: &mut Chunk,
    pos: BlockPos,
    block_state_id: u32,
    tags: &TagRegistry,
) {
    let regs = GameRegistries::global();
    let Some(name) = regs.block_name_from_state(block_state_id) else {
        chunk.remove_block_entity(pos);
        return;
    };
    let is_sign = if tags.block_tag_count() > 0 {
        tags.has_block_tag("minecraft:all_signs", &name)
    } else {
        name.ends_with("_sign")
    };
    match name.as_str() {
        "minecraft:chest" | "minecraft:trapped_chest" => {
            chunk.set_block_entity(pos, BlockEntity::new_chest());
        }
        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => {
            chunk.set_block_entity(pos, BlockEntity::new_furnace());
        }
        _ if is_sign => {
            chunk.set_block_entity(pos, BlockEntity::new_sign());
        }
        _ => {
            chunk.remove_block_entity(pos);
        }
    }
}
