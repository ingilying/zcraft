use std::sync::{Arc, atomic::AtomicI32};
use tokio::sync::watch;
use uuid::Uuid;
use zcraft::core::{BlockPos, GameRegistries};
use zcraft::entity::{GameMode, ItemStack};
use zcraft::protocol::packets::{ServerboundPlayerAction as Action, encode_block_changed_ack, ids};
use zcraft::server::TickMetrics;
use zcraft::server::level::{
    LevelAction, LevelHandle, OutboundReceiver, ServerLevel, outbound_channel,
};
use zcraft::world::{ChunkManager, SuperflatGenerator};

const TARGET: BlockPos = BlockPos::new(1, -48, 0);
async fn miner() -> (ServerLevel, LevelHandle, OutboundReceiver) {
    let (mut level, handle) = ServerLevel::new(
        Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        ))),
        Arc::new(TickMetrics::default()),
        Arc::new(AtomicI32::new(100)),
        watch::channel(false).0,
    );
    level.natural_spawning_enabled = false;
    level.set_gameplay_data(Arc::new(zcraft::world::GameplayDataPack::embedded()));
    let (tx, rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::from_u128(1),
        name: "Miner".into(),
        properties: vec![],
        view_distance: 2,
        tx,
    });
    level.tick().await;
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory.set(
                36,
                ItemStack::from_name("minecraft:iron_pickaxe", 1).unwrap(),
            );
            p.inventory.selected_hotbar = 0;
        })
        .unwrap();
    level.set_entity_on_ground(1, true);
    level
        .set_world_block(
            TARGET,
            GameRegistries::global()
                .block_state_id("minecraft:stone")
                .unwrap(),
        )
        .await;
    (level, handle, rx)
}
fn mine(handle: &LevelHandle, action: i32, pos: BlockPos, sequence: i32) {
    handle.send(LevelAction::PlayerBreakBlock {
        entity_id: 1,
        action,
        pos,
        sequence,
    });
}

#[tokio::test]
async fn slot_change_cancels_before_stop_and_preserves_acks() {
    let (mut level, h, mut rx) = miner().await;
    let stone = level.get_world_block(TARGET).await;
    mine(&h, Action::START_DESTROY_BLOCK, TARGET, 127);
    h.send(LevelAction::PlayerSelectSlot {
        entity_id: 1,
        slot: 1,
    });
    level.tick().await;
    assert!(level.mining_session(1).is_none());
    mine(&h, Action::STOP_DESTROY_BLOCK, TARGET, 128);
    level.tick().await;
    assert_eq!(level.get_world_block(TARGET).await, stone);
    let mut acks = vec![];
    while let Ok(packet) = rx.try_recv() {
        if packet.id == ids::PLAY_CB_BLOCK_CHANGED_ACK {
            acks.push(packet.body.to_vec());
        }
    }
    assert_eq!(
        acks,
        [
            encode_block_changed_ack(127).to_vec(),
            encode_block_changed_ack(128).to_vec()
        ]
    );
}

#[tokio::test]
async fn abort_then_restart_advances_only_new_target_while_frozen() {
    let (mut level, h, _rx) = miner().await;
    let other = BlockPos::new(2, -48, 0);
    let stone = level.get_world_block(TARGET).await;
    level.set_world_block(other, stone).await;
    level.with_player_mut(1, |p| p.portal_cooldown = 2).unwrap();
    level.tick_rate.set_frozen(true);
    let tick = level.current_tick;
    mine(&h, Action::START_DESTROY_BLOCK, TARGET, 1);
    mine(&h, Action::ABORT_DESTROY_BLOCK, TARGET, 2);
    mine(&h, Action::START_DESTROY_BLOCK, other, 3);
    level.tick().await;
    let session = level.mining_session(1).unwrap();
    assert_eq!(session.pos, other);
    level.tick().await;
    assert_eq!(level.current_tick, tick);
    assert!(level.mining_session(1).unwrap().accumulated > session.accumulated);
    assert_eq!(level.with_player(1, |p| p.portal_cooldown), Some(2));
    level.tick_rate.set_frozen(false);
    level.tick().await;
    assert_eq!(level.current_tick, tick + 1);
    assert_eq!(level.with_player(1, |p| p.portal_cooldown), Some(1));
    assert_eq!(level.get_world_block(TARGET).await, stone);
}

