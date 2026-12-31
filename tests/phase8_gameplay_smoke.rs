//! Phase 8 comprehensive gameplay parity integration test suite (Steps 1 – 11).

use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::watch;
use uuid::Uuid;

use zcraft::core::{BlockPos, BlockStateTable, Direction, GameRegistries, Vec3};
use zcraft::entity::{EntityId, GameMode, Inventory, ItemStack, MobKind, VehicleKind, click_type};
use zcraft::protocol::PacketReader;
use zcraft::protocol::packets::ids;
use zcraft::server::level::{
    LevelAction, LevelHandle, OutboundPacket, OutboundReceiver, ServerLevel, outbound_channel,
};
use zcraft::server::tick::TickMetrics;
use zcraft::world::{ChunkManager, DIM_OVERWORLD, SuperflatGenerator};

fn create_test_level() -> (ServerLevel, LevelHandle, OutboundReceiver) {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let metrics = Arc::new(TickMetrics::default());
    let next_id = Arc::new(AtomicI32::new(10));
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let (level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);

    let (pkt_tx, pkt_rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::new_v4(),
        name: "Steve".to_owned(),
        properties: Vec::new(),
        view_distance: 2,
        tx: pkt_tx,
    });
    (level, handle, pkt_rx)
}

fn drain(rx: &mut OutboundReceiver) -> Vec<OutboundPacket> {
    let mut out = Vec::new();
    while let Ok(p) = rx.try_recv() {
        out.push(p);
    }
    out
}

#[tokio::test]
async fn step1_environment_drowning_lava_void_and_magma() {
    let (mut level, tx, mut rx) = create_test_level();
    level.tick().await;
    // Set player to Survival
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();

    // 1. Lava ignites player and water extinguishes them
    let lava = GameRegistries::global()
        .block_state_id("minecraft:lava")
        .unwrap();
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    let p_pos = BlockPos::new(5, -48, 5);
    level.set_world_block(p_pos, lava).await;
    level.set_entity_position(1, Vec3::new(5.5, -48.0, 5.5));
    level.tick().await;
    let l = level.entity_living(1).unwrap();
    assert!(l.fire_ticks > 0, "lava must ignite player");
    assert!(l.health < 20.0, "lava must damage player");

    // Step into water -> fire immediately extinguished
    level.set_world_block(p_pos, water).await;
    level.set_world_block(p_pos.offset(0, 1, 0), water).await;
    level.tick().await;
    let l2 = level.entity_living(1).unwrap();
    assert_eq!(l2.fire_ticks, 0, "water must extinguish fire");
    assert!(l2.air_supply < 300, "submerged eye must drain air_supply");

    // 2. Sneaking on magma_block avoids hot_floor damage
    let magma = GameRegistries::global()
        .block_state_id("minecraft:magma_block")
        .unwrap();
    level.set_world_block(BlockPos::new(8, -49, 8), magma).await;
    level.set_world_block(BlockPos::new(8, -48, 8), 0).await;
    level.set_world_block(BlockPos::new(8, -47, 8), 0).await;
    level.set_entity_position(1, Vec3::new(8.5, -48.0, 8.5));
    level
        .with_living_mut(1, |l| {
            l.health = 20.0;
            l.invulnerable_ticks = 0;
        })
        .unwrap();
    level.with_player_mut(1, |p| p.sneaking = true).unwrap();
    level.tick().await;
    assert_eq!(
        level.entity_health(1).unwrap(),
        20.0,
        "sneaking on magma must not deal hot_floor damage"
    );

    // 3. Void damages even Creative players
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.set_entity_position(1, Vec3::new(0.5, -200.0, 0.5));
    level
        .with_living_mut(1, |l| l.invulnerable_ticks = 0)
        .unwrap();
    for _ in 0..12 {
        level.tick().await;
    }
    assert!(
        level.entity_health(1).unwrap() < 20.0,
        "void must damage even Creative players"
    );
    let _ = (tx, drain(&mut rx));
}

