//! Phase 7 comprehensive integration test suite covering:
//! 1. Zero-copy `Bytes` broadcast & chunk packet caching
//! 2. `PacketFramer::into_split()` full-duplex batched compression (including large frames) & AES-128-CFB8
//! 3. Moonrise-style `TicketManager` lifecycle & Rayon `ensure_tickets_loaded`
//! 4. Synchronous `TickChunkCache` reads/writes & deduplicated `relight_around_sync`
//! 5. `SpatialEntityTracker` 64-block enter/leave visibility + `BundleDelimiter` spawn batches
//! 6. MC 26.3 `VecDelta` delta movement packets (`54`/`55`/`57`) & >= 60% bandwidth reduction
//! 7. Multi-dimension parallel `DimensionActor` + `ServerCoordinator` atomic transfer
//! 8. Intra-dimension `RegionPartitioner` + `RegionScheduler` deterministic parallel execution

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use zcraft::core::{BlockPos, ChunkPos, Vec3};
use zcraft::entity::{MobKind, PlayerBundle, TransferredEntity, build_mob_entity};
use zcraft::protocol::PacketFramer;
use zcraft::protocol::packets::{
    VecDeltaCodec, encode_entity_position_sync, encode_rotate_head, ids,
};
use zcraft::server::config::EntityActivationConfig;
use zcraft::server::level::{
    DEFAULT_REGION_MERGE_DISTANCE, DimensionRuntime, DimensionWorld, END_SPAWN_POS, LevelAction,
    NETHER_SPAWN_POS, OutboundPacket, PacketBroadcaster, RegionPartitioner, RegionScheduler,
    SPAWN_POS, ServerCoordinator, ServerLevel,
};
use zcraft::server::tick::TickMetrics;
use zcraft::world::{
    ChunkLoadLevel, ChunkManager, DIM_OVERWORLD, DIM_THE_END, DIM_THE_NETHER, DimensionTypeDef,
    SuperflatGenerator, TickChunkCache, TicketKind, TicketManager, VoidGenerator,
};

fn drain(rx: &mut mpsc::UnboundedReceiver<OutboundPacket>) -> Vec<OutboundPacket> {
    let mut out = Vec::new();
    while let Ok(p) = rx.try_recv() {
        out.push(p);
    }
    out
}

#[tokio::test]
async fn zero_copy_bytes_broadcast_and_chunk_cache_share_buffers() {
    let mgr = ChunkManager::in_memory(Arc::new(SuperflatGenerator::default()));
    let c1 = mgr.encode_chunk_cached(ChunkPos::ZERO).await.unwrap();
    let c2 = mgr.encode_chunk_cached(ChunkPos::ZERO).await.unwrap();
    assert_eq!(
        c1.as_ptr(),
        c2.as_ptr(),
        "cached chunk Bytes must be zero-copy"
    );

    let mut net = PacketBroadcaster::new();
    let mut rxs = Vec::new();
    for id in 1..=100 {
        let (tx, rx) = mpsc::unbounded_channel();
        net.insert(id, tx);
        rxs.push(rx);
    }
    let pkt = OutboundPacket::new(ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, c1.clone());
    net.broadcast(pkt);
    for rx in &mut rxs {
        let got = rx.try_recv().unwrap();
        assert_eq!(got.body.as_ptr(), c1.as_ptr());
    }
}

#[tokio::test]
async fn split_framer_handles_large_compressed_encrypted_batches() {
    let (client_io, server_io) = tokio::io::duplex(512 * 1024);
    let mut client = PacketFramer::new();
    let mut server = PacketFramer::new();
    client.set_compression(Some(64));
    server.set_compression(Some(64));
    let secret = [0x3Cu8; 16];
    client.enable_encryption(&secret);
    server.enable_encryption(&secret);

    let (mut c_r_io, mut c_w_io) = tokio::io::split(client_io);
    let (mut s_r_io, mut s_w_io) = tokio::io::split(server_io);
    let (mut c_r, mut c_w) = client.into_split();
    let (mut s_r, mut s_w) = server.into_split();

    // Mix small frames and a 48 KiB compressible payload (like RegistryData / Chunk)
    let large_payload: Vec<u8> = (0..49152).map(|i| ((i / 17) & 0xFF) as u8).collect();
    let large_clone = large_payload.clone();

    let writer = tokio::spawn(async move {
        for i in 0..32i32 {
            c_w.encode_into_wire(i, &[i as u8; 12]).unwrap();
        }
        c_w.encode_into_wire(99, &large_clone).unwrap();
        c_w.flush_wire(&mut c_w_io).await.unwrap();
    });

    for i in 0..32i32 {
        let (id, body) = s_r.read_packet(&mut s_r_io).await.unwrap();
        assert_eq!(id, i);
        assert_eq!(body, vec![i as u8; 12]);
    }
    let (id, body) = s_r.read_packet(&mut s_r_io).await.unwrap();
    assert_eq!(id, 99);
    assert_eq!(body, large_payload);
    writer.await.unwrap();

    // Verify reverse direction uses independent cipher stream state
    s_w.write_packet(&mut s_w_io, 7, b"ack-ok").await.unwrap();
    let (id, body) = c_r.read_packet(&mut c_r_io).await.unwrap();
    assert_eq!(id, 7);
    assert_eq!(body, b"ack-ok");
}

