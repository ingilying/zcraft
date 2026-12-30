//! Regression tests for BUG-02 through BUG-07 and `/op` persistence.

use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::watch;
use uuid::Uuid;

use zcraft::core::{BlockPos, BlockStateTable, GameRegistries, Vec3};
use zcraft::entity::{GameMode, ItemStack, MobKind};
use zcraft::protocol::packets::ServerboundPlayerAction;
use zcraft::server::level::{
    LevelAction, LevelHandle, OutboundReceiver, ServerLevel, load_ops_file, outbound_channel,
    peek_saved_player_join_state,
};
use zcraft::server::{TickMetrics, execute_command, permission};
use zcraft::world::{ChunkManager, DIM_THE_NETHER, SuperflatGenerator};

fn make_level() -> (ServerLevel, LevelHandle) {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let (shutdown_tx, _) = watch::channel(false);
    ServerLevel::new(
        chunks,
        Arc::new(TickMetrics::default()),
        Arc::new(AtomicI32::new(100)),
        shutdown_tx,
    )
}

fn join_player(handle: &LevelHandle, entity_id: i32, name: &str) -> (Uuid, OutboundReceiver) {
    let uuid = Uuid::new_v4();
    let (tx, rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id,
        uuid,
        name: name.to_owned(),
        properties: Vec::new(),
        view_distance: 4,
        tx,
    });
    (uuid, rx)
}

#[tokio::test]
async fn bug02_item_falls_with_gravity_and_aabb_pickup_filters_spectator() {
    let (mut level, handle) = make_level();
    // Ensure chunk (0, 0) is loaded so superflat floor at y=-49 is solid.
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(0, -48, 0).chunk_pos())
        .await
        .unwrap();

    let (_uuid, _rx) = join_player(&handle, 1, "Alice");
    level.tick().await;

    // Keep the randomized launch within the single loaded chunk.
    level.handle_player_move(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Spectator)
        .unwrap();

    // Spawn diamond 2 blocks above the ground right over the spectator.
    let diamonds = ItemStack::from_name("minecraft:diamond", 3).unwrap();
    let item_id = level
        .spawn_item_entity(diamonds.clone(), Vec3::new(8.5, -46.0, 8.5), 0)
        .unwrap();

    for _ in 0..60 {
        level.tick().await;
    }

    // Spectator must NOT pick up the item, and gravity must have landed it on the floor (y = -48.0).
    let item_tf = level
        .entity_transform(item_id)
        .expect("spectator should not pick up item");
    assert!(
        (item_tf.position.y - (-48.0)).abs() < 1e-3,
        "item should land on floor at y=-48.0, got {}",
        item_tf.position.y
    );
    assert!(item_tf.on_ground);
    let landed = item_tf.position;

    // Switch to Survival and stand 1.2 blocks away horizontally (within inflated AABB 0.3 + 1.0 + 0.125 = 1.425).
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.handle_player_move(
        1,
        Vec3::new(landed.x + 1.2, landed.y, landed.z),
        None,
        None,
        true,
    );
    level.tick().await;

    assert!(
        !level.has_entity(item_id),
        "survival player within inflated AABB should pick up landed item"
    );
}

#[tokio::test]
async fn bug04_nether_player_persistence_and_accept_teleport_guard() {
    let dir = std::env::temp_dir().join(format!(
        "zcraft_bug04_{}_{}",
        std::process::id(),
        Uuid::new_v4().simple()
    ));
    let playerdata_dir = dir.join("playerdata");
    std::fs::create_dir_all(&playerdata_dir).unwrap();

    let (mut level, handle) = make_level();
    // Simulate a Nether DimensionActor: NO level_dat_path, only player_data_dir!
    level.set_player_data_dir(Some(playerdata_dir.clone()));

    let (uuid, _rx) = join_player(&handle, 1, "NetherExplorer");
    level.tick().await;

    // Place player in Nether with custom position and pending teleport guard.
    level.set_entity_dimension(1, DIM_THE_NETHER);
    level.set_entity_transform(1, Vec3::new(42.5, 70.0, -18.5), Some(135.0), None, true);
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.pending_teleport_id = Some(99);
        })
        .unwrap();

    // Stale PlayerMove while pending_teleport_id is Some(99) must be ignored!
    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: Vec3::new(0.5, -48.0, 0.5),
        yaw: Some(0.0),
        pitch: Some(0.0),
        on_ground: true,
    });
    level.tick().await;
    assert_eq!(
        level.entity_position(1).unwrap(),
        Vec3::new(42.5, 70.0, -18.5),
        "stale PlayerMove before AcceptTeleportation must not overwrite position"
    );

    // Confirm teleport 99 -> subsequent PlayerMove takes effect.
    handle.send(LevelAction::PlayerAcceptTeleport {
        entity_id: 1,
        teleport_id: 99,
    });
    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: Vec3::new(45.5, 70.0, -18.5),
        yaw: Some(135.0),
        pitch: Some(0.0),
        on_ground: true,
    });
    level.tick().await;
    assert_eq!(
        level.entity_position(1).unwrap(),
        Vec3::new(45.5, 70.0, -18.5)
    );

    // Disconnect triggers save even without level_dat_path.
    handle.send(LevelAction::PlayerLeave { entity_id: 1 });
    level.tick().await;

    let saved = peek_saved_player_join_state(&playerdata_dir, uuid)
        .expect("Nether playerdata should be saved via player_data_dir");
    assert_eq!(saved.dimension, DIM_THE_NETHER);
    assert_eq!(saved.position, Vec3::new(45.5, 70.0, -18.5));
    assert_eq!(saved.game_mode, GameMode::Survival);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn bug05_mining_recalcs_after_landing_and_completes_delayed_destroy() {
    let (mut level, handle) = make_level();
    let (_uuid, _rx) = join_player(&handle, 1, "Miner");
    level.tick().await;

    // Survival mode with iron pickaxe.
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
    // Start mid-air (0.2x penalty on tick 0)!
    level.set_entity_on_ground(1, false);

    let pos = BlockPos::new(1, -48, 0);
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    level.set_world_block(pos, stone).await;

    handle.send(LevelAction::PlayerBreakBlock {
        entity_id: 1,
        action: ServerboundPlayerAction::START_DESTROY_BLOCK,
        pos,
        sequence: 1,
    });
    level.tick().await;

    // Land on the ground immediately on the next tick.
    level.set_entity_on_ground(1, true);

    // Iron pickaxe on stone: speed=6, hardness=1.5, divisor=30 => delta = 6/45 = 0.1333/tick (~8 ticks).
    // Tick 4 times -> progress ~0.56 (< 0.7), then send STOP_DESTROY_BLOCK early (tests delayed_destroy!).
    for _ in 0..4 {
        level.tick().await;
    }
    handle.send(LevelAction::PlayerBreakBlock {
        entity_id: 1,
        action: ServerboundPlayerAction::STOP_DESTROY_BLOCK,
        pos,
        sequence: 2,
    });
    level.tick().await;

    // Tick a few more times -> delayed destroy must finish breaking the stone instead of rolling back!
    for _ in 0..6 {
        level.tick().await;
    }
    assert_eq!(
        level.get_world_block(pos).await,
        0,
        "mining started mid-air and stopped slightly early should complete via dynamic recalc + delayed destroy"
    );
}

#[tokio::test]
async fn bug06_2x2_deep_water_pool_refills_and_empty_bucket_use_item_scoops() {
    let (mut level, handle) = make_level();
    let regs = GameRegistries::global();
    let water_source = regs.block_state_id("minecraft:water").unwrap();
    let stone = regs.block_state_id("minecraft:stone").unwrap();

    // Build a 2-block-deep 2x2 enclosed water pool at x in 4..=5, z in 4..=5, y in -47..=-46.
    for x in 3..=6 {
        for z in 3..=6 {
            level.set_world_block(BlockPos::new(x, -48, z), stone).await;
            let is_interior = (4..=5).contains(&x) && (4..=5).contains(&z);
            for y in -47..=-46 {
                let state = if is_interior { water_source } else { stone };
                level.set_world_block(BlockPos::new(x, y, z), state).await;
            }
        }
    }

    // Scoop out one top corner source block (4, -46, 4) — note below it (4, -47, 4) is ALSO water!
    let scooped = BlockPos::new(4, -46, 4);
    level.set_world_block(scooped, 0).await;

    // Run 15 ticks so adjacent water sources tick and refill the gap.
    for _ in 0..15 {
        level.tick().await;
    }

    let refilled = level.get_world_block(scooped).await;
    assert_eq!(
        regs.block_name_from_state(refilled).as_deref(),
        Some("minecraft:water"),
        "missing corner of 2-deep 2x2 water pool must refill"
    );
    let level_prop = BlockStateTable::global()
        .properties(refilled)
        .into_iter()
        .find(|(k, _)| k == "level")
        .map(|(_, v)| v);
    assert_eq!(
        level_prop.as_deref(),
        Some("0"),
        "refilled corner in 2x2 pool must become a full water source (level=0)"
    );

    // Test empty bucket scooping via UseItem fluid raycast.
    let (_uuid, _rx) = join_player(&handle, 1, "Scooper");
    level.tick().await;
    // Stand next to (4, -46, 4) looking down at it: eye at (4.5, -44.38, 4.5), pitch = 90 (straight down).
    level.set_entity_position(1, Vec3::new(4.5, -46.0, 4.5));
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory
                .set(36, ItemStack::from_name("minecraft:bucket", 1).unwrap());
            p.inventory.selected_hotbar = 0;
        })
        .unwrap();
    handle.send(LevelAction::PlayerUseItem {
        entity_id: 1,
        hand: 0,
        sequence: 1,
        y_rot: 0.0,
        x_rot: 90.0,
    });
    level.tick().await;

    let held = level
        .with_player(1, |p| p.inventory.get(36).clone())
        .unwrap();
    assert_eq!(
        regs.items
            .get_key_by_id(held.item_id)
            .map(|k| k.to_string()),
        Some("minecraft:water_bucket".to_owned()),
        "empty bucket UseItem raycast should scoop water source into water_bucket"
    );
}

