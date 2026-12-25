//! Release-mode stress & performance benchmark suite for ZCraft.
//!
//! Run with: `cargo run --release --example stress_bench`

use std::sync::Arc;
use std::sync::atomic::AtomicI32;
use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio::sync::watch;
use uuid::Uuid;

use zcraft::core::{ChunkPos, MC_VERSION, PROTOCOL_VERSION, Vec3};
use zcraft::entity::{GameMode, MobKind};
use zcraft::protocol::packets::{
    ClientIntent, ClientIntentionPacket, KnownPack, ServerboundHelloPacket,
    encode_select_known_packs, ids,
};
use zcraft::protocol::{PacketFramer, PacketReader};
use zcraft::server::level::{
    AiBudget, DEFAULT_REGION_MERGE_DISTANCE, DimensionRuntime, DimensionWorld, END_SPAWN_POS,
    NETHER_SPAWN_POS, RegionPartitioner, RegionScheduler, SPAWN_POS, ServerCoordinator,
};
use zcraft::server::{
    LevelAction, ServerConfig, ServerLevel, TickMetrics, ZCraftServer, outbound_channel,
};
use zcraft::world::{
    ChunkGenerator, ChunkManager, DIM_OVERWORLD, DIM_THE_END, DIM_THE_NETHER, DimensionTypeDef,
    RegionCompression, RegionFile, RegistryAnvilMapper, SuperflatGenerator, VoidGenerator,
    chunk_to_nbt,
};

#[tokio::main]
async fn main() {
    println!("=== ZCraft Stress & Performance Benchmark (release) ===\n");

    if std::env::args().any(|arg| arg == "--actor-ecs") {
        bench_continuous_actions().await;
        bench_hecs_mixed_entities(5_000, 200).await;
        bench_hecs_mixed_entities(10_000, 200).await;
        return;
    }

    bench_chunk_gen_and_encode();
    bench_anvil_region_io();
    bench_server_level_tick_mspt(100, 30, 100).await;
    bench_entity_activation_range(4, 2000, 5000, 100).await;
    bench_entity_activation_range(64, 2000, 5000, 100).await;
    bench_concurrent_tcp_joins(100, 1).await;
    bench_phase7_500_players_5000_entities(500, 5000, 100).await;
    bench_phase7_region_and_dimension_scaling().await;
    bench_hecs_mixed_entities(5_000, 200).await;
    bench_hecs_mixed_entities(10_000, 200).await;
    bench_phase7_500_tcp_bots_broadcast(500, 0).await;
}

fn bench_chunk_gen_and_encode() {
    let generator = SuperflatGenerator::default();
    let n = 500;

    let t0 = Instant::now();
    let chunks: Vec<_> = (0..n)
        .map(|i| generator.generate_chunk(ChunkPos::new(i % 25, i / 25)))
        .collect();
    let gen_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let mut total_bytes = 0usize;
    for c in &chunks {
        total_bytes += c.encode_chunk_with_light_packet().len();
    }
    let enc_ms = t1.elapsed().as_secs_f64() * 1000.0;

    println!(
        "[1] Chunk Gen & Network Encode ({n} chunks):\n    \
         Generate: {gen_ms:.2} ms ({:.3} ms/chunk)\n    \
         Encode+Light: {enc_ms:.2} ms ({:.3} ms/chunk, avg {} bytes/chunk)\n",
        gen_ms / f64::from(n),
        enc_ms / f64::from(n),
        total_bytes / n as usize
    );
}

fn bench_anvil_region_io() {
    let generator = SuperflatGenerator::default();
    let mapper = RegistryAnvilMapper;
    let n = 64;
    let chunks: Vec<_> = (0..n)
        .map(|i| {
            let mut c = generator.generate_chunk(ChunkPos::new(i % 8, i / 8));
            for x in 0..8 {
                c.set_block(x, -48, 0, (x as u32) + 2);
            }
            chunk_to_nbt(&c, &mapper)
        })
        .collect();

    println!("[2] Anvil .mca RegionFile I/O ({n} chunks, Zlib vs LZ4):");
    for (label, comp) in [
        ("Zlib", RegionCompression::Zlib),
        ("LZ4 ", RegionCompression::Lz4),
    ] {
        let path = std::env::temp_dir().join(format!(
            "zcraft_bench_{}_{}.mca",
            label.trim(),
            Uuid::new_v4().simple()
        ));
        let t_w = Instant::now();
        {
            let mut rf = RegionFile::open(&path).unwrap();
            for (i, nbt) in chunks.iter().enumerate() {
                rf.write_chunk_nbt_with_compression((i % 8) as u8, (i / 8) as u8, nbt, comp)
                    .unwrap();
            }
        }
        let write_ms = t_w.elapsed().as_secs_f64() * 1000.0;
        let file_kb = std::fs::metadata(&path).unwrap().len() as f64 / 1024.0;

        let t_r = Instant::now();
        {
            let mut rf = RegionFile::open(&path).unwrap();
            for i in 0..n {
                assert!(
                    rf.read_chunk_nbt((i % 8) as u8, (i / 8) as u8)
                        .unwrap()
                        .is_some()
                );
            }
        }
        let read_ms = t_r.elapsed().as_secs_f64() * 1000.0;
        let _ = std::fs::remove_file(&path);

        println!(
            "    {label}: write={write_ms:.2} ms ({:.2} ms/chunk), read={read_ms:.2} ms ({:.2} ms/chunk), size={file_kb:.1} KiB",
            write_ms / n as f64,
            read_ms / n as f64
        );
    }
    println!();
}