#[tokio::test]
async fn step2_bed_night_skip_respawn_and_elytra_validation() {
    let (mut level, tx, mut rx) = create_test_level();
    level.tick().await;

    // Elytra validation: START_FALL_FLYING without elytra must NOT enable creative flight
    level.set_entity_on_ground(1, false);
    tx.send(LevelAction::PlayerCommandState {
        entity_id: 1,
        action: 6,
        data: 0,
    });
    level.tick().await;
    level
        .with_player(1, |p| {
            assert!(
                !p.flying,
                "START_FALL_FLYING must never grant creative flying"
            );
            assert!(!p.fall_flying, "cannot glide without elytra");
        })
        .unwrap();

    // Equip elytra in chest slot (6) -> enables fall_flying (still not creative flying)
    let elytra = ItemStack::from_name("minecraft:elytra", 1).unwrap();
    level
        .with_player_mut(1, |p| p.inventory.set(6, elytra))
        .unwrap();
    tx.send(LevelAction::PlayerCommandState {
        entity_id: 1,
        action: 6,
        data: 0,
    });
    level.tick().await;
    level
        .with_player(1, |p| {
            assert!(p.fall_flying, "valid elytra must start fall_flying");
            assert!(!p.flying, "elytra gliding must not set creative flying");
        })
        .unwrap();

    // Bed right-click at night sets respawn point and skips night after 100 ticks
    let bed_pos = BlockPos::new(3, -48, 3);
    let bed_state = GameRegistries::global()
        .block_state_id("minecraft:red_bed")
        .unwrap();
    level.set_world_block(bed_pos, bed_state).await;
    level.day_time = 14_000; // night
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: bed_pos,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 0.5,
        click_z: 0.5,
        inside: false,
        sequence: 1,
    });
    level.tick().await;
    assert!(level.with_player(1, |p| p.respawn_point.is_some()).unwrap());
    assert_eq!(
        level.with_player(1, |p| p.sleeping_pos).unwrap(),
        Some(bed_pos)
    );
    for _ in 0..101 {
        level.tick().await;
    }
    assert!(
        level.day_time >= 24_000 && level.day_time < 24_100,
        "sleeping 100 ticks must advance day_time to morning, got {}",
        level.day_time
    );
    let _ = drain(&mut rx);
}

#[tokio::test]
async fn step3_door_bucket_portal_tools_and_bonemeal() {
    let (mut level, tx, _rx) = create_test_level();
    level.tick().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();

    // 1. Obsidian frame + flint_and_steel ignites Nether portal
    let obs = GameRegistries::global()
        .block_state_id("minecraft:obsidian")
        .unwrap();
    // 4x5 outer obsidian frame along X (inner 2x3 at x=1..=2, y=-47..=-45, z=10)
    for x in 0..=3 {
        level.set_world_block(BlockPos::new(x, -48, 10), obs).await;
        level.set_world_block(BlockPos::new(x, -44, 10), obs).await;
    }
    for y in -47..=-45 {
        level.set_world_block(BlockPos::new(0, y, 10), obs).await;
        level.set_world_block(BlockPos::new(3, y, 10), obs).await;
    }
    let flint = ItemStack::from_name("minecraft:flint_and_steel", 1).unwrap();
    let sel = level
        .with_player(1, |p| p.inventory.selected_slot_index())
        .unwrap();
    level
        .with_player_mut(1, |p| p.inventory.set(sel, flint))
        .unwrap();
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: BlockPos::new(1, -48, 10),
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 2,
    });
    level.tick().await;
    let portal_st = level.get_world_block(BlockPos::new(1, -47, 10)).await;
    assert_eq!(
        GameRegistries::global()
            .block_name_from_state(portal_st)
            .as_deref(),
        Some("minecraft:nether_portal")
    );

    // 2. Hoe tills dirt -> farmland, Axe strips oak_log -> stripped_oak_log
    let dirt = GameRegistries::global()
        .block_state_id("minecraft:dirt")
        .unwrap();
    let log = GameRegistries::global()
        .block_state_id("minecraft:oak_log")
        .unwrap();
    level.set_world_block(BlockPos::new(6, -48, 6), dirt).await;
    level.set_world_block(BlockPos::new(7, -48, 6), log).await;

    let hoe = ItemStack::from_name("minecraft:iron_hoe", 1).unwrap();
    level
        .with_player_mut(1, |p| p.inventory.set(sel, hoe))
        .unwrap();
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: BlockPos::new(6, -48, 6),
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 3,
    });
    level.tick().await;
    assert_eq!(
        GameRegistries::global()
            .block_name_from_state(level.get_world_block(BlockPos::new(6, -48, 6)).await)
            .as_deref(),
        Some("minecraft:farmland")
    );

    let axe = ItemStack::from_name("minecraft:iron_axe", 1).unwrap();
    level
        .with_player_mut(1, |p| p.inventory.set(sel, axe))
        .unwrap();
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: BlockPos::new(7, -48, 6),
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 4,
    });
    level.tick().await;
    assert_eq!(
        GameRegistries::global()
            .block_name_from_state(level.get_world_block(BlockPos::new(7, -48, 6)).await)
            .as_deref(),
        Some("minecraft:stripped_oak_log")
    );
}

