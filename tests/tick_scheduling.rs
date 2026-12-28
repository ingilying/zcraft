//! End-to-end integration tests for game tick scheduling (Tasks 1–10 in `docs/TICK_SCHEDULING_PLAN.md`).

use std::sync::Arc;
use std::sync::atomic::AtomicI32;
use std::time::{Duration, Instant};

use tokio::sync::watch;
use uuid::Uuid;

use zcraft::core::{BlockPos, BlockStateTable, ChunkPos, GameRegistries, Vec3};
use zcraft::entity::ItemStack;
use zcraft::protocol::packets::ids;
use zcraft::server::level::{
    BlockEvent, EMPTY_DIMENSION_PAUSE_TICKS, LevelAction, outbound_channel,
};
use zcraft::server::{ServerLevel, TickMetrics, TickScheduler};
use zcraft::world::{
    ChunkManager, DIM_OVERWORLD, LevelData, SuperflatGenerator, TickKind, TickPriority,
};

fn make_in_memory_level() -> (ServerLevel, zcraft::server::LevelHandle) {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let metrics = Arc::new(TickMetrics::default());
    let next_id = Arc::new(AtomicI32::new(100));
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    ServerLevel::new(chunks, metrics, next_id, shutdown_tx)
}

#[test]
fn scheduler_catchup_and_skip_boundaries() {
    let t0 = Instant::now();
    let mut sched = TickScheduler::with_config(t0, Duration::from_millis(50), 5);

    // 1..=5 ticks behind: catches up without skipping.
    let step_5 = sched.begin_tick(t0 + Duration::from_millis(250));
    assert_eq!(step_5.skipped_ticks, 0);
    assert_eq!(sched.next_deadline(), t0 + Duration::from_millis(50));
    assert!(!sched.have_time_at(t0 + Duration::from_millis(250)));

    // >5 ticks behind (251ms behind next_deadline): fast-forwards and reports skipped ticks.
    let now_over = t0 + Duration::from_millis(301); // 251ms behind t0 + 50ms
    let step_skip = sched.begin_tick(now_over);
    assert!(step_skip.skipped_ticks >= 5);
    assert_eq!(sched.next_deadline(), now_over + Duration::from_millis(50));
    assert!(sched.have_time_at(now_over + Duration::from_millis(10)));
}

#[tokio::test]
async fn fluid_tick_flood_does_not_starve_redstone_and_unloaded_chunks_do_not_tick() {
    let (mut level, _handle) = make_in_memory_level();
    // Ensure chunk (0, 0) is loaded.
    let _ = level
        .chunks
        .get_or_load_chunk(ChunkPos::new(0, 0))
        .await
        .unwrap();

    // Place a redstone lamp + redstone block next to it in chunk (0, 0), and schedule a redstone tick.
    let lamp_pos = BlockPos::new(4, -50, 4);
    let power_pos = BlockPos::new(5, -50, 4);
    let lamp_off = BlockStateTable::global()
        .state_id(
            "minecraft:redstone_lamp",
            &[("lit".to_owned(), "false".to_owned())],
        )
        .expect("redstone_lamp state");
    let redstone_block = GameRegistries::global()
        .block_state_id("minecraft:redstone_block")
        .expect("redstone_block state");
    level
        .set_world_block_in(DIM_OVERWORLD, lamp_pos, lamp_off)
        .await;
    level
        .set_world_block_in(DIM_OVERWORLD, power_pos, redstone_block)
        .await;

    // Inject >500 fluid ticks into fluid_ticks queue on the same tick.
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .expect("water state");
    {
        let dim = level.dimensions.get_mut(DIM_OVERWORLD).unwrap();
        for i in 0..600 {
            let x = i % 16;
            let z = (i / 16) % 16;
            let y = -45 + (i / 256);
            dim.runtime.fluid_ticks.schedule(
                BlockPos::new(x, y, z),
                TickKind::Fluid,
                0,
                1,
                TickPriority::High,
            );
        }
        // Schedule a redstone tick in loaded chunk (0, 0) AND one in an unloaded chunk (50, 50).
        dim.runtime
            .block_ticks
            .schedule(lamp_pos, TickKind::Redstone, 0, 1, TickPriority::Normal);
        dim.runtime.block_ticks.schedule(
            BlockPos::new(805, 64, 805),
            TickKind::Redstone,
            0,
            1,
            TickPriority::ExtremelyHigh,
        );
    }
    let _ = water;

    // Execute 1 tick: redstone in loaded chunk runs despite 600 fluid ticks; unloaded chunk stays queued.
    level.tick().await;

    let lamp_after = level.get_world_block_sync(DIM_OVERWORLD, lamp_pos);
    let lit = BlockStateTable::global()
        .properties(lamp_after)
        .into_iter()
        .any(|(k, v)| k == "lit" && v == "true");
    assert!(
        lit,
        "redstone lamp must activate on the same tick despite 600 queued fluid ticks"
    );

    let dim = level.dimensions.get(DIM_OVERWORLD).unwrap();
    assert_eq!(
        dim.runtime.block_ticks.chunk_len(ChunkPos::new(50, 50)),
        1,
        "scheduled tick in unloaded chunk must not be executed"
    );
}