#[tokio::test]
async fn bug07_hostile_mobs_stroll_and_creeper_cancels_swell_in_creative() {
    let (mut level, handle) = make_level();
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(0, -48, 0).chunk_pos())
        .await
        .unwrap();

    // Creative player at spawn
    let (_uuid, _rx) = join_player(&handle, 1, "CreativePlayer");
    level.tick().await;
    assert_eq!(
        level.with_player(1, |p| p.game_mode).unwrap(),
        GameMode::Creative
    );

    level.day_time = 18_000;
    let start_pos = Vec3::new(7.5, -48.0, 7.5);
    let zombie_id = level.spawn_mob(MobKind::Zombie, start_pos).unwrap();
    let creeper_id = level
        .spawn_mob(MobKind::Creeper, Vec3::new(1.5, -48.0, 0.5))
        .unwrap();

    // Put creeper mid-swell (as if player just switched to Creative).
    assert!(level.set_mob_creeper_swell(creeper_id, 1, 15));

    // A stroll starts on a 1/60 roll per full selector pass. Keep the
    // original fuse deadline independent of the random movement gate.
    let mut moved = false;
    for tick in 1..=1200 {
        level.tick().await;
        moved |= level
            .entity_position(zombie_id)
            .unwrap()
            .distance_squared(start_pos)
            > 0.25;
        if tick == 80 {
            let (fuse, dir, _) = level.mob_creeper_state(creeper_id).unwrap();
            assert_eq!((fuse, dir), (0, -1));
        }
        if tick >= 80 && moved {
            break;
        }
    }
    assert!(moved, "zombie never strolled near a Creative player");

    let (fuse, swell_dir, _) = level
        .mob_creeper_state(creeper_id)
        .expect("creeper should not detonate on Creative player");
    assert_eq!(swell_dir, -1);
    assert_eq!(fuse, 0);
}

#[tokio::test]
async fn op_and_deop_commands_update_permissions_and_persist_ops_json() {
    let dir = std::env::temp_dir().join(format!(
        "zcraft_ops_{}_{}",
        std::process::id(),
        Uuid::new_v4().simple()
    ));
    let ops_path = dir.join("ops.json");

    let (mut level, handle) = make_level();
    level.enforce_op = true;
    level.add_op("Admin");
    level.set_ops_path(Some(ops_path.clone()));

    let (_u1, _rx1) = join_player(&handle, 1, "Admin");
    let (_u2, _rx2) = join_player(&handle, 2, "Bob");
    level.tick().await;

    assert_eq!(level.player_permission(1), permission::ADMIN);
    assert_eq!(level.player_permission(2), permission::ALL);

    // /op Bob
    execute_command(&mut level, 1, "op Bob").await;
    assert_eq!(level.player_permission(2), permission::ADMIN);

    // Persist ops.json (as done on shutdown and /save-all)
    level.save_ops();
    assert!(ops_path.exists());
    let reloaded = load_ops_file(&ops_path);
    assert!(reloaded.contains(&"admin".to_owned()));
    assert!(reloaded.contains(&"bob".to_owned()));

    // Fresh server loads ops.json and preserves Bob's admin status
    let (mut level2, handle2) = make_level();
    level2.enforce_op = true;
    level2.load_ops_from_path(&ops_path);
    let (_u3, _rx3) = join_player(&handle2, 10, "Bob");
    level2.tick().await;
    assert_eq!(level2.player_permission(10), permission::ADMIN);

    // /deop Bob revokes admin
    execute_command(&mut level, 1, "deop Bob").await;
    assert_eq!(level.player_permission(2), permission::ALL);
    level.save_ops();
    let reloaded_after_deop = load_ops_file(&ops_path);
    assert!(!reloaded_after_deop.contains(&"bob".to_owned()));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn dropped_items_land_on_glass_and_bottom_slabs() {
    let (mut level, handle) = make_level();
    let chunk = level
        .chunks
        .get_or_load_chunk(BlockPos::new(0, -48, 0).chunk_pos())
        .await
        .unwrap();
    let (_uuid, _rx) = join_player(&handle, 1, "Alice");
    level.tick().await;
    for (name, top) in [("minecraft:glass", -45.0), ("minecraft:oak_slab", -45.5)] {
        let state = GameRegistries::global().block_state_id(name).unwrap();
        {
            let mut chunk = chunk.write().unwrap();
            for x in 1..16 {
                for z in 1..16 {
                    chunk.set_block(x, -46, z, state);
                }
            }
        }
        let item = level
            .spawn_item_entity(
                ItemStack::from_name("minecraft:diamond", 1).unwrap(),
                Vec3::new(8.5, -44., 8.5),
                32767,
            )
            .unwrap();
        for _ in 0..60 {
            level.tick().await;
        }
        let tf = level.entity_transform(item).unwrap();
        assert!(
            tf.on_ground && (tf.position.y - top).abs() < 1e-6,
            "{name}: {tf:?}"
        );
    }
}

#[tokio::test]
async fn player_moves_check_walls_ground_and_water_before_damage() {
    let (mut level, handle) = make_level();
    let (_uuid, _rx) = join_player(&handle, 1, "Diver");
    level.tick().await;
    level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    level.set_world_block(BlockPos::new(4, -48, 4), water).await;
    level.set_entity_transform(1, Vec3::new(4.5, -41., 4.5), None, None, false);
    let go = |position| {
        handle.send(LevelAction::PlayerMove {
            entity_id: 1,
            position,
            yaw: None,
            pitch: None,
            on_ground: true,
        })
    };
    go(Vec3::new(4.5, -46., 4.5));
    level.tick().await;
    assert!(!level.entity_transform(1).unwrap().on_ground);
    assert_eq!(level.entity_living(1).unwrap().fall_distance, 5.);
    let bottom = Vec3::new(4.5, -48., 4.5);
    go(bottom);
    level.tick().await;
    assert_eq!(level.entity_position(1), Some(bottom));
    assert_eq!(level.entity_health(1), Some(20.));
    assert_eq!(level.entity_living(1).unwrap().fall_distance, 0.);
    level.with_living_mut(1, |l| l.fall_distance = 7.);
    level.handle_player_move_status(1, None, None, true);
    assert_eq!(level.entity_health(1), Some(20.));
    assert_eq!(level.entity_living(1).unwrap().fall_distance, 0.);
    let glass = GameRegistries::global()
        .block_state_id("minecraft:glass")
        .unwrap();
    level.set_world_block(BlockPos::new(5, -48, 4), glass).await;
    go(Vec3::new(6.5, -48., 4.5));
    level.tick().await;
    assert_eq!(level.entity_position(1), Some(bottom));
    assert!(
        level
            .with_player(1, |p| p.pending_teleport_id.is_some())
            .unwrap()
    );
}

#[tokio::test]
async fn arrows_sweep_shapes_and_choose_the_first_impact() {
    use zcraft::entity::ProjectileKind;
    use zcraft::world::DIM_OVERWORLD;
    let (mut level, _handle) = make_level();
    let wall = BlockPos::new(5, -48, 4);
    let glass = GameRegistries::global()
        .block_state_id("minecraft:glass")
        .unwrap();
    level.set_world_block(wall, glass).await;
    let shoot = |level: &mut ServerLevel| {
        level
            .spawn_projectile_in(
                DIM_OVERWORLD,
                1,
                ProjectileKind::Arrow,
                Vec3::new(1.5, -47.25, 4.5),
                Vec3::new(9., 0., 0.),
            )
            .unwrap()
    };
    let behind = level
        .spawn_mob(MobKind::Zombie, Vec3::new(7.5, -48., 4.5))
        .unwrap();
    let before = level.entity_health(behind).unwrap();
    let arrow = shoot(&mut level);
    level.tick_projectiles().await;
    assert!(!level.has_entity(arrow));
    assert_eq!(level.entity_health(behind), Some(before));
    let front = level
        .spawn_mob(MobKind::Zombie, Vec3::new(3.5, -48., 4.5))
        .unwrap();
    let hp = level.entity_health(front).unwrap();
    shoot(&mut level);
    level.tick_projectiles().await;
    assert!(level.entity_health(front).unwrap() < hp);
    level.set_entity_transform(front, Vec3::new(3.5, -48., 8.5), None, None, true);
    level
        .set_world_block(
            wall,
            GameRegistries::global()
                .block_state_id("minecraft:stone_slab")
                .unwrap(),
        )
        .await;
    shoot(&mut level);
    level.tick_projectiles().await;
    assert!(level.entity_health(behind).unwrap() < before);
}

#[tokio::test]
async fn arrow_moves_before_inertia_and_gravity_and_tracks_water_next_tick() {
    use zcraft::entity::ProjectileKind;
    let (mut level, _handle) = make_level();
    let air = f64::from(0.99_f32);
    let wet = f64::from(0.6_f32);
    let origin = Vec3::new(4.5, -47.5, 4.5);
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    for dx in [0, 1] {
        level
            .set_world_block(
                BlockPos::new(
                    origin.block_pos().x + dx,
                    origin.block_pos().y,
                    origin.block_pos().z,
                ),
                water,
            )
            .await;
    }
    let arrow = level
        .spawn_projectile_in(
            zcraft::world::DIM_OVERWORLD,
            1,
            ProjectileKind::Arrow,
            origin,
            Vec3::new(1., 0., 0.),
        )
        .unwrap();
    // The first baseTick has not recorded water yet, matching Paper.
    level.tick_projectiles().await;
    assert_eq!(
        level.entity_position(arrow),
        Some(Vec3::new(origin.x + 1., origin.y, origin.z))
    );
    assert_eq!(
        level.entity_velocity(arrow),
        Some(Vec3::new(air, -0.05, 0.))
    );
    // Second tick: movement is the old velocity; water inertia applies before gravity.
    level.tick_projectiles().await;
    assert_eq!(
        level.entity_position(arrow),
        Some(Vec3::new(origin.x + 1. + air, origin.y - 0.05, origin.z))
    );
    assert_eq!(
        level.entity_velocity(arrow),
        Some(Vec3::new(air * wet, -0.05 * wet - 0.05, 0.))
    );
}

#[tokio::test]
async fn boat_rider_cannot_cross_glass_or_move_independently() {
    use zcraft::{entity::VehicleKind, world::DIM_OVERWORLD};
    let (mut level, handle) = make_level();
    let (_uuid, _rx) = join_player(&handle, 1, "Rider");
    level.tick().await;
    level
        .set_world_block(
            BlockPos::new(5, -48, 4),
            GameRegistries::global()
                .block_state_id("minecraft:glass")
                .unwrap(),
        )
        .await;
    let start = Vec3::new(3.5, -48., 4.5);
    let boat = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, start);
    assert!(level.mount_vehicle(1, boat));
    for (x, expected) in [(7., start), (4., Vec3::new(4., -48., 4.5))] {
        handle.send(LevelAction::PlayerMoveVehicle {
            entity_id: 1,
            position: Vec3::new(x, -48., 4.5),
            yaw: 0.,
            pitch: 0.,
            on_ground: true,
        });
        handle.send(LevelAction::PlayerMove {
            entity_id: 1,
            position: Vec3::new(8., -48., 4.5),
            yaw: None,
            pitch: None,
            on_ground: true,
        });
        level.tick().await;
        assert_eq!(level.entity_position(boat), Some(expected));
        assert_eq!(level.entity_position(1), Some(expected));
    }
}