async fn bench_server_level_tick_mspt(num_players: usize, num_zombies: usize, ticks: usize) {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let metrics = Arc::new(TickMetrics::default());
    let next_id = Arc::new(AtomicI32::new(1000));
    let (shutdown_tx, _) = watch::channel(false);

    let (mut level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);
    let mut receivers = Vec::with_capacity(num_players);

    for i in 0..num_players {
        let (tx, rx) = outbound_channel();
        receivers.push(rx);
        let eid = (i + 1) as i32;
        handle.send(LevelAction::PlayerJoin {
            entity_id: eid,
            uuid: Uuid::new_v4(),
            name: format!("Bot{i}"),
            properties: vec![],
            view_distance: 2,
            tx,
        });
    }
    level.tick().await;

    // Switch players to Survival and spread them slightly around spawn
    for i in 0..num_players {
        let eid = (i + 1) as i32;
        level.with_player_mut(eid, |p| p.game_mode = GameMode::Survival);
        level.set_entity_position(
            eid,
            Vec3::new(
                SPAWN_POS.x + ((i % 10) as f64) * 1.5,
                SPAWN_POS.y,
                SPAWN_POS.z + ((i / 10) as f64) * 1.5,
            ),
        );
    }

    for z in 0..num_zombies {
        let _ = level.spawn_mob(
            MobKind::Zombie,
            Vec3::new(
                SPAWN_POS.x + (z as f64) * 0.5,
                SPAWN_POS.y,
                SPAWN_POS.z + 4.0,
            ),
        );
    }

    // Drain initial packets
    for rx in &mut receivers {
        while rx.try_recv().is_ok() {}
    }

    let mut durations = Vec::with_capacity(ticks);
    let mut total_outbound_pkts = 0usize;

    for t in 0..ticks {
        for i in 0..num_players {
            let eid = (i + 1) as i32;
            handle.send(LevelAction::PlayerMove {
                entity_id: eid,
                position: Vec3::new(
                    SPAWN_POS.x + ((i % 10) as f64) * 1.5 + (t as f64 * 0.05).sin(),
                    SPAWN_POS.y,
                    SPAWN_POS.z + ((i / 10) as f64) * 1.5,
                ),
                yaw: Some((t as f32) * 3.0),
                pitch: Some(0.0),
                on_ground: true,
            });
        }

        let t0 = Instant::now();
        level.tick().await;
        durations.push(t0.elapsed());

        for rx in &mut receivers {
            while rx.try_recv().is_ok() {
                total_outbound_pkts += 1;
            }
        }
    }

    durations.sort();
    let avg_ms = durations.iter().map(Duration::as_secs_f64).sum::<f64>() * 1000.0 / ticks as f64;
    let p95_ms = durations[(ticks * 95) / 100].as_secs_f64() * 1000.0;
    let p99_ms = durations[(ticks * 99) / 100].as_secs_f64() * 1000.0;
    let max_ms = durations.last().unwrap().as_secs_f64() * 1000.0;

    println!(
        "[3] ServerLevel Tick Loop ({num_players} moving players + {num_zombies} pathfinding zombies, {ticks} ticks):\n    \
         MSPT avg={avg_ms:.2} ms | p95={p95_ms:.2} ms | p99={p99_ms:.2} ms | max={max_ms:.2} ms (budget: 50.00 ms)\n    \
         Outbound packets queued: {total_outbound_pkts} ({:.0} pkts/tick)\n",
        total_outbound_pkts as f64 / ticks as f64
    );
}

