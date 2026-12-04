//! Network IO state-synchronization bridge: pre-encodes outbound `GameOutput`
//! operations off-lock into `SyncOp` batches and applies them to `Players` under
//! a single mutex acquisition per 20 TPS tick.
use crate::{
    game::{GameOutput, WorldEntitySync},
    players::{PlayerControl, Players, SyncOp, TrackedEntity, TrackedEntityPatch},
    protocol::{
        Clientbound,
        packets::{
            play_blocks::{BlockAck, BlockUpdate, LightUpdate},
            play_chat::SystemChat,
        },
    },
    world::{BlockPos, DimensionId, WorldMutation},
};
use std::{collections::BTreeMap, io, sync::Arc};

fn encode_packet(packet: Clientbound) -> io::Result<Arc<[u8]>> {
    Ok(packet.encode()?.into())
}

fn encode_chunk_updates(
    chunk: [i32; 2],
    changes: Vec<(BlockPos, i32)>,
    light_update: Option<Arc<[u8]>>,
) -> io::Result<Arc<[Arc<[u8]>]>> {
    if changes.is_empty() && light_update.is_none() {
        return Ok(Arc::from([]));
    }
    let mut bodies = Vec::with_capacity(changes.len() + usize::from(light_update.is_some()));
    for (pos, state) in changes {
        bodies.push(encode_packet(BlockUpdate(pos, state).into())?);
    }
    if let Some(light) = light_update {
        bodies.push(encode_packet(LightUpdate(chunk, light).into())?);
    }
    Ok(bodies.into())
}

fn push_mutation_ops(
    ops: &mut Vec<SyncOp>,
    dimension: DimensionId,
    mutation: WorldMutation,
) -> io::Result<()> {
    let mut per_chunk: BTreeMap<[i32; 2], Vec<Arc<[u8]>>> = BTreeMap::new();
    for (pos, state) in mutation.block_changes {
        let body = encode_packet(BlockUpdate(pos, state).into())?;
        per_chunk.entry(pos.chunk()).or_default().push(body);
    }
    for (chunk, light) in mutation.light_changes {
        let body = encode_packet(LightUpdate(chunk, light).into())?;
        per_chunk.entry(chunk).or_default().push(body);
    }
    for (chunk, bodies) in per_chunk {
        ops.push(SyncOp::PublishWorldUpdates {
            dimension,
            chunk,
            updates: bodies.into(),
        });
    }
    Ok(())
}

/// Asynchronous disk persistence or lazy-load task emitted by the ECS engine
/// and handled off the 20 TPS game-loop thread.
pub(crate) enum PersistOp {
    Player(Box<crate::game::Player>, Box<crate::game::Inventory>),
    LoadChunkEntities([i32; 2]),
    SaveChunkEntities([i32; 2], Vec<crate::world::SavedMob>),
}

