//! Loopback clients on a fixed-seed noise world. Run with --physics-tcp [players] [seconds].
use super::login;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use zcraft::{
    api::PlayerMoveEvent,
    core::Vec3,
    protocol::{
        PacketReader, PacketWriter,
        packets::{ServerboundMovePlayerPos, decode_disconnect, ids},
    },
    server::{GeneratorKind, ServerConfig, ZCraftServer},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Login,
    Moving,
    Stop,
}

#[derive(Default)]
struct Counts {
    ready: AtomicUsize,
    moves: AtomicUsize,
    chunks: AtomicUsize,
    forgets: AtomicUsize,
    corrections: AtomicUsize,
}

// Fly up first, then shuttle 64 blocks along one of four spokes.
fn offset(step: u64, index: usize) -> Vec3 {
    let phase = step.saturating_sub(16) % 256;
    let x = phase.min(256 - phase) as f64 * 0.5;
    let (x, z) = match index % 4 {
        0 => (x, 0.),
        1 => (-x, 0.),
        2 => (0., x),
        _ => (0., -x),
    };
    Vec3::new(x, step.min(16) as f64, z)
}

async fn client(
    addr: std::net::SocketAddr,
    index: usize,
    counts: Arc<Counts>,
    mut phase: watch::Receiver<Phase>,
) {
    let (stream, framer) = login(addr, format!("Probe{index}")).await;
    stream.set_nodelay(true).unwrap();
    let (mut rx, mut tx) = stream.into_split();
    let (mut reader, mut writer) = framer.into_split();
    let mut timer = interval(Duration::from_millis(50));
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut origin = None;
    let mut ready = false;
    let mut step = 0;
    let mut forgot = false;
    loop {
        // Keep the partial frame alive across timer ticks.
        let read = reader.read_packet(&mut rx);
        tokio::pin!(read);
        let (id, body) = loop {
            tokio::select! {
                packet = &mut read => break packet.unwrap(),
                changed = phase.changed() => {
                    changed.unwrap();
                    if *phase.borrow() == Phase::Stop {
                        assert!(forgot, "client {index} never crossed a chunk boundary");
                        return;
                    }
                }
                _ = timer.tick(), if ready && *phase.borrow() == Phase::Moving => {
                    step += 1;
                    let p: Vec3 = origin.unwrap();
                    let d = offset(step, index);
                    let position = Vec3::new(p.x + d.x, p.y + d.y, p.z + d.z);
                    let mv = ServerboundMovePlayerPos { position, flags: 0 };
                    writer.write_packet(&mut tx, ids::PLAY_SB_MOVE_PLAYER_POS, &mv.encode()).await.unwrap();
                    writer.write_packet(&mut tx, ids::PLAY_SB_CLIENT_TICK_END, &[]).await.unwrap();
                }
            }
        };
        match id {
            ids::PLAY_CB_PLAYER_POSITION => {
                let mut r = PacketReader::new(&body);
                let mut ack = PacketWriter::new();
                ack.write_varint(r.read_varint().unwrap());
                let position = r.read_vec3().unwrap();
                if origin.is_some() {
                    counts.corrections.fetch_add(1, Relaxed);
                }
                origin = Some(position);
                step = 0;
                ack.write_vec3(position);
                r.read_vec3().unwrap();
                ack.write_f32(r.read_f32().unwrap());
                ack.write_f32(r.read_f32().unwrap());
                assert_eq!(r.read_i32().unwrap(), 0);
                writer
                    .write_packet(
                        &mut tx,
                        ids::PLAY_SB_ACCEPT_TELEPORTATION,
                        &ack.into_bytes(),
                    )
                    .await
                    .unwrap();
            }
            ids::PLAY_CB_CHUNK_BATCH_FINISHED => {
                writer
                    .write_packet(
                        &mut tx,
                        ids::PLAY_SB_CHUNK_BATCH_RECEIVED,
                        &8f32.to_be_bytes(),
                    )
                    .await
                    .unwrap();
                if !ready {
                    assert!(origin.is_some());
                    writer
                        .write_packet(&mut tx, ids::PLAY_SB_PLAYER_ABILITIES, &[2])
                        .await
                        .unwrap();
                    ready = true;
                    counts.ready.fetch_add(1, Relaxed);
                }
            }
            ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT => {
                counts.chunks.fetch_add(1, Relaxed);
            }
            ids::PLAY_CB_FORGET_LEVEL_CHUNK => {
                forgot = true;
                counts.forgets.fetch_add(1, Relaxed);
            }
            ids::PLAY_CB_KEEP_ALIVE => writer
                .write_packet(&mut tx, ids::PLAY_SB_KEEP_ALIVE, &body)
                .await
                .unwrap(),
            ids::PLAY_CB_DISCONNECT => panic!(
                "client {index} disconnected at {step}: {}",
                decode_disconnect(&body).unwrap_or_else(|e| e.to_string())
            ),
            _ => {}
        }
    }
}