#[tokio::test]
async fn placement_and_attack_observe_interleaved_slot_changes() {
    use zcraft::core::{Direction, Vec3};
    let (mut level, h, _rx) = miner().await;
    level.set_entity_position(1, Vec3::new(0.5, -48., 0.5));
    let pig = level
        .spawn_mob(zcraft::entity::MobKind::Pig, Vec3::new(0.5, -48., 2.0))
        .unwrap();
    let hp = level.entity_health(pig).unwrap();
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(37, ItemStack::from_name("minecraft:oak_planks", 2).unwrap());
            p.inventory
                .set(38, ItemStack::from_name("minecraft:iron_sword", 1).unwrap());
        })
        .unwrap();
    h.send(LevelAction::PlayerSelectSlot {
        entity_id: 1,
        slot: 1,
    });
    h.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: TARGET,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.,
        click_z: 0.5,
        inside: false,
        sequence: 1,
    });
    h.send(LevelAction::PlayerSelectSlot {
        entity_id: 1,
        slot: 2,
    });
    h.send(LevelAction::PlayerAttack {
        attacker_id: 1,
        target_id: pig,
    });
    level.tick().await;
    assert_eq!(
        level.get_world_block(BlockPos::new(1, -47, 0)).await,
        GameRegistries::global()
            .block_state_id("minecraft:oak_planks")
            .unwrap()
    );
    assert!(level.entity_health(pig).unwrap() < hp);
    level
        .with_player(1, |p| {
            assert_eq!(p.inventory.selected_hotbar, 2);
            assert_eq!(p.inventory.get(37).count, 1);
            assert_eq!(p.inventory.get(38).components().damage, Some(1));
        })
        .unwrap();
}

#[tokio::test]
async fn stop_cannot_break_replacement_block() {
    let (mut level, h, _rx) = miner().await;
    mine(&h, Action::START_DESTROY_BLOCK, TARGET, 1);
    for _ in 0..6 {
        level.tick().await;
    }
    assert!(level.mining_session(1).unwrap().accumulated >= 0.7);
    let replacement = GameRegistries::global()
        .block_state_id("minecraft:dirt")
        .unwrap();
    level.set_world_block(TARGET, replacement).await;
    mine(&h, Action::STOP_DESTROY_BLOCK, TARGET, 2);
    level.tick().await;
    assert!(level.mining_session(1).is_none());
    assert_eq!(level.get_world_block(TARGET).await, replacement);
    assert_eq!(level.count_item_entities(|_| true), 0);
}

fn tool_damage(level: &ServerLevel, id: i32) -> i32 {
    level
        .with_player(id, |p| {
            p.inventory.held_item().components().damage.unwrap_or(0)
        })
        .unwrap()
}

#[tokio::test]
async fn cancelled_delayed_break_has_no_drops_or_tool_damage() {
    use zcraft::api::{BlockBreakEvent, Cancellable};
    let (mut level, h, _rx) = miner().await;
    let stone = level.get_world_block(TARGET).await;
    let calls = Arc::new(AtomicI32::new(0));
    let count = calls.clone();
    level.events.on::<BlockBreakEvent, _>(move |ev| {
        count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ev.set_cancelled(true);
    });
    mine(&h, Action::START_DESTROY_BLOCK, TARGET, 1);
    mine(&h, Action::STOP_DESTROY_BLOCK, TARGET, 2);
    for _ in 0..9 {
        level.tick().await;
    }
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert!(level.mining_session(1).is_none());
    assert_eq!(level.get_world_block(TARGET).await, stone);
    assert_eq!(tool_damage(&level, 1), 0);
    assert_eq!(level.count_item_entities(|_| true), 0);
}

