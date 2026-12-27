//! BUG-11: Dragon egg right-click / left-click teleports like `DragonEggBlock.teleport`.

use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::watch;
use uuid::Uuid;

use zcraft::core::{BlockPos, Direction, GameRegistries};
use zcraft::entity::GameMode;
use zcraft::protocol::packets::{ServerboundPlayerAction, ids};
use zcraft::server::level::{
    LevelAction, LevelHandle, OutboundReceiver, ServerLevel, outbound_channel,
};
use zcraft::server::tick::TickMetrics;
use zcraft::world::{ChunkManager, SuperflatGenerator};

fn create_test_level() -> (ServerLevel, LevelHandle, OutboundReceiver) {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let metrics = Arc::new(TickMetrics::default());
    let next_id = Arc::new(AtomicI32::new(10));
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let (level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);
    let (tx, rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::from_u128(1),
        name: "Builder".to_owned(),
        properties: Vec::new(),
        view_distance: 4,
        tx,
    });
    (level, handle, rx)
}

fn drain(rx: &mut OutboundReceiver) -> Vec<zcraft::server::level::OutboundPacket> {
    let mut out = Vec::new();
    while let Ok(p) = rx.try_recv() {
        out.push(p);
    }
    out
}

fn egg_state() -> u32 {
    GameRegistries::global()
        .block_state_id("minecraft:dragon_egg")
        .unwrap()
}

async fn egg_positions(level: &ServerLevel, origin: BlockPos, egg: u32) -> Vec<BlockPos> {
    let mut found = Vec::new();
    for dx in -16..=16 {
        for dy in -8..=8 {
            for dz in -16..=16 {
                let p = origin.offset(dx, dy, dz);
                if level.get_world_block(p).await == egg {
                    found.push(p);
                }
            }
        }
    }
    found
}

async fn assert_teleported(level: &ServerLevel, origin: BlockPos, egg: u32) {
    assert_eq!(
        level.get_world_block(origin).await,
        0,
        "origin must be cleared after teleport"
    );
    let positions = egg_positions(level, origin, egg).await;
    assert_eq!(
        positions.len(),
        1,
        "dragon egg must exist once: {positions:?}"
    );
    let dest = positions[0];
    assert_ne!(dest, origin, "dragon egg must move");
    let below = level.get_world_block(dest.offset(0, -1, 0)).await;
    assert_ne!(below, 0, "destination must rest on a non-air block");
    assert!(
        level.get_world_block(dest).await == egg,
        "destination must keep dragon egg state"
    );
}

#[tokio::test]
async fn right_click_empty_hand_teleports_dragon_egg() {
    let (mut level, tx, mut rx) = create_test_level();
    level.tick().await;
    drain(&mut rx);

    let egg = egg_state();
    let origin = BlockPos::new(4, -48, 4);
    level.set_world_block(origin, egg).await;

    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: origin,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 42,
    });
    level.tick().await;

    assert_teleported(&level, origin, egg).await;
    let pkts = drain(&mut rx);
    assert!(
        pkts.iter().any(|p| p.id == ids::PLAY_CB_BLOCK_CHANGED_ACK),
        "right-click must be acknowledged"
    );
    assert!(
        pkts.iter().any(|p| p.id == ids::PLAY_CB_LEVEL_EVENT),
        "teleport must emit level event 2015"
    );
}

#[tokio::test]
async fn left_click_teleports_dragon_egg_in_survival_and_creative_without_breaking() {
    for mode in [GameMode::Survival, GameMode::Creative] {
        let (mut level, tx, mut rx) = create_test_level();
        level.tick().await;
        level.with_player_mut(1, |p| p.game_mode = mode).unwrap();
        drain(&mut rx);

        let egg = egg_state();
        let origin = BlockPos::new(4, -48, 4);
        level.set_world_block(origin, egg).await;

        tx.send(LevelAction::PlayerBreakBlock {
            entity_id: 1,
            action: ServerboundPlayerAction::START_DESTROY_BLOCK,
            pos: origin,
            sequence: 77,
        });
        level.tick().await;

        assert_teleported(&level, origin, egg).await;
        let pkts = drain(&mut rx);
        assert!(
            pkts.iter().any(|p| p.id == ids::PLAY_CB_BLOCK_CHANGED_ACK),
            "{mode:?} left-click must be acknowledged"
        );
        assert!(
            pkts.iter().any(|p| p.id == ids::PLAY_CB_LEVEL_EVENT),
            "{mode:?} teleport must emit level event 2015"
        );
    }
}