#[tokio::test]
async fn entities_tick_before_block_entities_in_same_tick() {
    let (mut level, handle) = make_in_memory_level();
    let _ = level
        .chunks
        .get_or_load_chunk(ChunkPos::new(0, 0))
        .await
        .unwrap();

    // Join a nearby player so EAR keeps the dropped item active.
    let (tx, _rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::new_v4(),
        name: "Observer".into(),
        properties: Vec::new(),
        view_distance: 2,
        tx,
    });
    level.tick().await;
    level.handle_player_move(1, Vec3::new(6.0, -50.0, 6.0), None, None, true);

    // Place a solid stone floor at (2, -51, 2) and an unpowered oak pressure plate at (2, -50, 2).
    let floor_pos = BlockPos::new(2, -51, 2);
    let plate_pos = BlockPos::new(2, -50, 2);
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .expect("stone");
    let plate_off = BlockStateTable::global()
        .state_id(
            "minecraft:oak_pressure_plate",
            &[("powered".to_owned(), "false".to_owned())],
        )
        .expect("oak_pressure_plate state");
    level
        .set_world_block_in(DIM_OVERWORLD, floor_pos, stone)
        .await;
    level
        .set_world_block_in(DIM_OVERWORLD, plate_pos, plate_off)
        .await;

    // Spawn a dropped item just ABOVE the pressure plate's block cell (y = -48.9) with downward
    // velocity so during Phase 6 (`tick_item_entities`), it moves into `plate_pos` (y in [-50, -49)),
    // and then during Phase 7 (`tick_pressure_plates`) of the SAME tick, the plate powers on!
    let stack = ItemStack::from_name("minecraft:diamond", 1).unwrap();
    let item_id = level
        .spawn_item_entity_in(DIM_OVERWORLD, stack, Vec3::new(2.5, -48.9, 2.5), 0)
        .expect("spawned item entity");
    level.set_entity_velocity(item_id, Vec3::new(0.0, -0.5, 0.0));

    // Single tick: entity falls onto plate in Phase 6 -> pressure plate activates in Phase 7.
    level.tick().await;

    let plate_after = level.get_world_block_sync(DIM_OVERWORLD, plate_pos);
    let powered = BlockStateTable::global()
        .properties(plate_after)
        .into_iter()
        .any(|(k, v)| k == "powered" && v == "true");
    assert!(
        powered,
        "pressure plate must power on in the same tick as the item lands on it (Phase 6 before Phase 7)"
    );
}