#[tokio::test]
async fn simultaneous_delayed_breaks_settle_once() {
    let (mut level, h, mut miner_rx) = miner().await;
    let (tx, mut second_rx) = outbound_channel();
    h.send(LevelAction::PlayerJoin {
        entity_id: 2,
        uuid: Uuid::from_u128(2),
        name: "Second".into(),
        properties: vec![],
        view_distance: 2,
        tx,
    });
    level.tick().await;
    level
        .with_player_mut(2, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory.set(
                36,
                ItemStack::from_name("minecraft:iron_pickaxe", 1).unwrap(),
            );
            p.inventory.selected_hotbar = 0;
        })
        .unwrap();
    for id in [2, 1] {
        level.set_entity_on_ground(id, true);
        for (action, sequence) in [
            (Action::START_DESTROY_BLOCK, 1),
            (Action::STOP_DESTROY_BLOCK, 2),
        ] {
            h.send(LevelAction::PlayerBreakBlock {
                entity_id: id,
                action,
                pos: TARGET,
                sequence,
            });
        }
    }
    level.tick().await;
    for id in [1, 2] {
        assert!(level.mining_session(id).unwrap().delayed_destroy);
    }
    for _ in 0..8 {
        level.tick().await;
    }
    assert_eq!(level.get_world_block(TARGET).await, 0);
    let break_events = |rx: &mut OutboundReceiver| {
        let mut events = 0;
        while let Ok(packet) = rx.try_recv() {
            if packet.id == ids::PLAY_CB_LEVEL_EVENT
                && packet.body.starts_with(&2001i32.to_be_bytes())
            {
                events += 1;
            }
        }
        events
    };
    assert_eq!(break_events(&mut miner_rx), 0);
    assert_eq!(break_events(&mut second_rx), 1);
    assert_eq!(tool_damage(&level, 1), 1);
    assert_eq!(tool_damage(&level, 2), 0);
    assert_eq!(level.count_item_entities(|_| true), 1);
    for id in [1, 2] {
        assert!(level.mining_session(id).is_none());
    }
}

#[tokio::test]
async fn transfer_cancels_mining_even_with_identical_destination_block() {
    use zcraft::server::level::DimensionWorld;
    use zcraft::world::{DIM_THE_NETHER, DimensionTypeDef};
    let (mut level, h, _rx) = miner().await;
    let spawn = level.entity_position(1).unwrap();
    level.register_dimension(DimensionWorld {
        id: DIM_THE_NETHER.into(),
        dimension_type: DimensionTypeDef::nether_default(),
        dimension_type_id: 1,
        sea_level: 32,
        is_flat: true,
        spawn_pos: spawn,
        chunks: Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        ))),
        entity_activation: Default::default(),
        chunk_unload_delay_secs: 60,
        runtime: Default::default(),
    });
    let stone = level.get_world_block(TARGET).await;
    level
        .set_world_block_in(DIM_THE_NETHER, TARGET, stone)
        .await;
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(45, ItemStack::from_name("minecraft:shield", 1).unwrap())
        })
        .unwrap();
    use_item(&h, 1);
    level.tick().await;
    assert!(level.item_use(1).is_some());
    mine(&h, Action::START_DESTROY_BLOCK, TARGET, 1);
    level.tick().await;
    assert!(level.mining_session(1).is_some());
    assert!(
        level
            .transfer_player_dimension(1, DIM_THE_NETHER, Some(spawn))
            .await
    );
    assert!(level.item_use(1).is_none());
    assert!(level.mining_session(1).is_none());
    mine(&h, Action::STOP_DESTROY_BLOCK, TARGET, 2);
    level.tick().await;
    assert_eq!(
        level.get_world_block_in(DIM_THE_NETHER, TARGET).await,
        stone
    );
}