/// Compares tick cost with Entity Activation Range disabled vs enabled for a world where most
/// mobs / item drops sit far outside every player's activation range.
async fn bench_entity_activation_range(
    num_players: usize,
    num_zombies: usize,
    num_items: usize,
    ticks: usize,
) {
    println!(
        "[3b] Entity Activation Range ({num_players} players, {num_zombies} zombies + {num_items} items, {ticks} ticks):"
    );
    for (label, monsters, items) in [("EAR off", 4096_u32, 4096_u32), ("EAR on ", 32, 16)] {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let (shutdown_tx, _) = watch::channel(false);
        let (mut level, handle) = ServerLevel::new(
            chunks,
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(1000)),
            shutdown_tx,
        );
        if let Some(dim) = level.dimensions.get_mut(zcraft::world::DIM_OVERWORLD) {
            dim.entity_activation.monsters = monsters;
            dim.entity_activation.animals = monsters;
            dim.entity_activation.items = items;
        }

        let mut receivers = Vec::with_capacity(num_players);
        for i in 0..num_players {
            let (tx, rx) = outbound_channel();
            receivers.push(rx);
            handle.send(LevelAction::PlayerJoin {
                entity_id: (i + 1) as i32,
                uuid: Uuid::new_v4(),
                name: format!("Bot{i}"),
                properties: vec![],
                view_distance: 2,
                tx,
            });
        }
        level.tick().await;
        for i in 0..num_players {
            let eid = (i + 1) as i32;
            level.with_player_mut(eid, |p| p.game_mode = GameMode::Survival);
            // Cluster players around the origin so only nearby entities activate
            level.set_entity_position(
                eid,
                Vec3::new(((i % 8) as f64) * 2.0, SPAWN_POS.y, ((i / 8) as f64) * 2.0),
            );
        }

        // Entities must live in loaded chunks (idle sweeps drop entities in unloaded chunks),
        // so preload a 20x20 chunk area and spread entities over it: only a few land inside
        // the default 32 block monster range.
        let area: Vec<ChunkPos> = (-10..10)
            .flat_map(|cx| (-10..10).map(move |cz| ChunkPos::new(cx, cz)))
            .collect();
        level.chunks.preload_chunks_parallel(&area).await;
        let spread = |i: usize| -> Vec3 {
            let x = ((i * 37) % 320) as f64 - 160.0;
            let z = ((i * 91) % 320) as f64 - 160.0;
            Vec3::new(x, SPAWN_POS.y, z)
        };
        for z in 0..num_zombies {
            let _ = level.spawn_mob(MobKind::Zombie, spread(z));
        }
        let stack = zcraft::entity::ItemStack::from_name("minecraft:diamond", 1).unwrap();
        for i in 0..num_items {
            let _ = level.spawn_item_entity(stack.clone(), spread(i), 0);
        }

        let mut durations = Vec::with_capacity(ticks);
        for _ in 0..ticks {
            let t0 = Instant::now();
            level.tick().await;
            durations.push(t0.elapsed());
            for rx in &mut receivers {
                while rx.try_recv().is_ok() {}
            }
        }

        let active = level.active_entity_count();
        let inactive = level.entity_count() - active;
        durations.sort();
        let avg_ms =
            durations.iter().map(Duration::as_secs_f64).sum::<f64>() * 1000.0 / ticks as f64;
        let p95_ms = durations[(ticks * 95) / 100].as_secs_f64() * 1000.0;
        println!(
            "    {label}: MSPT avg={avg_ms:.2} ms | p95={p95_ms:.2} ms | active={active} inactive={inactive}"
        );
    }
    println!();
}

async fn bench_concurrent_tcp_joins(num_bots: usize, view_distance: i32) {
    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance,
        online_mode: false,
        max_players: (num_bots + 10) as u32,
        ..Default::default()
    };
    let server = ZCraftServer::bind(cfg).await.unwrap();
    let addr = server.local_addr();
    let (tx, rx) = watch::channel(false);
    let server_task = tokio::spawn(async move { server.run(rx).await.unwrap() });

    let expected_chunks = ((view_distance * 2 + 1) * (view_distance * 2 + 1)) as usize;
    let t0 = Instant::now();

    let mut tasks = Vec::with_capacity(num_bots);
    for i in 0..num_bots {
        tasks.push(tokio::spawn(async move {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let mut framer = PacketFramer::new();

            let hs = ClientIntentionPacket {
                protocol_version: PROTOCOL_VERSION,
                host_name: "localhost".to_owned(),
                port: addr.port(),
                intent: ClientIntent::Login,
            };
            framer
                .write_packet(&mut stream, ids::HS_SB_INTENTION, &hs.encode())
                .await
                .unwrap();

            let hello = ServerboundHelloPacket {
                name: format!("StressBot{i}"),
                profile_id: Uuid::new_v4(),
            };
            framer
                .write_packet(&mut stream, ids::LOGIN_SB_HELLO, &hello.encode())
                .await
                .unwrap();

            let (id, body) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::LOGIN_CB_COMPRESSION);
            let threshold = PacketReader::new(&body).read_varint().unwrap() as usize;
            framer.set_compression(Some(threshold));

            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::LOGIN_CB_FINISHED);
            framer
                .write_packet(&mut stream, ids::LOGIN_SB_ACKNOWLEDGED, &[])
                .await
                .unwrap();

            let _ = framer.read_packet(&mut stream).await.unwrap(); // brand
            let _ = framer.read_packet(&mut stream).await.unwrap(); // enabled features
            let _ = framer.read_packet(&mut stream).await.unwrap(); // known packs
            let packs = [KnownPack {
                namespace: "minecraft".to_owned(),
                id: "core".to_owned(),
                version: MC_VERSION.to_owned(),
            }];
            framer
                .write_packet(
                    &mut stream,
                    ids::CONFIG_SB_SELECT_KNOWN_PACKS,
                    &encode_select_known_packs(&packs),
                )
                .await
                .unwrap();
            loop {
                let (id, _) = framer.read_packet(&mut stream).await.unwrap();
                if id == ids::CONFIG_CB_FINISH {
                    break;
                }
            }
            framer
                .write_packet(&mut stream, ids::CONFIG_SB_FINISH, &[])
                .await
                .unwrap();

            // Receive PlayLogin + DefaultSpawnPos + SpawnPos + GameEvent + Center + ChunkBatchStart + chunks + BatchFinished
            for _ in 0..(6 + expected_chunks + 1) {
                let _ = framer.read_packet(&mut stream).await.unwrap();
            }
        }));
    }

    for t in tasks {
        t.await.unwrap();
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let _ = tx.send(true);
    server_task.await.unwrap();

    println!(
        "[4] Concurrent TCP Joins ({num_bots} bots, view_distance={view_distance}, {expected_chunks} chunks/bot, Zlib enabled):\n    \
         Total: {elapsed_ms:.2} ms ({:.2} ms/bot, {:.0} joins/sec)\n",
        elapsed_ms / num_bots as f64,
        num_bots as f64 / (elapsed_ms / 1000.0)
    );
}