#[tokio::test]
async fn periodic_time_sync_broadcasts_every_20_ticks() {
    let (mut level, handle) = make_in_memory_level();
    let (tx, mut rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::new_v4(),
        name: "ClockWatcher".into(),
        properties: Vec::new(),
        view_distance: 2,
        tx,
    });

    // Tick 1 processes PlayerJoin (which sends initial SET_TIME); drain initial join packets.
    level.tick().await;
    while rx.try_recv().is_ok() {}

    // Run ticks 2..=19: no periodic SET_TIME yet.
    for _ in 2..=19 {
        level.tick().await;
    }
    let mut time_packets_before_20 = 0;
    while let Ok(pkt) = rx.try_recv() {
        if pkt.id == ids::PLAY_CB_SET_TIME {
            time_packets_before_20 += 1;
        }
    }
    assert_eq!(time_packets_before_20, 0);

    // Tick 20: periodic SET_TIME must be broadcast.
    level.tick().await;
    let mut time_packets_at_20 = 0;
    while let Ok(pkt) = rx.try_recv() {
        if pkt.id == ids::PLAY_CB_SET_TIME {
            time_packets_at_20 += 1;
        }
    }
    assert_eq!(
        time_packets_at_20, 1,
        "online player must receive PLAY_CB_SET_TIME on tick 20"
    );
}

#[tokio::test]
async fn autosave_persists_dirty_chunks_players_and_level_dat() {
    let tmp_dir = std::env::temp_dir().join(format!("zcraft_autosave_{}", Uuid::new_v4().simple()));
    let region_dir = tmp_dir.join("region");
    let player_dir = tmp_dir.join("playerdata");
    let level_dat_path = tmp_dir.join("level.dat");

    let chunks = Arc::new(
        ChunkManager::with_region_dir(region_dir.clone(), Arc::new(SuperflatGenerator::default()))
            .expect("create persistent ChunkManager"),
    );
    let metrics = Arc::new(TickMetrics::default());
    let next_id = Arc::new(AtomicI32::new(100));
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let (mut level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);

    level.apply_level_data(LevelData::default(), Some(level_dat_path.clone()));
    level.set_player_data_dir(Some(player_dir.clone()));
    level.set_autosave_interval(5);

    let player_uuid = Uuid::new_v4();
    let (tx, _rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: player_uuid,
        name: "Saver".into(),
        properties: Vec::new(),
        view_distance: 2,
        tx,
    });

    // Modify a block to mark chunk (0, 0) dirty.
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .expect("stone");
    level
        .set_world_block_in(DIM_OVERWORLD, BlockPos::new(3, -40, 3), stone)
        .await;

    assert!(!level_dat_path.exists());

    // Run 5 ticks to trigger autosave.
    for _ in 0..5 {
        level.tick().await;
    }

    assert!(
        level_dat_path.exists(),
        "level.dat must be written on autosave"
    );
    let loaded_level_data = LevelData::load(&level_dat_path).expect("load saved level.dat");
    assert_eq!(loaded_level_data.game_time, 5);

    let player_file = player_dir.join(format!("{player_uuid}.dat"));
    assert!(
        player_file.exists(),
        "playerdata file must be written on autosave"
    );

    let region_file = region_dir.join("r.0.0.mca");
    assert!(
        region_file.exists(),
        "dirty chunk region file must be written on autosave"
    );

    level.shutdown_all_dimensions();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn empty_dimension_pauses_at_300_ticks_and_wakes_on_player_join() {
    let (mut level, handle) = make_in_memory_level();
    // Disable whole-server pause so we specifically test the 300-tick per-dimension `emptyTime` pause.
    level.pause_when_empty_seconds = 0;

    // Keep the unticketed probe chunk resident beyond the pause threshold.
    // Adding a ticket would keep the dimension awake and invalidate the test.
    level
        .dimensions
        .get_mut(DIM_OVERWORLD)
        .unwrap()
        .chunk_unload_delay_secs = 30;

    // Spawn a primed TNT with a 500-tick fuse (won't explode, lets us observe fuse countdown).
    let _ = level
        .chunks
        .get_or_load_chunk(ChunkPos::new(0, 0))
        .await
        .unwrap();
    let tnt_id = level
        .prime_tnt(DIM_OVERWORLD, BlockPos::new(0, -48, 0), None, 500)
        .await;

    // Run 299 empty ticks: TNT fuse ticks down normally.
    for _ in 0..(EMPTY_DIMENSION_PAUSE_TICKS - 1) {
        level.tick().await;
    }
    assert!(!level.is_dimension_empty_paused(DIM_OVERWORLD));
    let fuse_before_pause = level.primed_tnt_fuse(tnt_id).unwrap();
    assert_eq!(
        fuse_before_pause,
        500 - (EMPTY_DIMENSION_PAUSE_TICKS - 1) as u16
    );

    // Tick 300..310: empty_ticks >= 300 -> entity ticking is paused, so TNT fuse stays frozen!
    for _ in 0..10 {
        level.tick().await;
    }
    assert!(level.is_dimension_empty_paused(DIM_OVERWORLD));
    let fuse_during_pause = level.primed_tnt_fuse(tnt_id).unwrap();
    assert_eq!(
        fuse_during_pause, fuse_before_pause,
        "TNT fuse must stop ticking once empty_ticks >= 300"
    );

    // Player joins -> dimension immediately wakes and resumes ticking on the same tick!
    let (tx, _rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::new_v4(),
        name: "Waker".into(),
        properties: Vec::new(),
        view_distance: 2,
        tx,
    });
    level.tick().await;

    assert!(!level.is_dimension_empty_paused(DIM_OVERWORLD));
    let fuse_after_wake = level.primed_tnt_fuse(tnt_id).unwrap();
    assert_eq!(
        fuse_after_wake,
        fuse_before_pause - 1,
        "entity ticking must resume immediately when a player joins"
    );
}

