use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::watch;
use uuid::Uuid;

use zcraft::core::{BlockPos, Direction};
use zcraft::entity::ItemStack;
use zcraft::protocol::packets::ids;
use zcraft::server::level::{
    LevelAction, OutboundPacket, OutboundReceiver, ServerLevel, outbound_channel,
};
use zcraft::server::tick::TickMetrics;
use zcraft::world::{BlockEntity, ChunkManager, SuperflatGenerator};

fn make_level() -> (ServerLevel, zcraft::server::level::LevelHandle) {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let (shutdown_tx, _) = watch::channel(false);
    let (mut level, handle) = ServerLevel::new(
        chunks,
        Arc::new(TickMetrics::default()),
        Arc::new(AtomicI32::new(100)),
        shutdown_tx,
    );
    level.set_gameplay_data(Arc::new(zcraft::world::GameplayDataPack::embedded()));
    (level, handle)
}

async fn join(
    level: &mut ServerLevel,
    handle: &zcraft::server::level::LevelHandle,
) -> OutboundReceiver {
    let (tx, rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::new_v4(),
        name: "Tester".to_owned(),
        properties: vec![],
        view_distance: 2,
        tx,
    });
    level.tick().await;
    rx
}

fn drain(rx: &mut OutboundReceiver) -> Vec<OutboundPacket> {
    let mut out = Vec::new();
    while let Ok(pkt) = rx.try_recv() {
        out.push(pkt);
    }
    out
}

fn parse_set_data(packet: &OutboundPacket) -> Option<(i16, i16)> {
    if packet.id != ids::PLAY_CB_CONTAINER_SET_DATA {
        return None;
    }
    let body = packet.body.as_ref();
    let mut idx = 0;
    let mut container_id = 0u32;
    let mut shift = 0u32;
    loop {
        let byte = *body.get(idx)?;
        idx += 1;
        container_id |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    let _ = container_id;
    let prop = i16::from_be_bytes([*body.get(idx)?, *body.get(idx + 1)?]);
    let value = i16::from_be_bytes([*body.get(idx + 2)?, *body.get(idx + 3)?]);
    Some((prop, value))
}

async fn open_and_fuel(
    block_name: &str,
    input: &str,
    fuel: &str,
    pos: BlockPos,
) -> (ServerLevel, Vec<(i16, i16)>, BlockEntity) {
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle).await;
    let block_state = zcraft::core::GameRegistries::global()
        .block_state_id(block_name)
        .unwrap();
    level.set_world_block(pos, block_state).await;
    handle.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 1,
    });
    level.tick().await;
    drain(&mut rx);
    let cid = level
        .with_player(1, |p| p.open_menu.as_ref().unwrap().container_id)
        .unwrap();
    level
        .with_player_mut(1, |player| {
            player.inventory.carried = ItemStack::from_name(input, 1).unwrap();
        })
        .unwrap();
    handle.send(LevelAction::PlayerContainerClick {
        entity_id: 1,
        container_id: cid,
        state_id: 0,
        slot: 0,
        button: 0,
        mode: 0,
    });
    level.tick().await;
    level
        .with_player_mut(1, |player| {
            player.inventory.carried = ItemStack::from_name(fuel, 1).unwrap();
        })
        .unwrap();
    handle.send(LevelAction::PlayerContainerClick {
        entity_id: 1,
        container_id: cid,
        state_id: 0,
        slot: 1,
        button: 0,
        mode: 0,
    });
    level.tick().await;
    let packets: Vec<(i16, i16)> = drain(&mut rx).iter().filter_map(parse_set_data).collect();
    let chunk = level
        .chunks
        .get_or_load_chunk(pos.chunk_pos())
        .await
        .unwrap();
    let be = chunk.read().unwrap().block_entity(pos).cloned().unwrap();
    (level, packets, be)
}

fn furnace_fields(be: &BlockEntity) -> (i32, i32, i32, i32, &'static str) {
    let BlockEntity::Furnace {
        id,
        burn_time,
        cook_time,
        lit_total_time,
        cooking_total_time,
        ..
    } = be
    else {
        panic!("expected furnace block entity");
    };
    (
        *burn_time,
        *cook_time,
        *lit_total_time,
        *cooking_total_time,
        *id,
    )
}

#[tokio::test]
async fn coal_sets_lit_total_and_syncs_fuel_data_slot() {
    let (_level, packets, be) = open_and_fuel(
        "minecraft:furnace",
        "minecraft:raw_iron",
        "minecraft:coal",
        BlockPos::new(2, -48, 2),
    )
    .await;
    let (burn_time, _cook, lit_total, cooking_total, id) = furnace_fields(&be);
    assert_eq!(id, "minecraft:furnace");
    assert!(burn_time > 0 && burn_time <= 1600);
    assert_eq!(lit_total, 1600);
    assert_eq!(cooking_total, 200);
    assert!(
        packets.contains(&(1, 1600)),
        "data slot 1 must send lit_total_time=1600, got {packets:?}"
    );
    assert!(
        packets.contains(&(3, 200)),
        "data slot 3 must send cooking_total_time=200, got {packets:?}"
    );
}

#[tokio::test]
async fn lava_bucket_sets_lit_total_20000() {
    let (_level, packets, be) = open_and_fuel(
        "minecraft:furnace",
        "minecraft:raw_iron",
        "minecraft:lava_bucket",
        BlockPos::new(3, -48, 2),
    )
    .await;
    let (burn_time, _cook, lit_total, _cooking_total, _id) = furnace_fields(&be);
    assert!(burn_time > 0 && burn_time <= 20000);
    assert_eq!(lit_total, 20000);
    let BlockEntity::Furnace { items, .. } = &be else {
        unreachable!()
    };
    assert_eq!(
        items[1],
        ItemStack::from_name("minecraft:bucket", 1).unwrap()
    );
    assert!(
        packets.contains(&(1, 20000)),
        "data slot 1 must send lit_total_time=20000, got {packets:?}"
    );
}

#[tokio::test]
async fn blast_furnace_and_smoker_use_cook_total_100() {
    let (_level, blast_packets, blast_be) = open_and_fuel(
        "minecraft:blast_furnace",
        "minecraft:raw_iron",
        "minecraft:coal",
        BlockPos::new(4, -48, 2),
    )
    .await;
    let (_burn, _cook, _lit_total, blast_total, blast_id) = furnace_fields(&blast_be);
    assert_eq!(blast_id, "minecraft:blast_furnace");
    assert_eq!(blast_total, 100);
    assert!(
        blast_packets.contains(&(3, 100)),
        "blast furnace slot 3 must be 100, got {blast_packets:?}"
    );

    let (_level, smoker_packets, smoker_be) = open_and_fuel(
        "minecraft:smoker",
        "minecraft:beef",
        "minecraft:coal",
        BlockPos::new(5, -48, 2),
    )
    .await;
    let (_burn, _cook, _lit_total, smoker_total, smoker_id) = furnace_fields(&smoker_be);
    assert_eq!(smoker_id, "minecraft:smoker");
    assert_eq!(smoker_total, 100);
    assert!(
        smoker_packets.contains(&(3, 100)),
        "smoker slot 3 must be 100, got {smoker_packets:?}"
    );
}
