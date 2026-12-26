//! Three live dimension actors, simulated play connections and timed transfer bursts.
//! cargo run --release --example actor_stress -- [players] [seconds] [transfers_per_second] [cluster|split]
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use uuid::Uuid;
use zcraft::core::{ChunkPos, Vec3};
use zcraft::protocol::packets::ids;
use zcraft::server::level::{
    CoordinatorEvent, DimensionActor, DimensionHandle, DimensionWorld, LevelRouter, OutboundSender,
    PortalArrival, ServerCoordinator, outbound_channel, outbound_channel_with_limits,
};
use zcraft::server::{LevelAction, TickMetrics};
use zcraft::world::{
    ChunkManager, DIM_OVERWORLD, DIM_THE_END, DIM_THE_NETHER, DimensionTypeDef, VoidGenerator,
};

const DIMS: [&str; 3] = [DIM_OVERWORLD, DIM_THE_NETHER, DIM_THE_END];
const DEADLINE: Duration = Duration::from_secs(30);
const SPAWN: Vec3 = Vec3::new(8.5, 80., 8.5);

struct World {
    handle: DimensionHandle,
    chunks: Arc<ChunkManager>,
    metrics: Arc<TickMetrics>,
}

fn worlds(coord: &mut ServerCoordinator, stop: &watch::Sender<bool>) -> Vec<World> {
    let next = Arc::new(AtomicI32::new(100_000));
    DIMS.iter()
        .enumerate()
        .map(|(i, &dim)| {
            let chunks = Arc::new(ChunkManager::in_memory(Arc::new(VoidGenerator)));
            let metrics = Arc::new(TickMetrics::default());
            let world = DimensionWorld {
                id: dim.into(),
                dimension_type: match dim {
                    DIM_OVERWORLD => DimensionTypeDef::overworld_default(),
                    DIM_THE_NETHER => DimensionTypeDef::nether_default(),
                    _ => DimensionTypeDef::end_default(),
                },
                dimension_type_id: i as i32,
                sea_level: 63,
                is_flat: true,
                spawn_pos: SPAWN,
                chunks: chunks.clone(),
                entity_activation: Default::default(),
                chunk_unload_delay_secs: 0,
                runtime: Default::default(),
            };
            let (mut actor, handle) =
                DimensionActor::new(world, metrics.clone(), next.clone(), stop.clone());
            actor.level_mut().natural_spawning_enabled = false;
            actor.level_mut().level_data.dragon_killed = true;
            coord.register_and_spawn_actor(actor, handle.clone());
            World {
                handle,
                chunks,
                metrics,
            }
        })
        .collect()
}

fn join(router: &LevelRouter, id: i32, dim: usize, tx: OutboundSender) {
    assert!(router.set_entity_route(id, DIMS[dim]));
    router.send(LevelAction::PlayerJoin {
        entity_id: id,
        uuid: Uuid::from_u128(id as u128),
        name: format!("Bot{id}"),
        properties: vec![],
        view_distance: 1,
        tx,
    });
}

fn chunk_probe_position(step: usize) -> Vec3 {
    // Reverse at the ends of the 32 stops so a new lap never jumps 992 blocks.
    let phase = step % 62;
    Vec3::new(128.5 + phase.min(62 - phase) as f64 * 32., 80., 8.5)
}

fn movement(router: &LevelRouter, id: i32, position: Vec3) {
    router.send(LevelAction::PlayerMove {
        entity_id: id,
        position,
        yaw: None,
        pitch: None,
        on_ground: true,
    });
}