#[tokio::test]
async fn boats_float_horses_land_and_carts_stop_at_walls() {
    use zcraft::{entity::VehicleKind, world::DIM_OVERWORLD};
    let (mut level, handle) = make_level();
    let (_uuid, _rx) = join_player(&handle, 1, "Observer");
    level.tick().await;
    let block = |name| GameRegistries::global().block_state_id(name).unwrap();
    level
        .set_world_block(BlockPos::new(4, -48, 4), block("minecraft:water"))
        .await;
    let boat = level.spawn_vehicle(
        DIM_OVERWORLD,
        VehicleKind::Boat,
        Vec3::new(4.5, -47.55, 4.5),
    );
    let horse = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Horse, Vec3::new(9.5, -45., 9.5));
    let rail = BlockStateTable::global()
        .state_id(
            "minecraft:powered_rail",
            &[
                ("shape".into(), "east_west".into()),
                ("powered".into(), "true".into()),
            ],
        )
        .unwrap();
    level.set_world_block(BlockPos::new(8, -48, 4), rail).await;
    level
        .set_world_block(BlockPos::new(9, -48, 4), block("minecraft:stone"))
        .await;
    let cart = level.spawn_vehicle(
        DIM_OVERWORLD,
        VehicleKind::Minecart,
        Vec3::new(8.5, -48., 4.5),
    );
    // A stationary cart would kick away from the conductor. Drive into it
    // explicitly to exercise wall clipping before the powered rail restarts it.
    level.set_entity_velocity(cart, Vec3::new(0.2, 0., 0.));
    level.tick().await;
    assert!(level.entity_position(boat).unwrap().y > -47.55);
    assert!((level.entity_position(cart).unwrap().x - 8.51).abs() < 1e-6);
    assert_eq!(level.entity_velocity(cart).unwrap().x, -0.02);
    for _ in 0..16 {
        level.tick().await;
    }
    assert_eq!(level.entity_position(horse).unwrap().y, -48.);
    assert!(level.entity_transform(horse).unwrap().on_ground);
}

#[tokio::test]
async fn shallow_fluids_use_actual_eye_and_body_heights() {
    let (mut level, handle) = make_level();
    let (_uuid, _rx) = join_player(&handle, 1, "Swimmer");
    level.tick().await;
    level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
    let state = |name, level| {
        BlockStateTable::global()
            .state_id_from_str_pairs(name, &[("level", level)])
            .unwrap()
    };
    let feet = BlockPos::new(5, -48, 5);
    level
        .set_world_block(feet, state("minecraft:lava", "7"))
        .await;
    level.set_entity_transform(1, Vec3::new(5.5, -47.8, 5.5), None, None, false);
    level.tick().await;
    assert_eq!(level.entity_living(1).unwrap().fire_ticks, 0);
    level.set_world_block(feet, 0).await;
    level.set_entity_transform(1, Vec3::new(5.5, -48., 5.5), None, None, true);
    let head = feet.offset(0, 1, 0);
    level
        .set_world_block(head, state("minecraft:water", "3"))
        .await;
    level.tick().await;
    assert_eq!(level.entity_living(1).unwrap().air_supply, 300);
    level.with_player_mut(1, |p| p.sneaking = true);
    level.tick().await;
    assert_eq!(level.entity_living(1).unwrap().air_supply, 299);
    level
        .set_world_block(
            head,
            GameRegistries::global()
                .block_state_id("minecraft:bubble_column")
                .unwrap(),
        )
        .await;
    level.tick().await;
    assert_eq!(level.entity_living(1).unwrap().air_supply, 300);
}

#[tokio::test]
async fn item_buoyancy_uses_submerged_depth_and_side_contact() {
    let (mut level, handle) = make_level();
    let (_uuid, _rx) = join_player(&handle, 1, "Observer");
    level.tick().await;
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    for z in [4, 8] {
        level.set_world_block(BlockPos::new(5, -48, z), water).await;
    }
    let mut drop = |pos| {
        let id = level
            .spawn_item_entity(
                ItemStack::from_name("minecraft:diamond", 1).unwrap(),
                pos,
                32767,
            )
            .unwrap();
        level.set_entity_velocity(id, Vec3::ZERO);
        id
    };
    let edge = drop(Vec3::new(4.95, -47.6, 4.5));
    let shallow = drop(Vec3::new(5.5, -47.18, 8.5));
    level.tick().await;
    assert!(level.entity_velocity(edge).unwrap().y > 0.);
    assert!(level.entity_velocity(shallow).unwrap().y < 0.);
}

#[tokio::test]
async fn bubble_column_follows_support_and_stops_at_waterlogged_slab() {
    let (mut level, handle) = make_level();
    let (_uuid, _rx) = join_player(&handle, 1, "Diver");
    level.tick().await;
    let block = |name| GameRegistries::global().block_state_id(name).unwrap();
    let props = BlockStateTable::global();
    let base = BlockPos::new(7, -49, 7);
    let water = block("minecraft:water");
    let slab = props.with_property(block("minecraft:oak_slab"), "waterlogged", "true");
    for y in 1..=3 {
        for (dx, dz) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
            level
                .set_world_block(base.offset(dx, y, dz), block("minecraft:glass"))
                .await;
        }
        level.set_world_block(base.offset(0, y, 0), water).await;
    }
    level.set_world_block(base.offset(0, 4, 0), slab).await;
    for (support, ticks, expected) in [
        ("minecraft:soul_sand", 21, Some("false")),
        ("minecraft:magma_block", 6, Some("true")),
        ("minecraft:stone", 6, None),
    ] {
        level.set_world_block(base, block(support)).await;
        for _ in 0..ticks {
            level.tick().await;
        }
        for y in 1..=3 {
            let state = level.get_world_block(base.offset(0, y, 0)).await;
            if let Some(drag) = expected {
                assert!(
                    props.has_property(state, "drag", drag),
                    "{support} at {y}, state {state}"
                );
            } else {
                assert_eq!(state, water);
            }
        }
        assert_eq!(level.get_world_block(base.offset(0, 4, 0)).await, slab);
    }
}

#[tokio::test]
async fn lava_reacts_at_the_correct_cell_for_each_contact_direction() {
    let (mut level, handle) = make_level();
    let (_uuid, _rx) = join_player(&handle, 1, "Builder");
    level.tick().await;
    let block = |name| GameRegistries::global().block_state_id(name).unwrap();
    let lava = block("minecraft:lava");
    let water = block("minecraft:water");
    let flow = BlockStateTable::global().with_property(lava, "level", "2");
    for (x, liquid, result) in [
        (3, lava, "minecraft:obsidian"),
        (7, flow, "minecraft:cobblestone"),
        (11, lava, "minecraft:basalt"),
    ] {
        let p = BlockPos::new(x, -48, 5);
        level.set_world_block(p, liquid).await;
        let neighbor = if x == 11 {
            level
                .set_world_block(p.offset(0, -1, 0), block("minecraft:soul_soil"))
                .await;
            block("minecraft:blue_ice")
        } else {
            water
        };
        level.set_world_block(p.offset(1, 0, 0), neighbor).await;
        level.tick().await;
        assert_eq!(level.get_world_block(p).await, block(result));
        assert_eq!(level.get_world_block(p.offset(1, 0, 0)).await, neighbor);
    }
    let below = BlockPos::new(7, -48, 12);
    level.set_world_block(below, water).await;
    let above = below.offset(0, 1, 0);
    level.set_world_block(above, lava).await;
    for _ in 0..31 {
        level.tick().await;
    }
    assert_eq!(level.get_world_block(below).await, block("minecraft:stone"));
    assert_eq!(level.get_world_block(above).await, lava);
}