fn use_item(h: &LevelHandle, hand: i32) {
    h.send(LevelAction::PlayerUseItem {
        entity_id: 1,
        hand,
        sequence: 1,
        y_rot: 0.,
        x_rot: 0.,
    });
}

#[tokio::test]
async fn food_interruption_and_completion_consume_at_most_once() {
    let (mut level, h, _rx) = miner().await;
    level.with_living_mut(1, |l| l.food = 10).unwrap();
    level
        .with_player_mut(1, |p| {
            p.inventory.set(
                36,
                ItemStack::from_name("minecraft:cooked_beef", 2).unwrap(),
            )
        })
        .unwrap();
    use_item(&h, 0);
    level.tick().await;
    assert_eq!(level.item_use(1).unwrap().ticks, 1);
    h.send(LevelAction::PlayerSelectSlot {
        entity_id: 1,
        slot: 1,
    });
    h.send(LevelAction::PlayerSelectSlot {
        entity_id: 1,
        slot: 0,
    });
    level.tick().await;
    assert!(level.item_use(1).is_none());
    assert_eq!(
        level.with_player(1, |p| p.inventory.held_item().count),
        Some(2)
    );
    use_item(&h, 0);
    for _ in 0..32 {
        level.tick().await;
    }
    assert!(level.item_use(1).is_none());
    h.send(LevelAction::PlayerReleaseUse { entity_id: 1 });
    level.tick().await;
    assert_eq!(
        level.with_player(1, |p| p.inventory.held_item().count),
        Some(1)
    );
    assert_eq!(level.entity_living(1).unwrap().food, 18);
}

#[tokio::test]
async fn bow_release_requires_charge_and_is_idempotent() {
    let (mut level, h, _rx) = miner().await;
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:bow", 1).unwrap());
            p.inventory
                .set(37, ItemStack::from_name("minecraft:arrow", 3).unwrap());
        })
        .unwrap();
    for (ticks, remaining) in [(1, 3), (4, 2)] {
        use_item(&h, 0);
        for _ in 0..ticks {
            level.tick().await;
        }
        for _ in 0..2 {
            h.send(LevelAction::PlayerReleaseUse { entity_id: 1 });
        }
        level.tick_rate.set_frozen(true);
        level.tick().await;
        level.tick_rate.set_frozen(false);
        assert!(level.item_use(1).is_none());
        assert_eq!(
            level.with_player(1, |p| p.inventory.get(37).count),
            Some(remaining)
        );
        assert_eq!(
            level
                .find_entities_by_kind(zcraft::entity::EntityKind::Projectile)
                .len(),
            usize::from(3 - remaining)
        );
    }
}

#[tokio::test]
async fn death_interrupts_item_use() {
    let (mut level, h, _rx) = miner().await;
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:bow", 1).unwrap())
        })
        .unwrap();
    use_item(&h, 0);
    level.tick().await;
    assert!(level.item_use(1).is_some());
    level.hurt(1, None, zcraft::api::DamageKind::Generic, 1000.);
    assert!(level.entity_living(1).unwrap().dead);
    assert!(
        level
            .entities
            .get_comp::<zcraft::entity::UsingItem>(1)
            .is_none()
    );
}

#[tokio::test]
async fn mining_and_offhand_shield_replace_each_other_in_packet_order() {
    let (mut level, h, mut rx) = miner().await;
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(45, ItemStack::from_name("minecraft:shield", 1).unwrap());
        })
        .unwrap();
    while rx.try_recv().is_ok() {}
    use_item(&h, 1);
    mine(&h, Action::START_DESTROY_BLOCK, TARGET, 1);
    level.tick().await;
    assert!(level.item_use(1).is_none());
    assert!(level.mining_session(1).is_some());
    use_item(&h, 1);
    mine(&h, Action::STOP_DESTROY_BLOCK, TARGET, 2);
    level.tick().await;
    assert!(level.mining_session(1).is_none());
    assert_eq!(level.item_use(1).unwrap().hand, 1);
    assert_eq!(use_flags(&mut rx), [3, 0, 3]);
}