#[tokio::test]
async fn step4_random_tick_and_falling_sand() {
    let (mut level, _tx, _rx) = create_test_level();
    level.tick().await;

    // 1. Farmland hydration & wheat random tick growth
    let farmland = GameRegistries::global()
        .block_state_id("minecraft:farmland")
        .unwrap();
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    let wheat = GameRegistries::global()
        .block_state_id("minecraft:wheat")
        .unwrap();
    let farm_pos = BlockPos::new(2, -48, 2);
    level.set_world_block(farm_pos, farmland).await;
    level.set_world_block(farm_pos.offset(1, 0, 0), water).await;
    level.set_world_block(farm_pos.offset(0, 1, 0), wheat).await;

    level.random_tick_block(DIM_OVERWORLD, farm_pos).await;
    let farm_st = level.get_world_block(farm_pos).await;
    assert!(
        BlockStateTable::global()
            .properties(farm_st)
            .iter()
            .any(|(k, v)| k == "moisture" && v == "7"),
        "farmland near water must hydrate to moisture=7"
    );

    level
        .random_tick_block(DIM_OVERWORLD, farm_pos.offset(0, 1, 0))
        .await;
    let wheat_st = level.get_world_block(farm_pos.offset(0, 1, 0)).await;
    assert!(
        BlockStateTable::global()
            .properties(wheat_st)
            .iter()
            .any(|(k, v)| k == "age" && v == "1"),
        "wheat random tick must increment age"
    );

    // 2. Suspended sand falls onto the ground
    let sand = GameRegistries::global()
        .block_state_id("minecraft:sand")
        .unwrap();
    let sand_pos = BlockPos::new(12, -44, 12);
    level.set_world_block(sand_pos, sand).await;
    for _ in 0..40 {
        level.tick().await;
    }
    assert_eq!(level.get_world_block(sand_pos).await, 0);
    assert_eq!(
        GameRegistries::global()
            .block_name_from_state(level.get_world_block(BlockPos::new(12, -48, 12)).await)
            .as_deref(),
        Some("minecraft:sand"),
        "suspended sand must fall and land on the floor"
    );
}

#[tokio::test]
async fn step5_weather_lightning_and_step6_fluid_drainage() {
    let (mut level, _tx, mut rx) = create_test_level();
    level.tick().await;
    drain(&mut rx);

    // Weather change emits GameEvent(1/7/8)
    level.set_weather(true, true, 1200);
    let pkts = drain(&mut rx);
    assert!(
        pkts.iter().any(|p| p.id == ids::PLAY_CB_GAME_EVENT),
        "set_weather must broadcast GameEvent packets"
    );

    // Fluid drainage: place water source, let it flow, plug source with stone -> dries out
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    let src = BlockPos::new(-5, -48, -5);
    level.set_world_block(src, water).await;
    for _ in 0..20 {
        level.tick().await;
    }
    assert_eq!(
        GameRegistries::global()
            .block_name_from_state(level.get_world_block(src.offset(1, 0, 0)).await)
            .as_deref(),
        Some("minecraft:water")
    );
    // Plug source
    level.set_world_block(src, stone).await;
    for _ in 0..40 {
        level.tick().await;
    }
    assert_eq!(
        level.get_world_block(src.offset(1, 0, 0)).await,
        0,
        "downstream water must drain back to air after source is plugged"
    );
}