#[tokio::test]
async fn water_prefers_the_nearest_drop_over_a_flat_floor() {
    let (mut level, handle) = make_level();
    let (_uuid, _rx) = join_player(&handle, 1, "Observer");
    level.tick().await;
    let src = BlockPos::new(7, -48, 7);
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    level.set_world_block(src.offset(2, -1, 0), 0).await;
    level.set_world_block(src, water).await;
    for _ in 0..5 {
        level.tick().await;
    }
    assert_ne!(level.get_world_block(src.offset(1, 0, 0)).await, 0);
    for (x, z) in [(-1, 0), (0, -1), (0, 1)] {
        assert_eq!(level.get_world_block(src.offset(x, 0, z)).await, 0);
    }
    for _ in 0..10 {
        level.tick().await;
    }
    let state = level.get_world_block(src.offset(2, -1, 0)).await;
    assert!(BlockStateTable::global().has_property(state, "level", "8"));
}

#[tokio::test]
async fn submerged_sprinting_surface_swimming_and_low_clearance_crawl() {
    use zcraft::protocol::entity_data::{POSE_STANDING, POSE_SWIMMING};
    let (mut level, handle) = make_level();
    let (_uuid, _rx) = join_player(&handle, 1, "Diver");
    level.tick().await;
    level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
    let pos = Vec3::new(7.5, -48., 7.5);
    level.set_entity_transform(1, pos, None, None, true);
    let feet = pos.block_pos();
    let head = feet.offset(0, 1, 0);
    let id = |name| GameRegistries::global().block_state_id(name).unwrap();
    let water = id("minecraft:water");
    level.set_world_block(feet, water).await;
    handle.send(LevelAction::PlayerInput {
        entity_id: 1,
        flags: 0x40,
    });
    level.tick().await;
    let pose = |level: &ServerLevel| {
        level
            .with_player(1, |p| (p.swimming, p.pose(), p.eye_height()))
            .unwrap()
    };
    assert_eq!(pose(&level), (false, POSE_STANDING, 1.62));
    level.set_world_block(head, water).await;
    level.tick().await;
    assert_eq!(pose(&level), (true, POSE_SWIMMING, 0.4));
    level.set_world_block(head, 0).await;
    level.tick().await;
    assert_eq!(pose(&level), (true, POSE_SWIMMING, 0.4));
    level.set_world_block(head, id("minecraft:stone")).await;
    handle.send(LevelAction::PlayerInput {
        entity_id: 1,
        flags: 0,
    });
    level.tick().await;
    assert_eq!(pose(&level), (false, POSE_SWIMMING, 0.4));
    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: Vec3::new(8.5, -48., 7.5),
        yaw: None,
        pitch: None,
        on_ground: true,
    });
    level.tick().await;
    assert_eq!(level.entity_position(1).unwrap().x, 8.5);
    assert_eq!(pose(&level), (false, POSE_STANDING, 1.62));
}

#[tokio::test]
async fn boat_submersion_timer_resets_then_ejects_after_sixty_ticks() {
    use zcraft::{entity::VehicleKind, world::DIM_OVERWORLD};
    let (mut level, handle) = make_level();
    let (_uuid, _rx) = join_player(&handle, 1, "Passenger");
    level.tick().await;
    let pos = Vec3::new(8.5, -48., 8.5);
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    level.set_world_block(pos.block_pos(), water).await;
    let boat = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, pos);
    assert!(level.mount_vehicle(1, boat));
    let riding = |level: &ServerLevel| level.with_player(1, |p| p.riding_vehicle_id).unwrap();
    for _ in 0..20 {
        level.tick().await;
    }
    level.set_entity_position(boat, Vec3::new(8.5, -47.55, 8.5));
    level.tick().await;
    level.set_entity_position(boat, pos);
    for _ in 0..59 {
        level.tick().await;
    }
    assert_eq!(riding(&level), Some(boat));
    level.tick().await;
    assert_eq!(riding(&level), None);
    assert!(!level.mount_vehicle(1, boat));
    level.set_entity_position(boat, Vec3::new(8.5, -47.55, 8.5));
    level.tick().await;
    assert!(level.mount_vehicle(1, boat));
}

#[tokio::test]
async fn command_teleports_cross_walls_and_only_latest_ack_unlocks_motion() {
    let (mut level, h) = make_level();
    let (_, mut rx) = join_player(&h, 1, "Traveler");
    level.tick().await;
    level.ops.insert("traveler".into());
    level.set_entity_transform(1, Vec3::new(1.5, -48., 2.5), Some(42.), Some(13.), true);
    level
        .set_world_block(
            BlockPos::new(3, -48, 2),
            GameRegistries::global()
                .block_state_id("minecraft:stone")
                .unwrap(),
        )
        .await;
    level.with_living_mut(1, |l| l.fall_distance = 9.);
    let mut ids = Vec::new();
    for x in [1025.5, 1026.5] {
        execute_command(&mut level, 1, &format!("tp {x} -48 2.5")).await;
        assert_eq!(level.entity_position(1).unwrap().x, x);
        let pending = level
            .with_player(1, |p| p.pending_teleport_id)
            .flatten()
            .expect("command must wait for confirmation");
        let packet = loop {
            let pkt = rx.try_recv().expect("missing teleport packet");
            if pkt.id == zcraft::protocol::packets::ids::PLAY_CB_PLAYER_POSITION {
                break pkt;
            }
        };
        let mut reader = zcraft::protocol::PacketReader::new(&packet.body);
        assert_eq!(reader.read_varint().unwrap(), pending);
        assert_eq!(reader.read_vec3().unwrap(), Vec3::new(x, -48., 2.5));
        assert_eq!(reader.read_vec3().unwrap(), Vec3::ZERO);
        assert_eq!(reader.read_f32().unwrap(), 42.);
        assert_eq!(reader.read_f32().unwrap(), 13.);
        assert!(level.entity_transform(1).unwrap().on_ground);
        ids.push(pending);
    }
    assert_ne!(ids[0], ids[1]);
    assert_eq!(level.entity_living(1).unwrap().fall_distance, 0.);
    for invalid in ["tp NaN 64 0", "tp 30000000 0 0", "tp overworld 0 inf 0"] {
        execute_command(&mut level, 1, invalid).await;
    }
    let go = |x| {
        h.send(LevelAction::PlayerMove {
            entity_id: 1,
            position: Vec3::new(x, -48., 2.5),
            yaw: None,
            pitch: None,
            on_ground: true,
        })
    };
    let ack = |teleport_id| {
        h.send(LevelAction::PlayerAcceptTeleport {
            entity_id: 1,
            teleport_id,
        })
    };
    go(1025.5);
    ack(ids[0]);
    go(1025.75);
    h.send(LevelAction::PlayerMoveStatus {
        entity_id: 1,
        yaw: Some(0.),
        pitch: None,
        on_ground: true,
    });
    level.tick().await;
    assert_eq!(level.entity_position(1).unwrap().x, 1026.5);
    assert_eq!(level.entity_transform(1).unwrap().yaw, 42.);
    ack(ids[1]);
    ack(ids[1]);
    go(1026.75);
    level.tick().await;
    assert_eq!(level.entity_position(1).unwrap().x, 1026.75);
    assert_eq!(level.with_player(1, |p| p.pending_teleport_id), Some(None));
}

#[tokio::test]
async fn initial_position_and_rollback_gate_moves_in_packet_order() {
    let (mut level, h) = make_level();
    let (_, _rx) = join_player(&h, 1, "Walker");
    h.send(LevelAction::PlayerInitialPositionSent { entity_id: 1 });
    level.tick().await;
    let start = level.entity_position(1).unwrap();
    let send = |dx| {
        h.send(LevelAction::PlayerMove {
            entity_id: 1,
            position: Vec3::new(start.x + dx, start.y, start.z),
            yaw: None,
            pitch: None,
            on_ground: false,
        })
    };
    let confirm = |teleport_id| {
        h.send(LevelAction::PlayerAcceptTeleport {
            entity_id: 1,
            teleport_id,
        })
    };
    send(1.);
    level.tick().await;
    assert_eq!(level.entity_position(1), Some(start));
    confirm(1);
    send(0.25);
    send(0.5);
    level.tick().await;
    let accepted = level.entity_position(1).unwrap();
    assert_eq!(accepted.x, start.x + 0.5);
    send(129.5);
    send(0.75);
    level.tick().await;
    let correction = level
        .with_player(1, |p| p.pending_teleport_id)
        .flatten()
        .unwrap();
    assert_ne!(correction, 1);
    assert_eq!(level.entity_position(1), Some(accepted));
    confirm(1);
    send(1.);
    level.tick().await;
    assert_eq!(level.entity_position(1), Some(accepted));
    confirm(correction);
    send(0.75);
    level.tick().await;
    assert_eq!(level.entity_position(1).unwrap().x, start.x + 0.75);
}