fn use_flags(rx: &mut OutboundReceiver) -> Vec<u8> {
    use zcraft::protocol::entity_data::{
        DATA_LIVING_FLAGS, EntityDataValue, decode_set_entity_data,
    };
    let mut flags = Vec::new();
    while let Ok(pkt) = rx.try_recv() {
        if pkt.id != ids::PLAY_CB_SET_ENTITY_DATA {
            continue;
        }
        let (id, entries) = decode_set_entity_data(&pkt.body).unwrap();
        if id == 1 {
            for (index, value) in entries {
                if index == DATA_LIVING_FLAGS
                    && let EntityDataValue::Byte(flags_byte) = value
                {
                    flags.push(flags_byte);
                }
            }
        }
    }
    flags
}

#[tokio::test]
async fn late_observer_sees_raised_shield_and_one_clear_on_leave() {
    let (mut level, h, _rx) = miner().await;
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(45, ItemStack::from_name("minecraft:shield", 1).unwrap());
        })
        .unwrap();
    use_item(&h, 1);
    level.tick().await;
    let (tx, mut observer) = outbound_channel();
    h.send(LevelAction::PlayerJoin {
        entity_id: 2,
        uuid: Uuid::from_u128(2),
        name: "Observer".into(),
        properties: vec![],
        view_distance: 2,
        tx,
    });
    level.tick().await;
    assert_eq!(use_flags(&mut observer), [3]);
    h.send(LevelAction::PlayerLeave { entity_id: 1 });
    level.tick().await;
    assert_eq!(use_flags(&mut observer), [0]);
    assert!(!level.has_entity(1));
}

#[tokio::test]
async fn repeated_use_preserves_charge_but_swapping_twice_interrupts() {
    let (mut level, h, _rx) = miner().await;
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:bow", 1).unwrap());
            p.inventory
                .set(37, ItemStack::from_name("minecraft:arrow", 3).unwrap());
        })
        .unwrap();
    for ticks in 1..=4 {
        use_item(&h, 0);
        h.send(LevelAction::PlayerSelectSlot {
            entity_id: 1,
            slot: 0,
        });
        level.tick().await;
        assert_eq!(level.item_use(1).unwrap().ticks, ticks);
    }
    level.tick_rate.set_frozen(true);
    for _ in 0..2 {
        h.send(LevelAction::PlayerSwapHands { entity_id: 1 });
    }
    h.send(LevelAction::PlayerReleaseUse { entity_id: 1 });
    level.tick().await;
    assert!(level.item_use(1).is_none());
    assert_eq!(level.with_player(1, |p| p.inventory.get(37).count), Some(3));
    assert!(!level.has_entity_of_kind(zcraft::entity::EntityKind::Projectile));
}

#[tokio::test]
async fn editing_active_slot_then_restoring_it_cannot_revive_charge() {
    let (mut level, h, _rx) = miner().await;
    let bow = ItemStack::from_name("minecraft:bow", 1).unwrap();
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Creative;
            p.inventory.set(36, bow.clone());
        })
        .unwrap();
    use_item(&h, 0);
    for _ in 0..4 {
        level.tick().await;
    }
    level.tick_rate.set_frozen(true);
    h.send(LevelAction::PlayerSetCreativeSlot {
        entity_id: 1,
        slot: 37,
        stack: bow.clone(),
    });
    level.tick().await;
    assert_eq!(level.item_use(1).unwrap().ticks, 4);
    for stack in [ItemStack::empty(), bow] {
        h.send(LevelAction::PlayerSetCreativeSlot {
            entity_id: 1,
            slot: 36,
            stack,
        });
    }
    h.send(LevelAction::PlayerReleaseUse { entity_id: 1 });
    level.tick().await;
    assert!(level.item_use(1).is_none());
    assert!(!level.has_entity_of_kind(zcraft::entity::EntityKind::Projectile));
}