#[tokio::test]
async fn ticket_state_machine_and_rayon_pipeline_lifecycle() {
    let mgr = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let mut tm = TicketManager::new();
    tm.upsert_player_ticket(1, ChunkPos::new(0, 0), 3, 1);
    assert_eq!(
        tm.level_of(ChunkPos::new(0, 0)),
        ChunkLoadLevel::EntityTicking
    );
    assert_eq!(tm.level_of(ChunkPos::new(2, 0)), ChunkLoadLevel::Ticking);
    assert_eq!(tm.level_of(ChunkPos::new(3, 0)), ChunkLoadLevel::Border);

    let active: Vec<ChunkPos> = tm.active_chunks().into_iter().collect();
    let loaded_count = mgr.ensure_tickets_loaded(&active).await;
    assert_eq!(loaded_count, active.len());
    // Light is computed once during parallel batch encoding (avoiding redundant relight on send)
    let encoded = mgr.encode_chunks_batch_parallel(&[ChunkPos::ZERO]).await;
    assert_eq!(encoded.len(), 1);
    let h = mgr.get_loaded_sync(ChunkPos::ZERO).unwrap();
    assert!(h.read().unwrap().block_light().is_some());
    assert!(h.read().unwrap().sky_light().is_some());

    // Portal ticket expires cleanly after TTL
    tm.add_ticket(
        TicketKind::Portal,
        ChunkPos::new(20, 20),
        1,
        0,
        Some(100),
        50,
    );
    assert_eq!(
        tm.level_of(ChunkPos::new(20, 20)),
        ChunkLoadLevel::EntityTicking
    );
    assert_eq!(tm.tick_expirations(150), 1);
    assert_eq!(tm.level_of(ChunkPos::new(20, 20)), ChunkLoadLevel::Unloaded);

    // Unload candidate appears once grace period expires
    let loaded_set: HashSet<ChunkPos> = [ChunkPos::new(20, 20)].into_iter().collect();
    assert!(tm.drain_unload_candidates(&loaded_set, 150, 20).is_empty());
    assert_eq!(
        tm.drain_unload_candidates(&loaded_set, 170, 20),
        vec![ChunkPos::new(20, 20)]
    );
}

#[tokio::test]
async fn tick_chunk_cache_sync_mutations_and_relight() {
    let mgr = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    mgr.encode_chunk_cached(ChunkPos::ZERO).await.unwrap();
    let torch = zcraft::core::GameRegistries::global()
        .block_state_id("minecraft:torch")
        .unwrap();

    let mut cache = TickChunkCache::new(Arc::clone(&mgr));
    let pos = BlockPos::new(8, -48, 8);
    assert_eq!(cache.set_block(pos, torch), Some(0));
    assert_eq!(cache.get_block(pos), torch);

    let modified = cache.take_modified_chunks();
    assert_eq!(modified, vec![ChunkPos::ZERO]);
    let light_updates = mgr.relight_around_sync(ChunkPos::ZERO);
    assert_eq!(light_updates.len(), 1);
    assert_eq!(cache.get_block_light(pos), 14);
}