// Default single-packet speed checks apply before collision queries.
// These are ordinary player and vehicle packets, never server teleports.
#[tokio::test]
async fn movement_query_boundary_and_vehicle_confirmation() {
    use zcraft::{entity::VehicleKind, world::DIM_OVERWORLD};
    for vehicle in [false, true] {
        let limit = if vehicle { 20. } else { 10. };
        for dx in [10., 11., 20., 21., 127., 128., 129.] {
            let (mut level, h) = make_level();
            let (_, _rx) = join_player(&h, 1, "Probe");
            level.tick().await;
            let from = Vec3::new(2.5, 80., 2.5);
            let to = Vec3::new(from.x + dx, from.y, from.z);
            level.set_entity_transform(1, from, None, None, false);
            let id = if vehicle {
                let boat = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, from);
                assert!(level.mount_vehicle(1, boat));
                let movement = || {
                    h.send(LevelAction::PlayerMoveVehicle {
                        entity_id: 1,
                        position: to,
                        yaw: 0.,
                        pitch: 0.,
                        on_ground: false,
                    })
                };
                h.send(LevelAction::PlayerInitialPositionSent { entity_id: 1 });
                movement();
                level.tick().await;
                assert_eq!(level.entity_position(boat).unwrap().x, from.x);
                h.send(LevelAction::PlayerAcceptTeleport {
                    entity_id: 1,
                    teleport_id: 1,
                });
                // Undo gravity from the waiting tick so the boundary is exact.
                level.set_entity_transform(boat, from, None, None, false);
                level.set_entity_velocity(boat, Vec3::ZERO);
                movement();
                boat
            } else {
                h.send(LevelAction::PlayerMove {
                    entity_id: 1,
                    position: to,
                    yaw: None,
                    pitch: None,
                    on_ground: false,
                });
                1
            };
            level.tick().await;
            assert_eq!(
                level.entity_position(id).unwrap().x,
                if dx <= limit { to.x } else { from.x },
                "vehicle={vehicle} dx={dx}"
            );
            let pending = level.with_player(1, |p| p.pending_teleport_id).flatten();
            assert_eq!(pending.is_some(), !vehicle && dx > limit);
        }
    }
}

#[tokio::test]
async fn movement_speed_accounts_for_gliding_velocity_and_tick_origin() {
    // Several client ticks can arrive during one server tick.
    for (gliding, velocity, steps, accepted) in [
        (false, 0., vec![10., 20.], 20.),
        (false, 0., vec![10., 20.01], 10.),
        (false, 0., vec![9., 18., 27., 36., 45., 54.], 45.),
        (false, 0., vec![10., -10.1], 10.),
        (true, 0., vec![17.], 17.),
        (true, 0., vec![18.], 0.),
        (false, 6., vec![11.], 11.),
        (false, 6., vec![12.], 0.),
    ] {
        let (mut level, h) = make_level();
        let (_, _rx) = join_player(&h, 1, "Flier");
        level.tick().await;
        level.set_entity_transform(1, Vec3::new(0., 80., 0.), None, None, false);
        level.set_entity_velocity(1, Vec3::new(velocity, 0., 0.));
        if gliding {
            level.with_player_mut(1, |p| {
                p.inventory
                    .set(6, ItemStack::from_name("minecraft:elytra", 1).unwrap())
            });
            h.send(LevelAction::PlayerCommandState {
                entity_id: 1,
                action: 6,
                data: 0,
            });
        }
        for &x in &steps {
            h.send(LevelAction::PlayerMove {
                entity_id: 1,
                position: Vec3::new(x, 80., 0.),
                yaw: None,
                pitch: None,
                on_ground: false,
            });
        }
        level.tick().await;
        assert_eq!(
            level.entity_position(1).unwrap().x,
            accepted,
            "{steps:?}, gliding={gliding} velocity={velocity}"
        );
    }
}

#[tokio::test]
async fn movement_distinguishes_edge_noise_existing_overlap_and_new_shapes() {
    let (mut level, h) = make_level();
    let (_, _rx) = join_player(&h, 1, "Edges");
    level.tick().await;
    level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    let slab = GameRegistries::global()
        .block_state_id("minecraft:stone_slab")
        .unwrap();
    level.set_world_block(BlockPos::new(5, -48, 4), stone).await;
    level.set_world_block(BlockPos::new(6, -48, 4), stone).await;
    level.set_world_block(BlockPos::new(3, -48, 4), slab).await;
    let go = |x, y| {
        h.send(LevelAction::PlayerMove {
            entity_id: 1,
            position: Vec3::new(x, y, 4.5),
            yaw: None,
            pitch: None,
            on_ground: true,
        })
    };
    level.set_entity_transform(1, Vec3::new(2.5, -48., 4.5), None, None, true);
    // Landing on the slab and stepping back down onto the floor.
    for (x, y) in [(3.5, -47.5), (4.5, -48.), (4.700001, -48.)] {
        go(x, y);
        level.tick().await;
        assert_eq!(level.entity_position(1), Some(Vec3::new(x, y, 4.5)));
        assert!(level.entity_transform(1).unwrap().on_ground);
    }
    // A block placed over the player must not trap them.
    level.set_entity_transform(1, Vec3::new(5.5, -48., 4.5), None, None, true);
    go(5.2, -48.);
    level.tick().await;
    assert_eq!(level.entity_position(1).unwrap().x, 5.2);
    go(4.5, -48.);
    level.tick().await;
    assert_eq!(level.entity_position(1).unwrap().x, 4.5);
    // A new overlap is rejected even below the horizontal residual threshold.
    go(4.71, -48.);
    level.tick().await;
    assert_eq!(level.entity_position(1).unwrap().x, 4.5);
    assert!(
        level
            .with_player(1, |p| p.pending_teleport_id.is_some())
            .unwrap()
    );
}

#[tokio::test]
async fn unloaded_chunk_policy_checks_margin_without_loading_or_blocking_tp() {
    use zcraft::{core::ChunkPos, world::DIM_OVERWORLD};
    // Use a remote chunk outside the join loader's view, including negative coordinates.
    for (origin, sign) in [(100, 1.), (-101, -1.)] {
        let (mut level, h) = make_level();
        let (_, _rx) = join_player(&h, 1, "Scout");
        level.tick().await;
        level.ops.insert("scout".into());
        let here = ChunkPos::new(origin, 0);
        let next = ChunkPos::new(origin + sign as i32, 0);
        level.chunks.get_or_load_chunk(here).await.unwrap();
        level
            .dimensions
            .get_mut(DIM_OVERWORLD)
            .unwrap()
            .runtime
            .prevent_moving_into_unloaded_chunks = true;
        let x = f64::from(origin * 16) + 8.;
        let start = Vec3::new(x, 80., 8.);
        level.set_entity_transform(1, start, None, None, false);
        let go = |position| {
            h.send(LevelAction::PlayerMove {
                entity_id: 1,
                position,
                yaw: None,
                pitch: None,
                on_ground: false,
            })
        };
        // Feet remain within the loaded chunk, but the expanded box reaches its neighbour.
        let target = Vec3::new(x + sign * 4.7, 80., 8.);
        go(target);
        level.tick().await;
        assert_eq!(level.entity_position(1), Some(start));
        assert!(level.chunks.get_loaded_sync(next).is_none());
        let teleport_id = level
            .with_player(1, |p| p.pending_teleport_id)
            .flatten()
            .unwrap();
        h.send(LevelAction::PlayerAcceptTeleport {
            entity_id: 1,
            teleport_id,
        });
        level.chunks.get_or_load_chunk(next).await.unwrap();
        go(target);
        level.tick().await;
        assert_eq!(level.entity_position(1), Some(target));
        execute_command(&mut level, 1, "tp 5000 90 8").await;
        assert_eq!(level.entity_position(1), Some(Vec3::new(5000.5, 90., 8.5)));
    }
}

#[tokio::test]
async fn unloaded_chunk_policy_checks_both_vehicle_and_passenger() {
    use zcraft::{core::ChunkPos, entity::VehicleKind, world::DIM_OVERWORLD};
    for rider_at_edge in [true, false] {
        let (mut level, h) = make_level();
        let (_, _rx) = join_player(&h, 1, "Rider");
        level.tick().await;
        level
            .chunks
            .get_or_load_chunk(ChunkPos::new(100, 0))
            .await
            .unwrap();
        level
            .dimensions
            .get_mut(DIM_OVERWORLD)
            .unwrap()
            .runtime
            .prevent_moving_into_unloaded_chunks = true;
        let start = Vec3::new(1608., 80., 8.);
        let boat = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, start);
        assert!(level.mount_vehicle(1, boat));
        if rider_at_edge {
            level.set_entity_transform(1, Vec3::new(1613., 80., 8.), None, None, false);
        }
        // At x=1612.5 only the hull margin reaches chunk 101.
        let x = if rider_at_edge { 1609. } else { 1612.5 };
        h.send(LevelAction::PlayerMoveVehicle {
            entity_id: 1,
            position: Vec3::new(x, 80., 8.),
            yaw: 0.,
            pitch: 0.,
            on_ground: false,
        });
        level.tick().await;
        assert_eq!(level.entity_position(boat).unwrap().x, start.x);
        assert!(
            level
                .chunks
                .get_loaded_sync(ChunkPos::new(101, 0))
                .is_none()
        );
    }
}

// Replay the same two inputs as the Paper boat probe, through the level action queue.
#[tokio::test]
async fn boat_corrects_only_the_second_move_to_last_accepted_position() {
    use zcraft::{
        entity::VehicleKind,
        protocol::{PacketReader, packets::ids},
        world::DIM_OVERWORLD,
    };
    let (mut level, h) = make_level();
    let (_, mut rx) = join_player(&h, 1, "BoatProbe");
    level.tick().await;
    let boat = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, Vec3::new(27.5, -42., 2.5));
    assert!(level.mount_vehicle(1, boat));
    let accepted = Vec3::new(47.5, -42., 2.5);
    for x in [47.5, 68.5] {
        h.send(LevelAction::PlayerMoveVehicle {
            entity_id: 1,
            position: Vec3::new(x, -42., 2.5),
            yaw: 0.,
            pitch: 0.,
            on_ground: false,
        });
        level.tick().await;
        let mut corrections = Vec::new();
        while let Ok(pkt) = rx.try_recv() {
            if pkt.id == ids::PLAY_CB_MOVE_VEHICLE {
                corrections.push(PacketReader::new(&pkt.body).read_vec3().unwrap());
            }
        }
        assert_eq!(corrections, if x == 47.5 { vec![] } else { vec![accepted] });
        assert_eq!(level.entity_position(boat), Some(accepted));
        assert_eq!(level.entity_position(1), Some(accepted));
    }
}