#[tokio::test]
async fn same_dimension_teleport_and_spectator_mode_interrupt_actions() {
    let (mut level, h, _rx) = miner().await;
    level.ops.insert("miner".into());
    mine(&h, Action::START_DESTROY_BLOCK, TARGET, 1);
    level.tick().await;
    assert!(level.mining_session(1).is_some());
    h.send(LevelAction::PlayerCommand {
        entity_id: 1,
        command: "tp 5 -48 1".into(),
    });
    level.tick().await;
    assert!(level.mining_session(1).is_none());
    assert_eq!(
        level.entity_position(1),
        Some(zcraft::core::Vec3::new(5.5, -48., 1.5))
    );
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:crossbow", 1).unwrap());
        })
        .unwrap();
    use_item(&h, 0);
    for _ in 0..5 {
        level.tick().await;
    }
    assert_eq!(level.item_use(1).unwrap().ticks, 5);
    h.send(LevelAction::PlayerCommand {
        entity_id: 1,
        command: "gamemode spectator".into(),
    });
    h.send(LevelAction::PlayerReleaseUse { entity_id: 1 });
    use_item(&h, 0);
    mine(&h, Action::START_DESTROY_BLOCK, TARGET, 2);
    level.tick().await;
    assert_eq!(
        level.with_player(1, |p| p.game_mode),
        Some(GameMode::Spectator)
    );
    assert!(level.item_use(1).is_none());
    assert!(level.mining_session(1).is_none());
    assert_ne!(level.get_world_block(TARGET).await, 0);
    assert_eq!(
        level.with_player(1, |p| p
            .inventory
            .held_item()
            .components()
            .custom_data
            .as_ref()
            .and_then(|c| c.get_byte("charged"))),
        Some(None)
    );
}

#[tokio::test]
async fn repeated_stop_does_not_extend_delayed_mining_deadline() {
    let (mut level, h, mut rx) = miner().await;
    let obsidian = GameRegistries::global()
        .block_state_id("minecraft:obsidian")
        .unwrap();
    level.set_world_block(TARGET, obsidian).await;
    mine(&h, Action::START_DESTROY_BLOCK, TARGET, 1);
    for seq in 2..=21 {
        mine(&h, Action::STOP_DESTROY_BLOCK, TARGET, seq);
        level.tick().await;
        if seq == 2 {
            assert!(level.mining_session(1).unwrap().delayed_destroy);
        }
    }
    assert!(level.mining_session(1).is_none());
    assert_eq!(level.get_world_block(TARGET).await, obsidian);
    let mut acks = Vec::new();
    while let Ok(pkt) = rx.try_recv() {
        if pkt.id == ids::PLAY_CB_BLOCK_CHANGED_ACK {
            acks.push(pkt.body.to_vec());
        }
    }
    assert_eq!(
        acks,
        (1..=21).map(encode_block_changed_ack).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn trident_release_requires_ten_ticks_and_consumes_once() {
    let (mut level, h, _rx) = miner().await;
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:trident", 1).unwrap());
        })
        .unwrap();
    for (ticks, thrown) in [(9, false), (10, true)] {
        use_item(&h, 0);
        for _ in 0..ticks {
            level.tick().await;
        }
        level.tick_rate.set_frozen(true);
        for _ in 0..2 {
            h.send(LevelAction::PlayerReleaseUse { entity_id: 1 });
        }
        level.tick().await;
        level.tick_rate.set_frozen(false);
        assert!(level.item_use(1).is_none());
        assert_eq!(
            level.with_player(1, |p| p.inventory.held_item().is_empty()),
            Some(thrown)
        );
        assert_eq!(
            level
                .find_entities_by_kind(zcraft::entity::EntityKind::Projectile)
                .len(),
            usize::from(thrown)
        );
    }
}

