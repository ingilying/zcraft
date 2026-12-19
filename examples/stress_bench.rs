//! Release-mode stress & performance benchmark suite for ZCraft.
//!
//! Run with: `cargo run --release --example stress_bench`

use std::sync::Arc;
use std::sync::atomic::AtomicI32;
use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use zcraft::core::{ChunkPos, MC_VERSION, PROTOCOL_VERSION, Vec3};
use zcraft::entity::{GameMode, MobKind};
use zcraft::protocol::packets::{
    ClientIntent, ClientIntentionPacket, KnownPack, ServerboundHelloPacket,
    encode_select_known_packs, ids,
};
use zcraft::protocol::{PacketFramer, PacketReader};
use zcraft::server::level::SPAWN_POS;
use zcraft::server::{LevelAction, ServerConfig, ServerLevel, TickMetrics, ZCraftServer};
use zcraft::world::{
    ChunkGenerator, ChunkManager, RegionCompression, RegionFile, RegistryAnvilMapper,
    SuperflatGenerator, chunk_to_nbt,
};

#[tokio::main]
async fn main() {
    println!("=== ZCraft Stress & Performance Benchmark (release) ===\n");

    bench_chunk_gen_and_encode();
    bench_anvil_region_io();
    bench_server_level_tick_mspt(100, 30, 100).await;
    bench_entity_activation_range(4, 2000, 5000, 100).await;
    bench_entity_activation_range(64, 2000, 5000, 100).await;
    bench_concurrent_tcp_joins(100, 1).await;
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
        let (tx, rx) = mpsc::unbounded_channel();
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
        if let Some(e) = level.entities.get_mut(&eid) {
            if let Some(p) = e.player.as_mut() {
                p.game_mode = GameMode::Survival;
            }
            e.transform.position = Vec3::new(
                SPAWN_POS.x + ((i % 10) as f64) * 1.5,
                SPAWN_POS.y,
                SPAWN_POS.z + ((i / 10) as f64) * 1.5,
            );
        }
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
            let (tx, rx) = mpsc::unbounded_channel();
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
            if let Some(e) = level.entities.get_mut(&((i + 1) as i32))
                && let Some(p) = e.player.as_mut()
            {
                p.game_mode = GameMode::Survival;
            }
            // Cluster players around the origin so only nearby entities activate
            level
                .entities
                .get_mut(&((i + 1) as i32))
                .unwrap()
                .transform
                .position = Vec3::new(((i % 8) as f64) * 2.0, SPAWN_POS.y, ((i / 8) as f64) * 2.0);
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

        let active = level.entities.values().filter(|e| e.active).count();
        let inactive = level.entities.len() - active;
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