#[tokio::test]
async fn gliding_checks_start_and_continuation_separately() {
    use zcraft::{
        entity::{ActiveEffect, VehicleKind},
        world::DIM_OVERWORLD,
    };
    let (mut level, h) = make_level();
    let (_, _rx) = join_player(&h, 1, "Glider");
    level.tick().await;
    let pos = Vec3::new(8.5, -47.9, 8.5);
    level.set_entity_transform(1, pos, None, None, false);
    let chunk = level
        .chunks
        .get_or_load_chunk(pos.block_pos().chunk_pos())
        .await
        .unwrap();
    let set_block = |name| {
        let state = GameRegistries::global().block_state_id(name).unwrap();
        chunk.write().unwrap().set_block(8, -48, 8, state);
    };
    let equip = |level: &mut ServerLevel| {
        level.with_player_mut(1, |p| {
            p.inventory
                .set(6, ItemStack::from_name("minecraft:elytra", 1).unwrap())
        });
    };
    let start = || {
        h.send(LevelAction::PlayerCommandState {
            entity_id: 1,
            action: 6,
            data: 0,
        })
    };
    let gliding = |level: &ServerLevel| level.with_player(1, |p| p.fall_flying).unwrap();
    equip(&mut level);
    for liquid in ["minecraft:water", "minecraft:lava"] {
        set_block(liquid);
        start();
        level.tick().await;
        assert!(!gliding(&level), "{liquid}");
    }
    set_block("minecraft:air");
    start();
    level.tick().await;
    assert!(gliding(&level));
    start();
    level.tick().await;
    assert!(!gliding(&level), "repeated start");
    start();
    level.tick().await;
    assert!(gliding(&level));
    level.with_player_mut(1, |p| p.inventory.set(6, ItemStack::empty()));
    level.tick().await;
    assert!(!gliding(&level), "unequipped");
    equip(&mut level);
    start();
    level.tick().await;
    assert!(gliding(&level));
    level.with_player_mut(1, |p| {
        p.effects
            .push(ActiveEffect::from_name("minecraft:levitation", 40, 0).unwrap())
    });
    level.tick().await;
    assert!(!gliding(&level), "levitation");
    level.with_player_mut(1, |p| p.effects.clear());
    let boat = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, pos);
    assert!(level.mount_vehicle(1, boat));
    start();
    level.tick().await;
    assert!(!gliding(&level), "passenger");
}

#[tokio::test]
async fn flying_modes_distinguish_destination_collisions_from_speed_checks() {
    use GameMode::*;
    for (mode, target, expected) in [
        (Survival, 10.5, 0.5),
        (Adventure, 10.5, 0.5),
        (Creative, 5.5, 0.5),
        (Creative, 10.5, 10.5),
        (Spectator, 5.5, 5.5),
    ] {
        let (mut level, h) = make_level();
        let (_, _rx) = join_player(&h, 1, "Modes");
        level.tick().await;
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        for y in -42..=-40 {
            level.set_world_block(BlockPos::new(5, y, 0), stone).await;
        }
        level.with_player_mut(1, |p| {
            p.game_mode = mode;
            p.flying = matches!(mode, Creative | Spectator);
        });
        level.set_entity_transform(1, Vec3::new(0.5, -42., 0.5), None, None, false);
        let go = |x| {
            h.send(LevelAction::PlayerMove {
                entity_id: 1,
                position: Vec3::new(x, -42., 0.5),
                yaw: None,
                pitch: None,
                on_ground: false,
            })
        };
        go(target);
        level.tick().await;
        assert_eq!(level.entity_position(1).unwrap().x, expected, "{mode:?}");
        if expected == target {
            go(target + 11.);
            level.tick().await;
            assert_eq!(level.entity_position(1).unwrap().x, expected, "{mode:?}");
        }
        assert!(
            level
                .with_player(1, |p| p.pending_teleport_id)
                .flatten()
                .is_some()
        );
    }
}

#[tokio::test]
async fn movement_rules_only_exempt_the_relevant_speed_checks() {
    use zcraft::world::DIM_OVERWORLD;
    for (disable_player, disable_elytra, gliding, dx, accepted) in [
        (false, true, false, 20., false),
        (false, true, true, 20., true),
        (true, false, true, 20., true),
        (true, false, false, 20., true),
        (true, true, false, 129., false),
    ] {
        let (mut level, h) = make_level();
        let (_, _rx) = join_player(&h, 1, "Rules");
        level.tick().await;
        let runtime = &mut level.dimensions.get_mut(DIM_OVERWORLD).unwrap().runtime;
        runtime.disable_player_movement_check = disable_player;
        runtime.disable_elytra_movement_check = disable_elytra;
        level.set_entity_transform(1, Vec3::new(5.5, -42., 0.5), None, None, false);
        level.with_player_mut(1, |p| {
            p.game_mode = if gliding {
                GameMode::Survival
            } else {
                GameMode::Spectator
            };
            p.flying = !gliding;
            p.inventory
                .set(6, ItemStack::from_name("minecraft:elytra", 1).unwrap());
        });
        if gliding {
            h.send(LevelAction::PlayerCommandState {
                entity_id: 1,
                action: 6,
                data: 0,
            });
        }
        h.send(LevelAction::PlayerMove {
            entity_id: 1,
            position: Vec3::new(5.5 + dx, -42., 0.5),
            yaw: None,
            pitch: None,
            on_ground: false,
        });
        level.tick().await;
        assert_eq!(
            level.entity_position(1).unwrap().x,
            if accepted { 5.5 + dx } else { 5.5 }
        );
    }
}

#[tokio::test]
async fn teleport_moves_the_player_ticket_before_ack_and_without_a_sweep() {
    use zcraft::{
        core::ChunkPos,
        world::{ChunkLoadLevel, DIM_OVERWORLD},
    };
    let (mut level, h) = make_level();
    let (_, _rx) = join_player(&h, 1, "Tickets");
    level.tick().await;
    level.ops.insert("tickets".into());
    let mut previous = level.with_player(1, |p| p.current_chunk).unwrap();
    let load = |level: &mut ServerLevel, pos| {
        level
            .dimensions
            .get_mut(DIM_OVERWORLD)
            .unwrap()
            .runtime
            .tickets
            .level_of(pos)
    };
    assert_eq!(load(&mut level, previous), ChunkLoadLevel::EntityTicking);
    for chunk_x in [256, -256] {
        let target = ChunkPos::new(chunk_x, 0);
        assert!(!level.chunks.is_loaded_sync(target));
        execute_command(&mut level, 1, &format!("tp {} 80 8", chunk_x * 16 + 8)).await;
        assert_eq!(load(&mut level, previous), ChunkLoadLevel::Unloaded);
        assert_eq!(load(&mut level, target), ChunkLoadLevel::EntityTicking);
        assert_eq!(
            load(&mut level, ChunkPos::new(128, 0)),
            ChunkLoadLevel::Unloaded
        );
        assert!(
            level
                .with_player(1, |p| p.pending_teleport_id)
                .flatten()
                .is_some()
        );
        previous = target;
    }
    h.send(LevelAction::PlayerLeave { entity_id: 1 });
    level.tick().await;
    assert_eq!(load(&mut level, previous), ChunkLoadLevel::Unloaded);
}

#[tokio::test]
async fn remote_command_sends_position_before_streaming_the_destination() {
    use zcraft::{
        core::ChunkPos,
        protocol::{PacketReader, packets::ids},
    };
    let (mut level, h) = make_level();
    let (_, mut rx) = join_player(&h, 1, "Remote");
    level.tick().await;
    level.ops.insert("remote".into());
    assert!(!level.chunks.is_loaded_sync(ChunkPos::new(256, 0)));
    execute_command(&mut level, 1, "tp 4104 80 8").await;
    let mut positioned = false;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            while let Ok(packet) = rx.try_recv() {
                let mut r = PacketReader::new(&packet.body);
                match packet.id {
                    ids::PLAY_CB_PLAYER_POSITION => {
                        let teleport_id = r.read_varint().unwrap();
                        assert_eq!(r.read_vec3().unwrap(), Vec3::new(4104.5, 80., 8.5));
                        positioned = true;
                        h.send(LevelAction::PlayerAcceptTeleport {
                            entity_id: 1,
                            teleport_id,
                        });
                    }
                    ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT => {
                        if (r.read_i32().unwrap(), r.read_i32().unwrap()) == (256, 0) {
                            assert!(positioned);
                            return;
                        }
                    }
                    ids::PLAY_CB_CHUNK_BATCH_FINISHED => {
                        h.send(LevelAction::PlayerChunkBatchReceived {
                            entity_id: 1,
                            desired_chunks_per_tick: 10.,
                        })
                    }
                    _ => {}
                }
            }
            level.tick().await;
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("destination chunk never arrived");
}