#[tokio::test]
async fn full_hunger_blocks_normal_food_but_allows_golden_apples() {
    let (mut level, h, _rx) = miner().await;
    level.with_living_mut(1, |l| l.food = 20).unwrap();
    for (name, allowed) in [("minecraft:apple", false), ("minecraft:golden_apple", true)] {
        level
            .with_player_mut(1, |p| {
                p.inventory.set(36, ItemStack::from_name(name, 2).unwrap())
            })
            .unwrap();
        use_item(&h, 0);
        level.tick().await;
        assert_eq!(level.item_use(1).is_some(), allowed);
        for _ in 0..32 {
            level.tick().await;
        }
        assert_eq!(
            level.with_player(1, |p| p.inventory.held_item().count),
            Some(if allowed { 1 } else { 2 })
        );
    }
}

#[tokio::test]
async fn spawn_eggs_use_clicked_face_hand_and_game_mode() {
    use zcraft::entity::{MobKind, OFFHAND_SLOT};
    let (mut level, h, _rx) = miner().await;
    for (name, slot, mode, pos, expected) in [
        ("minecraft:pig_spawn_egg", 36, GameMode::Survival, TARGET, 1),
        (
            "minecraft:fox_spawn_egg",
            OFFHAND_SLOT,
            GameMode::Creative,
            TARGET,
            1,
        ),
        (
            "minecraft:bee_spawn_egg",
            36,
            GameMode::Survival,
            BlockPos::new(40, -48, 0),
            0,
        ),
    ] {
        let kind = MobKind::from_spawn_egg(name).unwrap();
        level
            .with_player_mut(1, |p| {
                p.game_mode = mode;
                p.inventory
                    .set(slot, ItemStack::from_name(name, 2).unwrap())
            })
            .unwrap();
        h.send(LevelAction::PlayerPlaceBlock {
            entity_id: 1,
            hand: i32::from(slot == OFFHAND_SLOT),
            pos,
            direction: zcraft::core::Direction::Up,
            click_x: 0.5,
            click_y: 1.,
            click_z: 0.5,
            inside: false,
            sequence: 1,
        });
        level.tick().await;
        let mobs = level.find_mobs_by_kind(kind);
        assert_eq!(mobs.len(), expected, "{name}");
        if expected > 0 {
            let p = level.entity_position(mobs[0]).unwrap();
            assert!((p.y + 47.).abs() < 0.01 && (p.x - 1.5).abs() < 0.2);
        }
        let consumed = mode == GameMode::Survival && expected == 1;
        assert_eq!(
            level.with_player(1, |p| p.inventory.get(slot).count),
            Some(if consumed { 1 } else { 2 })
        );
    }
}