#[tokio::test]
async fn tick_rate_freeze_pauses_world_but_keeps_player_actions_responsive() {
    let (mut level, handle) = make_in_memory_level();
    let (tx, _rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::new_v4(),
        name: "Freezer".into(),
        properties: Vec::new(),
        view_distance: 2,
        tx,
    });
    level.tick().await;
    let tick_before = level.current_tick;
    let day_before = level.day_time;

    // Freeze world simulation.
    level.tick_rate.set_frozen(true);
    let target_pos = Vec3::new(10.5, -48.0, 10.5);
    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: target_pos,
        yaw: Some(90.0),
        pitch: Some(0.0),
        on_ground: true,
    });
    level.tick().await;

    // World time stayed frozen, yet player movement was processed!
    assert_eq!(level.current_tick, tick_before);
    assert_eq!(level.day_time, day_before);
    assert_eq!(level.entity_position(1).unwrap(), target_pos);

    // Sprint 5 ticks while frozen: world advances exactly 5 ticks then freezes again.
    level.tick_rate.start_sprint(5);
    for _ in 0..8 {
        level.tick().await;
    }
    assert_eq!(level.current_tick, tick_before + 5);
    assert!(!level.tick_rate.is_sprinting());
}

#[tokio::test]
async fn block_event_queue_deduplicates_duplicate_piston_triggers() {
    let (mut level, _handle) = make_in_memory_level();
    let ev = BlockEvent {
        pos: BlockPos::new(1, -50, 1),
        block_state_id: 100,
        event_id: 0,
        event_param: 5,
    };
    assert!(level.queue_block_event(DIM_OVERWORLD, ev));
    assert!(!level.queue_block_event(DIM_OVERWORLD, ev));
    assert_eq!(
        level
            .dimensions
            .get(DIM_OVERWORLD)
            .unwrap()
            .runtime
            .block_events
            .len(),
        1
    );
}

#[tokio::test]
async fn empty_server_saves_once_and_resumes_on_join() {
    let (mut level, handle) = make_in_memory_level();
    level.pause_when_empty_seconds = 1;
    level.set_autosave_interval(0);
    for _ in 0..zcraft::core::TICKS_PER_SECOND {
        level.tick().await;
    }
    assert!(level.is_paused_when_empty());
    let paused_at = level.current_tick;
    assert_eq!(level.level_data.game_time, paused_at as i64);
    // save_level_data copies the current tick to game_time on every save.
    level.level_data.game_time = -1;
    level.tick().await;
    assert_eq!(level.level_data.game_time, -1);
    assert_eq!(level.current_tick, paused_at);
    let (tx, _rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::from_u128(1),
        name: "Waker".into(),
        properties: vec![],
        view_distance: 2,
        tx,
    });
    level.tick().await;
    assert!(!level.is_paused_when_empty());
    assert_eq!(level.current_tick, paused_at + 1);
}