#[tokio::test]
async fn spatial_tracker_visibility_bundles_and_bandwidth_savings() {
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

    let (tx_a, mut rx_a) = mpsc::unbounded_channel();
    let (tx_b, mut rx_b) = mpsc::unbounded_channel();

    // Join A at spawn (0.5, -48, 0.5) and move A to (100.5, -48, 0.5) before B joins at spawn.
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::new_v4(),
        name: "Alice".into(),
        properties: Vec::new(),
        view_distance: 4,
        tx: tx_a,
    });
    level.tick().await;
    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: Vec3::new(100.5, -48.0, 0.5),
        yaw: Some(0.0),
        pitch: Some(0.0),
        on_ground: true,
    });
    level.tick().await;
    drain(&mut rx_a);

    // B joins 100 blocks away -> neither receives AddEntity for the other
    handle.send(LevelAction::PlayerJoin {
        entity_id: 2,
        uuid: Uuid::new_v4(),
        name: "Bob".into(),
        properties: Vec::new(),
        view_distance: 4,
        tx: tx_b,
    });
    level.tick().await;
    let pkts_a = drain(&mut rx_a);
    let pkts_b = drain(&mut rx_b);
    assert!(!pkts_a.iter().any(|p| p.id == ids::PLAY_CB_ADD_ENTITY));
    assert!(!pkts_b.iter().any(|p| p.id == ids::PLAY_CB_ADD_ENTITY));

    // A walks within 50 blocks of B -> both receive BundleDelimiter-wrapped AddEntity + equipment,
    // and MUST NOT receive a duplicate same-tick MoveEntityPos/PosRot delta that would cause client drift.
    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: Vec3::new(40.5, -48.0, 0.5),
        yaw: Some(0.0),
        pitch: Some(0.0),
        on_ground: true,
    });
    level.tick().await;
    let pkts_a = drain(&mut rx_a);
    let pkts_b = drain(&mut rx_b);
    assert!(pkts_a.iter().any(|p| p.id == ids::PLAY_CB_BUNDLE_DELIMITER));
    assert!(pkts_a.iter().any(|p| p.id == ids::PLAY_CB_ADD_ENTITY));
    assert!(pkts_b.iter().any(|p| p.id == ids::PLAY_CB_BUNDLE_DELIMITER));
    assert!(pkts_b.iter().any(|p| p.id == ids::PLAY_CB_ADD_ENTITY));
    assert!(
        !pkts_b.iter().any(|p| matches!(
            p.id,
            ids::PLAY_CB_MOVE_ENTITY_POS
                | ids::PLAY_CB_MOVE_ENTITY_POS_ROT
                | ids::PLAY_CB_MOVE_ENTITY_ROT
                | ids::PLAY_CB_ENTITY_POSITION_SYNC
        )),
        "newly-entered observer must not receive a duplicate same-tick delta after AddEntity"
    );

    // Compare compact delta movement bytes vs legacy EntityPositionSync + RotateHead across 50 small steps
    let mut delta_bytes = 0usize;
    let mut legacy_bytes = 0usize;
    for step in 1..=50 {
        let next_pos = Vec3::new(40.5 - f64::from(step) * 0.2, -48.0, 0.5);
        handle.send(LevelAction::PlayerMove {
            entity_id: 1,
            position: next_pos,
            yaw: Some(0.0),
            pitch: Some(0.0),
            on_ground: true,
        });
        level.tick().await;
        for p in drain(&mut rx_b) {
            delta_bytes += p.body.len();
        }
        legacy_bytes += encode_entity_position_sync(1, next_pos, 0.0, 0.0, true).len()
            + encode_rotate_head(1, 0.0).len();
    }
    assert!(
        delta_bytes * 100 <= legacy_bytes * 40,
        "expected >= 60% bandwidth reduction: delta={delta_bytes}B vs legacy={legacy_bytes}B"
    );

    // A walks back out beyond 64 blocks -> both receive RemoveEntities
    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: Vec3::new(120.5, -48.0, 0.5),
        yaw: Some(0.0),
        pitch: Some(0.0),
        on_ground: true,
    });
    level.tick().await;
    let pkts_a = drain(&mut rx_a);
    let pkts_b = drain(&mut rx_b);
    assert!(pkts_a.iter().any(|p| p.id == ids::PLAY_CB_REMOVE_ENTITIES));
    assert!(pkts_b.iter().any(|p| p.id == ids::PLAY_CB_REMOVE_ENTITIES));

    // Sanity check VecDeltaCodec accuracy
    let (dx, dy, dz) = VecDeltaCodec::try_delta(Vec3::ZERO, Vec3::new(1.25, -0.5, 3.75)).unwrap();
    let dec = VecDeltaCodec::apply_delta(Vec3::ZERO, dx, dy, dz);
    assert!((dec.x - 1.25).abs() < 1.0 / 4096.0);
}