// Check exact identities, not just population totals. Only called between transfer waves.
async fn verify(worlds: &[World], expected: &[usize], marker: Option<Vec3>) {
    timeout(DEADLINE, async {
        loop {
            let mut seen = HashSet::new();
            let mut ready = true;
            for (dim, w) in worlds.iter().enumerate() {
                for (id, pos) in w.handle.player_positions().await.expect("actor stopped") {
                    assert!(seen.insert(id), "duplicate player {id}");
                    assert_eq!(
                        expected.get(id as usize - 1),
                        Some(&dim),
                        "wrong owner for {id}"
                    );
                    ready &= marker.is_none_or(|target| target == pos);
                }
            }
            if ready && seen.len() == expected.len() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("missing player or routed movement");
}

#[derive(Default)]
struct Samples {
    // One latency per received respawn, including queueing behind earlier transfers.
    latency: Vec<f64>,
    peak_packets: usize,
    peak_bytes: usize,
    peak_moving: usize,
    peak_buffered: usize,
    loaded: HashSet<(usize, ChunkPos)>,
    added: usize,
    removed: usize,
}

impl Samples {
    fn sample(&mut self, router: &LevelRouter, senders: &[OutboundSender]) {
        let (moving, buffered, _) = router.transfer_backlog();
        self.peak_moving = self.peak_moving.max(moving);
        self.peak_buffered = self.peak_buffered.max(buffered);
        let mut bytes = 0;
        for (i, tx) in senders.iter().enumerate() {
            assert!(!tx.is_closed(), "healthy bot {} disconnected", i + 1);
            self.peak_packets = self.peak_packets.max(tx.queued_packets());
            bytes += tx.queued_bytes();
        }
        self.peak_bytes = self.peak_bytes.max(bytes);
    }

    fn sample_chunks(&mut self, worlds: &[World]) {
        let current: HashSet<_> = worlds
            .iter()
            .enumerate()
            .flat_map(|(i, w)| {
                w.chunks
                    .loaded_positions_sync()
                    .into_iter()
                    .map(move |pos| (i, pos))
            })
            .collect();
        self.added += current.difference(&self.loaded).count();
        self.removed += self.loaded.difference(&current).count();
        self.loaded = current;
    }
}

async fn run(n: usize, seconds: u64, batch: usize, cluster: bool) {
    assert!(
        (12..=1000).contains(&n) && (1..=86400).contains(&seconds) && (1..=n - 3).contains(&batch)
    );
    let (stop, rx) = watch::channel(false);
    let mut coord = ServerCoordinator::new(stop.clone());
    let worlds = worlds(&mut coord, &stop);
    let router = coord.router().unwrap();
    let events = coord.event_sender();
    let coordinator = tokio::spawn(coord.run_event_loop(rx));
    let (ack, mut acks) = mpsc::unbounded_channel();
    let batches = Arc::new(AtomicU64::new(0));
    let mut owners = Vec::new();
    let mut senders = Vec::new();
    let mut clients = Vec::new();

    // The first three clients drive chunk loading independently of the transfer waves.
    for i in 0..n {
        let id = i as i32 + 1;
        let (tx, mut rx) = outbound_channel();
        let route = router.clone();
        let replies = ack.clone();
        let counter = batches.clone();
        clients.push(tokio::spawn(async move {
            while let Some(pkt) = rx.recv().await {
                match pkt.id {
                    ids::PLAY_CB_PLAYER_POSITION => {
                        let teleport_id = zcraft::protocol::PacketReader::new(&pkt.body)
                            .read_varint()
                            .unwrap();
                        route.send(LevelAction::PlayerAcceptTeleport {
                            entity_id: id,
                            teleport_id,
                        });
                    }
                    ids::PLAY_CB_RESPAWN => replies.send((id, Instant::now())).unwrap(),
                    ids::PLAY_CB_CHUNK_BATCH_FINISHED => {
                        counter.fetch_add(1, Ordering::Relaxed);
                        route.send(LevelAction::PlayerChunkBatchReceived {
                            entity_id: id,
                            desired_chunks_per_tick: 9.,
                        });
                    }
                    _ => {}
                }
            }
        }));
        let dim = if cluster { 0 } else { i % 3 };
        owners.push(dim);
        join(&router, id, dim, tx.clone());
        senders.push(tx);
    }
    verify(&worlds, &owners, None).await;
    // A stalled connection receives the join burst but never reads its queue.
    let (slow, _stalled) = outbound_channel_with_limits(32, 1024 * 1024);
    join(&router, n as i32 + 1, 0, slow.clone());
    timeout(DEADLINE, async {
        let mut yaw = 0.;
        while !slow.is_overflowed() {
            sleep(Duration::from_millis(20)).await;
            yaw += 10.;
            router.send(LevelAction::PlayerMoveStatus {
                entity_id: 1,
                yaw: Some(yaw),
                pitch: None,
                on_ground: true,
            });
        }
        let expected = owners.iter().filter(|&&owner| owner == 0).count();
        while worlds[0].handle.summary().await.unwrap().player_count != expected {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("stalled connection survived");
    verify(&worlds, &owners, None).await;
    let mut stats = Samples::default();
    let mut pending = HashSet::new();
    let mut sent_at = Instant::now();
    let mut frame = 0usize;
    let mut waves = 0usize;
    let mut checked = 0;
    let mut probe = interval(Duration::from_millis(5));
    probe.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut timer = interval(Duration::from_millis(50));
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let start = Instant::now();
    let mut next_report = 0;
    println!("players={n} seconds={seconds} batch={batch} cluster={cluster} slow_evicted=1");
    loop {
        tokio::select! {
            biased;
            _ = timer.tick() => {}
            _ = probe.tick() => {
                stats.sample(&router, &senders);
                continue;
            }
        }
        let elapsed = start.elapsed();
        while let Ok((id, received)) = acks.try_recv() {
            assert!(pending.remove(&id), "unexpected respawn {id}");
            stats
                .latency
                .push((received - sent_at).as_secs_f64() * 1000.);
        }
        stats.sample(&router, &senders);
        let settled = pending.is_empty() && router.transfer_backlog().0 == 0;
        assert!(
            settled || sent_at.elapsed() < DEADLINE,
            "transfer timed out: {pending:?}"
        );
        if settled && checked < waves {
            verify(&worlds, &owners, None).await;
            checked = waves;
        }
        if elapsed.as_secs() >= seconds && settled {
            break;
        }
        if elapsed.as_secs() < seconds && settled && elapsed.as_secs() >= waves as u64 {
            sent_at = Instant::now();
            for j in 0..batch {
                let i = 3 + (waves * batch + j) % (n - 3);
                let id = i as i32 + 1;
                let old = owners[i];
                owners[i] = (old + 1) % 3;
                pending.insert(id);
                events
                    .send(CoordinatorEvent::RequestTransfer {
                        entity_id: id,
                        from_dim: DIMS[old].into(),
                        target_dim: DIMS[owners[i]].into(),
                        arrival: PortalArrival::Direct(Some(SPAWN)),
                    })
                    .unwrap();
            }
            waves += 1;
        }
        // Continue accepting movement even during a handoff. Keep fanout bounded at high density.
        for &id in &pending {
            router.send(LevelAction::PlayerMoveStatus {
                entity_id: id,
                yaw: Some((frame % 360) as f32),
                pitch: None,
                on_ground: true,
            });
        }
        for j in 0..24.min(n - 3) {
            let id = 4 + ((frame * 24 + j) % (n - 3)) as i32;
            movement(&router, id, Vec3::new(1.5 + (frame % 12) as f64, 80., 8.5));
        }
        if frame.is_multiple_of(5) {
            for id in 1..=3 {
                movement(&router, id, chunk_probe_position(frame / 5));
            }
        }
        if elapsed.as_secs() >= next_report {
            stats.sample_chunks(&worlds);
            let first = worlds[0].metrics.snapshot();
            let rss = first.rss_mib;
            if elapsed.as_secs() >= 10 && elapsed.as_secs().is_multiple_of(10) {
                let mut tails = vec![first.p99_mspt];
                tails.extend(worlds[1..].iter().map(|w| w.metrics.snapshot().p99_mspt));
                println!("t={}s rolling_mspt_p99={tails:.2?}", elapsed.as_secs());
            }
            println!(
                "t={}s transfers={} chunks={} rss_mib={} peak_queue={} buffered={}",
                elapsed.as_secs(),
                stats.latency.len(),
                stats.loaded.len(),
                rss.map_or("n/a".into(), |v| format!("{v:.1}")),
                stats.peak_packets,
                stats.peak_buffered
            );
            next_report = elapsed.as_secs() + 1;
        }
        frame += 1;
    }
    let elapsed = start.elapsed();
    assert!(waves > 0 && checked == waves);
    assert_eq!(stats.latency.len(), waves * batch);
    assert_eq!(router.transfer_backlog(), (0, 0, 0));
    stats.sample_chunks(&worlds);
    for world in &worlds {
        let s = world.metrics.snapshot();
        println!(
            "{} ticks={} tps={:.2} mspt_avg={:.2} p95={:.2} p99={:.2} max={:.2}",
            world.handle.id, s.ticks, s.tps, s.avg_mspt, s.p95_mspt, s.p99_mspt, s.max_mspt
        );
    }
    // A fresh routed position proves the post-handoff route reaches the expected owner.
    // The server rejects single movement packets longer than 128 blocks, so approach the
    // marker in bounded steps instead of teleporting the synthetic clients straight to it.
    let marker = Vec3::new(7.25, 81., 7.25);
    const STEP: f64 = 64.;
    for world in &worlds {
        for (id, from) in world
            .handle
            .player_positions()
            .await
            .expect("actor stopped")
        {
            let mut next = from;
            while next.distance_squared(marker) > STEP * STEP {
                let delta = Vec3::new(marker.x - next.x, marker.y - next.y, marker.z - next.z);
                let length = delta.length_squared().sqrt();
                next = Vec3::new(
                    next.x + delta.x / length * STEP,
                    next.y + delta.y / length * STEP,
                    next.z + delta.z / length * STEP,
                );
                movement(&router, id, next);
            }
        }
    }
    for id in 1..=n as i32 {
        movement(&router, id, marker);
    }
    verify(&worlds, &owners, Some(marker)).await;
    stats.sample(&router, &senders);
    assert!(acks.try_recv().is_err());
    stats.latency.sort_unstable_by(f64::total_cmp);
    let percentile = |p: usize| stats.latency[(stats.latency.len() * p).div_ceil(100) - 1];
    println!(
        "verified={n} elapsed={:.2}s waves={waves} transfers={} respawn_ms_p50={:.2} p95={:.2} p99={:.2} chunks_added={} removed={} chunk_acks={} peak_packets_per_client={} peak_bytes_total={} peak_moving={} peak_buffered={}",
        elapsed.as_secs_f64(),
        stats.latency.len(),
        percentile(50),
        percentile(95),
        percentile(99),
        stats.added,
        stats.removed,
        batches.load(Ordering::Relaxed),
        stats.peak_packets,
        stats.peak_bytes,
        stats.peak_moving,
        stats.peak_buffered
    );
    stop.send(true).unwrap();
    timeout(DEADLINE, coordinator)
        .await
        .expect("shutdown timed out")
        .unwrap();
    drop(senders);
    timeout(DEADLINE, async {
        for client in clients {
            client.await.unwrap();
        }
    })
    .await
    .expect("client shutdown timed out");
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let players: usize = args.next().map_or(100, |v| v.parse().expect("players"));
    let seconds = args.next().map_or(10, |v| v.parse().expect("seconds"));
    let batch = args.next().map_or(12.min(players.saturating_sub(3)), |v| {
        v.parse().expect("batch")
    });
    let cluster = match args.next().as_deref() {
        Some("cluster") => true,
        Some("split") | None => false,
        _ => panic!("expected cluster or split"),
    };
    assert!(
        args.next().is_none(),
        "usage: actor_stress [players] [seconds] [batch] [cluster|split]"
    );
    run(players, seconds, batch, cluster).await;
}

#[cfg(test)]
mod tests {
    #[test]
    fn chunk_probes_stay_within_movement_limit_across_laps() {
        let mut previous = super::SPAWN;
        for step in 0..=124 {
            let next = super::chunk_probe_position(step);
            assert!(
                previous.distance_squared(next) <= 128. * 128.,
                "step {step}"
            );
            previous = next;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn real_actors_transfer_players_and_evict_stalled_connection() {
        super::run(12, 1, 3, false).await;
    }
}