#[tokio::test]
async fn dropped_items_launch_and_merge_only_when_the_stack_fits() {
    use zcraft::core::Vec3;
    let (mut level, h, mut rx) = miner().await;
    h.send(LevelAction::PlayerDropItem {
        entity_id: 1,
        all: false,
    });
    level.tick().await;
    let packet = std::iter::from_fn(|| rx.try_recv().ok())
        .find(|packet| packet.id == ids::PLAY_CB_ADD_ENTITY)
        .expect("player receives thrown item");
    let mut reader = zcraft::protocol::PacketReader::new(&packet.body);
    let thrown = reader.read_varint().unwrap();
    reader.read_uuid().unwrap();
    reader.read_varint().unwrap();
    let origin = reader.read_vec3().unwrap();
    let launch = reader.read_lp_vec3().unwrap();
    assert!((origin.y + 46.68).abs() < 0.01);
    assert!((0.27..0.33).contains(&launch.x.hypot(launch.z)));
    let v = level.entity_velocity(thrown).unwrap();
    assert!((0.26..0.33).contains(&v.x.hypot(v.z)));
    assert!(level.entity_position(thrown).unwrap().y > -47.);
    assert_eq!(
        level.with_item_entity(thrown, |d| d.pickup_delay_ticks),
        Some(39)
    );
    let mut items = vec![];
    for (count, delay, x) in [(40, 100, 2.9), (20, 150, 3.1), (50, 200, 3.2)] {
        let id = level
            .spawn_item_entity(
                ItemStack::from_name("minecraft:stone", count).unwrap(),
                Vec3::new(x, -48., 0.5),
                delay,
            )
            .unwrap();
        let v = level.entity_velocity(id).unwrap();
        assert_eq!(v.y, 0.2);
        assert!(v.x.abs() <= 0.1 && v.z.abs() <= 0.1);
        level.set_entity_velocity(id, Vec3::ZERO);
        items.push(id);
    }
    for _ in 0..40 {
        level.tick().await;
    }
    let mut stacks: Vec<_> = items
        .iter()
        .filter_map(|&id| level.with_item_entity(id, |d| (d.stack.count, d.pickup_delay_ticks)))
        .collect();
    stacks.sort();
    assert_eq!(stacks, [(50, 160), (60, 110)]);
}

#[tokio::test]
async fn mined_ore_drops_launch_and_only_eligible_ores_give_xp() {
    use zcraft::entity::{ExperienceOrbData, ItemEntityData, Velocity};
    for (ore, range) in [
        ("minecraft:iron_ore", 0..=0),
        ("minecraft:deepslate_diamond_ore", 3..=7),
    ] {
        let (mut level, h, _rx) = miner().await;
        level
            .set_world_block(
                TARGET,
                GameRegistries::global().block_state_id(ore).unwrap(),
            )
            .await;
        mine(&h, Action::START_DESTROY_BLOCK, TARGET, 1);
        for _ in 0..40 {
            level.tick().await;
            if level.mining_session(1).unwrap().accumulated >= 1.0 {
                break;
            }
        }
        mine(&h, Action::STOP_DESTROY_BLOCK, TARGET, 2);
        level.tick().await;
        assert_eq!(level.get_world_block(TARGET).await, 0);
        assert!(
            level
                .entities
                .query::<(&ItemEntityData, &Velocity)>()
                .iter()
                .any(|(_, v)| v.0.y > 0.0),
            "{ore}"
        );
        let xp: i32 = level
            .entities
            .query::<&ExperienceOrbData>()
            .iter()
            .map(|orb| orb.value)
            .sum();
        assert!(range.contains(&xp), "{ore} gave {xp}");
    }
}

#[tokio::test]
async fn scrolling_then_equipping_keeps_absolute_hotbar_slots() {
    let (mut level, h, mut rx) = miner().await;
    while rx.try_recv().is_ok() {}
    let boots = ItemStack::from_name("minecraft:iron_boots", 1).unwrap();
    level
        .with_player_mut(1, |p| p.inventory.set(38, boots.clone()))
        .unwrap();
    for slot in [1, 2, 3, 2] {
        h.send(LevelAction::PlayerSelectSlot { entity_id: 1, slot });
    }
    use_item(&h, 0);
    h.send(LevelAction::PlayerSelectSlot {
        entity_id: 1,
        slot: 0,
    });
    level.tick().await;
    level
        .with_player(1, |p| {
            assert_eq!(p.inventory.get(8), &boots);
            assert!(p.inventory.get(38).is_empty());
            assert_eq!(
                p.inventory.held_item(),
                &ItemStack::from_name("minecraft:iron_pickaxe", 1).unwrap()
            );
        })
        .unwrap();
    while let Ok(pkt) = rx.try_recv() {
        assert_ne!(pkt.id, ids::PLAY_CB_SET_HELD_SLOT);
        assert_ne!(pkt.id, ids::PLAY_CB_SET_EQUIPMENT);
    }
}
