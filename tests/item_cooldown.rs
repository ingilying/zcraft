//! BUG-1 regression: item/weapon use cooldowns, chorus fruit, and minimum attack charge.

use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::watch;
use uuid::Uuid;

use zcraft::core::{BlockPos, GameRegistries, Vec3};
use zcraft::entity::{GameMode, ItemStack, MobKind};
use zcraft::protocol::PacketReader;
use zcraft::protocol::packets::ids;
use zcraft::server::level::{
    LevelAction, LevelHandle, OutboundPacket, OutboundReceiver, ServerLevel, outbound_channel,
};
use zcraft::server::tick::TickMetrics;
use zcraft::world::{ChunkManager, SuperflatGenerator};

fn make_level() -> (ServerLevel, LevelHandle, OutboundReceiver) {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let (level, handle) = ServerLevel::new(
        chunks,
        Arc::new(TickMetrics::default()),
        Arc::new(AtomicI32::new(100)),
        shutdown_tx,
    );
    let (tx, rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::from_u128(1),
        name: "Steve".to_owned(),
        properties: Vec::new(),
        view_distance: 4,
        tx,
    });
    (level, handle, rx)
}

fn drain(rx: &mut OutboundReceiver) -> Vec<OutboundPacket> {
    let mut out = Vec::new();
    while let Ok(p) = rx.try_recv() {
        out.push(p);
    }
    out
}

fn cooldown_events(packets: &[OutboundPacket]) -> Vec<(String, i32)> {
    packets
        .iter()
        .filter(|p| p.id == ids::PLAY_CB_COOLDOWN)
        .map(|p| {
            let mut r = PacketReader::new(&p.body);
            let group = r.read_identifier().unwrap().to_string();
            let duration = r.read_varint().unwrap();
            (group, duration)
        })
        .collect()
}

fn use_item(handle: &LevelHandle, hand: i32, sequence: i32) {
    handle.send(LevelAction::PlayerUseItem {
        entity_id: 1,
        hand,
        sequence,
        y_rot: 0.0,
        x_rot: 0.0,
    });
}

fn give_held(level: &mut ServerLevel, item: &str, count: u8) {
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory.selected_hotbar = 0;
            p.inventory
                .set(36, ItemStack::from_name(item, count).unwrap());
        })
        .unwrap();
}

fn held_count(level: &ServerLevel) -> u8 {
    level.with_player(1, |p| p.inventory.get(36).count).unwrap()
}

#[tokio::test]
async fn ender_pearl_cooldown_blocks_until_expiry_and_syncs_packets() {
    let (mut level, handle, mut rx) = make_level();
    level.tick().await;
    drain(&mut rx);
    give_held(&mut level, "minecraft:ender_pearl", 2);

    use_item(&handle, 0, 1);
    level.tick().await;
    assert_eq!(held_count(&level), 1, "first ender pearl must be consumed");
    let started = cooldown_events(&drain(&mut rx));
    assert_eq!(
        started,
        vec![("minecraft:ender_pearl".to_owned(), 20)],
        "start cooldown packet must carry 20 ticks"
    );

    use_item(&handle, 0, 2);
    level.tick().await;
    assert_eq!(
        held_count(&level),
        1,
        "second ender pearl within cooldown must not be consumed"
    );
    assert!(
        cooldown_events(&drain(&mut rx)).is_empty(),
        "blocked use must not restart cooldown"
    );

    // Cooldown expires after 20 ticks total from the first use.
    for _ in 0..18 {
        level.tick().await;
    }
    let expired = cooldown_events(&drain(&mut rx));
    assert_eq!(
        expired,
        vec![("minecraft:ender_pearl".to_owned(), 0)],
        "expiry must send duration 0"
    );

    use_item(&handle, 0, 3);
    level.tick().await;
    assert_eq!(
        held_count(&level),
        0,
        "ender pearl must be usable again after expiry"
    );
    assert_eq!(
        cooldown_events(&drain(&mut rx)),
        vec![("minecraft:ender_pearl".to_owned(), 20)]
    );
}

#[tokio::test]
async fn wind_charge_starts_10_tick_cooldown() {
    let (mut level, handle, mut rx) = make_level();
    level.tick().await;
    drain(&mut rx);
    give_held(&mut level, "minecraft:wind_charge", 2);

    use_item(&handle, 0, 1);
    level.tick().await;
    assert_eq!(held_count(&level), 1);
    assert_eq!(
        cooldown_events(&drain(&mut rx)),
        vec![("minecraft:wind_charge".to_owned(), 10)]
    );

    for _ in 0..9 {
        level.tick().await;
    }
    assert_eq!(
        cooldown_events(&drain(&mut rx)),
        vec![("minecraft:wind_charge".to_owned(), 0)]
    );
}