fn current_rss_mib() -> f64 {
    let pid = std::process::id().to_string();
    if let Ok(output) = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        && let Ok(text) = String::from_utf8(output.stdout)
        && let Ok(kb) = text.trim().parse::<u64>()
    {
        return kb as f64 / 1024.0;
    }
    0.0
}

async fn bench_phase7_500_players_5000_entities(
    num_players: usize,
    num_entities: usize,
    ticks: usize,
) {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let (shutdown_tx, _) = watch::channel(false);
    let (mut level, handle) = ServerLevel::new(
        chunks,
        Arc::new(TickMetrics::default()),
        Arc::new(AtomicI32::new(10_000)),
        shutdown_tx,
    );
    level.natural_spawning_enabled = false;

    // Disperse 500 players across 20 spatial clusters (25 players per cluster, 160 blocks apart)
    let mut receivers = Vec::with_capacity(num_players);
    let mut cluster_chunks = Vec::new();
    for c in 0..20i32 {
        let cx = (c % 5) * 10;
        let cz = (c / 5) * 10;
        for dx in -3..=3 {
            for dz in -3..=3 {
                cluster_chunks.push(ChunkPos::new(cx + dx, cz + dz));
            }
        }
    }
    level.chunks.ensure_tickets_loaded(&cluster_chunks).await;

    for i in 0..num_players {
        let (tx, rx) = outbound_channel();
        receivers.push(rx);
        handle.send(LevelAction::PlayerJoin {
            entity_id: (i + 1) as i32,
            uuid: Uuid::new_v4(),
            name: format!("P7Bot{i}"),
            properties: vec![],
            view_distance: 2,
            tx,
        });
    }
    level.tick().await;

    let mut player_origins = Vec::with_capacity(num_players);
    for i in 0..num_players {
        let cluster = (i % 20) as i32;
        let local = (i / 20) as i32;
        let base_x = f64::from((cluster % 5) * 160 + (local % 5) * 3) + 0.5;
        let base_z = f64::from((cluster / 5) * 160 + (local / 5) * 3) + 0.5;
        let pos = Vec3::new(base_x, SPAWN_POS.y, base_z);
        player_origins.push(pos);
        let eid = (i + 1) as i32;
        level.set_entity_position(eid, pos);
        level.with_player_mut(eid, |p| p.current_chunk = pos.block_pos().chunk_pos());
    }

    // Spawn 5,000 entities (2,500 mobs + 2,500 dropped items) distributed across the 20 clusters
    let num_mobs = num_entities / 2;
    let num_items = num_entities - num_mobs;
    for m in 0..num_mobs {
        let cluster = (m % 20) as i32;
        let base_x = f64::from((cluster % 5) * 160) + ((m % 16) as f64) - 8.0;
        let base_z = f64::from((cluster / 5) * 160) + (((m / 16) % 16) as f64) - 8.0;
        let _ = level.spawn_mob(MobKind::Zombie, Vec3::new(base_x, SPAWN_POS.y, base_z));
    }
    let stack = zcraft::entity::ItemStack::from_name("minecraft:diamond", 1).unwrap();
    for it in 0..num_items {
        let cluster = (it % 20) as i32;
        let base_x = f64::from((cluster % 5) * 160) + ((it % 16) as f64) + 12.0;
        let base_z = f64::from((cluster / 5) * 160) + (((it / 16) % 16) as f64) + 12.0;
        let _ = level.spawn_item_entity(stack.clone(), Vec3::new(base_x, SPAWN_POS.y, base_z), 0);
    }

    // Warmup tick & drain initial spawn bundles
    level.tick().await;
    for rx in &mut receivers {
        while rx.try_recv().is_ok() {}
    }

    let mut durations = Vec::with_capacity(ticks);
    let mut total_bytes = 0usize;
    let mut total_pkts = 0usize;

    for t in 0..ticks {
        let dx = (t as f64 * 0.1).sin() * 0.3;
        let dz = (t as f64 * 0.1).cos() * 0.3;
        for (i, origin) in player_origins.iter().enumerate() {
            handle.send(LevelAction::PlayerMove {
                entity_id: (i + 1) as i32,
                position: Vec3::new(origin.x + dx, origin.y, origin.z + dz),
                yaw: Some((t as f32) * 2.0),
                pitch: Some(0.0),
                on_ground: true,
            });
        }

        let t0 = Instant::now();
        level.tick().await;
        durations.push(t0.elapsed());

        for rx in &mut receivers {
            while let Ok(pkt) = rx.try_recv() {
                total_pkts += 1;
                total_bytes += pkt.body.len();
            }
        }
    }

    durations.sort();
    let avg_ms = durations.iter().map(Duration::as_secs_f64).sum::<f64>() * 1000.0 / ticks as f64;
    let p95_ms = durations[(ticks * 95) / 100].as_secs_f64() * 1000.0;
    let p99_ms = durations[(ticks * 99) / 100].as_secs_f64() * 1000.0;
    let max_ms = durations.last().unwrap().as_secs_f64() * 1000.0;
    let rss_mib = current_rss_mib();

    println!(
        "[5] Phase 7: {num_players} Players + {num_entities} Active Entities ({ticks} ticks):\n    \
         MSPT avg={avg_ms:.2} ms | p95={p95_ms:.2} ms | p99={p99_ms:.2} ms | max={max_ms:.2} ms (target P99 < 30.00 ms)\n    \
         Outbound: {:.0} pkts/tick ({:.1} KiB/tick) | Process RSS: {rss_mib:.1} MiB (target < 512 MiB)\n",
        total_pkts as f64 / ticks as f64,
        (total_bytes as f64 / ticks as f64) / 1024.0
    );
}