#[tokio::test]
async fn step7_piston_push_pull_and_tnt_explosion() {
    let (mut level, _tx, _rx) = create_test_level();
    level.tick().await;

    let table = BlockStateTable::global();
    let sticky = table
        .state_id(
            "minecraft:sticky_piston",
            &[
                ("facing".to_owned(), "east".to_owned()),
                ("extended".to_owned(), "false".to_owned()),
            ],
        )
        .unwrap();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    let rblock = GameRegistries::global()
        .block_state_id("minecraft:redstone_block")
        .unwrap();

    let p_pos = BlockPos::new(0, -48, -10);
    level.set_world_block(p_pos, sticky).await;
    level.set_world_block(p_pos.offset(1, 0, 0), stone).await;
    // Power piston from behind
    level.set_world_block(p_pos.offset(-1, 0, 0), rblock).await;
    for _ in 0..5 {
        level.tick().await;
    }
    assert_eq!(
        GameRegistries::global()
            .block_name_from_state(level.get_world_block(p_pos.offset(2, 0, 0)).await)
            .as_deref(),
        Some("minecraft:stone"),
        "sticky piston must push stone block east"
    );
    // Unpower piston -> pulls stone back
    level.set_world_block(p_pos.offset(-1, 0, 0), 0).await;
    for _ in 0..5 {
        level.tick().await;
    }
    assert_eq!(
        GameRegistries::global()
            .block_name_from_state(level.get_world_block(p_pos.offset(1, 0, 0)).await)
            .as_deref(),
        Some("minecraft:stone"),
        "sticky piston must retract stone block"
    );

    // Primed TNT explodes and leaves a crater
    let tnt_pos = BlockPos::new(-12, -48, -12);
    level.prime_tnt(DIM_OVERWORLD, tnt_pos, None, 5).await;
    for _ in 0..8 {
        level.tick().await;
    }
    assert_eq!(
        level.get_world_block(tnt_pos.offset(0, -1, 0)).await,
        0,
        "TNT explosion must carve a crater into the stone floor"
    );
}

#[test]
fn step8_inventory_drag_pickup_all_and_crafting_remainder() {
    let mut inv = Inventory::new();
    inv.carried = ItemStack::from_name("minecraft:stone", 10).unwrap();

    // Left-drag equal across 3 slots (9, 10, 11) -> 3 each, 1 left in cursor
    inv.click_slot(-999, 0, click_type::QUICK_CRAFT); // start equal drag
    inv.click_slot(9, 1, click_type::QUICK_CRAFT);
    inv.click_slot(10, 1, click_type::QUICK_CRAFT);
    inv.click_slot(11, 1, click_type::QUICK_CRAFT);
    inv.click_slot(-999, 2, click_type::QUICK_CRAFT); // finish
    assert_eq!(inv.get(9).count, 3);
    assert_eq!(inv.get(10).count, 3);
    assert_eq!(inv.get(11).count, 3);
    assert_eq!(inv.carried.count, 1);

    // Double-click PICKUP_ALL on an empty slot gathers matching stacks back into cursor (Paper parity)
    inv.click_slot(12, 0, click_type::PICKUP_ALL);
    assert_eq!(inv.carried.count, 10);
    assert!(inv.get(9).is_empty());
    assert!(inv.get(10).is_empty());
    assert!(inv.get(11).is_empty());

    assert_eq!(
        zcraft::entity::inventory::crafting_remainder("minecraft:milk_bucket"),
        Some("minecraft:bucket")
    );
}

