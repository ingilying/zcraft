use super::*;
use crate::protocol::packets::play::{KeepAlive, TimeUpdate, WorldBorder};
use std::sync::Barrier;

#[test]
fn admission_is_atomic_for_both_capacity_and_identity() {
    for duplicate in [false, true] {
        let players = Players::new(if duplicate { 16 } else { 1 });
        let barrier = Barrier::new(16);
        let reservations = std::thread::scope(|scope| {
            let mut attempts = Vec::new();
            for i in 0..16 {
                let players = &players;
                let barrier = &barrier;
                attempts.push(scope.spawn(move || {
                    barrier.wait();
                    players.reserve(Uuid::from_u128(if duplicate { 0 } else { i }))
                }));
            }
            attempts
                .into_iter()
                .map(|attempt| attempt.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(
            reservations.iter().filter(|result| result.is_ok()).count(),
            1
        );
        let expected = if duplicate {
            AdmissionError::Duplicate
        } else {
            AdmissionError::Full
        };
        assert!(
            reservations
                .iter()
                .filter_map(|result| result.as_ref().err())
                .all(|err| err == &expected)
        );
        assert_eq!(players.online_count(), 0);
        drop(reservations);
        assert!(players.reserve(Uuid::nil()).is_ok());
    }
    assert_eq!(
        Players::new(0).reserve(Uuid::nil()).unwrap_err(),
        AdmissionError::Full
    );
}

#[test]
fn broadcast_allowlist_has_fixed_bounded_encodings() {
    use crate::protocol::packets::play::{DefaultSpawnPosition, GameEvent};

    let players = Players::new(0);
    for (packet, size) in [
        (Clientbound::from(TimeUpdate::default()), 21),
        (Clientbound::from(GameEvent::start_raining()), 6),
        (Clientbound::from(WorldBorder), 40),
        (Clientbound::from(DefaultSpawnPosition::default()), 37),
    ] {
        assert_eq!(packet.encode().unwrap().len(), size);
        assert!(players.broadcast(&packet).is_ok());
    }
}

fn ready_view(reservation: &Reservation) {
    reservation.set_view([0, 0], 2);
    reservation.chunk_sent([0, 0]);
}

fn peer(i: u128) -> Peer {
    Peer {
        uuid: Uuid::from_u128(i),
        name: Arc::from(format!("Player{i}")),
        id: i as i32,
        game_mode: crate::config::GameMode::Spectator,
        pose: EntityPose::new([0.0; 3], 0.0, 0.0, false),
        info: Arc::from([0x3e]),
    }
}

fn pose_in([x, z]: Chunk, yaw: f32) -> EntityPose {
    EntityPose::new(
        [f64::from(x) * 16.0 + 0.5, 65.0, f64::from(z) * 16.0 + 0.5],
        yaw,
        0.0,
        false,
    )
}

fn assert_visibility_matches_scan(players: &Players, reservations: &[Option<Reservation>]) {
    for reservation in reservations.iter().flatten() {
        while reservation.inbox().pop().is_some() {}
    }
    let registry = lock(&players.registry);
    let mut expected_entities = ChunkIndex::default();
    let mut expected_watchers = ChunkIndex::default();
    for (&uuid, slot) in &registry.players {
        let mut expected_wire = ChunkIndex::default();
        if let Some(peer) = &slot.visible {
            expected_entities.insert((slot.dimension, pose_chunk(peer.pose)), uuid);
            for &chunk in &slot.sent_chunks {
                if in_view(slot.view, chunk) {
                    expected_watchers.insert((slot.dimension, chunk), uuid);
                }
            }
            let mut tab_count = 0;
            for (&other, remote) in &registry.players {
                let Some(source) = remote.visible.as_ref().filter(|_| other != uuid) else {
                    continue;
                };
                tab_count += 1;
                let chunk = pose_chunk(source.pose);
                let known = slot.known.get(&other).expect("online peer in Tab");
                assert_eq!(known.id, source.id);
                assert_eq!(known.pose, slot.tracks(chunk).then_some(source.pose));
                if known.pose.is_some() {
                    expected_wire.insert(chunk, other);
                }
            }
            assert_eq!(slot.known.len(), tab_count);
        } else if !slot.lagged {
            assert!(slot.known.is_empty());
        }
        if !slot.lagged {
            assert_eq!(slot.wire_entities.0, expected_wire.0);
        }
    }
    assert_eq!(registry.entities.0, expected_entities.0);
    assert_eq!(registry.watchers.0, expected_watchers.0);
}

#[test]
fn spatial_indexes_match_scan_across_batched_lifecycle_changes() {
    let players = Players::new(8);
    let mut reservations: Vec<_> = (1..=8)
        .map(|i| Some(players.reserve(Uuid::from_u128(i)).unwrap()))
        .collect();
    let mut serial = 8;
    for round in 0..96i32 {
        for (index, slot) in reservations.iter_mut().enumerate() {
            let i = index as i32;
            let x = (round + 2 * i).rem_euclid(7) - 4;
            let z = (round / 2 + i).rem_euclid(5) - 3;
            let chunk = [x, z];
            if (round + i) % 11 == 0 {
                drop(slot.take());
                *slot = Some(players.reserve(Uuid::from_u128(index as u128 + 1)).unwrap());
            }
            let reservation = slot.as_ref().unwrap();
            if (round + i) % 7 == 0 {
                reservation.pause();
            }
            reservation.set_view(chunk, 2 + (round + i) % 3);
            reservation.before_unload(&HashSet::from([[x - 2, z], [x + 2, z + 1]]));
            for offset in [-1, 0, 1] {
                reservation.chunk_sent([x + offset, z]);
                reservation.chunk_sent([x, z + offset]);
            }
            // Also exercise a later view expansion over a sent but out-of-view chunk.
            reservation.chunk_sent([x + 4, z]);
            serial += 1;
            let mut source = peer(index as u128 + 1);
            source.id = serial;
            source.pose = pose_in(chunk, round as f32);
            reservation.show(source);
            reservation.update_pose(pose_in([x - 1, z], 30.0));
            reservation.update_pose(pose_in(chunk, 60.0));
        }
        assert_visibility_matches_scan(&players, &reservations);
    }
    reservations.clear();
    let registry = lock(&players.registry);
    assert!(registry.players.is_empty());
    assert!(registry.entities.0.is_empty());
    assert!(registry.watchers.0.is_empty());
}

#[test]
fn sparse_grid_notifies_only_old_and_new_chunk_watchers() {
    let players = Players::new(68);
    let reservations: Vec<_> = (1..=68)
        .map(|i| players.reserve(Uuid::from_u128(i)).unwrap())
        .collect();
    for (index, reservation) in reservations.iter().enumerate() {
        let chunk = match index {
            0 | 1 => [-1, 0],
            2 => [0, 0],
            3 => [1, 0],
            _ => [100 * index as i32, -100],
        };
        reservation.set_view(chunk, 2);
        reservation.chunk_sent(chunk);
        let mut source = peer(index as u128 + 1);
        source.pose = pose_in(chunk, 0.0);
        reservation.show(source);
    }
    for reservation in &reservations {
        while reservation.inbox().pop().is_some() {}
    }
    let source = Uuid::from_u128(1);
    reservations[0].update_pose(pose_in([-1, 0], 90.0));
    let dirty = || {
        let registry = lock(&players.registry);
        registry
            .players
            .iter()
            .filter_map(|(&uuid, slot)| slot.dirty.contains(&source).then_some(uuid))
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(dirty(), BTreeSet::from([Uuid::from_u128(2)]));
    assert!(matches!(
        reservations[1].inbox().pop(),
        Some(Delivery::Move { .. })
    ));
    reservations[0].update_pose(pose_in([0, 0], 180.0));
    assert_eq!(
        dirty(),
        BTreeSet::from([Uuid::from_u128(2), Uuid::from_u128(3)])
    );
    assert!(matches!(
        reservations[1].inbox().pop(),
        Some(Delivery::Despawn(1))
    ));
    assert!(matches!(
        reservations[2].inbox().pop(),
        Some(Delivery::Spawn(_))
    ));
    reservations[3].chunk_sent([0, 0]);
    assert!(matches!(
        reservations[3].inbox().pop(),
        Some(Delivery::Spawn(_))
    ));
    reservations[3].set_view([5, 0], 2);
    assert!(matches!(
        reservations[3].inbox().pop(),
        Some(Delivery::Despawn(1))
    ));
    assert!(dirty().is_empty());
}

#[test]
fn tab_is_global_but_spawn_requires_a_sent_in_range_chunk() {
    let players = Players::new(2);
    let alice = players.reserve(peer(1).uuid).unwrap();
    let bob = players.reserve(peer(2).uuid).unwrap();
    let pose = |x, yaw| EntityPose::new([x, 65.0, 0.0], yaw, 0.0, false);
    ready_view(&alice);
    bob.set_view([10, 0], 2);
    bob.chunk_sent([10, 0]);
    alice.show(peer(1));
    bob.show(Peer {
        pose: pose(160.0, 0.0),
        ..peer(2)
    });
    let view = alice.inbox();
    assert!(matches!(view.pop(), Some(Delivery::Add { peer, spawn: false }) if peer.id == 2));
    assert!(
        matches!(bob.inbox().pop(), Some(Delivery::Add { peer, spawn: false }) if peer.id == 1)
    );
    bob.update_pose(pose(168.0, 180.0));
    assert!(view.pop().is_none());

    let latest = pose(48.5, 90.0);
    bob.update_pose(latest);
    alice.set_view([0, 0], 3);
    assert!(view.pop().is_none(), "desired is not yet sent");
    alice.chunk_sent([3, 0]);
    assert!(matches!(view.pop(), Some(Delivery::Spawn(p)) if p.id == 2 && p.pose == latest));
    assert!(bob.inbox().pop().is_none(), "visibility is directional");

    // Shrinking the window invalidates pending pose updates immediately.
    bob.update_pose(pose(49.0, 0.0));
    alice.set_view([0, 0], 2);
    assert_eq!(
        alice.before_unload(&HashSet::from([[3, 0]])),
        [RemoveEntities(vec![2]).into()]
    );
    assert!(view.pop().is_none(), "no duplicate despawn or stale move");
    alice.set_view([0, 0], 3);
    assert!(
        view.pop().is_none(),
        "resizing cannot restore unloaded chunks"
    );
    alice.chunk_sent([3, 0]);
    assert!(matches!(view.pop(), Some(Delivery::Spawn(p)) if p.id == 2));
    bob.update_pose(pose(160.0, 0.0));
    assert!(matches!(view.pop(), Some(Delivery::Despawn(2))));
    drop(bob);
    assert!(matches!(
        view.pop(),
        Some(Delivery::Remove { id: None, .. })
    ));
}

#[test]
fn reconfiguration_clears_known_players_and_rebuilds_from_latest_pose() {
    let players = Players::new(2);
    let alice = players.reserve(peer(1).uuid).unwrap();
    let bob = players.reserve(peer(2).uuid).unwrap();
    alice.enter_play();
    bob.enter_play();
    ready_view(&alice);
    ready_view(&bob);
    alice.show(peer(1));
    bob.show(peer(2));
    assert!(
        matches!(alice.inbox().pop(), Some(Delivery::Add { peer, spawn: true }) if peer.id == 2)
    );
    assert!(matches!(bob.inbox().pop(), Some(Delivery::Add { peer, spawn: true }) if peer.id == 1));
    let pose = EntityPose::new([7.0; 3], 90.0, 0.0, false);
    alice.update_pose(pose);
    let replies = alice.pause();
    assert_eq!(
        replies,
        [
            RemoveEntities(vec![2]).into(),
            RemovePlayerInfo(vec![peer(2).uuid]).into()
        ]
    );
    assert_eq!(players.online_count(), 2);
    let inbox = bob.inbox();
    assert!(matches!(
        inbox.pop(),
        Some(Delivery::Remove { id: Some(1), .. })
    ));
    assert!(inbox.pop().is_none());
    bob.update_pose(pose);
    alice.enter_play();
    assert!(alice.inbox().pop().is_none());
    ready_view(&alice);
    alice.show(peer(1));
    assert!(matches!(inbox.pop(), Some(Delivery::Add { peer, spawn: true }) if peer.id == 1));
    assert!(
        matches!(alice.inbox().pop(), Some(Delivery::Add { peer, spawn: true }) if peer.id == 2 && peer.pose == pose)
    );
    drop(bob);
    // Pausing before flushing a departure still removes the known entry.
    assert_eq!(
        alice.pause(),
        [
            RemoveEntities(vec![2]).into(),
            RemovePlayerInfo(vec![peer(2).uuid]).into()
        ]
    );
    assert_eq!(players.online_count(), 1);
}

#[test]
fn simultaneous_entry_delivers_each_peer_once() {
    let players = Players::new(8);
    let reservations: Vec<_> = (1..=8)
        .map(|i| players.reserve(peer(i).uuid).unwrap())
        .collect();
    let barrier = Barrier::new(reservations.len());
    std::thread::scope(|scope| {
        for (index, reservation) in reservations.iter().enumerate() {
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                ready_view(reservation);
                reservation.show(peer(index as u128 + 1));
            });
        }
    });
    for (index, reservation) in reservations.iter().enumerate() {
        let mut actual = Vec::new();
        while let Some(Delivery::Add { peer, spawn: true }) = reservation.inbox().pop() {
            actual.push(peer.id);
        }
        actual.sort_unstable();
        assert_eq!(
            actual,
            (1..=8)
                .filter(|&id| id != index as i32 + 1)
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn initial_roster_exceeds_live_queue_and_skips_unseen_departures() {
    let players = Players::new(50);
    let mut peers: Vec<Reservation> = Vec::new();
    for i in 1..45 {
        let reservation = players.reserve(peer(i).uuid).unwrap();
        reservation.show(peer(i));
        peers.push(reservation);
        for peer in &peers {
            while peer.inbox().pop().is_some() {}
        }
    }
    let newcomer = players.reserve(peer(50).uuid).unwrap();
    newcomer.show(peer(50));
    drop(peers.pop().unwrap());
    let inbox = newcomer.inbox();
    let mut seen = Vec::new();
    while let Some(delivery) = inbox.pop() {
        let Delivery::Add { peer, spawn: false } = delivery else {
            panic!("unexpected entity or departure")
        };
        seen.push(peer.id);
    }
    seen.sort_unstable();
    assert_eq!(seen, (1..44).collect::<Vec<_>>());
}

#[tokio::test]
async fn overflow_isolates_the_slow_recipient_and_preserves_healthy_order() {
    let players = Players::new(3);
    let slow = players.reserve(Uuid::nil()).unwrap();
    let healthy = players.reserve(Uuid::from_u128(1)).unwrap();
    let _pending = players.reserve(Uuid::from_u128(2)).unwrap();
    slow.enter_play();
    healthy.enter_play();
    let healthy_inbox = healthy.inbox();
    for index in 0..BROADCAST_QUEUE_CAPACITY {
        let packet = if index % 2 == 0 {
            TimeUpdate::default().into()
        } else {
            WorldBorder.into()
        };
        assert_eq!(
            players.broadcast(&packet).unwrap(),
            BroadcastReport {
                queued: 2,
                lagged: 0
            }
        );
        assert_eq!(
            &*healthy_inbox.next().await.bodies().unwrap().next().unwrap(),
            packet.encode().unwrap()
        );
    }
    let packet = TimeUpdate::default().into();
    assert_eq!(
        players.broadcast(&packet).unwrap(),
        BroadcastReport {
            queued: 1,
            lagged: 1
        }
    );
    slow.inbox().cancelled().await;
    assert!(slow.inbox().pop().is_none());
    assert_eq!(
        players.broadcast(&WorldBorder.into()).unwrap(),
        BroadcastReport {
            queued: 1,
            lagged: 0
        }
    );
    for id in [0x73, 0x2c] {
        assert_eq!(
            healthy_inbox.next().await.bodies().unwrap().next().unwrap()[0],
            id
        );
    }
    assert!(players.broadcast(&KeepAlive { id: 0 }.into()).is_err());
    drop(slow);
    assert_eq!(players.online_ids(), vec![Uuid::from_u128(1)]);
}

#[test]
fn pausing_discards_packets_and_stale_inbox_cannot_read_a_new_reservation() {
    let players = Players::new(1);
    let first = players.reserve(Uuid::nil()).unwrap();
    let stale = first.inbox();
    first.enter_play();
    let packet = TimeUpdate::default().into();
    assert_eq!(players.broadcast(&packet).unwrap().queued, 1);
    first.pause();
    assert_eq!(players.online_count(), 1);
    assert!(stale.pop().is_none());
    assert_eq!(players.broadcast(&packet).unwrap().queued, 0);
    first.enter_play();
    first.enter_play();
    assert_eq!(players.online_count(), 1);
    assert_eq!(players.broadcast(&packet).unwrap().queued, 1);
    drop(first);
    let second = players.reserve(Uuid::nil()).unwrap();
    second.enter_play();
    assert_eq!(players.broadcast(&packet).unwrap().queued, 1);
    assert!(stale.pop().is_none());
    assert!(second.inbox().pop().is_some());
}

#[test]
fn respawn_reset_clears_chunk_watchers_and_rebuilds_entities() {
    let players = Players::new(2);
    let alice = players.reserve(peer(1).uuid).unwrap();
    let bob = players.reserve(peer(2).uuid).unwrap();
    alice.enter_play();
    bob.enter_play();
    ready_view(&alice);
    ready_view(&bob);
    alice.watch_blocks([0, 0], std::sync::Arc::from([]));
    alice.show(peer(1));
    bob.show(peer(2));
    assert!(
        matches!(alice.inbox().pop(), Some(Delivery::Add { peer, spawn: true }) if peer.id == 2)
    );
    assert!(
        matches!(bob.inbox().pop(), Some(Delivery::Add { peer, spawn: true }) if peer.id == 1)
    );

    // Respawn resets Alice's chunk watchers, sent chunks, and client-side entity tracking.
    alice.reset_for_respawn([0, 0], 2);

    // Block updates to [0, 0] must not be delivered until Alice re-subscribes after chunk resend.
    players.publish_world_updates([0, 0], std::sync::Arc::from([std::sync::Arc::from(&[1u8][..])]));
    assert!(alice.inbox().pop().is_none());

    // Once [0, 0] is sent again post-respawn, Bob is freshly Spawned (not re-Added to Tab).
    alice.chunk_sent([0, 0]);
    assert!(matches!(
        alice.inbox().pop(),
        Some(Delivery::Spawn(pkt)) if pkt.id == 2
    ));
}

#[test]
fn world_entity_aoi_filters_by_chunk_enters_moves_updates_and_despawns() {
    use crate::{
        game::{Item, ItemStack},
        world::DimensionId,
    };

    let players = Players::new(2);
    let alice = players.reserve(peer(1).uuid).unwrap();
    let bob = players.reserve(peer(2).uuid).unwrap();
    alice.enter_play();
    bob.enter_play();
    alice.set_view([0, 0], 1);
    alice.chunk_sent([0, 0]);
    bob.set_view([10, 10], 1);
    bob.chunk_sent([10, 10]);
    let mut bob_peer = peer(2);
    bob_peer.pose = pose_in([10, 10], 0.0);
    alice.show(peer(1));
    bob.show(bob_peer);
    // Drain initial Tab roster deliveries.
    while alice.inbox().pop().is_some() {}
    while bob.inbox().pop().is_some() {}

    let stone = Item::by_name("stone").unwrap();
    let drop_uuid = Uuid::from_u128(9001);
    players.apply_sync_batch(vec![SyncOp::SpawnWorldEntity(Box::new(
        TrackedEntity::item_drop(
            100,
            DimensionId::Overworld,
            drop_uuid,
            [8.5, 65.0, 8.5],
            [0.0, 0.2, 0.0],
            ItemStack::new(stone, 1).unwrap(),
        ),
    ))]);

    // Alice watches [0, 0] -> receives SpawnWorldEntity; Bob watches [10, 10] -> nothing.
    assert!(matches!(
        alice.inbox().pop(),
        Some(Delivery::SpawnWorldEntity(e)) if e.id == 100
    ));
    assert!(bob.inbox().pop().is_none());

    // Patch stack count 1 -> 5: only Alice gets metadata update.
    players.apply_sync_batch(vec![SyncOp::PatchWorldEntity {
        id: 100,
        patch: TrackedEntityPatch::ItemDropStack(ItemStack::new(stone, 5).unwrap()),
    }]);
    assert!(matches!(
        alice.inbox().pop(),
        Some(Delivery::UpdateWorldEntity { entity, meta_changed: true, move_changed: false })
            if entity.id == 100
    ));
    assert!(bob.inbox().pop().is_none());

    // Move entity from [0, 0] into [10, 10]: Alice despawns, Bob spawns with latest pos & stack!
    players.apply_sync_batch(vec![SyncOp::MoveWorldEntity {
        id: 100,
        position: [168.5, 65.0, 168.5],
        yaw: 0.0,
        pitch: 0.0,
        on_ground: false,
        velocity: [0.1, 0.0, 0.0],
    }]);
    assert!(matches!(alice.inbox().pop(), Some(Delivery::Despawn(100))));
    match bob.inbox().pop() {
        Some(Delivery::SpawnWorldEntity(entity)) => {
            assert_eq!(entity.id, 100);
            assert_eq!(entity.position, [168.5, 65.0, 168.5]);
            assert_eq!(entity.chunk, [10, 10]);
            assert_eq!(
                entity.data,
                entities::TrackedEntityData::ItemDrop {
                    uuid: drop_uuid,
                    stack: ItemStack::new(stone, 5).unwrap(),
                }
            );
        }
        other => panic!("expected SpawnWorldEntity for Bob, got {other:?}"),
    }

    // Collect animation + removal in one tick batch: Bob sees CollectItem BEFORE RemoveEntities; Alice sees nothing.
    let collect_pkt: std::sync::Arc<[u8]> = std::sync::Arc::from(&[0x6f, 1, 2, 3][..]);
    players.apply_sync_batch(vec![
        SyncOp::WorldEntityEvent {
            entity_id: 100,
            packet: collect_pkt.clone(),
        },
        SyncOp::RemoveWorldEntities(vec![100]),
    ]);
    assert!(alice.inbox().pop().is_none());
    assert!(matches!(bob.inbox().pop(), Some(Delivery::Packet(p)) if p == collect_pkt));
    assert!(matches!(
        bob.inbox().pop(),
        Some(Delivery::RemoveWorldEntities(ids)) if ids == vec![100]
    ));
}

#[test]
fn burst_of_world_entities_coalesces_without_overflowing_broadcast_queue() {
    use crate::{
        game::{Item, ItemStack},
        world::DimensionId,
    };

    let players = Players::new(2);
    let alice = players.reserve(peer(1).uuid).unwrap();
    alice.enter_play();
    ready_view(&alice);
    alice.show(peer(1));
    while alice.inbox().pop().is_some() {}

    let stone = Item::by_name("stone").unwrap();
    let count = BROADCAST_QUEUE_CAPACITY * 2;
    let ops: Vec<SyncOp> = (0..count)
        .map(|i| {
            SyncOp::SpawnWorldEntity(Box::new(TrackedEntity::item_drop(
                1000 + i as i32,
                DimensionId::Overworld,
                Uuid::from_u128(10_000 + i as u128),
                [8.5, 65.0, 8.5],
                [0.0, 0.1, 0.0],
                ItemStack::new(stone, 1).unwrap(),
            )))
        })
        .collect();
    players.apply_sync_batch(ops);

    let mut spawned = 0;
    while let Some(delivery) = alice.inbox().pop() {
        if matches!(delivery, Delivery::SpawnWorldEntity(_)) {
            spawned += 1;
        }
    }
    assert_eq!(spawned, count);
    // Player must remain healthy and non-lagged.
    assert_eq!(players.online_count(), 1);
}

#[test]
fn world_entities_spawn_on_join_and_respawn_and_despawn_on_unload() {
    use crate::{
        game::{Item, ItemStack},
        world::DimensionId,
    };

    let players = Players::new(2);
    let stone = Item::by_name("stone").unwrap();
    // Pre-existing drops in [0, 0] and far-away [20, 20].
    players.apply_sync_batch(vec![
        SyncOp::SpawnWorldEntity(Box::new(TrackedEntity::item_drop(
            200,
            DimensionId::Overworld,
            Uuid::from_u128(200),
            [8.5, 65.0, 8.5],
            [0.0, 0.0, 0.0],
            ItemStack::new(stone, 3).unwrap(),
        ))),
        SyncOp::SpawnWorldEntity(Box::new(TrackedEntity::item_drop(
            201,
            DimensionId::Overworld,
            Uuid::from_u128(201),
            [328.5, 65.0, 328.5],
            [0.0, 0.0, 0.0],
            ItemStack::new(stone, 3).unwrap(),
        ))),
    ]);

    // Charlie joins watching only [0, 0]: automatically sees #200, never #201.
    let charlie = players.reserve(peer(3).uuid).unwrap();
    charlie.enter_play();
    charlie.set_view([0, 0], 1);
    charlie.chunk_sent([0, 0]);
    charlie.show(peer(3));
    assert!(matches!(
        charlie.inbox().pop(),
        Some(Delivery::SpawnWorldEntity(e)) if e.id == 200
    ));
    assert!(charlie.inbox().pop().is_none());

    // Unloading [0, 0] emits RemoveEntities([200]) before ForgetChunk.
    let unload_replies = charlie.before_unload(&HashSet::from([[0, 0]]));
    assert_eq!(unload_replies, vec![RemoveEntities(vec![200]).into()]);

    // Respawning at [0, 0] and resending [0, 0] cleanly respawns #200.
    charlie.reset_for_respawn([0, 0], 1);
    charlie.chunk_sent([0, 0]);
    assert!(matches!(
        charlie.inbox().pop(),
        Some(Delivery::SpawnWorldEntity(e)) if e.id == 200
    ));
}

#[test]
fn world_entity_spawn_delivery_is_wrapped_in_bundle_delimiters() {
    use crate::{
        game::{Item, ItemStack},
        protocol::packets::play::BundleDelimiter,
        world::DimensionId,
    };

    assert_eq!(Clientbound::from(BundleDelimiter).encode().unwrap(), [0x00]);

    let stone = Item::by_name("stone").unwrap();
    let entity = TrackedEntity::item_drop(
        300,
        DimensionId::Overworld,
        Uuid::from_u128(300),
        [8.5, 65.0, 8.5],
        [0.1, 0.2, -0.1],
        ItemStack::new(stone, 4).unwrap(),
    );
    let frames: Vec<Arc<[u8]>> = Delivery::SpawnWorldEntity(Box::new(entity))
        .bodies()
        .unwrap()
        .collect();
    assert_eq!(frames.len(), 5);
    assert_eq!(&*frames[0], &[0x00]); // BundleDelimiter start
    assert_eq!(frames[1][0], 0x01); // SpawnEntity
    assert_eq!(frames[2][0], 0x65); // EntityMetadata
    assert_eq!(frames[3][0], 0x67); // EntityVelocity
    assert_eq!(&*frames[4], &[0x00]); // BundleDelimiter end
}

#[test]
fn world_entity_aoi_enforces_tracking_range_and_reconciles_on_movement_and_view_resize() {
    use crate::{
        game::{Item, ItemStack},
        world::DimensionId,
    };

    let players = Players::new(2);
    let alice = players.reserve(peer(1).uuid).unwrap();
    alice.enter_play();
    // Large view distance (10 chunks = 160 blocks) with chunk [8, 0] loaded (128 blocks away).
    alice.set_view([0, 0], 10);
    alice.chunk_sent([0, 0]);
    alice.chunk_sent([2, 0]);
    alice.chunk_sent([8, 0]);
    alice.show(peer(1));
    while alice.inbox().pop().is_some() {}

    let stone = Item::by_name("stone").unwrap();
    // ItemDrop in [8, 0] at x = 128.5: chunk is loaded, but 128.5 > ItemEntity tracking_range (96.0).
    players.apply_sync_batch(vec![SyncOp::SpawnWorldEntity(Box::new(
        TrackedEntity::item_drop(
            400,
            DimensionId::Overworld,
            Uuid::from_u128(400),
            [128.5, 65.0, 0.5],
            [0.0, 0.0, 0.0],
            ItemStack::new(stone, 1).unwrap(),
        ),
    ))]);
    assert!(alice.inbox().pop().is_none());

    // Walking horizontally to x = 40.0 brings distance to 88.5 <= 96.0 -> entity spawns!
    players.apply_sync_batch(vec![SyncOp::UpdatePlayerPose {
        uuid: peer(1).uuid,
        pose: EntityPose::new([40.0, 65.0, 0.5], 0.0, 0.0, true),
    }]);
    assert!(matches!(
        alice.inbox().pop(),
        Some(Delivery::SpawnWorldEntity(e)) if e.id == 400
    ));

    // Walking back to x = 20.0 pushes distance to 108.5 > 96.0 -> entity despawns!
    players.apply_sync_batch(vec![SyncOp::UpdatePlayerPose {
        uuid: peer(1).uuid,
        pose: EntityPose::new([20.0, 65.0, 0.5], 0.0, 0.0, true),
    }]);
    assert!(matches!(alice.inbox().pop(), Some(Delivery::Despawn(400))));

    // Reset Alice to origin with view_radius = 2 (32 blocks) and place drop in [2, 0] at x = 40.5.
    players.apply_sync_batch(vec![
        SyncOp::UpdatePlayerPose {
            uuid: peer(1).uuid,
            pose: EntityPose::new([0.5, 65.0, 0.5], 0.0, 0.0, true),
        },
        SyncOp::SpawnWorldEntity(Box::new(TrackedEntity::item_drop(
            401,
            DimensionId::Overworld,
            Uuid::from_u128(401),
            [40.5, 65.0, 0.5],
            [0.0, 0.0, 0.0],
            ItemStack::new(stone, 2).unwrap(),
        ))),
    ]);
    // Drain initial spawn of #401 while view_radius is still 10.
    assert!(matches!(
        alice.inbox().pop(),
        Some(Delivery::SpawnWorldEntity(e)) if e.id == 401
    ));
    // Shrinking view_radius to 2 (32 blocks) keeps [2, 0] in view, but 40.0 > min(96, 32) -> despawns!
    alice.set_view([0, 0], 2);
    assert!(matches!(alice.inbox().pop(), Some(Delivery::Despawn(401))));
    // Expanding view_radius to 4 (64 blocks) makes 40.0 <= min(96, 64) -> respawns!
    alice.set_view([0, 0], 4);
    assert!(matches!(
        alice.inbox().pop(),
        Some(Delivery::SpawnWorldEntity(e)) if e.id == 401
    ));
}

#[test]
fn tracked_mob_aoi_bundle_and_update_packets() {
    let mob = TrackedEntity::mob(
        500,
        DimensionId::Overworld,
        Uuid::from_u128(500),
        154, // minecraft:zombie
        8,
        [8.5, 64.0, 8.5],
        90.0,
        0.0,
        [0.0, 0.0, 0.0],
        20.0,
    );
    let spawn_frames: Vec<Arc<[u8]>> = Delivery::SpawnWorldEntity(Box::new(mob.clone()))
        .bodies()
        .unwrap()
        .collect();
    // BundleDelimiter + SpawnEntity + EntityMetadata + EntityVelocity + BundleDelimiter
    assert_eq!(spawn_frames.len(), 5);
    assert_eq!(spawn_frames[0].as_ref(), &[0x00]); // BundleDelimiter
    assert_eq!(spawn_frames[1][0], 0x01); // SpawnEntity
    assert_eq!(spawn_frames[2][0], 0x65); // EntityMetadata
    assert_eq!(spawn_frames[3][0], 0x67); // EntityVelocity
    assert_eq!(spawn_frames[4].as_ref(), &[0x00]); // BundleDelimiter

    let update_frames: Vec<Arc<[u8]>> = mob
        .encode_update(true, true)
        .unwrap()
        .into_iter()
        .flatten()
        .collect();
    // EntityMetadata + EntityTeleport + EntityVelocity + EntityHeadRotation
    assert_eq!(update_frames.len(), 4);
    assert_eq!(update_frames[0][0], 0x65);
    assert_eq!(update_frames[1][0], 0x80);
    assert_eq!(update_frames[2][0], 0x67);
    assert_eq!(update_frames[3][0], 0x55);
}