async fn bench_phase7_region_and_dimension_scaling() {
    // Part A: 4 dispersed clusters in one dimension (serial vs Rayon RegionScheduler)
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let centers = [
        Vec3::new(0.5, -48.0, 0.5),
        Vec3::new(512.5, -48.0, 0.5),
        Vec3::new(0.5, -48.0, 512.5),
        Vec3::new(512.5, -48.0, 512.5),
    ];
    let mut entities = zcraft::entity::EntityStore::new();
    let mut active_chunks = Vec::new();
    let mut eid = 1;
    for (idx, &center) in centers.iter().enumerate() {
        let cpos = center.block_pos().chunk_pos();
        chunks.get_or_load_chunk(cpos).await.unwrap();
        active_chunks.push(cpos);
        let puuid = Uuid::new_v4();
        entities.spawn_bundle(
            eid,
            puuid,
            zcraft::entity::PlayerBundle::new(
                eid,
                puuid,
                format!("RegP{idx}"),
                Vec::new(),
                DIM_OVERWORLD.to_owned(),
                center,
                4,
            ),
        );
        eid += 1;
        for m in 0..500 {
            let muuid = Uuid::new_v4();
            entities.with_spawn_builder(eid, muuid, |b| {
                zcraft::entity::build_mob_entity(
                    b,
                    eid,
                    muuid,
                    DIM_OVERWORLD.to_owned(),
                    MobKind::Zombie,
                    Vec3::new(
                        center.x + 4.0 + f64::from(m % 10),
                        center.y,
                        center.z + f64::from((m / 10) % 10),
                    ),
                );
            });
            eid += 1;
        }
    }

    let regions = RegionPartitioner::partition(
        &active_chunks,
        &entities,
        DIM_OVERWORLD,
        DEFAULT_REGION_MERGE_DISTANCE,
    );
    let work = RegionScheduler::prepare(&regions, &entities, &chunks);

    let iters = 100;
    let t_ser = Instant::now();
    for _ in 0..iters {
        let _ = RegionScheduler::execute_serial(&work);
    }
    let ser_ms = t_ser.elapsed().as_secs_f64() * 1000.0;

    let t_par = Instant::now();
    for _ in 0..iters {
        let _ = RegionScheduler::execute_parallel(&work);
    }
    let par_ms = t_par.elapsed().as_secs_f64() * 1000.0;

    // Part B: 3 parallel DimensionActors running concurrently
    let (shutdown_tx, _) = watch::channel(false);
    let mut coord = ServerCoordinator::new(shutdown_tx);
    let next_id = Arc::new(AtomicI32::new(1));
    let mk = |id: &str, spawn: Vec3| DimensionWorld {
        id: id.to_owned(),
        dimension_type: DimensionTypeDef::overworld_default(),
        dimension_type_id: 0,
        sea_level: 63,
        is_flat: true,
        spawn_pos: spawn,
        chunks: Arc::new(ChunkManager::in_memory(Arc::new(VoidGenerator))),
        entity_activation: zcraft::server::config::EntityActivationConfig::default(),
        chunk_unload_delay_secs: 60,
        runtime: DimensionRuntime::default(),
    };
    let ow = coord.spawn_dimension(
        mk(DIM_OVERWORLD, SPAWN_POS),
        Arc::new(TickMetrics::default()),
        Arc::clone(&next_id),
    );
    let nether = coord.spawn_dimension(
        mk(DIM_THE_NETHER, NETHER_SPAWN_POS),
        Arc::new(TickMetrics::default()),
        Arc::clone(&next_id),
    );
    let end = coord.spawn_dimension(
        mk(DIM_THE_END, END_SPAWN_POS),
        Arc::new(TickMetrics::default()),
        Arc::clone(&next_id),
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    let ow_ticks = ow.summary().await.unwrap().ticks_executed;
    let nether_ticks = nether.summary().await.unwrap().ticks_executed;
    let end_ticks = end.summary().await.unwrap().ticks_executed;
    coord.shutdown().await;

    println!(
        "[6] Phase 7: Regionized Parallel Scaling ({} regions, 2000 mobs x {iters} iters) & 3 DimensionActors:\n    \
         RegionScheduler: serial={ser_ms:.2} ms vs parallel={par_ms:.2} ms (speedup={:.2}x)\n    \
         3-Dimension Parallel Actors (250ms window): overworld={ow_ticks} ticks, nether={nether_ticks} ticks, end={end_ticks} ticks\n",
        regions.len(),
        ser_ms / par_ms.max(0.001)
    );
}

/// Stage 6 hecs ECS mixed-entity benchmark (players + diverse mobs + dropped items + XP orbs + projectiles).
async fn bench_hecs_mixed_entities(total_entities: usize, ticks: usize) {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let (shutdown_tx, _) = watch::channel(false);
    let (mut level, handle) = ServerLevel::new(
        chunks,
        Arc::new(TickMetrics::default()),
        Arc::new(AtomicI32::new(100_000)),
        shutdown_tx,
    );
    level.natural_spawning_enabled = false;
    if std::env::var_os("ZCRAFT_AI_UNLIMITED").is_some() {
        level.ai_budget = AiBudget::UNLIMITED;
    } else if let Ok(limits) = std::env::var("ZCRAFT_AI_BUDGET") {
        let (paths, strolls) = limits.split_once(',').expect("expected paths,strolls");
        level.ai_budget = AiBudget {
            max_path_searches: paths.parse().expect("path budget"),
            max_stroll_starts: strolls.parse().expect("stroll budget"),
        };
    }

    let area: Vec<ChunkPos> = (-12..12)
        .flat_map(|cx| (-12..12).map(move |cz| ChunkPos::new(cx, cz)))
        .collect();
    level.chunks.preload_chunks_parallel(&area).await;

    let num_players = 50usize;
    let mut receivers = Vec::with_capacity(num_players);
    for i in 0..num_players {
        let (tx, rx) = outbound_channel();
        receivers.push(rx);
        handle.send(LevelAction::PlayerJoin {
            entity_id: (i + 1) as i32,
            uuid: Uuid::new_v4(),
            name: format!("EcsBot{i}"),
            properties: vec![],
            view_distance: 2,
            tx,
        });
    }
    level.tick().await;
    for i in 0..num_players {
        let eid = (i + 1) as i32;
        let x = ((i % 10) as f64) * 24.0 - 108.0;
        let z = ((i / 10) as f64) * 32.0 - 64.0;
        let pos = Vec3::new(x, SPAWN_POS.y, z);
        level.set_entity_position(eid, pos);
        level.with_player_mut(eid, |p| p.current_chunk = pos.block_pos().chunk_pos());
    }

    let remaining = total_entities.saturating_sub(num_players);
    let num_mobs = remaining * 35 / 100;
    let num_items = remaining * 35 / 100;
    let num_orbs = remaining * 20 / 100;
    let num_projectiles = remaining - num_mobs - num_items - num_orbs;

    let spread = |i: usize| -> Vec3 {
        let x = ((i * 53) % 360) as f64 - 180.0;
        let z = ((i * 97) % 360) as f64 - 180.0;
        Vec3::new(x, SPAWN_POS.y, z)
    };
    let species = [
        MobKind::Zombie,
        MobKind::Skeleton,
        MobKind::Creeper,
        MobKind::Pig,
        MobKind::Villager,
    ];
    for m in 0..num_mobs {
        let _ = level.spawn_mob(species[m % species.len()], spread(m));
    }
    let stack = zcraft::entity::ItemStack::from_name("minecraft:iron_ingot", 1).unwrap();
    for it in 0..num_items {
        let _ = level.spawn_item_entity(stack.clone(), spread(it + num_mobs), 20);
    }
    for o in 0..num_orbs {
        let _ = level.spawn_experience_orbs(DIM_OVERWORLD, spread(o + num_mobs + num_items), 3);
    }
    for p in 0..num_projectiles {
        let pos = spread(p + num_mobs + num_items + num_orbs);
        let _ = level.spawn_projectile_in(
            DIM_OVERWORLD,
            1,
            zcraft::entity::ProjectileKind::Arrow,
            Vec3::new(pos.x, pos.y + 8.0, pos.z),
            Vec3::new(0.2, 0.1, 0.2),
        );
    }

    level.tick().await;
    let initial = level.ai_work();
    println!("  AI warmup {initial:?}");
    assert!(initial.path_searches <= level.ai_budget.max_path_searches);
    for rx in &mut receivers {
        while rx.try_recv().is_ok() {}
    }

    level.set_tick_profiling(true);
    level.set_replication_profiling(std::env::var_os("ZCRAFT_PROFILE_REPLICATION").is_some());
    let growths = level.outbound_buffer_growths();
    let live_count = level.entity_count();
    let mut oldest = [0; 2];
    let mut peak = [0usize; 4];
    let mut totals = [0usize; 4];
    let mut durations = Vec::with_capacity(ticks);
    for _ in 0..ticks {
        let t0 = Instant::now();
        level.tick().await;
        durations.push(t0.elapsed());
        let work = level.ai_work();
        oldest[0] = oldest[0].max(work.oldest_path_ticks);
        oldest[1] = oldest[1].max(work.oldest_stroll_ticks);
        assert!(work.path_searches <= level.ai_budget.max_path_searches);
        assert!(work.stroll_starts <= level.ai_budget.max_stroll_starts);
        for (i, count) in [
            work.path_searches,
            work.paths_deferred,
            work.stroll_starts,
            work.strolls_deferred,
        ]
        .into_iter()
        .enumerate()
        {
            peak[i] = peak[i].max(count);
            totals[i] += count;
        }
        for rx in &mut receivers {
            while rx.try_recv().is_ok() {}
        }
    }
    println!(
        "  AI [paths, deferred paths, strolls, deferred strolls] peak={peak:?} totals={totals:?} oldest={oldest:?}"
    );
    durations.sort();
    assert!(
        receivers.iter().all(|rx| !rx.was_overflowed()),
        "mixed workload lost a client to backpressure"
    );
    println!(
        "  outbound buffer growths={}",
        level.outbound_buffer_growths() - growths
    );
    for stage in level.tick_profile() {
        println!(
            "  {:?} n={} mean={:.3} p95={:.3} p99={:.3} ms work={:.1}",
            stage.phase, stage.samples, stage.mean_ms, stage.p95_ms, stage.p99_ms, stage.mean_work
        );
    }
    let avg_ms = durations.iter().map(Duration::as_secs_f64).sum::<f64>() * 1000.0 / ticks as f64;
    let p95_ms = durations[(ticks * 95) / 100].as_secs_f64() * 1000.0;
    let p99_ms = durations[(ticks * 99) / 100].as_secs_f64() * 1000.0;
    let max_ms = durations.last().unwrap().as_secs_f64() * 1000.0;
    let rss_mib = current_rss_mib();

    println!(
        "[6b] hecs ECS Mixed Workload ({live_count} entities: {num_players} players + {num_mobs} mobs + {num_items} items + {num_orbs} XP orbs + {num_projectiles} projectiles, {ticks} ticks):\n    \
         MSPT avg={avg_ms:.2} ms | p95={p95_ms:.2} ms | p99={p99_ms:.2} ms | max={max_ms:.2} ms | Process RSS: {rss_mib:.1} MiB\n"
    );
}

async fn bench_phase7_500_tcp_bots_broadcast(num_bots: usize, view_distance: i32) {
    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance,
        online_mode: false,
        max_players: (num_bots + 10) as u32,
        ..Default::default()
    };
    let server = ZCraftServer::bind(cfg).await.unwrap();
    let addr = server.local_addr();
    let (tx, rx) = watch::channel(false);
    let server_task = tokio::spawn(async move { server.run(rx).await.unwrap() });

    let expected_chunks = ((view_distance * 2 + 1) * (view_distance * 2 + 1)) as usize;
    let t0 = Instant::now();

    let mut tasks = Vec::with_capacity(num_bots);
    for i in 0..num_bots {
        tasks.push(tokio::spawn(async move {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let mut framer = PacketFramer::new();
            let hs = ClientIntentionPacket {
                protocol_version: PROTOCOL_VERSION,
                host_name: "localhost".to_owned(),
                port: addr.port(),
                intent: ClientIntent::Login,
            };
            framer
                .write_packet(&mut stream, ids::HS_SB_INTENTION, &hs.encode())
                .await
                .unwrap();
            let hello = ServerboundHelloPacket {
                name: format!("TcpBot{i}"),
                profile_id: Uuid::new_v4(),
            };
            framer
                .write_packet(&mut stream, ids::LOGIN_SB_HELLO, &hello.encode())
                .await
                .unwrap();
            let (id, body) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::LOGIN_CB_COMPRESSION);
            let threshold = PacketReader::new(&body).read_varint().unwrap() as usize;
            framer.set_compression(Some(threshold));
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::LOGIN_CB_FINISHED);
            framer
                .write_packet(&mut stream, ids::LOGIN_SB_ACKNOWLEDGED, &[])
                .await
                .unwrap();
            let _ = framer.read_packet(&mut stream).await.unwrap();
            let _ = framer.read_packet(&mut stream).await.unwrap();
            let _ = framer.read_packet(&mut stream).await.unwrap();
            let packs = [KnownPack {
                namespace: "minecraft".to_owned(),
                id: "core".to_owned(),
                version: MC_VERSION.to_owned(),
            }];
            framer
                .write_packet(
                    &mut stream,
                    ids::CONFIG_SB_SELECT_KNOWN_PACKS,
                    &encode_select_known_packs(&packs),
                )
                .await
                .unwrap();
            loop {
                let (id, _) = framer.read_packet(&mut stream).await.unwrap();
                if id == ids::CONFIG_CB_FINISH {
                    break;
                }
            }
            framer
                .write_packet(&mut stream, ids::CONFIG_SB_FINISH, &[])
                .await
                .unwrap();
            for _ in 0..(6 + expected_chunks + 1) {
                let _ = framer.read_packet(&mut stream).await.unwrap();
            }
        }));
    }

    for t in tasks {
        t.await.unwrap();
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let rss_mib = current_rss_mib();

    let _ = tx.send(true);
    server_task.await.unwrap();

    println!(
        "[7] Phase 7: {num_bots} Concurrent TCP Bots Login + Zlib Compression:\n    \
         Total: {elapsed_ms:.2} ms ({:.2} ms/bot, {:.0} joins/sec) | Peak RSS: {rss_mib:.1} MiB\n",
        elapsed_ms / num_bots as f64,
        num_bots as f64 / (elapsed_ms / 1000.0)
    );
}