#[tokio::test]
async fn chorus_fruit_teleports_and_starts_cooldown() {
    let (mut level, handle, mut rx) = make_level();
    level.tick().await;
    // Load the destination chunks used by the ±8 teleport search.
    for cx in -1..=1 {
        for cz in -1..=1 {
            let _ = level
                .chunks
                .get_or_load_chunk(BlockPos::new(cx * 16, -48, cz * 16).chunk_pos())
                .await;
        }
    }
    level.handle_player_move(1, Vec3::new(8.5, -48.0, 8.5), Some(0.0), Some(0.0), true);
    drain(&mut rx);
    give_held(&mut level, "minecraft:chorus_fruit", 1);

    use_item(&handle, 0, 1);
    for _ in 0..32 {
        level.tick().await;
    }

    assert_eq!(held_count(&level), 0, "chorus fruit must be consumed");
    let pos = level.entity_position(1).unwrap();
    assert!(
        (pos.x - 8.5).abs() > 1e-6 || (pos.z - 8.5).abs() > 1e-6 || (pos.y + 48.0).abs() > 1e-6,
        "chorus fruit must teleport the player (still at {pos:?})"
    );
    let pkts = drain(&mut rx);
    assert!(
        cooldown_events(&pkts).contains(&("minecraft:chorus_fruit".to_owned(), 20)),
        "chorus fruit must start its 20 tick cooldown"
    );
    assert!(
        pkts.iter().any(|p| p.id == ids::PLAY_CB_PLAYER_POSITION),
        "teleport must send player position"
    );
}

#[tokio::test]
async fn spear_minimum_attack_charge_rejects_quick_attacks() {
    let (mut level, handle, _rx) = make_level();
    level.tick().await;
    level.handle_player_move(1, Vec3::new(0.5, -48.0, 0.5), Some(0.0), Some(0.0), true);
    give_held(&mut level, "minecraft:diamond_spear", 1);
    let target = level
        .spawn_mob(MobKind::Pig, Vec3::new(0.5, -48.0, 2.5))
        .unwrap();
    let before = level.entity_health(target).unwrap();

    level
        .with_player_mut(1, |p| p.ticks_since_last_attack = 0)
        .unwrap();
    handle.send(LevelAction::PlayerAttack {
        attacker_id: 1,
        target_id: target,
    });
    level.tick().await;
    assert_eq!(
        level.entity_health(target).unwrap(),
        before,
        "spear attack before MINIMUM_ATTACK_CHARGE must be rejected"
    );

    level
        .with_player_mut(1, |p| p.ticks_since_last_attack = 100)
        .unwrap();
    handle.send(LevelAction::PlayerAttack {
        attacker_id: 1,
        target_id: target,
    });
    level.tick().await;
    assert!(
        level.entity_health(target).unwrap() < before,
        "spear attack at full charge must damage target"
    );
}

#[tokio::test]
async fn same_item_slot_switch_keeps_attack_charge() {
    let (mut level, handle, _rx) = make_level();
    level.tick().await;
    let sword = ItemStack::from_name("minecraft:diamond_sword", 1).unwrap();
    let stone = ItemStack::from_name("minecraft:stone", 1).unwrap();
    level
        .with_player_mut(1, |p| {
            p.inventory.set(36, sword.clone());
            p.inventory.set(37, sword);
            p.inventory.set(38, stone);
            p.inventory.selected_hotbar = 0;
            p.ticks_since_last_attack = 10;
        })
        .unwrap();

    handle.send(LevelAction::PlayerSelectSlot {
        entity_id: 1,
        slot: 1,
    });
    level.tick().await;
    assert_eq!(
        level.with_player(1, |p| p.inventory.selected_hotbar),
        Some(1)
    );
    assert!(
        level.with_player(1, |p| p.ticks_since_last_attack) > Some(10),
        "switching to the same item type must not reset attack charge"
    );

    handle.send(LevelAction::PlayerSelectSlot {
        entity_id: 1,
        slot: 2,
    });
    level.tick().await;
    assert!(
        level.with_player(1, |p| p.ticks_since_last_attack) <= Some(1),
        "switching to a different item type must reset attack charge"
    );
    let _ = GameRegistries::global();
}