#[tokio::test]
async fn level_profile_separates_frozen_and_normal_work_and_bounds_history() {
    use zcraft::server::level::TickPhase;
    let (mut level, handle) = make_in_memory_level();
    level.tick().await;
    assert!(level.tick_profile().is_empty());
    level.set_tick_profiling(true);
    let (tx, _rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::from_u128(1),
        name: "Profiler".into(),
        properties: vec![],
        view_distance: 2,
        tx,
    });
    level.tick().await;
    let profile = level.tick_profile();
    let stage = |phase| profile.iter().find(|s| s.phase == phase).unwrap();
    assert_eq!(stage(TickPhase::Input).mean_work, 1.);
    assert_eq!(stage(TickPhase::Survival).mean_work, 1.);
    assert_eq!(stage(TickPhase::Pathfinding).mean_work, 0.);
    assert!(
        !profile
            .iter()
            .any(|s| s.phase == TickPhase::ReplicationTransforms)
    );
    level.set_replication_profiling(true);
    level.tick().await;
    let detailed = level.tick_profile();
    for phase in [
        TickPhase::ReplicationTransforms,
        TickPhase::ReplicationVisibility,
        TickPhase::ReplicationFlush,
    ] {
        assert_eq!(
            detailed.iter().find(|s| s.phase == phase).unwrap().samples,
            1
        );
    }
    level.tick_rate.set_frozen(true);
    for _ in 0..257 {
        level.tick().await;
    }
    let frozen = level.tick_profile();
    assert!(
        frozen
            .iter()
            .all(|s| s.samples == 256 && s.p95_ms <= s.p99_ms)
    );
    assert!(
        frozen
            .iter()
            .any(|s| s.phase == TickPhase::Input && s.mean_work == 0.)
    );
    assert!(!frozen.iter().any(|s| s.phase == TickPhase::MobAi));
    level.set_tick_profiling(false);
    assert!(level.tick_profile().is_empty());
}

#[tokio::test]
async fn scheduled_fire_spreads_east_into_planks() {
    let (mut level, _handle) = make_in_memory_level();
    let regs = GameRegistries::global();
    let pos = BlockPos::new(8, -48, 8);
    let east = pos.offset(1, 0, 0);
    level
        .set_world_block(
            pos.offset(0, -1, 0),
            regs.block_state_id("minecraft:netherrack").unwrap(),
        )
        .await;
    level
        .set_world_block(east, regs.block_state_id("minecraft:oak_planks").unwrap())
        .await;
    level
        .set_world_block(pos, regs.block_state_id("minecraft:fire").unwrap())
        .await;
    for _ in 0..295 {
        level.tick().await;
        if regs.block_name_static_from_state(level.get_world_block_sync(DIM_OVERWORLD, east))
            == Some("minecraft:fire")
        {
            return;
        }
    }
    panic!("fire did not reach adjacent planks");
}

#[tokio::test]
async fn removing_support_updates_only_the_affected_lichen_face() {
    let (mut level, _handle) = make_in_memory_level();
    let regs = GameRegistries::global();
    let table = BlockStateTable::global();
    let pos = BlockPos::new(15, 1, 8);
    let east = pos.offset(1, 0, 0);
    let floor = pos.offset(0, -1, 0);
    for support in [east, floor] {
        level
            .set_world_block(support, regs.block_state_id("minecraft:stone").unwrap())
            .await;
    }
    let lichen = regs.block_state_id("minecraft:glow_lichen").unwrap();
    let down = table.with_property(lichen, "down", "true");
    level
        .set_world_block(pos, table.with_property(down, "east", "true"))
        .await;
    level.set_world_block(east, 0).await;
    assert_eq!(level.get_world_block(pos).await, down);
    level.set_world_block(floor, 0).await;
    assert_eq!(level.get_world_block(pos).await, 0);
}