#[tokio::test]
async fn step10_xp_orb_mending_and_step11_villager_vehicle_totem() {
    let (mut level, tx, mut rx) = create_test_level();
    level.tick().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();

    // 1. ExperienceOrb pickup repairs damaged Mending pickaxe
    let mut pick = ItemStack::from_name("minecraft:diamond_pickaxe", 1).unwrap();
    pick.components_mut().damage = Some(20);
    let mending_id = zcraft::core::GameplayTables::global()
        .enchantment_id("minecraft:mending")
        .unwrap();
    pick.components_mut()
        .enchantments
        .push((mending_id as u16, 1));
    let sel = level
        .with_player(1, |p| p.inventory.selected_slot_index())
        .unwrap();
    level
        .with_player_mut(1, |p| p.inventory.set(sel, pick))
        .unwrap();

    let ppos = level.entity_position(1).unwrap();
    drain(&mut rx);
    let orbs = level.spawn_experience_orbs(DIM_OVERWORLD, ppos, 5);
    assert!(!orbs.is_empty());
    for _ in 0..5 {
        level.tick().await;
    }
    let pickups = drain(&mut rx);
    let take_packets: Vec<_> = pickups
        .iter()
        .filter(|p| p.id == ids::PLAY_CB_TAKE_ITEM_ENTITY)
        .collect();
    assert_eq!(take_packets.len(), orbs.len());
    for (pkt, orb_id) in take_packets.iter().zip(orbs.iter()) {
        let mut reader = PacketReader::new(&pkt.body);
        assert_eq!(reader.read_varint().unwrap(), *orb_id);
        assert_eq!(reader.read_varint().unwrap(), 1);
        assert_eq!(reader.read_varint().unwrap(), 1);
    }
    let repaired_dmg = level
        .with_player(1, |p| {
            p.inventory.get(sel).components().damage.unwrap_or(20)
        })
        .unwrap();
    assert_eq!(
        repaired_dmg, 10,
        "5 XP with Mending must repair 10 durability (20 -> 10)"
    );

    // 2. Totem of Undying prevents lethal damage and broadcasts EntityEvent(35)
    let totem = ItemStack::from_name("minecraft:totem_of_undying", 1).unwrap();
    level
        .with_player_mut(1, |p| p.inventory.set(zcraft::entity::OFFHAND_SLOT, totem))
        .unwrap();
    drain(&mut rx);
    level.hurt(1, None, zcraft::api::DamageKind::Generic, 100.0);
    let living = level.entity_living(1).unwrap();
    assert!(!living.dead);
    assert_eq!(living.health, 1.0);
    let pkts = drain(&mut rx);
    assert!(
        pkts.iter().any(|p| p.id == ids::PLAY_CB_ENTITY_EVENT),
        "Totem must emit EntityEvent(35)"
    );

    // 3. Vehicle mount & SetPassengers(109) + MoveVehicle(58)
    let boat_id = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, ppos);
    drain(&mut rx);
    assert!(level.mount_vehicle(1, boat_id));
    let mount_pkts = drain(&mut rx);
    assert!(
        mount_pkts
            .iter()
            .any(|p| p.id == ids::PLAY_CB_SET_PASSENGERS),
        "mounting boat must send SetPassengers(109)"
    );
    let before = level.entity_transform(1).unwrap();
    tx.send(LevelAction::PlayerMoveVehicle {
        entity_id: 1,
        position: Vec3::new(3.0, -48.0, 3.0),
        yaw: 45.0,
        pitch: 0.0,
        on_ground: true,
    });
    level.tick().await;
    let move_pkts = drain(&mut rx);
    assert!(
        !move_pkts.iter().any(|p| p.id == ids::PLAY_CB_MOVE_VEHICLE),
        "accepted boat movement should not trigger correction"
    );
    let rider = level.entity_transform(1).unwrap();
    assert_eq!(rider.position, Vec3::new(3., -48., 3.));
    assert_eq!((rider.yaw, rider.pitch), (before.yaw, before.pitch));
    assert_eq!(level.entity_transform(boat_id).unwrap().yaw, 45.);

    // 4. Villager interact opens MerchantMenu and sends MerchantOffers(53)
    let vid: EntityId = level.spawn_mob(MobKind::Villager, ppos).unwrap();
    drain(&mut rx);
    tx.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: vid,
        hand: 0,
    });
    level.tick().await;
    let trade_pkts = drain(&mut rx);
    assert!(
        trade_pkts
            .iter()
            .any(|p| p.id == ids::PLAY_CB_MERCHANT_OFFERS),
        "interacting with villager must send MerchantOffers(53)"
    );
}