#[tokio::test]
async fn three_dimension_actors_run_in_parallel_and_transfer_atomically() {
    let (shutdown_tx, _) = watch::channel(false);
    let mut coord = ServerCoordinator::new(shutdown_tx);
    let next_id = Arc::new(AtomicI32::new(10));

    let make_dim = |id: &str, spawn: Vec3| DimensionWorld {
        id: id.to_owned(),
        dimension_type: match id {
            DIM_THE_NETHER => DimensionTypeDef::nether_default(),
            DIM_THE_END => DimensionTypeDef::end_default(),
            _ => DimensionTypeDef::overworld_default(),
        },
        dimension_type_id: match id {
            DIM_THE_NETHER => 3,
            DIM_THE_END => 2,
            _ => 0,
        },
        sea_level: 63,
        is_flat: true,
        spawn_pos: spawn,
        chunks: Arc::new(ChunkManager::in_memory(Arc::new(VoidGenerator))),
        entity_activation: EntityActivationConfig::default(),
        chunk_unload_delay_secs: 60,
        runtime: DimensionRuntime::default(),
    };

    let ow = coord.spawn_dimension(
        make_dim(DIM_OVERWORLD, SPAWN_POS),
        Arc::new(TickMetrics::default()),
        Arc::clone(&next_id),
    );
    let nether = coord.spawn_dimension(
        make_dim(DIM_THE_NETHER, NETHER_SPAWN_POS),
        Arc::new(TickMetrics::default()),
        Arc::clone(&next_id),
    );
    let end = coord.spawn_dimension(
        make_dim(DIM_THE_END, END_SPAWN_POS),
        Arc::new(TickMetrics::default()),
        Arc::clone(&next_id),
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    let player = TransferredEntity::from_player(PlayerBundle::new(
        1,
        Uuid::new_v4(),
        "Explorer".into(),
        Vec::new(),
        DIM_OVERWORLD.to_owned(),
        SPAWN_POS,
        4,
    ));
    assert!(coord.insert_entity(DIM_OVERWORLD, player, Some(tx)));

    // Allow all 3 actors to advance at least 2 independent ticks concurrently
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    assert!(ow.summary().await.unwrap().ticks_executed >= 2);
    assert!(nether.summary().await.unwrap().ticks_executed >= 2);
    assert!(end.summary().await.unwrap().ticks_executed >= 2);

    // Overworld -> Nether -> End -> Overworld atomic roundtrip
    assert!(
        coord
            .transfer_entity(1, DIM_THE_NETHER, NETHER_SPAWN_POS)
            .await
    );
    assert_eq!(nether.summary().await.unwrap().player_count, 1);
    assert_eq!(ow.summary().await.unwrap().player_count, 0);

    assert!(coord.transfer_entity(1, DIM_THE_END, END_SPAWN_POS).await);
    assert_eq!(end.summary().await.unwrap().player_count, 1);
    assert_eq!(nether.summary().await.unwrap().player_count, 0);

    assert!(coord.transfer_entity(1, DIM_OVERWORLD, SPAWN_POS).await);
    assert_eq!(ow.summary().await.unwrap().player_count, 1);
    assert_eq!(end.summary().await.unwrap().player_count, 0);

    coord.shutdown().await;
}

#[tokio::test]
async fn region_scheduler_four_clusters_parallel_matches_serial_deterministically() {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let centers = [
        Vec3::new(0.5, -48.0, 0.5),
        Vec3::new(512.5, -48.0, 0.5),
        Vec3::new(0.5, -48.0, 512.5),
        Vec3::new(512.5, -48.0, 512.5),
    ];

    let build_store = || {
        let mut store = zcraft::entity::EntityStore::new();
        let mut eid = 1;
        for (idx, &center) in centers.iter().enumerate() {
            let puuid = Uuid::from_u128(eid as u128);
            store.spawn_bundle(
                eid,
                puuid,
                PlayerBundle::new(
                    eid,
                    puuid,
                    format!("Cluster{idx}"),
                    Vec::new(),
                    DIM_OVERWORLD.to_owned(),
                    center,
                    4,
                ),
            );
            eid += 1;
            for m in 0..25 {
                let muuid = Uuid::from_u128(eid as u128);
                store.with_spawn_builder(eid, muuid, |b| {
                    build_mob_entity(
                        b,
                        eid,
                        muuid,
                        DIM_OVERWORLD.to_owned(),
                        MobKind::Zombie,
                        Vec3::new(
                            center.x + 6.0 + f64::from(m % 5),
                            center.y,
                            center.z + f64::from(m / 5),
                        ),
                    );
                });
                eid += 1;
            }
        }
        store
    };

    let mut active_chunks = Vec::new();
    for &center in &centers {
        let cpos = center.block_pos().chunk_pos();
        chunks.get_or_load_chunk(cpos).await.unwrap();
        active_chunks.push(cpos);
    }

    let mut entities_s = build_store();
    let mut entities_p = build_store();

    let regions = RegionPartitioner::partition(
        &active_chunks,
        &entities_s,
        DIM_OVERWORLD,
        DEFAULT_REGION_MERGE_DISTANCE,
    );
    assert_eq!(regions.len(), 4);

    let work = RegionScheduler::prepare(&regions, &entities_s, &chunks);
    let serial = RegionScheduler::execute_serial(&work);
    let parallel = RegionScheduler::execute_parallel(&work);
    assert_eq!(serial, parallel);

    RegionScheduler::commit(&serial, &mut entities_s);
    RegionScheduler::commit(&parallel, &mut entities_p);
    for id in entities_s.ids() {
        assert_eq!(entities_s.position(id), entities_p.position(id));
    }
}