pub(super) async fn run(players: usize, seconds: u64) {
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        simulation_distance: 1,
        online_mode: false,
        max_players: players.try_into().unwrap(),
        seed: Some(42),
        generator: GeneratorKind::Noise,
        ..Default::default()
    };
    config.world_defaults.chunk_unload_delay_secs = 1;
    let mut server = ZCraftServer::bind(config).await.unwrap();
    let addr = server.local_addr();
    let chunks = server.overworld_chunk_monitor();
    let metrics = server.metrics();
    let counts = Arc::new(Counts::default());
    let events = counts.clone();
    server.events_mut().on::<PlayerMoveEvent, _>(move |_| {
        events.moves.fetch_add(1, Relaxed);
    });
    let (stop, shutdown) = watch::channel(false);
    let server = tokio::spawn(server.run(shutdown));
    let (phase, _) = watch::channel(Phase::Login);
    let mut clients = tokio::task::JoinSet::new();
    for i in 0..players {
        clients.spawn(client(addr, i, counts.clone(), phase.subscribe()));
    }
    timeout(Duration::from_secs(120), async {
        while counts.ready.load(Relaxed) < players {
            tokio::select! {
                result = clients.join_next() => panic!("client failed during login: {result:?}"),
                _ = sleep(Duration::from_millis(50)) => {}
            }
        }
    })
    .await
    .expect("login timeout");
    let start = Instant::now();
    phase.send(Phase::Moving).unwrap();
    for second in 1..=seconds {
        let deadline = start + Duration::from_secs(second);
        tokio::select! {
            result = clients.join_next() => panic!("client exited early: {result:?}"),
            _ = tokio::time::sleep_until(deadline.into()) => {}
        }
        if second % 10 == 0 || second == seconds {
            let s = metrics.snapshot();
            println!(
                "t={second} players={players} ticks={} tps={:.2} avg_mspt={:.2} p95={:.2} p99={:.2} rss_mib={:?} resident={} moves={} chunks={} forgets={} corrections={}",
                s.ticks,
                s.tps,
                s.avg_mspt,
                s.p95_mspt,
                s.p99_mspt,
                s.rss_mib,
                chunks().unwrap(),
                counts.moves.load(Relaxed),
                counts.chunks.load(Relaxed),
                counts.forgets.load(Relaxed),
                counts.corrections.load(Relaxed)
            );
        }
    }
    phase.send(Phase::Stop).unwrap();
    timeout(Duration::from_secs(15), async {
        while let Some(result) = clients.join_next().await {
            result.unwrap();
        }
    })
    .await
    .unwrap();
    sleep(Duration::from_secs(4)).await;
    let remaining = chunks().unwrap();
    println!(
        "after_disconnect resident={remaining} rss_mib={:?}",
        metrics.snapshot().rss_mib
    );
    stop.send(true).unwrap();
    timeout(Duration::from_secs(30), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(counts.moves.load(Relaxed) >= players);
    assert_eq!(
        counts.corrections.load(Relaxed),
        0,
        "unexpected position correction"
    );
    assert_eq!(
        remaining, 0,
        "overworld chunks still resident after disconnect"
    );
}

#[test]
fn routes_reverse_without_jumping_across_chunks() {
    for i in 0..4 {
        let mut prev = offset(0, i);
        for step in 1..=272 {
            let next = offset(step, i);
            assert!(prev.distance_squared(next) <= 1.);
            prev = next;
        }
        assert_eq!(prev, offset(16, i));
        assert_eq!(offset(144, i).distance_squared(prev), 4096.);
    }
}