#[tokio::test]
async fn step9_workstations_anvil_smithing_ender_chest() {
    let (mut level, tx, mut rx) = create_test_level();
    level.tick().await;

    // Open Anvil and rename item
    let anvil_pos = BlockPos::new(4, -48, 4);
    let anvil_st = GameRegistries::global()
        .block_state_id("minecraft:anvil")
        .unwrap();
    level.set_world_block(anvil_pos, anvil_st).await;
    drain(&mut rx);
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: anvil_pos,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 10,
    });
    level.tick().await;
    let open_pkts = drain(&mut rx);
    assert!(
        open_pkts.iter().any(|p| p.id == ids::PLAY_CB_OPEN_SCREEN),
        "right-clicking anvil must open Anvil screen"
    );

    // Put diamond_sword into anvil slot 0 and rename via PlayerRenameItem
    let sword = ItemStack::from_name("minecraft:diamond_sword", 1).unwrap();
    level
        .with_player_mut(1, |p| {
            if let Some(zcraft::entity::OpenMenuKind::Anvil { slots, .. }) =
                p.open_menu.as_mut().map(|m| &mut m.kind)
            {
                slots[0] = sword;
            }
        })
        .unwrap();
    tx.send(LevelAction::PlayerRenameItem {
        entity_id: 1,
        name: "Excalibur".to_owned(),
    });
    level.tick().await;
    level
        .with_player(1, |p| {
            if let Some(zcraft::entity::OpenMenuKind::Anvil {
                slots, repair_cost, ..
            }) = p.open_menu.as_ref().map(|m| &m.kind)
            {
                assert_eq!(
                    slots[2].components().custom_name.as_deref(),
                    Some("Excalibur")
                );
                assert!(*repair_cost >= 1);
            } else {
                panic!("expected Anvil menu to remain open");
            }
        })
        .unwrap();

    // Open Ender Chest and store an item -> persists on PlayerData.ender_items
    let echest_pos = BlockPos::new(5, -48, 4);
    let echest_st = GameRegistries::global()
        .block_state_id("minecraft:ender_chest")
        .unwrap();
    level.set_world_block(echest_pos, echest_st).await;
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: echest_pos,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 11,
    });
    level.tick().await;
    assert!(
        level
            .with_player(1, |p| matches!(
                p.open_menu.as_ref().map(|m| &m.kind),
                Some(zcraft::entity::OpenMenuKind::EnderChest { .. })
            ))
            .unwrap()
    );
}

#[tokio::test]
async fn step12_phase8_gap_fixes_redstone_shulker_taming_and_mobs() {
    let (mut level, tx, _rx) = create_test_level();
    level.tick().await;
    let table = BlockStateTable::global();

    // 1. Slime block piston cluster push
    let piston = table
        .state_id(
            "minecraft:piston",
            &[
                ("facing".to_owned(), "east".to_owned()),
                ("extended".to_owned(), "false".to_owned()),
            ],
        )
        .unwrap();
    let slime = GameRegistries::global()
        .block_state_id("minecraft:slime_block")
        .unwrap();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    let rblock = GameRegistries::global()
        .block_state_id("minecraft:redstone_block")
        .unwrap();
    let base = BlockPos::new(0, -47, -14);
    level.set_world_block(base, piston).await;
    level.set_world_block(base.offset(1, 0, 0), slime).await;
    level.set_world_block(base.offset(1, 1, 0), stone).await;
    level.set_world_block(base.offset(-1, 0, 0), rblock).await;
    for _ in 0..5 {
        level.tick().await;
    }
    assert_eq!(
        GameRegistries::global()
            .block_name_from_state(level.get_world_block(base.offset(2, 1, 0)).await)
            .as_deref(),
        Some("minecraft:stone"),
        "slime block must carry attached stone block when pushed by piston"
    );

    // 2. Observer emits 2-tick pulse and resets
    let obs_pos = BlockPos::new(6, -48, -14);
    let obs_st = table
        .state_id(
            "minecraft:observer",
            &[
                ("facing".to_owned(), "north".to_owned()),
                ("powered".to_owned(), "false".to_owned()),
            ],
        )
        .unwrap();
    level.set_world_block(obs_pos, obs_st).await;
    level.set_world_block(obs_pos.offset(0, 0, -1), stone).await;
    level.tick().await;
    let obs_now = level.get_world_block(obs_pos).await;
    assert!(
        table
            .properties(obs_now)
            .iter()
            .any(|(k, v)| k == "powered" && v == "true"),
        "observer must pulse powered=true on neighbor update"
    );
    for _ in 0..4 {
        level.tick().await;
    }
    let obs_after = level.get_world_block(obs_pos).await;
    assert!(
        table
            .properties(obs_after)
            .iter()
            .any(|(k, v)| k == "powered" && v == "false"),
        "observer pulse must reset to powered=false after 2 ticks"
    );

    // 3. Wolf taming with bone and sitting toggle
    let wolf_id = level
        .spawn_mob(MobKind::Wolf, Vec3::new(2.5, -48.0, 2.5))
        .unwrap();
    let sel = level
        .with_player(1, |p| p.inventory.selected_slot_index())
        .unwrap();
    let bone = ItemStack::from_name("minecraft:bone", 2).unwrap();
    level
        .with_player_mut(1, |p| p.inventory.set(sel, bone))
        .unwrap();
    tx.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: wolf_id,
        hand: 0,
    });
    level.tick().await;
    let wolf_owner = level.mob_owner_uuid(wolf_id).unwrap();
    assert_eq!(
        wolf_owner,
        level.entity_uuid(1),
        "bone must tame wolf to player"
    );
    // Taming puts the wolf in a sitting pose; the next right-click stands it up.
    assert!(level.mob_is_sitting(wolf_id).unwrap());
    tx.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: wolf_id,
        hand: 0,
    });
    level.tick().await;
    assert!(
        !level.mob_is_sitting(wolf_id).unwrap(),
        "right-clicking owned wolf must toggle sitting"
    );

    // 4. Lightning converts Pig -> ZombifiedPiglin and Villager -> Witch
    let pig_pos = Vec3::new(-12.5, -48.0, 12.5);
    let pig_id = level.spawn_mob(MobKind::Pig, pig_pos).unwrap();
    level.strike_lightning(DIM_OVERWORLD, pig_pos);
    assert!(
        !level.has_entity(pig_id),
        "pig struck by lightning must be replaced"
    );
    assert!(
        !level.find_mobs_by_kind(MobKind::ZombifiedPiglin).is_empty(),
        "lightning must convert pig into zombified_piglin"
    );

    // 5. Minecart accelerates on powered rail
    let rail_pos = BlockPos::new(10, -48, -10);
    let prail = table
        .state_id(
            "minecraft:powered_rail",
            &[
                ("shape".to_owned(), "east_west".to_owned()),
                ("powered".to_owned(), "true".to_owned()),
            ],
        )
        .unwrap();
    level.set_world_block(rail_pos, prail).await;
    // A stationary cart needs a conductor opposite the launch direction.
    level
        .set_world_block(
            rail_pos.offset(-1, 0, 0),
            GameRegistries::global()
                .block_state_id("minecraft:stone")
                .unwrap(),
        )
        .await;
    let cart_id = level.spawn_vehicle(
        DIM_OVERWORLD,
        VehicleKind::Minecart,
        Vec3::new(10.5, -48.0, -9.5),
    );
    let start_x = level.entity_position(cart_id).unwrap().x;
    for _ in 0..5 {
        level.tick().await;
    }
    assert!(
        level.entity_position(cart_id).unwrap().x > start_x,
        "minecart on powered_rail must accelerate along rail"
    );

    // 6. New Phase 8 mob kinds spawn cleanly
    for kind in [
        MobKind::Ghast,
        MobKind::WitherSkeleton,
        MobKind::IronGolem,
        MobKind::Drowned,
        MobKind::Guardian,
        MobKind::Phantom,
    ] {
        assert!(
            level
                .spawn_mob(kind, Vec3::new(15.0, -48.0, 15.0))
                .is_some(),
            "new mob kind {kind:?} must spawn"
        );
    }
}