#[tokio::test]
async fn custom_ability_speeds_drive_packets_and_player_and_boat_limits() {
    use zcraft::{
        entity::{AbilitySpeeds, VehicleKind},
        protocol::{PacketReader, packets::ids},
        world::DIM_OVERWORLD,
    };
    for (flying, boat, limit) in [
        (false, false, 15.),
        (true, false, 25.),
        (false, true, 30.),
        (true, true, 50.),
    ] {
        for dx in [limit, limit + 0.01] {
            let (mut level, h) = make_level();
            let (_, mut rx) = join_player(&h, 1, "Speed");
            level.tick().await;
            level.ops.insert("speed".into());
            level.with_player_mut(1, |p| {
                p.ability_speeds = AbilitySpeeds {
                    walk: 0.15,
                    fly: 0.125,
                }
            });
            while rx.try_recv().is_ok() {}
            execute_command(&mut level, 1, "gamemode creative").await;
            let packet = std::iter::from_fn(|| rx.try_recv().ok())
                .find(|p| p.id == ids::PLAY_CB_PLAYER_ABILITIES)
                .unwrap();
            let mut reader = PacketReader::new(&packet.body);
            reader.read_u8().unwrap();
            assert_eq!(reader.read_f32().unwrap(), 0.125);
            assert_eq!(reader.read_f32().unwrap(), 0.15);
            let from = Vec3::new(0., 80., 0.);
            level.set_entity_transform(1, from, None, None, false);
            level.with_player_mut(1, |p| p.flying = flying);
            let position = Vec3::new(dx, 80., 0.);
            let subject = if boat {
                let id = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, from);
                assert!(level.mount_vehicle(1, id));
                h.send(LevelAction::PlayerMoveVehicle {
                    entity_id: 1,
                    position,
                    yaw: 0.,
                    pitch: 0.,
                    on_ground: false,
                });
                id
            } else {
                h.send(LevelAction::PlayerMove {
                    entity_id: 1,
                    position,
                    yaw: None,
                    pitch: None,
                    on_ground: false,
                });
                1
            };
            level.tick().await;
            assert_eq!(
                level.entity_position(subject).unwrap().x,
                if dx == limit { dx } else { 0. },
                "boat={boat}, flying={flying}, dx={dx}"
            );
        }
    }
}

#[tokio::test]
async fn mace_smash_grace_skips_only_path_error_and_expires() {
    for (fall, wait, x, accepted) in [
        (1.5, 0, 7.5, false),
        (1.51, 0, 7.5, true),
        (2., 0, 5.5, false),
        (2., 0, 11.5, false),
        (2., 38, 7.5, true),
        (2., 39, 7.5, false),
    ] {
        let (mut level, h) = make_level();
        let (_, _rx) = join_player(&h, 1, "Smash");
        level.tick().await;
        level.set_entity_transform(1, Vec3::new(0.5, -45., 0.5), None, None, false);
        level.with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory
                .set(36, ItemStack::from_name("minecraft:mace", 1).unwrap());
        });
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        level.set_world_block(BlockPos::new(5, -45, 0), stone).await;
        level.with_living_mut(1, |l| l.fall_distance = fall);
        let target = level
            .spawn_mob(MobKind::Pig, Vec3::new(0.5, -46., 1.5))
            .unwrap();
        h.send(LevelAction::PlayerAttack {
            attacker_id: 1,
            target_id: target,
        });
        level.tick().await;
        if fall > 1.5 {
            assert_eq!(level.entity_living(1).map(|l| l.fall_distance), Some(0.));
            assert_eq!(level.entity_velocity(1).unwrap().y, f64::from(0.01_f32));
        }
        for _ in 0..wait {
            level.tick().await;
        }
        h.send(LevelAction::PlayerMove {
            entity_id: 1,
            position: Vec3::new(x, -45., 0.5),
            yaw: None,
            pitch: None,
            on_ground: false,
        });
        level.tick().await;
        assert_eq!(
            level.entity_position(1).unwrap().x,
            if accepted { x } else { 0.5 },
            "fall={fall} wait={wait} x={x}"
        );
    }
}

#[tokio::test]
async fn player_support_depends_on_boots_and_descending_input() {
    for (block, boots, descending, supported) in [
        ("scaffolding", None, false, true),
        ("scaffolding", None, true, false),
        ("powder_snow", None, false, false),
        ("powder_snow", Some("minecraft:iron_boots"), false, false),
        ("powder_snow", Some("minecraft:leather_boots"), false, true),
        ("powder_snow", Some("minecraft:leather_boots"), true, false),
    ] {
        let (mut level, h) = make_level();
        let (_, _rx) = join_player(&h, 1, "Walker");
        level.tick().await;
        level.with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            if let Some(name) = boots {
                p.inventory.set(8, ItemStack::from_name(name, 1).unwrap());
            }
        });
        let state = GameRegistries::global()
            .block_state_id(&format!("minecraft:{block}"))
            .unwrap();
        level.set_world_block(BlockPos::new(3, -48, 3), state).await;
        level.set_entity_transform(1, Vec3::new(3.5, -46.8, 3.5), None, None, false);
        h.send(LevelAction::PlayerInput {
            entity_id: 1,
            flags: if descending { 0x20 } else { 0 },
        });
        h.send(LevelAction::PlayerMove {
            entity_id: 1,
            position: Vec3::new(3.5, -47., 3.5),
            yaw: None,
            pitch: None,
            on_ground: !supported,
        });
        level.tick().await;
        let tf = level.entity_transform(1).unwrap();
        assert_eq!(tf.position.y, -47.);
        assert_eq!(
            tf.on_ground, supported,
            "{block} {boots:?} descending={descending}"
        );
        if !supported {
            h.send(LevelAction::PlayerMove {
                entity_id: 1,
                position: Vec3::new(3.5, -47.8, 3.5),
                yaw: None,
                pitch: None,
                on_ground: false,
            });
            level.tick().await;
            assert_eq!(level.entity_position(1).unwrap().y, -47.8);
        }
    }
}

#[tokio::test]
async fn powder_snow_cushions_high_falls_only_on_its_supporting_surface() {
    for (x, height, cushioned) in [(3.5, f64::from(0.9_f32), true), (4.2, 1., false)] {
        let (mut level, h) = make_level();
        let (_, _rx) = join_player(&h, 1, "Landing");
        level.tick().await;
        level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
        for (bx, block) in [(3, "minecraft:powder_snow"), (4, "minecraft:stone")] {
            level
                .set_world_block(
                    BlockPos::new(bx, -48, 3),
                    GameRegistries::global().block_state_id(block).unwrap(),
                )
                .await;
        }
        level.set_entity_transform(1, Vec3::new(x, -46.8, 3.5), None, None, false);
        level.with_living_mut(1, |l| l.fall_distance = 8.);
        h.send(LevelAction::PlayerMove {
            entity_id: 1,
            position: Vec3::new(x, -48. + height, 3.5),
            yaw: None,
            pitch: None,
            on_ground: false,
        });
        level.tick().await;
        let tf = level.entity_transform(1).unwrap();
        assert_eq!(tf.position.y, -48. + height);
        assert!(tf.on_ground);
        let living = level.entity_living(1).unwrap();
        assert_eq!(living.fall_distance, 0.);
        assert_eq!(living.health == 20., cushioned);
    }
}

#[tokio::test]
async fn world_border_checks_new_contacts_but_allows_teleport_and_reentry() {
    const BORDER: f64 = 29_999_984.;
    for mode in [GameMode::Survival, GameMode::Creative, GameMode::Spectator] {
        let (mut level, h) = make_level();
        let (_, _rx) = join_player(&h, 1, "Border");
        level.tick().await;
        level.ops.insert("border".into());
        level.with_player_mut(1, |p| p.game_mode = mode);
        let start = Vec3::new(BORDER - 0.5, 80., 0.5);
        level.set_entity_transform(1, start, None, None, false);
        let go = |x| {
            h.send(LevelAction::PlayerMove {
                entity_id: 1,
                position: Vec3::new(x, 80., 0.5),
                yaw: None,
                pitch: None,
                on_ground: false,
            })
        };
        // Only the player's box crosses the border, by less than the moved-wrongly threshold.
        go(BORDER - 0.2);
        level.tick().await;
        let expected = if mode == GameMode::Spectator {
            BORDER - 0.2
        } else {
            start.x
        };
        assert_eq!(level.entity_position(1).unwrap().x, expected);
        execute_command(&mut level, 1, "tp 29999985.5 80 0.5").await;
        assert_eq!(level.entity_position(1).unwrap().x, BORDER + 1.5);
        let teleport_id = level
            .with_player(1, |p| p.pending_teleport_id)
            .flatten()
            .unwrap();
        h.send(LevelAction::PlayerAcceptTeleport {
            entity_id: 1,
            teleport_id,
        });
        go(start.x);
        level.tick().await;
        assert_eq!(level.entity_position(1).unwrap(), start);
    }
}