/// Compare fixed input patterns without sockets or client-side rendering.
/// ACK latency ends at tick flush, including world simulation and outbound batching.
async fn bench_continuous_actions() {
    use zcraft::core::{BlockPos, GameRegistries};
    use zcraft::protocol::packets::{ServerboundPlayerAction as Action, encode_block_changed_ack};
    const PLAYERS: i32 = 50;
    const WARMUP: i32 = 20;
    const TICKS: i32 = 200;
    for mode in ["idle", "mining", "restart"] {
        let (mut level, handle) = ServerLevel::new(
            Arc::new(ChunkManager::in_memory(Arc::new(
                SuperflatGenerator::default(),
            ))),
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(100_000)),
            watch::channel(false).0,
        );
        level.natural_spawning_enabled = false;
        let mut clients = Vec::new();
        for id in 1..=PLAYERS {
            let (tx, rx) = outbound_channel();
            handle.send(LevelAction::PlayerJoin {
                entity_id: id,
                uuid: Uuid::from_u128(id as u128),
                name: format!("Miner{id}"),
                properties: vec![],
                view_distance: 2,
                tx,
            });
            clients.push(rx);
        }
        level.tick().await;
        let pos_for = |id: i32| BlockPos::new((id - 1) % 10, -48, (id - 1) / 10);
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        for id in 1..=PLAYERS {
            let pos = pos_for(id);
            level.set_entity_position(id, Vec3::new(pos.x as f64 + 0.5, -48., pos.z as f64 - 0.5));
            level.set_entity_on_ground(id, true);
            level
                .with_player_mut(id, |p| p.game_mode = GameMode::Survival)
                .unwrap();
            level.set_world_block(pos, stone).await;
        }
        let mut tick_ms = Vec::new();
        let mut ack_ms = Vec::new();
        let mut enqueue = Vec::new();
        for t in 0..WARMUP + TICKS {
            enqueue.clear();
            for id in 1..=PLAYERS {
                let action = match mode {
                    "idle" => continue,
                    "mining" if t > 0 => Action::CHANGE_DESTROY_DIRECTION,
                    "restart" if t % 2 == 1 => Action::ABORT_DESTROY_BLOCK,
                    _ => Action::START_DESTROY_BLOCK,
                };
                enqueue.push(Instant::now());
                handle.send(LevelAction::PlayerBreakBlock {
                    entity_id: id,
                    action,
                    pos: pos_for(id),
                    sequence: t,
                });
            }
            let start = Instant::now();
            level.tick().await;
            let end = Instant::now();
            let expected = encode_block_changed_ack(t);
            for (index, rx) in clients.iter_mut().enumerate() {
                let mut count = 0;
                while let Ok(pkt) = rx.try_recv() {
                    if pkt.id == ids::PLAY_CB_BLOCK_CHANGED_ACK {
                        assert_eq!(pkt.body.as_ref(), expected.as_slice());
                        count += 1;
                    }
                }
                assert_eq!(
                    count,
                    usize::from(mode != "idle"),
                    "missing or duplicate ACK at tick {t}"
                );
                if t >= WARMUP && count > 0 {
                    ack_ms.push((end - enqueue[index]).as_secs_f64() * 1000.);
                }
            }
            if t >= WARMUP {
                tick_ms.push((end - start).as_secs_f64() * 1000.);
            }
        }
        let stats = |values: &mut Vec<f64>| {
            if values.is_empty() {
                return String::from("n/a");
            }
            values.sort_unstable_by(f64::total_cmp);
            let p = |pct: usize| values[(values.len() * pct).div_ceil(100) - 1];
            format!("{:.3}/{:.3}/{:.3}", p(50), p(95), p(99))
        };
        println!(
            "[actions] {mode} players={PLAYERS} ticks={TICKS} p50/p95/p99 ms tick={} enqueue-to-flush={} max_unacked_after_tick=0",
            stats(&mut tick_ms),
            stats(&mut ack_ms)
        );
    }
}