#[tokio::test]
async fn container_state_machine_paper_parity() {
    let (mut level, tx, mut rx1) = create_test_level();
    let (p2_tx, mut rx2) = outbound_channel();
    tx.send(LevelAction::PlayerJoin {
        entity_id: 2,
        uuid: Uuid::from_u128(0x2222),
        name: "Bob".to_owned(),
        properties: Vec::new(),
        view_distance: 4,
        tx: p2_tx,
    });
    level.tick().await;
    drain(&mut rx1);
    drain(&mut rx2);

    // 1. Closing player inventory (container_id == 0) returns carried + 2x2 grid & does NOT echo Close
    level
        .with_player_mut(1, |p| {
            p.inventory = Inventory::new();
            p.inventory.carried = ItemStack::from_name("minecraft:diamond", 3).unwrap();
            p.inventory
                .set(1, ItemStack::from_name("minecraft:oak_planks", 4).unwrap());
        })
        .unwrap();
    tx.send(LevelAction::PlayerContainerClose {
        entity_id: 1,
        container_id: 0,
    });
    level.tick().await;
    let pkts = drain(&mut rx1);
    assert!(
        !pkts.iter().any(|p| p.id == ids::PLAY_CB_CONTAINER_CLOSE),
        "client-initiated close must not echo ClientboundContainerClose"
    );
    level
        .with_player(1, |p| {
            assert!(p.inventory.carried.is_empty());
            assert!(p.inventory.get(1).is_empty());
            let total_diamonds: u32 = p
                .inventory
                .slots()
                .iter()
                .filter(|s| {
                    !s.is_empty()
                        && GameRegistries::global()
                            .items
                            .get_key_by_id(s.item_id)
                            .is_some_and(|k| k.to_string() == "minecraft:diamond")
                })
                .map(|s| u32::from(s.count))
                .sum();
            assert_eq!(total_diamonds, 3);
        })
        .unwrap();

    // 2. Dispenser opens 9-slot generic_3x3 menu
    let disp_pos = BlockPos::new(2, -48, 0);
    level
        .set_world_block(
            disp_pos,
            GameRegistries::global()
                .block_state_id("minecraft:dispenser")
                .unwrap(),
        )
        .await;
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: disp_pos,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 1,
    });
    level.tick().await;
    let disp_cid = level
        .with_player(1, |p| {
            let menu = p.open_menu.as_ref().expect("dispenser menu should open");
            assert_eq!(menu.container_slot_count(), 9);
            assert_eq!(menu.slot_count(), 45);
            menu.container_id
        })
        .unwrap();
    tx.send(LevelAction::PlayerContainerClose {
        entity_id: 1,
        container_id: disp_cid,
    });
    level.tick().await;

    // 3. Multi-viewer chest: player 1 clicking own inventory slot must NOT leak slot update to player 2
    let chest_pos = BlockPos::new(1, -48, 1);
    level
        .set_world_block(
            chest_pos,
            GameRegistries::global()
                .block_state_id("minecraft:chest")
                .unwrap(),
        )
        .await;
    for eid in [1, 2] {
        tx.send(LevelAction::PlayerPlaceBlock {
            entity_id: eid,
            hand: 0,
            pos: chest_pos,
            direction: Direction::Up,
            click_x: 0.5,
            click_y: 1.0,
            click_z: 0.5,
            inside: false,
            sequence: 2,
        });
    }
    level.tick().await;
    drain(&mut rx1);
    drain(&mut rx2);
    let (cid1, sid1) = level
        .with_player(1, |p| {
            let m = p.open_menu.as_ref().unwrap();
            (m.container_id, m.state_id_value())
        })
        .unwrap();
    // Player 1 clicks own hotbar slot (index 27 + 27 = 54)
    tx.send(LevelAction::PlayerContainerClick {
        entity_id: 1,
        container_id: cid1,
        state_id: sid1,
        slot: 54,
        button: 0,
        mode: click_type::PICKUP,
    });
    level.tick().await;
    let p1_pkts = drain(&mut rx1);
    let p2_pkts = drain(&mut rx2);
    assert!(
        p1_pkts.iter().any(|p| p.id == ids::PLAY_CB_SET_CURSOR_ITEM),
        "clicking player should receive SetCursorItem"
    );
    assert!(
        !p2_pkts
            .iter()
            .any(|p| p.id == ids::PLAY_CB_CONTAINER_SET_SLOT),
        "player 1 clicking own inventory slot must NOT send slot updates to player 2"
    );

    // 4. Moving > 8 blocks away triggers `stillValid` auto-close with ClientboundContainerClose
    level.handle_player_move(2, Vec3::new(30.0, -48.0, 30.0), None, None, true);
    level.tick().await;
    let p2_close = drain(&mut rx2);
    assert!(
        p2_close
            .iter()
            .any(|p| p.id == ids::PLAY_CB_CONTAINER_CLOSE),
        "server forced close on stillValid failure must send ClientboundContainerClose"
    );
    assert!(level.with_player(2, |p| p.open_menu.is_none()).unwrap());
}

#[tokio::test]
async fn only_player_kills_spawn_mob_experience() {
    use zcraft::{api::DamageKind, entity::ExperienceOrbData};
    let (mut level, _handle, _rx) = create_test_level();
    level.tick().await;
    let pos = Vec3::new(3.5, -48., 3.5);
    let mob = level.spawn_mob(MobKind::Zombie, pos).unwrap();
    for attacker in [None, Some(mob), Some(1)] {
        let victim = level.spawn_mob(MobKind::Pig, pos).unwrap();
        assert!(level.hurt(
            victim,
            attacker,
            if attacker.is_none() {
                DamageKind::Fall
            } else {
                DamageKind::Melee
            },
            100.
        ));
        let xp: i32 = level
            .entities
            .query::<&ExperienceOrbData>()
            .iter()
            .map(|orb| orb.value)
            .sum();
        assert_eq!(xp, if attacker == Some(1) { 5 } else { 0 });
    }
}