#[tokio::test]
async fn living_contacts_apply_landing_damage_once_for_client_driven_players() {
    for (block, sneaking, height, expected) in [
        ("minecraft:slime_block", false, 1., 20.),
        ("minecraft:slime_block", true, 1., 20.),
        ("minecraft:honey_block", false, 0.9375, 19.),
        ("minecraft:stone", false, 1., 15.),
    ] {
        let (mut level, h) = make_level();
        let (_, _rx) = join_player(&h, 1, "Landing");
        level.tick().await;
        level.with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.sneaking = sneaking;
        });
        level
            .set_world_block(
                BlockPos::new(3, -48, 3),
                GameRegistries::global().block_state_id(block).unwrap(),
            )
            .await;
        level.set_entity_transform(1, Vec3::new(3.5, -46.8, 3.5), None, None, false);
        level.with_living_mut(1, |l| l.fall_distance = 8.);
        let position = Vec3::new(3.5, -48. + height, 3.5);
        h.send(LevelAction::PlayerMove {
            entity_id: 1,
            position,
            yaw: None,
            pitch: None,
            on_ground: true,
        });
        level.tick().await;
        assert_eq!(
            level.entity_transform(1).unwrap().position,
            position,
            "{block}"
        );
        let stats = level.entity_living(1).unwrap();
        assert_eq!(stats.fall_distance, 0.);
        assert_eq!(stats.health, expected, "{block} sneak {sneaking}");
        // The client supplies the rebound. Crouching stays put and repeated
        // ground packets must not apply a second landing.
        let rebound = block == "minecraft:slime_block" && !sneaking;
        let next = if rebound {
            Vec3::new(3.5, position.y + 0.43878912, 3.5)
        } else {
            position
        };
        h.send(LevelAction::PlayerMove {
            entity_id: 1,
            position: next,
            yaw: None,
            pitch: None,
            on_ground: !rebound,
        });
        level.tick().await;
        let tf = level.entity_transform(1).unwrap();
        assert_eq!(tf.position, next);
        assert_eq!(tf.on_ground, !rebound);
        assert_eq!(level.entity_living(1).unwrap().health, expected);
    }
}

#[tokio::test]
async fn movement_effects_expire_on_mobs_without_double_moving_players() {
    let (mut level, h) = make_level();
    let (_, _rx) = join_player(&h, 1, "Floating");
    level.tick().await;
    let start = Vec3::new(4.5, -43., 4.5);
    level
        .chunks
        .get_or_load_chunk(start.block_pos().chunk_pos())
        .await
        .unwrap();
    level.set_entity_transform(1, Vec3::new(7.5, -43., 4.5), None, None, false);
    let pig = level.spawn_mob(MobKind::Pig, start).unwrap();
    level.set_entity_transform(pig, start, None, None, false);
    level.set_entity_velocity(pig, Vec3::ZERO);
    level.apply_effect(pig, "minecraft:levitation", 2, 1);
    level.tick().await;
    assert!(
        (level.entity_velocity(pig).unwrap().y - 0.0196).abs() < 1e-6,
        "{:?}",
        level.entity_velocity(pig)
    );
    level.tick().await;
    assert!(level.entity_velocity(pig).unwrap().y < 0.);
    level.apply_effect(pig, "minecraft:slow_falling", 40, 0);
    level.set_entity_velocity(pig, Vec3::new(0., -0.1, 0.));
    level.tick().await;
    assert!((level.entity_velocity(pig).unwrap().y + 0.1078).abs() < 1e-6);
    level.clear_effects(pig);
    level.tick().await;
    assert!(level.entity_velocity(pig).unwrap().y < -0.17);
    for effect in ["minecraft:slow_falling", "minecraft:levitation"] {
        let at = Vec3::new(7.5, -43., 4.5);
        level.set_entity_transform(1, at, None, None, false);
        level.with_living_mut(1, |l| l.fall_distance = 7.);
        level.apply_effect(1, effect, 20, 0);
        let next = Vec3::new(at.x, at.y - 0.1, at.z);
        h.send(LevelAction::PlayerMove {
            entity_id: 1,
            position: next,
            yaw: None,
            pitch: None,
            on_ground: false,
        });
        level.tick().await;
        assert_eq!(level.entity_position(1), Some(next));
        assert_eq!(level.entity_living(1).unwrap().fall_distance, 0.);
        level.remove_effect(1, effect);
    }
}

#[tokio::test]
async fn explosion_impulses_are_personal_and_range_limited() {
    use zcraft::protocol::packets::ids;
    use zcraft::world::DIM_OVERWORLD;
    let (mut level, h) = make_level();
    let mut receivers = Vec::new();
    for id in 1..=6 {
        receivers.push(join_player(&h, id, &format!("Blast{id}")).1);
    }
    level.tick().await;
    let center = Vec3::new(8., 80., 8.);
    for (id, dx) in [(1, -3.), (2, 3.), (3, 4.5), (4, 64.), (5, 2.), (6, 1.)] {
        level.set_entity_transform(id, Vec3::new(8. + dx, 80., 8.), None, None, false);
        level.set_entity_velocity(id, Vec3::ZERO);
        level.with_player_mut(id, |p| {
            p.game_mode = match id {
                5 => GameMode::Spectator,
                6 => GameMode::Creative,
                _ => GameMode::Survival,
            };
            p.flying = id == 6;
            if id == 2 {
                let mut boots = ItemStack::from_name("minecraft:diamond_boots", 1).unwrap();
                let ench = zcraft::core::GameplayTables::global()
                    .enchantment_id("minecraft:blast_protection")
                    .unwrap();
                boots.components_mut().enchantments.push((ench as u16, 4));
                p.inventory.set(8, boots);
            }
        });
    }
    level
        .trigger_explosion(DIM_OVERWORLD, Some(1), center, 2., false)
        .await;
    assert!(level.entity_health(1).unwrap() < 20.);
    // Protection IV contributes 8 EPF on top of the boots' armor.
    assert!(level.entity_health(2).unwrap() > 16.);
    for (index, rx) in receivers.iter_mut().enumerate() {
        let packets = std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|p| p.id == ids::PLAY_CB_EXPLODE)
            .collect::<Vec<_>>();
        if index == 3 {
            assert!(packets.is_empty());
            continue;
        }
        assert_eq!(packets.len(), 1);
        let bytes = &packets[0].body;
        if index >= 2 {
            assert_eq!(bytes[32], 0);
            continue;
        }
        assert_eq!(bytes[32], 1);
        let read = |offset| f64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap());
        let v = Vec3::new(read(33), read(41), read(49));
        assert_eq!(v, level.entity_velocity(index as i32 + 1).unwrap());
        assert_eq!(v.x < 0., index == 0);
        assert!(v.y > 0. && v.z == 0.);
        let expected = if index == 0 { 0.25 } else { 0.1 };
        assert!((v.length_squared().sqrt() - expected).abs() < 1e-6);
    }
}

#[tokio::test]
async fn explosion_uses_intact_cover_and_adds_to_mob_motion() {
    use zcraft::world::DIM_OVERWORLD;
    let (mut level, _h) = make_level();
    let center = Vec3::new(8.5, 80., 8.5);
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for y in 79..=81 {
        for z in 7..=9 {
            level.set_world_block(BlockPos::new(9, y, z), stone).await;
        }
    }
    let behind = level
        .spawn_mob(MobKind::Pig, Vec3::new(11.5, 80., 8.5))
        .unwrap();
    let open = level
        .spawn_mob(MobKind::Pig, Vec3::new(5.5, 80., 8.5))
        .unwrap();
    let initial = Vec3::new(0.1, 0.1, 0.);
    for id in [behind, open] {
        level.set_entity_velocity(id, initial);
    }
    level
        .trigger_explosion(DIM_OVERWORLD, None, center, 2., true)
        .await;
    assert_eq!(level.get_world_block(BlockPos::new(9, 80, 8)).await, 0);
    assert_eq!(level.entity_velocity(behind), Some(initial));
    let v = level.entity_velocity(open).unwrap();
    assert!(v.x < 0. && v.y > initial.y);
    assert!((v.distance_squared(initial).sqrt() - 0.25).abs() < 1e-6);
    assert!(level.entity_health(open).unwrap() < level.entity_health(behind).unwrap());
}

#[tokio::test]
async fn cancelled_explosion_damage_suppresses_impulse_but_immunity_does_not() {
    use zcraft::api::{DamageKind, EntityDamageEvent, EventPriority};
    let (mut level, _h) = make_level();
    let pos = Vec3::new(8., 90., 8.);
    let a = level.spawn_mob(MobKind::Pig, pos).unwrap();
    let b = level.spawn_mob(MobKind::Pig, pos).unwrap();
    level.with_living_mut(b, |l| l.invulnerable_ticks = 10);
    level
        .events
        .register::<EntityDamageEvent, _>(EventPriority::Normal, false, move |ev| {
            if ev.kind == DamageKind::Explosion && ev.victim_id == a {
                ev.cancelled = true;
            }
        });
    level
        .trigger_explosion(
            zcraft::world::DIM_OVERWORLD,
            None,
            Vec3::new(5., 90., 8.),
            2.,
            false,
        )
        .await;
    assert_eq!(level.entity_health(a), level.entity_health(b));
    assert_eq!(level.entity_velocity(a), Some(Vec3::ZERO));
    assert!(level.entity_velocity(b).unwrap().x > 0.);
}

#[tokio::test]
async fn returning_arrow_can_hit_its_owner_after_clearing_the_launch_area() {
    use zcraft::entity::ProjectileKind;
    use zcraft::world::DIM_OVERWORLD;
    let (mut level, _h) = make_level();
    let owner = level
        .spawn_mob(MobKind::Zombie, Vec3::new(1., 80., 0.))
        .unwrap();
    let arrow = level
        .spawn_projectile_in(
            DIM_OVERWORLD,
            owner,
            ProjectileKind::Arrow,
            Vec3::new(1., 81., 0.),
            Vec3::new(3., 0., 0.),
        )
        .unwrap();
    let hp = level.entity_health(owner).unwrap();
    for _ in 0..2 {
        level.tick_projectiles().await;
    }
    assert_eq!(level.entity_health(owner), Some(hp));
    level.set_entity_velocity(arrow, Vec3::new(-7., 0., 0.));
    level.tick_projectiles().await;
    assert!(!level.has_entity(arrow));
    assert!(level.entity_health(owner).unwrap() < hp);
}
