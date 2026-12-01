//! Network IO state-synchronization bridge: pre-encodes protocol-agnostic
//! `GameOutput` events off-lock into `SyncOp` batches and applies them to
//! `Players` under a single batched mutex acquisition per 20 TPS tick.
use crate::{
    config::GameMode,
    game::{ContainerOpenSync, GameOutput},
    players::{PlayerControl, Players, SyncOp, TrackedEntity, TrackedEntityPatch},
    protocol::{
        Clientbound,
        packets::{
            play::{
                BlockDestruction, GameEvent, HurtAnimation, LevelEvent, PlayerAbilities,
                SetExperience, SoundEffect, TimeUpdate, UpdateHealth,
            },
            play_blocks::{
                BlockAck, BlockAction, BlockUpdate, CloseContainer, ContainerSetData,
                InventoryContent, LightUpdate, OpenScreen, SelectedSlot, SetInventorySlot,
            },
            play_chat::SystemChat,
            play_entities::{
                CollectItem, DamageEvent, EntityAnimation, EntityEquipment, EntityMetadata,
                EntityVelocity, SwingAnimation,
            },
        },
    },
    world::{BlockPos, DimensionId, TimeSnapshot, WeatherEvent, WorldMutation, chunk_at},
};
use std::{collections::BTreeMap, io, sync::Arc};

pub(super) fn encode_time(time: TimeSnapshot) -> TimeUpdate {
    TimeUpdate {
        world_age: time.world_age,
        time_of_day: time.day_time,
    }
}

pub(super) fn encode_weather(event: WeatherEvent) -> Clientbound {
    match event {
        WeatherEvent::StartRaining => GameEvent::start_raining().into(),
        WeatherEvent::StopRaining => GameEvent::stop_raining().into(),
        WeatherEvent::RainLevel(level) => GameEvent::rain_level(level).into(),
        WeatherEvent::ThunderLevel(level) => GameEvent::thunder_level(level).into(),
    }
}

pub(super) fn furnace_property_packets(window_id: u8, props: [i16; 4]) -> [Clientbound; 4] {
    [
        ContainerSetData {
            window_id,
            property: 0,
            value: props[0],
        }
        .into(),
        ContainerSetData {
            window_id,
            property: 1,
            value: props[1],
        }
        .into(),
        ContainerSetData {
            window_id,
            property: 2,
            value: props[2],
        }
        .into(),
        ContainerSetData {
            window_id,
            property: 3,
            value: props[3],
        }
        .into(),
    ]
}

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

fn push_chest_lid_op(
    ops: &mut Vec<SyncOp>,
    dimension: DimensionId,
    pos: BlockPos,
    viewer_count: usize,
) -> io::Result<()> {
    let Some(chest_block_id) = crate::game::registry()
        .block_by_name("chest")
        .map(|(id, _)| id as i32)
    else {
        return Ok(());
    };
    let body = encode_packet(
        BlockAction {
            pos,
            action_id: 1,
            action_param: viewer_count.min(255) as u8,
            block_id: chest_block_id,
        }
        .into(),
    )?;
    ops.push(SyncOp::PublishWorldUpdates {
        dimension,
        chunk: pos.chunk(),
        updates: Arc::from([body]),
    });
    Ok(())
}