/// Pre-encode a batch of ECS `GameOutput` operations off-lock and apply them to
/// `Players` under a single mutex acquisition. Any persistence/load events are
/// delegated to `on_persist` so the dedicated game-loop thread never blocks on
/// disk I/O.
pub(crate) fn apply_outputs(
    players: &Players,
    outputs: Vec<GameOutput>,
    mut on_persist: impl FnMut(PersistOp),
) -> io::Result<()> {
    let dimension = DimensionId::Overworld;
    let mut ops = Vec::with_capacity(outputs.len());

    for output in outputs {
        match output {
            GameOutput::SendPacket { uuid, packet } => {
                ops.push(SyncOp::SendPackets {
                    uuid,
                    packets: vec![encode_packet(*packet)?],
                });
            }
            GameOutput::BroadcastToViewers {
                uuid,
                include_self,
                packet,
            } => {
                let encoded = encode_packet(*packet)?;
                ops.push(SyncOp::BroadcastToViewersOf {
                    uuid,
                    packet: encoded.clone(),
                });
                if include_self {
                    ops.push(SyncOp::SendPackets {
                        uuid,
                        packets: vec![encoded],
                    });
                }
            }
            GameOutput::BroadcastToChunk { chunk, packet } => {
                ops.push(SyncOp::BroadcastToChunk {
                    dimension,
                    chunk,
                    packet: encode_packet(*packet)?,
                });
            }
            GameOutput::BroadcastGlobal(packet) => {
                ops.push(SyncOp::BroadcastGlobal(encode_packet(*packet)?));
            }
            GameOutput::BroadcastSystemChat(msg) => {
                ops.push(SyncOp::BroadcastSystemChat(encode_packet(
                    SystemChat(msg).into(),
                )?));
            }
            GameOutput::WorldMutated { mutation, ack: None } => {
                push_mutation_ops(&mut ops, dimension, mutation)?;
            }
            GameOutput::WorldMutated {
                mutation,
                ack: Some((actor, chunk, sequence)),
            } => {
                let mut center_light = None;
                for (nc, light) in mutation.light_changes {
                    if nc == chunk {
                        center_light = Some(light);
                    } else {
                        let body = encode_packet(LightUpdate(nc, light).into())?;
                        ops.push(SyncOp::PublishLightChunk {
                            dimension,
                            chunk: nc,
                            light: body,
                        });
                    }
                }
                let updates = encode_chunk_updates(chunk, mutation.block_changes, center_light)?;
                let ack = encode_packet(BlockAck(sequence).into())?;
                ops.push(SyncOp::PublishBlocksFor {
                    actor,
                    dimension,
                    chunk,
                    updates,
                    ack,
                });
            }
            GameOutput::BlockCorrected {
                player,
                corrections,
                sequence,
            } => {
                let mut encoded = Vec::with_capacity(corrections.len());
                for (pos, state) in corrections {
                    let body = encode_packet(BlockUpdate(pos, state).into())?;
                    encoded.push((pos.chunk(), body));
                }
                let ack = encode_packet(BlockAck(sequence).into())?;
                ops.push(SyncOp::CorrectBlocksFor {
                    player,
                    corrections: encoded,
                    ack,
                });
            }
            GameOutput::PlayerPoseUpdated { uuid, pose } => {
                ops.push(SyncOp::UpdatePlayerPose { uuid, pose });
            }
            GameOutput::PlayerGameModeChanged { uuid, mode } => {
                ops.push(SyncOp::UpdatePlayerGameMode { uuid, mode });
            }
            GameOutput::PlayerTeleported {
                uuid,
                position,
                yaw,
                pitch,
            } => {
                ops.push(SyncOp::SendControl {
                    uuid,
                    control: PlayerControl::SyncTeleport {
                        position,
                        yaw,
                        pitch,
                    },
                });
            }
            GameOutput::PlayerRespawned {
                uuid,
                spawn,
                game_mode,
                health,
                food,
                saturation,
                missing_bed,
                inventory,
            } => {
                ops.push(SyncOp::SendControl {
                    uuid,
                    control: PlayerControl::SyncRespawn {
                        spawn,
                        game_mode,
                        health,
                        food,
                        saturation,
                        missing_bed,
                        inventory,
                    },
                });
            }
            GameOutput::WorldEntity(sync) => match sync {
                WorldEntitySync::SpawnItemDrop {
                    id,
                    uuid,
                    position,
                    velocity,
                    stack,
                } => {
                    ops.push(SyncOp::SpawnWorldEntity(Box::new(
                        TrackedEntity::item_drop(id, dimension, uuid, position, velocity, stack),
                    )));
                }
                WorldEntitySync::PatchItemDrop { id, stack } => {
                    ops.push(SyncOp::PatchWorldEntity {
                        id,
                        patch: TrackedEntityPatch::ItemDropStack(stack),
                    });
                }
                WorldEntitySync::SpawnMob {
                    id,
                    uuid,
                    entity_type,
                    tracking_range_chunks,
                    position,
                    yaw,
                    pitch,
                    velocity,
                    health,
                } => {
                    ops.push(SyncOp::SpawnWorldEntity(Box::new(TrackedEntity::mob(
                        id,
                        dimension,
                        uuid,
                        entity_type,
                        tracking_range_chunks,
                        position,
                        yaw,
                        pitch,
                        velocity,
                        health,
                    ))));
                }
                WorldEntitySync::PatchMobMeta {
                    id,
                    on_fire,
                    health,
                } => {
                    ops.push(SyncOp::PatchWorldEntity {
                        id,
                        patch: TrackedEntityPatch::LivingMeta {
                            on_fire,
                            health_bits: health.to_bits(),
                        },
                    });
                }
                WorldEntitySync::Move {
                    id,
                    position,
                    yaw,
                    pitch,
                    on_ground,
                    velocity,
                } => {
                    ops.push(SyncOp::MoveWorldEntity {
                        id,
                        position,
                        yaw,
                        pitch,
                        on_ground,
                        velocity,
                    });
                }
                WorldEntitySync::Event { entity_id, packet } => {
                    ops.push(SyncOp::WorldEntityEvent {
                        entity_id,
                        packet: encode_packet(*packet)?,
                    });
                }
                WorldEntitySync::Remove(ids) => {
                    if !ids.is_empty() {
                        ops.push(SyncOp::RemoveWorldEntities(ids));
                    }
                }
            },
            GameOutput::PersistPlayer { player, inventory } => {
                on_persist(PersistOp::Player(player, inventory));
            }
            GameOutput::LoadChunkEntities { chunk } => {
                on_persist(PersistOp::LoadChunkEntities(chunk));
            }
            GameOutput::PersistChunkEntities { chunk, mobs } => {
                on_persist(PersistOp::SaveChunkEntities(chunk, mobs));
            }
        }
    }

    players.apply_sync_batch(ops);
    Ok(())
}