/// Pre-encode a batch of ECS `GameOutput` events off-lock and apply them to
/// `Players` under a single mutex acquisition. Any `PersistPlayer` events are
/// delegated to `on_persist` so the dedicated game-loop thread never blocks on
/// playerdata disk I/O.
pub(crate) fn apply_outputs(
    players: &Players,
    outputs: Vec<GameOutput>,
    mut on_persist: impl FnMut(Box<crate::game::Player>, Box<crate::game::Inventory>),
) -> io::Result<()> {
    let dimension = DimensionId::Overworld;
    let mut ops = Vec::with_capacity(outputs.len());

    for output in outputs {
        match output {
            GameOutput::TimeUpdated(time) => {
                ops.push(SyncOp::BroadcastGlobal(encode_packet(
                    encode_time(time).into(),
                )?));
            }
            GameOutput::WeatherChanged(event) => {
                ops.push(SyncOp::BroadcastGlobal(encode_packet(encode_weather(
                    event,
                ))?));
            }
            GameOutput::WorldMutated(mutation) => {
                push_mutation_ops(&mut ops, dimension, mutation)?;
            }
            GameOutput::WorldMutatedWithAck {
                actor,
                chunk,
                mutation,
                sequence,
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
            GameOutput::BlockAckOnly { player, sequence } => {
                let ack = encode_packet(BlockAck(sequence).into())?;
                ops.push(SyncOp::CorrectBlocksFor {
                    player,
                    corrections: Vec::new(),
                    ack,
                });
            }
            GameOutput::ChestLidUpdated { pos, viewer_count } => {
                push_chest_lid_op(&mut ops, dimension, pos, viewer_count)?;
            }
            GameOutput::BroadcastSystemChat(msg) => {
                ops.push(SyncOp::BroadcastSystemChat(encode_packet(
                    SystemChat(msg).into(),
                )?));
            }
            GameOutput::ItemDropSpawned {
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
            GameOutput::ItemDropUpdated { id, stack } => {
                ops.push(SyncOp::PatchWorldEntity {
                    id,
                    patch: TrackedEntityPatch::ItemDropStack(stack),
                });
            }
            GameOutput::ItemDropMoved {
                id,
                position,
                velocity,
            } => {
                ops.push(SyncOp::MoveWorldEntity {
                    id,
                    position,
                    velocity,
                });
            }
            GameOutput::ItemDropCollected {
                drop_id,
                collector_id,
                count,
            } => {
                let packet = encode_packet(
                    CollectItem {
                        collected_id: drop_id,
                        collector_id,
                        count: i32::from(count),
                    }
                    .into(),
                )?;
                ops.push(SyncOp::WorldEntityEvent {
                    entity_id: drop_id,
                    packet,
                });
            }
            GameOutput::EntitiesRemoved(ids) => {
                if !ids.is_empty() {
                    ops.push(SyncOp::RemoveWorldEntities(ids));
                }
            }
            GameOutput::BlockDestruction {
                entity_id,
                pos,
                stage,
            } => {
                let body = encode_packet(
                    BlockDestruction {
                        entity_id,
                        pos,
                        stage,
                    }
                    .into(),
                )?;
                ops.push(SyncOp::PublishWorldUpdates {
                    dimension,
                    chunk: pos.chunk(),
                    updates: Arc::from([body]),
                });
            }
            GameOutput::PlayerPoseUpdated { uuid, pose } => {
                ops.push(SyncOp::UpdatePlayerPose { uuid, pose });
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
                        inventory: Box::new(inventory),
                    },
                });
            }
            GameOutput::PlayerGameModeChanged {
                uuid,
                mode,
                health,
                food,
                saturation,
                inventory,
            } => {
                ops.push(SyncOp::UpdatePlayerGameMode { uuid, mode });
                let mut packets = vec![
                    encode_packet(GameEvent::change_game_mode(mode).into())?,
                    encode_packet(PlayerAbilities(mode).into())?,
                ];
                if mode == GameMode::Survival {
                    packets.push(encode_packet(
                        UpdateHealth::new(health, food, saturation).into(),
                    )?);
                }
                if mode != GameMode::Spectator {
                    packets.push(encode_packet(InventoryContent::player(&inventory).into())?);
                    packets.push(encode_packet(SelectedSlot(inventory.selected()).into())?);
                }
                ops.push(SyncOp::SendPackets { uuid, packets });
            }
            GameOutput::PlayerVitalsUpdated {
                uuid,
                health,
                food,
                saturation,
            } => {
                ops.push(SyncOp::SendPackets {
                    uuid,
                    packets: vec![encode_packet(
                        UpdateHealth::new(health, food, saturation).into(),
                    )?],
                });
            }
            GameOutput::PlayerHurt {
                uuid,
                entity_id,
                damage_type_id,
                attacker_entity_id,
                source_pos,
                yaw,
            } => {
                let damage_event = encode_packet(
                    DamageEvent::new(
                        entity_id,
                        damage_type_id,
                        attacker_entity_id,
                        attacker_entity_id,
                        source_pos,
                    )
                    .into(),
                )?;
                let hurt = encode_packet(HurtAnimation::new(entity_id, yaw).into())?;
                ops.push(SyncOp::BroadcastToViewersOf {
                    uuid,
                    packet: damage_event.clone(),
                });
                ops.push(SyncOp::BroadcastToViewersOf {
                    uuid,
                    packet: hurt.clone(),
                });
                ops.push(SyncOp::SendPackets {
                    uuid,
                    packets: vec![damage_event, hurt],
                });
            }
            GameOutput::PlayerKnockback {
                uuid,
                entity_id,
                velocity,
            } => {
                let packet = encode_packet(EntityVelocity::new(entity_id, velocity).into())?;
                ops.push(SyncOp::BroadcastToViewersOf {
                    uuid,
                    packet: packet.clone(),
                });
                ops.push(SyncOp::SendPackets {
                    uuid,
                    packets: vec![packet],
                });
            }
            GameOutput::PlayerExperienceUpdated {
                uuid,
                progress,
                level,
                total,
            } => {
                ops.push(SyncOp::SendPackets {
                    uuid,
                    packets: vec![encode_packet(
                        SetExperience::new(progress, level, total).into(),
                    )?],
                });
            }
            GameOutput::EntityAnimated {
                uuid,
                entity_id,
                animation,
            } => {
                let packet = encode_packet(
                    EntityAnimation {
                        id: entity_id,
                        animation,
                    }
                    .into(),
                )?;
                ops.push(SyncOp::BroadcastToViewersOf {
                    uuid,
                    packet: packet.clone(),
                });
                ops.push(SyncOp::SendPackets {
                    uuid,
                    packets: vec![packet],
                });
            }
            GameOutput::PlaySound {
                position,
                sound_id,
                source,
                volume,
                pitch,
            } => {
                let packet = encode_packet(
                    SoundEffect::new(
                        sound_id,
                        source,
                        position,
                        volume,
                        pitch,
                        rand::random::<i64>(),
                    )
                    .into(),
                )?;
                ops.push(SyncOp::BroadcastToChunk {
                    dimension,
                    chunk: chunk_at(position[0], position[2]),
                    packet,
                });
            }
            GameOutput::LevelEvent {
                pos,
                event_id,
                data,
            } => {
                let packet = encode_packet(
                    LevelEvent {
                        event_id,
                        pos,
                        data,
                        global: false,
                    }
                    .into(),
                )?;
                ops.push(SyncOp::BroadcastToChunk {
                    dimension,
                    chunk: pos.chunk(),
                    packet,
                });
            }
            GameOutput::PlayerMetadataChanged {
                uuid,
                entity_id,
                on_fire,
                sneaking,
                sprinting,
                air_supply,
            } => {
                let packet = encode_packet(
                    EntityMetadata::Player {
                        id: entity_id,
                        on_fire,
                        sneaking,
                        sprinting,
                        air_supply,
                    }
                    .into(),
                )?;
                ops.push(SyncOp::BroadcastToViewersOf {
                    uuid,
                    packet: packet.clone(),
                });
                ops.push(SyncOp::SendPackets {
                    uuid,
                    packets: vec![packet],
                });
            }
            GameOutput::PlayerArmSwing {
                uuid,
                entity_id,
                hand,
            } => {
                let packet = encode_packet(
                    SwingAnimation {
                        id: entity_id,
                        hand,
                    }
                    .into(),
                )?;
                ops.push(SyncOp::BroadcastToViewersOf { uuid, packet });
            }
            GameOutput::PlayerEquipmentChanged {
                uuid,
                entity_id,
                main_hand,
                off_hand,
                armor,
            } => {
                let packet = encode_packet(
                    EntityEquipment {
                        id: entity_id,
                        main_hand,
                        off_hand,
                        armor: Some(armor),
                    }
                    .into(),
                )?;
                ops.push(SyncOp::BroadcastToViewersOf { uuid, packet });
            }
            GameOutput::PlayerInventorySynced { uuid, inventory } => {
                ops.push(SyncOp::SendPackets {
                    uuid,
                    packets: vec![encode_packet(InventoryContent::player(&inventory).into())?],
                });
            }
            GameOutput::PlayerSlotSynced {
                uuid,
                state_id,
                slot,
                item,
            } => {
                ops.push(SyncOp::SendPackets {
                    uuid,
                    packets: vec![encode_packet(
                        SetInventorySlot {
                            state_id,
                            slot,
                            item,
                        }
                        .into(),
                    )?],
                });
            }
            GameOutput::PlayerSystemMessage { uuid, message } => {
                ops.push(SyncOp::SendPackets {
                    uuid,
                    packets: vec![encode_packet(SystemChat(message).into())?],
                });
            }
            GameOutput::ContainerOpened {
                uuid,
                window_id,
                screen,
            } => {
                let packets = match screen {
                    ContainerOpenSync::CraftingTable { slots, carried } => vec![
                        encode_packet(
                            OpenScreen {
                                window_id: i32::from(window_id),
                                menu_type: 12,
                                title: "Crafting".into(),
                            }
                            .into(),
                        )?,
                        encode_packet(
                            InventoryContent::container(window_id, 0, slots, carried).into(),
                        )?,
                    ],
                    ContainerOpenSync::Chest { slots, carried } => vec![
                        encode_packet(
                            OpenScreen {
                                window_id: i32::from(window_id),
                                menu_type: 2,
                                title: "Chest".into(),
                            }
                            .into(),
                        )?,
                        encode_packet(
                            InventoryContent::container(window_id, 0, slots, carried).into(),
                        )?,
                    ],
                    ContainerOpenSync::Furnace {
                        slots,
                        carried,
                        properties,
                    } => {
                        let mut pkts = Vec::with_capacity(6);
                        pkts.push(encode_packet(
                            OpenScreen {
                                window_id: i32::from(window_id),
                                menu_type: 14,
                                title: "Furnace".into(),
                            }
                            .into(),
                        )?);
                        pkts.push(encode_packet(
                            InventoryContent::container(window_id, 0, slots, carried).into(),
                        )?);
                        for prop_pkt in furnace_property_packets(window_id, properties) {
                            pkts.push(encode_packet(prop_pkt)?);
                        }
                        pkts
                    }
                };
                ops.push(SyncOp::SendPackets { uuid, packets });
            }
            GameOutput::ContainerSynced {
                uuid,
                window_id,
                state_id,
                slots,
                carried,
                furnace_props,
            } => {
                let mut packets = Vec::with_capacity(if furnace_props.is_some() { 5 } else { 1 });
                packets.push(encode_packet(
                    InventoryContent::container(window_id, state_id, slots, carried).into(),
                )?);
                if let Some(props) = furnace_props {
                    for prop_pkt in furnace_property_packets(window_id, props) {
                        packets.push(encode_packet(prop_pkt)?);
                    }
                }
                ops.push(SyncOp::SendPackets { uuid, packets });
            }
            GameOutput::ContainerClosed { uuid, window_id } => {
                ops.push(SyncOp::SendPackets {
                    uuid,
                    packets: vec![encode_packet(CloseContainer(window_id).into())?],
                });
            }
            GameOutput::PersistPlayer { player, inventory } => {
                on_persist(player, inventory);
            }
        }
    }

    players.apply_sync_batch(ops);
    Ok(())
}
