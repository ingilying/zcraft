//! P3 fixed fluid field and wet entity checks against Paper 26.3.

use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::watch;
use uuid::Uuid;

use zcraft::core::{BlockPos, BlockStateTable, GameRegistries, Vec3};
use zcraft::entity::{GameMode, ItemStack, MobKind, ProjectileKind, VehicleKind};
use zcraft::server::level::{
    LevelAction, LevelHandle, OutboundReceiver, ServerLevel, outbound_channel,
};
use zcraft::server::tick::TickMetrics;
use zcraft::world::{ChunkManager, DIM_OVERWORLD, SuperflatGenerator};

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

fn join(handle: &LevelHandle, entity_id: i32, name: &str) -> OutboundReceiver {
    let (tx, rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id,
        uuid: Uuid::new_v4(),
        name: name.to_owned(),
        properties: Vec::new(),
        view_distance: 4,
        tx,
    });
    rx
}

fn block(name: &str) -> u32 {
    GameRegistries::global()
        .block_state_id(name)
        .unwrap_or_else(|| panic!("missing {name}"))
}

fn prop(state: u32, key: &str) -> Option<String> {
    BlockStateTable::global()
        .properties(state)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

async fn set(level: &mut ServerLevel, x: i32, y: i32, z: i32, state: u32) {
    level.set_world_block(BlockPos::new(x, y, z), state).await;
}

async fn get(level: &mut ServerLevel, x: i32, y: i32, z: i32) -> u32 {
    level.get_world_block(BlockPos::new(x, y, z)).await
}

fn assert_vec(actual: Vec3, expected: [f64; 3], what: &str) {
    let error = (actual.x - expected[0])
        .abs()
        .max((actual.y - expected[1]).abs())
        .max((actual.z - expected[2]).abs());
    assert!(
        error < 1e-5,
        "{what}: actual={actual:?} expected={expected:?} error={error}"
    );
}

/// Confined 1-wide channel from x=1 (source) to x=6 with a stone floor at y=80.
async fn lane(level: &mut ServerLevel, z: i32, target: Option<u32>) -> (i32, i32) {
    let stone = block("minecraft:stone");
    for x in 0..=7 {
        set(level, x, 80, z, stone).await;
        for y in 81..=82 {
            set(level, x, y, z - 1, stone).await;
            set(level, x, y, z + 1, stone).await;
            set(level, x, y, z, 0).await;
        }
    }
    for y in 81..=82 {
        set(level, 0, y, z, stone).await;
        set(level, 7, y, z, stone).await;
    }
    set(level, 1, 81, z, block("minecraft:water")).await;
    let (tx, ty) = if let Some(state) = target {
        set(level, 2, 81, z, state).await;
        (2, z)
    } else {
        (1, z)
    };
    (tx, ty)
}

#[tokio::test]
async fn waterloggable_blocks_use_paper_face_occlusion() {
    let (mut level, handle) = make_level();
    let _ = join(&handle, 1, "Observer");
    level.tick().await;
    let slab = BlockStateTable::global()
        .state_id(
            "minecraft:oak_slab",
            &[
                ("type".into(), "bottom".into()),
                ("waterlogged".into(), "false".into()),
            ],
        )
        .unwrap();
    let double_slab = BlockStateTable::global()
        .state_id(
            "minecraft:stone_slab",
            &[
                ("type".into(), "double".into()),
                ("waterlogged".into(), "false".into()),
            ],
        )
        .unwrap();
    let trapdoor = |open: &str| {
        BlockStateTable::global()
            .state_id(
                "minecraft:oak_trapdoor",
                &[
                    ("facing".into(), "north".into()),
                    ("half".into(), "bottom".into()),
                    ("open".into(), open.into()),
                    ("waterlogged".into(), "false".into()),
                ],
            )
            .unwrap()
    };
    let (_, slab_z) = lane(&mut level, 3, Some(slab)).await;
    let (_, closed_z) = lane(&mut level, 9, Some(trapdoor("false"))).await;
    let (_, open_z) = lane(&mut level, 15, Some(trapdoor("true"))).await;
    let (_, double_z) = lane(&mut level, 21, Some(double_slab)).await;
    for _ in 0..30 {
        level.tick().await;
    }
    // Flowing water cannot enter SimpleWaterloggedBlock; only source water can.
    for z in [slab_z, closed_z, open_z, double_z] {
        assert_eq!(
            prop(get(&mut level, 2, 81, z).await, "waterlogged").as_deref(),
            Some("false"),
            "z={z}"
        );
        assert_eq!(get(&mut level, 3, 81, z).await, 0, "z={z}");
    }

    // Two source neighbours turn the middle cell into source water, which may waterlog.
    let slab_z = 27;
    let stone = block("minecraft:stone");
    for x in 0..=7 {
        set(&mut level, x, 80, slab_z, stone).await;
        set(&mut level, x, 80, slab_z - 1, stone).await;
        set(&mut level, x, 80, slab_z + 1, stone).await;
        for y in 81..=82 {
            set(&mut level, x, y, slab_z - 1, stone).await;
            set(&mut level, x, y, slab_z + 1, stone).await;
            set(&mut level, x, y, slab_z, 0).await;
        }
    }
    for y in 81..=82 {
        set(&mut level, 0, y, slab_z, stone).await;
        set(&mut level, 7, y, slab_z, stone).await;
    }
    set(&mut level, 1, 81, slab_z, block("minecraft:water")).await;
    set(&mut level, 2, 81, slab_z, slab).await;
    set(&mut level, 3, 81, slab_z, block("minecraft:water")).await;
    for _ in 0..10 {
        level.tick().await;
    }
    assert_eq!(
        prop(get(&mut level, 2, 81, slab_z).await, "waterlogged").as_deref(),
        Some("true")
    );
}

/// Stone channel at y=81: source at x=10, stable levels 0,1,2,... to the east.
async fn flow_arena() -> (ServerLevel, LevelHandle) {
    let (mut level, handle) = make_level();
    let _ = join(&handle, 1, "Observer");
    level.tick().await;
    let stone = block("minecraft:stone");
    for x in 9..=18 {
        for z in 1..=5 {
            set(&mut level, x, 80, z, stone).await;
            for y in 81..=82 {
                let wall = !(3..=3).contains(&z) || x == 9 || x == 17 || x >= 18;
                let state = if wall { stone } else { 0 };
                set(&mut level, x, y, z, state).await;
            }
        }
    }
    // The 3..=3 row above is the clearing; walls occupy z=1..2 and z=4..5.
    for x in 10..=16 {
        for y in 81..=82 {
            set(&mut level, x, y, 3, 0).await;
            set(&mut level, x, 80, 3, stone).await;
        }
    }
    for y in 81..=82 {
        set(&mut level, 9, y, 3, stone).await;
        set(&mut level, 17, y, 3, stone).await;
    }
    for x in 9..=18 {
        for z in 6..=8 {
            set(&mut level, x, 80, z, stone).await;
        }
    }
    set(&mut level, 10, 81, 3, block("minecraft:water")).await;
    for _ in 0..30 {
        level.tick().await;
    }
    level.set_entity_transform(1, Vec3::new(12.5, 81.0, 7.5), None, None, true);
    assert_eq!(
        prop(get(&mut level, 11, 81, 3).await, "level").as_deref(),
        Some("1")
    );
    assert_eq!(
        prop(get(&mut level, 12, 81, 3).await, "level").as_deref(),
        Some("2")
    );
    level
        .dimensions
        .get_mut(DIM_OVERWORLD)
        .unwrap()
        .entity_activation
        .items = 2048;
    (level, handle)
}

#[tokio::test]
async fn item_arrow_snowball_and_boat_accumulate_flow_like_paper() {
    let (mut level, _handle) = flow_arena().await;

    // ItemEntity: baseTick current, water drag, air drag, then refresh at new pos.
    let item = level
        .spawn_item_entity(
            ItemStack::from_name("minecraft:stone", 1).unwrap(),
            Vec3::new(11.5, 81.2, 3.5),
            32767,
        )
        .unwrap();
    level.set_entity_velocity(item, Vec3::ZERO);
    level.tick().await;
    let tf = level.entity_transform(item).unwrap();
    let vel = level.entity_velocity(item).unwrap();
    assert_vec(
        tf.position,
        [11.513860000133514, 81.20050000002375, 3.5],
        "item t1 pos",
    );
    assert_vec(
        vel,
        [0.02758280039520264, 0.0004900000328104948, 0.0],
        "item t1 vel",
    );
    level.tick().await;
    let tf = level.entity_transform(item).unwrap();
    let vel = level.entity_velocity(item).unwrap();
    assert_vec(
        tf.position,
        [11.555026972921329, 81.20149000008031, 3.5],
        "item t2 pos",
    );
    assert_vec(
        vel,
        [0.05434363411725649, 0.0009702000743107886, 0.0],
        "item t2 vel",
    );
    level.entities.queue_despawn(item);
    level.entities.flush_commands();

    // Arrow: displacement uses the velocity captured before inertia; current applies last.
    let arrow = level
        .spawn_projectile_in(
            DIM_OVERWORLD,
            0,
            ProjectileKind::Arrow,
            Vec3::new(11.5, 81.2, 3.5),
            Vec3::ZERO,
        )
        .unwrap();
    level.tick().await;
    let tf = level.entity_transform(arrow).unwrap();
    let vel = level.entity_velocity(arrow).unwrap();
    assert_vec(tf.position, [11.5, 81.2, 3.5], "arrow t1 pos");
    assert_vec(vel, [0.014, -0.05, 0.0], "arrow t1 vel");
    level.tick().await;
    let tf = level.entity_transform(arrow).unwrap();
    let vel = level.entity_velocity(arrow).unwrap();
    assert_vec(tf.position, [11.514, 81.15, 3.5], "arrow t2 pos");
    assert_vec(vel, [0.0224, -0.08, 0.0], "arrow t2 vel");
    level.entities.queue_despawn(arrow);
    level.entities.flush_commands();

    // Thrown projectile: gravity then water inertia before moving; current applies last.
    let snow = level
        .spawn_projectile_in(
            DIM_OVERWORLD,
            0,
            ProjectileKind::Snowball,
            Vec3::new(11.5, 81.2, 3.5),
            Vec3::ZERO,
        )
        .unwrap();
    level.tick().await;
    let tf = level.entity_transform(snow).unwrap();
    let vel = level.entity_velocity(snow).unwrap();
    assert_vec(tf.position, [11.5, 81.1703, 3.5], "snowball t1 pos");
    assert_vec(vel, [0.014, -0.0297, 0.0], "snowball t1 vel");
    level.tick().await;
    let tf = level.entity_transform(snow).unwrap();
    let vel = level.entity_velocity(snow).unwrap();
    assert_vec(tf.position, [11.5112, 81.12254, 3.5], "snowball t2 pos");
    assert_vec(vel, [0.0252, -0.04776, 0.0], "snowball t2 vel");
    level.entities.queue_despawn(snow);
    level.entities.flush_commands();

    // Boat: current before floatBoat, submerged flowing drag 0.9 and -0.0007 per tick.
    let boat = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, Vec3::new(11.5, 81.2, 3.5));
    level.set_entity_velocity(boat, Vec3::ZERO);
    level.tick().await;
    let tf = level.entity_transform(boat).unwrap();
    let vel = level.entity_velocity(boat).unwrap();
    assert_vec(tf.position, [11.5126, 81.1993, 3.5], "boat t1 pos");
    assert_vec(vel, [0.0126, -0.0007, 0.0], "boat t1 vel");
    level.tick().await;
    let tf = level.entity_transform(boat).unwrap();
    let vel = level.entity_velocity(boat).unwrap();
    assert_vec(tf.position, [11.53654, 81.1979, 3.5], "boat t2 pos");
    assert_vec(vel, [0.02394, -0.0014, 0.0], "boat t2 vel");
}

#[tokio::test]
async fn aquatic_mobs_and_players_are_not_pushed_by_server_currents() {
    let (mut level, _handle) = flow_arena().await;
    let squid = level
        .spawn_mob(MobKind::GlowSquid, Vec3::new(11.5, 81.2, 3.5))
        .unwrap();
    level.set_entity_velocity(squid, Vec3::ZERO);
    level.tick().await;
    assert_eq!(level.entity_velocity(squid).unwrap().x, 0.0);

    assert!(level.remove_entity(squid));

    let pig = level
        .spawn_mob(MobKind::Pig, Vec3::new(11.5, 81.2, 3.5))
        .unwrap();
    // RandomStroll actively swims against the flow when the pig is in water.
    assert!(level.remove_mob_goal(pig, zcraft::entity::ai::MobGoal::RandomStroll));
    level.set_entity_velocity(pig, Vec3::ZERO);
    level.tick().await;
    assert!(level.entity_velocity(pig).unwrap().x > 0.0);
    assert!(level.remove_entity(pig));

    // Isolate the current from the contact impulse tested below.
    let in_flow = Vec3::new(11.5, 81.2, 3.5);
    level.set_entity_transform(1, in_flow, None, None, false);
    assert!(level.set_entity_velocity(1, Vec3::ZERO));
    let before = level.entity_velocity(1).unwrap();
    level.tick().await;
    // Player 1 has not sent movement; server current must not integrate it.
    assert_eq!(level.entity_velocity(1).unwrap(), before);
    assert_eq!(level.entity_transform(1).unwrap().position, in_flow);
}

#[tokio::test]
async fn current_driven_mob_pushes_player_without_integrating_player_position() {
    let (mut level, _handle) = flow_arena().await;
    let start = Vec3::new(11.5, 81.2, 3.5);
    level.set_entity_transform(1, start, None, None, false);
    level.set_entity_velocity(1, Vec3::ZERO);
    let pig = level.spawn_mob(MobKind::Pig, start).unwrap();
    // RandomStroll actively swims against the flow when the pig is in water.
    assert!(level.remove_mob_goal(pig, zcraft::entity::ai::MobGoal::RandomStroll));
    level.set_entity_velocity(pig, Vec3::ZERO);
    level.tick().await;
    // Initially coincident centers. Only the pig's post-travel push contributes.
    let dx = level.entity_position(pig).unwrap().x - start.x;
    assert!((dx - 0.014).abs() < 1e-7);
    assert_vec(
        level.entity_velocity(1).unwrap(),
        [-dx.sqrt() * f64::from(0.05_f32), 0., 0.],
        "current-induced contact",
    );
    assert_eq!(level.entity_position(1), Some(start));
}

#[tokio::test]
async fn breaking_waterlogged_blocks_leaves_the_water_source() {
    let (mut level, handle) = make_level();
    let _ = join(&handle, 1, "Breaker");
    level.tick().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    let slab = BlockStateTable::global()
        .state_id(
            "minecraft:oak_slab",
            &[
                ("type".into(), "bottom".into()),
                ("waterlogged".into(), "true".into()),
            ],
        )
        .unwrap();
    let pos = BlockPos::new(5, -48, 5);
    set(&mut level, pos.x, pos.y, pos.z, slab).await;
    handle.send(LevelAction::PlayerBreakBlock {
        entity_id: 1,
        action: zcraft::protocol::packets::ServerboundPlayerAction::START_DESTROY_BLOCK,
        pos,
        sequence: 1,
    });
    level.tick().await;
    let state = level.get_world_block(pos).await;
    assert_eq!(
        GameRegistries::global()
            .block_name_from_state(state)
            .as_deref(),
        Some("minecraft:water")
    );
    assert_eq!(prop(state, "level").as_deref(), Some("0"));
}

fn use_bucket(handle: &LevelHandle, sequence: i32, yaw: f32, pitch: f32) {
    handle.send(LevelAction::PlayerUseItem {
        entity_id: 1,
        hand: 0,
        sequence,
        y_rot: yaw,
        x_rot: pitch,
    });
}

fn equip_bucket(level: &mut ServerLevel, name: &str) {
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory.selected_hotbar = 0;
            p.inventory.set(36, ItemStack::from_name(name, 1).unwrap());
        })
        .unwrap();
}

#[tokio::test]
async fn bucket_uses_the_hit_face_even_when_the_ray_barely_crosses_a_cell() {
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Diagonal");
    level.tick().await;
    level.set_entity_position(1, Vec3::new(0.5, 69., 0.49));
    set(&mut level, 1, 70, 1, block("minecraft:stone")).await;
    equip_bucket(&mut level, "minecraft:water_bucket");
    // +X crosses first. The ray spends only 0.014 blocks in the north neighbor.
    use_bucket(&handle, 1, -45., 0.);
    level.tick().await;
    assert_eq!(get(&mut level, 1, 70, 0).await, block("minecraft:water"));
    assert_eq!(get(&mut level, 0, 70, 0).await, 0);
}

#[tokio::test]
async fn bucket_evaporates_water_but_pours_lava_in_the_nether() {
    use zcraft::server::level::DimensionWorld;
    use zcraft::world::{DIM_THE_NETHER, DimensionTypeDef};
    let (mut level, handle) = make_level();
    level.register_dimension(DimensionWorld {
        id: DIM_THE_NETHER.into(),
        dimension_type: DimensionTypeDef::nether_default(),
        dimension_type_id: 1,
        sea_level: 32,
        is_flat: false,
        spawn_pos: Vec3::new(0.5, 70., 0.5),
        chunks: Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        ))),
        entity_activation: Default::default(),
        chunk_unload_delay_secs: 60,
        runtime: Default::default(),
    });
    let mut rx = join(&handle, 1, "Steam");
    level.tick().await;
    level.set_entity_dimension(1, DIM_THE_NETHER);
    level.set_entity_position(1, Vec3::new(0.5, 70., 0.5));
    let target = BlockPos::new(0, 70, 0);
    level
        .set_world_block_in(
            DIM_THE_NETHER,
            target.offset(0, -1, 0),
            block("minecraft:stone"),
        )
        .await;
    let slab = block("minecraft:stone_slab");
    for (seq, item, initial, expected) in [
        (1, "minecraft:water_bucket", 0, 0),
        (2, "minecraft:water_bucket", slab, slab),
        (3, "minecraft:lava_bucket", 0, block("minecraft:lava")),
    ] {
        level
            .set_world_block_in(DIM_THE_NETHER, target, initial)
            .await;
        while rx.try_recv().is_ok() {}
        equip_bucket(&mut level, item);
        use_bucket(&handle, seq, 0., 90.);
        level.tick().await;
        let packets: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        if item == "minecraft:water_bucket" {
            use zcraft::protocol::packets::ids;
            assert!(packets.iter().any(|p| p.id == ids::PLAY_CB_SOUND));
            let smoke = packets
                .iter()
                .find(|p| p.id == ids::PLAY_CB_LEVEL_PARTICLES)
                .unwrap();
            assert!(smoke.body.ends_with(&[8, 1]));
        }
        assert_eq!(
            level.get_world_block_in(DIM_THE_NETHER, target).await,
            expected
        );
        assert_eq!(
            level.with_player(1, |p| p.inventory.get(36).item_id),
            GameRegistries::global().item_id("minecraft:bucket")
        );
    }
}

#[tokio::test]
async fn bucket_ignores_flowing_liquid_and_rays_above_a_source_surface() {
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Surface");
    level.tick().await;
    equip_bucket(&mut level, "minecraft:bucket");
    let flowing = BlockStateTable::global()
        .state_id_from_str_pairs("minecraft:water", &[("level", "1")])
        .unwrap();
    for (seq, state, y) in [(1, flowing, 69.), (2, block("minecraft:lava"), 69.32)] {
        level.set_entity_position(1, Vec3::new(0.5, y, 0.5));
        set(&mut level, 0, 70, 1, state).await;
        use_bucket(&handle, seq, 0., 0.);
        level.tick().await;
        assert_eq!(get(&mut level, 0, 70, 1).await, state);
    }
}

const DISPENSER: BlockPos = BlockPos::new(1, 70, 1);
const OUTPUT: BlockPos = BlockPos::new(1, 70, 0);

async fn machine(kind: &str, name: &str, count: u8) -> ServerLevel {
    let (mut level, _handle) = make_level();
    let state = BlockStateTable::global()
        .state_id_from_str_pairs(kind, &[("facing", "north"), ("triggered", "false")])
        .unwrap();
    level.set_world_block(DISPENSER, state).await;
    let chunk = level.chunks.get_loaded_sync(DISPENSER.chunk_pos()).unwrap();
    chunk.write().unwrap().set_block_entity(
        DISPENSER,
        zcraft::world::BlockEntity::Chest {
            items: [(5, ItemStack::from_name(name, count).unwrap())].into(),
        },
    );
    level
}

fn machine_slot(level: &ServerLevel, slot: u8) -> Option<ItemStack> {
    let chunk = level.chunks.get_loaded_sync(DISPENSER.chunk_pos()).unwrap();
    let chunk = chunk.read().unwrap();
    let Some(zcraft::world::BlockEntity::Chest { items }) = chunk.block_entity(DISPENSER) else {
        panic!("machine lost its inventory");
    };
    items.get(&slot).cloned()
}

async fn power(level: &mut ServerLevel, on: bool) {
    level
        .set_world_block(
            DISPENSER.offset(1, 0, 0),
            if on {
                block("minecraft:redstone_block")
            } else {
                0
            },
        )
        .await;
    level.tick().await;
}

#[tokio::test]
async fn dispenser_pours_and_recovers_fluids_and_powder_snow_once_per_pulse() {
    for (bucket, fluid) in [
        ("minecraft:water_bucket", "minecraft:water"),
        ("minecraft:lava_bucket", "minecraft:lava"),
        ("minecraft:powder_snow_bucket", "minecraft:powder_snow"),
    ] {
        let mut level = machine("minecraft:dispenser", bucket, 1).await;
        power(&mut level, true).await;
        level.tick().await;
        assert_eq!(
            machine_slot(&level, 5),
            ItemStack::from_name("minecraft:bucket", 1)
        );
        assert_eq!(level.get_world_block(OUTPUT).await, block(fluid));
        power(&mut level, false).await;
        power(&mut level, true).await;
        assert_eq!(machine_slot(&level, 5), ItemStack::from_name(bucket, 1));
        assert_eq!(level.get_world_block(OUTPUT).await, 0);
        assert!(!level.any_item_entity(|_| true));
    }
}

#[tokio::test]
async fn dispenser_stacked_buckets_drain_waterlogged_slab_and_keep_remainder() {
    let mut level = machine("minecraft:dispenser", "minecraft:bucket", 2).await;
    let wet = BlockStateTable::global()
        .state_id_from_str_pairs(
            "minecraft:stone_slab",
            &[("type", "bottom"), ("waterlogged", "true")],
        )
        .unwrap();
    level.set_world_block(OUTPUT, wet).await;
    power(&mut level, true).await;
    assert_eq!(
        machine_slot(&level, 5),
        ItemStack::from_name("minecraft:bucket", 1)
    );
    assert_eq!(
        machine_slot(&level, 0),
        ItemStack::from_name("minecraft:water_bucket", 1)
    );
    assert_eq!(
        prop(level.get_world_block(OUTPUT).await, "waterlogged").as_deref(),
        Some("false")
    );
}

#[tokio::test]
async fn dispenser_blocked_and_dropper_eject_the_original_bucket() {
    for (kind, state) in [
        ("minecraft:dispenser", block("minecraft:stone")),
        ("minecraft:dropper", 0),
    ] {
        let mut level = machine(kind, "minecraft:water_bucket", 1).await;
        level.set_world_block(OUTPUT, state).await;
        power(&mut level, true).await;
        assert!(machine_slot(&level, 5).is_none());
        assert_eq!(level.get_world_block(OUTPUT).await, state);
        assert_eq!(
            level.count_item_entities(
                |i| i.stack == ItemStack::from_name("minecraft:water_bucket", 1).unwrap()
            ),
            1
        );
    }
}

#[tokio::test]
async fn dispenser_full_inventory_ejects_only_the_filled_bucket() {
    let mut level = machine("minecraft:dispenser", "minecraft:bucket", 2).await;
    let chunk = level.chunks.get_loaded_sync(DISPENSER.chunk_pos()).unwrap();
    let items = (0..9)
        .map(|k| (k, ItemStack::from_name("minecraft:bucket", 2).unwrap()))
        .collect();
    chunk
        .write()
        .unwrap()
        .set_block_entity(DISPENSER, zcraft::world::BlockEntity::Chest { items });
    level.set_world_block(OUTPUT, block("minecraft:lava")).await;
    power(&mut level, true).await;
    assert_eq!(level.get_world_block(OUTPUT).await, 0);
    assert_eq!(
        (0..9)
            .map(|k| machine_slot(&level, k).unwrap().count)
            .sum::<u8>(),
        17
    );
    assert_eq!(
        level.count_item_entities(
            |i| i.stack == ItemStack::from_name("minecraft:lava_bucket", 1).unwrap()
        ),
        1
    );
}

#[tokio::test]
async fn fish_bucket_captures_and_releases_one_persistent_fish_with_health() {
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Fish");
    level.tick().await;
    let kind = MobKind::from_spawn_egg("minecraft:cod_spawn_egg").unwrap();
    level.set_entity_position(1, Vec3::new(1.5, 70., 0.5));
    let fish = level.spawn_mob(kind, Vec3::new(2.5, 70., 0.5)).unwrap();
    level.with_living_mut(fish, |l| l.health = 1.5);
    equip_bucket(&mut level, "minecraft:water_bucket");
    handle.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: fish,
        hand: 0,
    });
    level.tick().await;
    assert!(!level.has_entity(fish));
    let bucket = level
        .with_player(1, |p| p.inventory.get(36).clone())
        .unwrap();
    assert_eq!(
        bucket.item_id,
        GameRegistries::global()
            .item_id("minecraft:cod_bucket")
            .unwrap()
    );
    assert_eq!(
        bucket
            .components()
            .bucket_entity_data
            .as_ref()
            .unwrap()
            .get_float("Health"),
        Some(1.5)
    );
    level
        .set_world_block(OUTPUT.offset(0, -1, 0), block("minecraft:stone"))
        .await;
    use_bucket(&handle, 1, 0., 90.);
    level.tick().await;
    assert_eq!(
        level.get_world_block(OUTPUT).await,
        block("minecraft:water")
    );
    let released = level.find_mobs_by_kind(kind);
    assert_eq!(released.len(), 1);
    assert_eq!(level.entity_health(released[0]), Some(1.5));
    level.set_entity_position(1, Vec3::new(200., 70., 0.));
    level.tick_despawn_sphere();
    assert!(level.has_entity(released[0]));
    assert_eq!(
        level.with_player(1, |p| p.inventory.get(36).clone()),
        ItemStack::from_name("minecraft:bucket", 1)
    );
}

#[tokio::test]
async fn dispenser_fish_buckets_release_once_and_do_not_spawn_through_walls() {
    for species in [
        "cod",
        "salmon",
        "pufferfish",
        "tropical_fish",
        "axolotl",
        "tadpole",
    ] {
        let name = format!("minecraft:{species}_bucket");
        let kind = MobKind::from_spawn_egg(&format!("minecraft:{species}_spawn_egg")).unwrap();
        let mut level = machine("minecraft:dispenser", &name, 1).await;
        power(&mut level, true).await;
        level.tick().await;
        assert_eq!(level.find_mobs_by_kind(kind).len(), 1, "{species}");
        assert_eq!(
            level.get_world_block(OUTPUT).await,
            block("minecraft:water")
        );
        assert_eq!(
            machine_slot(&level, 5),
            ItemStack::from_name("minecraft:bucket", 1)
        );
    }
    let mut level = machine("minecraft:dispenser", "minecraft:cod_bucket", 1).await;
    level
        .set_world_block(OUTPUT, block("minecraft:stone"))
        .await;
    power(&mut level, true).await;
    assert!(
        level
            .find_mobs_by_kind(MobKind::from_spawn_egg("minecraft:cod_spawn_egg").unwrap())
            .is_empty()
    );
    assert_eq!(
        level.count_item_entities(
            |i| i.stack == ItemStack::from_name("minecraft:cod_bucket", 1).unwrap()
        ),
        1
    );
}

#[tokio::test]
async fn fish_bucket_requires_reach_and_water_and_preserves_creative_offhand() {
    use zcraft::entity::OFFHAND_SLOT;
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Catch");
    level.tick().await;
    let kind = MobKind::from_spawn_egg("minecraft:salmon_spawn_egg").unwrap();
    let fish = level.spawn_mob(kind, Vec3::new(1.5, 70., 0.5)).unwrap();
    let interact = || {
        handle.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: fish,
            hand: 1,
        })
    };
    let water = ItemStack::from_name("minecraft:water_bucket", 1).unwrap();
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Creative;
        p.inventory.set(OFFHAND_SLOT, water.clone());
    });
    level.set_entity_position(1, Vec3::new(14.5, 70., 0.5));
    interact();
    level.tick().await;
    assert!(level.has_entity(fish));
    level.set_entity_position(1, Vec3::new(2.5, 70., 0.5));
    level.with_player_mut(1, |p| {
        p.inventory.set(
            OFFHAND_SLOT,
            ItemStack::from_name("minecraft:bucket", 1).unwrap(),
        )
    });
    interact();
    level.tick().await;
    assert!(level.has_entity(fish));
    level.with_player_mut(1, |p| p.inventory.set(OFFHAND_SLOT, water.clone()));
    interact();
    interact();
    level.tick().await;
    assert!(!level.has_entity(fish));
    let id = GameRegistries::global()
        .item_id("minecraft:salmon_bucket")
        .unwrap();
    level
        .with_player(1, |p| {
            assert_eq!(p.inventory.get(OFFHAND_SLOT), &water);
            assert_eq!(
                p.inventory
                    .slots()
                    .iter()
                    .filter(|s| s.item_id == id)
                    .count(),
                1
            );
        })
        .unwrap();
}

async fn click_top(level: &mut ServerLevel, handle: &LevelHandle, pos: BlockPos) -> ItemStack {
    handle.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos,
        direction: zcraft::core::Direction::Up,
        click_x: 0.5,
        click_y: 1.,
        click_z: 0.5,
        inside: false,
        sequence: 10,
    });
    level.tick().await;
    level
        .with_player(1, |p| p.inventory.get(36).clone())
        .unwrap()
}

#[tokio::test]
async fn powder_snow_places_on_click_and_is_picked_up_by_ray() {
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Snow");
    level.tick().await;
    let floor = OUTPUT.offset(0, -1, 0);
    level.set_world_block(floor, block("minecraft:stone")).await;
    level.set_entity_position(1, Vec3::new(2.5, 70., 0.5));
    equip_bucket(&mut level, "minecraft:powder_snow_bucket");
    assert_eq!(
        Some(click_top(&mut level, &handle, floor).await),
        ItemStack::from_name("minecraft:bucket", 1)
    );
    assert_eq!(
        level.get_world_block(OUTPUT).await,
        block("minecraft:powder_snow")
    );
    level.set_entity_position(1, Vec3::new(1.5, 71., 0.5));
    use_bucket(&handle, 11, 0., 90.);
    level.tick().await;
    assert_eq!(level.get_world_block(OUTPUT).await, 0);
    assert_eq!(
        level.with_player(1, |p| p.inventory.get(36).clone()),
        ItemStack::from_name("minecraft:powder_snow_bucket", 1)
    );
}

#[tokio::test]
async fn cauldrons_swap_full_buckets_and_bottles_one_level_at_a_time() {
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Cauldron");
    level.tick().await;
    level.set_entity_position(1, Vec3::new(2.5, 70., 0.5));
    let empty = block("minecraft:cauldron");
    level.set_world_block(OUTPUT, empty).await;
    for (item, name) in [
        ("minecraft:lava_bucket", "minecraft:lava_cauldron"),
        (
            "minecraft:powder_snow_bucket",
            "minecraft:powder_snow_cauldron",
        ),
        ("minecraft:water_bucket", "minecraft:water_cauldron"),
    ] {
        equip_bucket(&mut level, item);
        assert_eq!(
            Some(click_top(&mut level, &handle, OUTPUT).await),
            ItemStack::from_name("minecraft:bucket", 1)
        );
        let full = level.get_world_block(OUTPUT).await;
        assert_eq!(
            GameRegistries::global().block_name_static_from_state(full),
            Some(name)
        );
        if item == "minecraft:water_bucket" {
            equip_bucket(&mut level, "minecraft:glass_bottle");
            let potion = click_top(&mut level, &handle, OUTPUT).await;
            assert_eq!(
                potion.components().potion_id.as_deref(),
                Some("minecraft:water")
            );
            let partial = level.get_world_block(OUTPUT).await;
            assert!(BlockStateTable::global().has_property(partial, "level", "2"));
            equip_bucket(&mut level, "minecraft:bucket");
            assert_eq!(
                Some(click_top(&mut level, &handle, OUTPUT).await),
                ItemStack::from_name("minecraft:bucket", 1)
            );
            assert_eq!(level.get_world_block(OUTPUT).await, partial);
            level.with_player_mut(1, |p| p.inventory.set(36, potion));
            assert_eq!(
                Some(click_top(&mut level, &handle, OUTPUT).await),
                ItemStack::from_name("minecraft:glass_bottle", 1)
            );
            assert_eq!(level.get_world_block(OUTPUT).await, full);
            equip_bucket(&mut level, "minecraft:bucket");
        }
        assert_eq!(
            Some(click_top(&mut level, &handle, OUTPUT).await),
            ItemStack::from_name(item, 1)
        );
        assert_eq!(level.get_world_block(OUTPUT).await, empty);
    }
}

#[tokio::test]
async fn aquatic_buckets_keep_name_variants_and_locked_age_on_recapture() {
    use zcraft::nbt::{NbtCompound, NbtTag};
    for (species, age, variants) in [
        ("salmon", None, vec![("minecraft:salmon/size", 2)]),
        (
            "axolotl",
            Some(-1234),
            vec![("minecraft:axolotl/variant", 4)],
        ),
        ("tadpole", Some(456), vec![]),
        (
            "tropical_fish",
            None,
            vec![
                ("minecraft:tropical_fish/pattern", 0x501),
                ("minecraft:tropical_fish/base_color", 12),
                ("minecraft:tropical_fish/pattern_color", 4),
            ],
        ),
    ] {
        let (mut level, handle) = make_level();
        let _rx = join(&handle, 1, "Fish");
        level.tick().await;
        level.set_entity_position(1, Vec3::new(1.5, 70., 0.5));
        level
            .set_world_block(OUTPUT.offset(0, -1, 0), block("minecraft:stone"))
            .await;
        let item = format!("minecraft:{species}_bucket");
        equip_bucket(&mut level, &item);
        level.with_player_mut(1, |p| {
            let c = p.inventory.get_mut(36).unwrap().components_mut();
            c.custom_name = Some("泡泡".into());
            if let Some(ticks) = age {
                let mut data = NbtCompound::new();
                data.insert("Age", NbtTag::Int(ticks));
                data.insert("AgeLocked", NbtTag::Byte(1));
                c.bucket_entity_data = Some(Box::new(data));
            }
            for &(key, id) in &variants {
                assert!(c.aquatic_variants.set(key, id));
            }
        });
        use_bucket(&handle, 1, 0., 90.);
        level.tick().await;
        let kind = MobKind::from_spawn_egg(&format!("minecraft:{species}_spawn_egg")).unwrap();
        let fish = level.find_mobs_by_kind(kind)[0];
        if species == "axolotl" {
            assert_eq!(level.mob_is_baby(fish), Some(true));
        }
        equip_bucket(&mut level, "minecraft:water_bucket");
        handle.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: fish,
            hand: 0,
        });
        level.tick().await;
        assert!(!level.has_entity(fish));
        let captured = level
            .with_player(1, |p| p.inventory.get(36).clone())
            .unwrap();
        let c = captured.components();
        assert_eq!(c.custom_name.as_deref(), Some("泡泡"));
        for (key, id) in variants {
            assert_eq!(c.aquatic_variants.get(key), Some(id));
        }
        let data = c.bucket_entity_data.as_ref().unwrap();
        assert_eq!(data.get_int("Age"), age);
        if age.is_some() {
            assert_eq!(data.get_byte("AgeLocked"), Some(1));
        }
    }
}

#[tokio::test]
async fn unlocked_axolotl_grows_after_release() {
    use zcraft::nbt::{NbtCompound, NbtTag};
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Grow");
    level.tick().await;
    level.set_entity_position(1, Vec3::new(1.5, 70., 0.5));
    level
        .set_world_block(OUTPUT.offset(0, -1, 0), block("minecraft:stone"))
        .await;
    equip_bucket(&mut level, "minecraft:axolotl_bucket");
    level.with_player_mut(1, |p| {
        let mut data = NbtCompound::new();
        data.insert("Age", NbtTag::Int(-3));
        p.inventory
            .get_mut(36)
            .unwrap()
            .components_mut()
            .bucket_entity_data = Some(Box::new(data));
    });
    use_bucket(&handle, 1, 0., 90.);
    level.tick().await;
    let kind = MobKind::from_spawn_egg("minecraft:axolotl_spawn_egg").unwrap();
    let fish = level.find_mobs_by_kind(kind)[0];
    assert_eq!(level.mob_is_baby(fish), Some(true));
    for _ in 0..4 {
        level.tick().await;
    }
    assert_eq!(level.mob_is_baby(fish), Some(false));
}

#[tokio::test]
async fn tadpole_becomes_one_persistent_named_frog() {
    use zcraft::nbt::{NbtCompound, NbtTag};
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Grow");
    level.tick().await;
    level.set_entity_position(1, Vec3::new(1.5, 70., 0.5));
    level
        .set_world_block(OUTPUT.offset(0, -1, 0), block("minecraft:stone"))
        .await;
    equip_bucket(&mut level, "minecraft:tadpole_bucket");
    level.with_player_mut(1, |p| {
        let mut data = NbtCompound::new();
        data.insert("Age", NbtTag::Int(23998));
        let comp = p.inventory.get_mut(36).unwrap().components_mut();
        comp.bucket_entity_data = Some(Box::new(data));
        comp.custom_name = Some("Bean".into());
    });
    use_bucket(&handle, 1, 0., 90.);
    for _ in 0..4 {
        level.tick().await;
    }
    assert!(
        level
            .find_mobs_by_kind(MobKind::from_spawn_egg("minecraft:tadpole_spawn_egg").unwrap())
            .is_empty()
    );
    let frogs =
        level.find_mobs_by_kind(MobKind::from_spawn_egg("minecraft:frog_spawn_egg").unwrap());
    assert_eq!(frogs.len(), 1);
    let tag = level.entity_to_nbt(frogs[0]).unwrap();
    assert_eq!(tag.get_string("CustomName"), Some("Bean"));
    assert_eq!(tag.get_byte("PersistenceRequired"), Some(1));
}

#[tokio::test]
async fn axolotls_return_water_buckets_and_cannot_breed_on_cooldown() {
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Breed");
    level.tick().await;
    level.set_entity_position(1, Vec3::new(1.5, 70., 0.5));
    let kind = MobKind::from_spawn_egg("minecraft:axolotl_spawn_egg").unwrap();
    let a = level.spawn_mob(kind, Vec3::new(2., 70., 0.5)).unwrap();
    let b = level.spawn_mob(kind, Vec3::new(3., 70., 0.5)).unwrap();
    for (target_id, expected) in [
        (a, "minecraft:water_bucket"),
        (b, "minecraft:water_bucket"),
        (a, "minecraft:tropical_fish_bucket"),
    ] {
        equip_bucket(&mut level, "minecraft:tropical_fish_bucket");
        handle.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id,
            hand: 0,
        });
        level.tick().await;
        assert_eq!(
            level.with_player(1, |p| p.inventory.get(36).clone()),
            ItemStack::from_name(expected, 1)
        );
    }
    assert_eq!(level.find_mobs_by_kind(kind).len(), 2);
    for _ in 0..150 {
        for (id, x) in [(a, 2.), (b, 3.)] {
            level.set_entity_position(id, Vec3::new(x, 70., 0.5));
        }
        level.tick().await;
        if level.find_mobs_by_kind(kind).len() == 3 {
            break;
        }
    }
    assert_eq!(level.find_mobs_by_kind(kind).len(), 3);
    for id in [a, b] {
        assert!((5997..=6000).contains(&level.entity_to_nbt(id).unwrap().get_int("Age").unwrap()));
    }
}

#[tokio::test]
async fn pufferfish_ignore_creative_and_inflate_near_survival_players() {
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Puff");
    level.tick().await;
    level
        .set_world_block(OUTPUT.offset(0, -1, 0), block("minecraft:stone"))
        .await;
    level.set_entity_position(1, Vec3::new(1.5, 70., 0.5));
    let kind = MobKind::from_spawn_egg("minecraft:pufferfish_spawn_egg").unwrap();
    let id = level.spawn_mob(kind, Vec3::new(1.5, 70., 0.5)).unwrap();
    for (mode, expected) in [(GameMode::Creative, 0), (GameMode::Survival, 1)] {
        level.with_player_mut(1, |p| p.game_mode = mode);
        // Allow one selector update and the next Pufferfish.tick.
        for _ in 0..3 {
            level.tick().await;
        }
        assert_eq!(
            level.entity_to_nbt(id).unwrap().get_int("PuffState"),
            Some(expected)
        );
    }
}

#[tokio::test]
async fn frog_variant_uses_spawn_biome_and_survives_reload() {
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Frog");
    level.tick().await;
    level
        .set_world_block(OUTPUT, block("minecraft:stone"))
        .await;
    let kind = MobKind::from_spawn_egg("minecraft:frog_spawn_egg").unwrap();
    for (i, (biome, variant)) in [
        ("minecraft:plains", "minecraft:temperate"),
        ("minecraft:desert", "minecraft:warm"),
        ("minecraft:snowy_plains", "minecraft:cold"),
    ]
    .into_iter()
    .enumerate()
    {
        let chunk = level.chunks.get_loaded_sync(OUTPUT.chunk_pos()).unwrap();
        {
            let mut guard = chunk.write().unwrap();
            let index = ((OUTPUT.y - guard.min_y()) >> 4) as usize;
            guard.sections_mut()[index]
                .set_uniform_biome(GameRegistries::global().biome_id(biome).unwrap());
        }
        let id = level.spawn_mob(kind, Vec3::new(1.5, 71., 0.5)).unwrap();
        let tag = level.entity_to_nbt(id).unwrap();
        assert_eq!(tag.get_string("variant"), Some(variant));
        level.remove_entity(id);
        let restored = 900 + i as i32;
        assert!(level.spawn_entity_from_nbt(restored, &tag));
        assert_eq!(
            level.entity_to_nbt(restored).unwrap().get_string("variant"),
            Some(variant)
        );
    }
}

#[tokio::test]
async fn pufferfish_sting_applies_poison_only_after_successful_damage() {
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Sting");
    level.tick().await;
    level.set_entity_position(1, Vec3::new(1.5, 70., 0.5));
    level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
    let kind = MobKind::from_spawn_egg("minecraft:pufferfish_spawn_egg").unwrap();
    level.spawn_mob(kind, Vec3::new(1.5, 70., 0.5)).unwrap();
    level.with_living_mut(1, |l| l.invulnerable_ticks = 5);
    level.tick().await;
    level.tick().await;
    assert!(level.with_player(1, |p| p.effects.is_empty()).unwrap());
    level.with_living_mut(1, |l| l.invulnerable_ticks = 0);
    level.tick().await;
    assert_eq!(level.entity_health(1), Some(18.));
    assert!(
        level
            .with_player(1, |p| zcraft::entity::has_effect(
                &p.effects,
                "minecraft:poison"
            ))
            .unwrap()
    );
}

#[tokio::test]
async fn axolotl_hunts_in_water_and_plays_dead_after_nonlethal_hit() {
    use zcraft::world::noise::coord_hash;
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Hunt");
    level.tick().await;
    level.set_entity_position(1, Vec3::new(2.5, 70., 0.5));
    level
        .set_world_block(OUTPUT, block("minecraft:water"))
        .await;
    let ax = level
        .spawn_mob(
            MobKind::from_spawn_egg("minecraft:axolotl_spawn_egg").unwrap(),
            Vec3::new(1.5, 70., 0.5),
        )
        .unwrap();
    let cod = level
        .spawn_mob(
            MobKind::from_spawn_egg("minecraft:cod_spawn_egg").unwrap(),
            Vec3::new(1.75, 70., 0.5),
        )
        .unwrap();
    let before = level.entity_health(cod).unwrap();
    for _ in 0..25 {
        level.set_entity_position(ax, Vec3::new(1.5, 70., 0.5));
        level.set_entity_position(cod, Vec3::new(1.75, 70., 0.5));
        level.tick().await;
        if level.entity_health(cod) != Some(before) {
            break;
        }
    }
    assert_eq!(
        level.mob_brain_activity(ax),
        Some(zcraft::entity::Activity::Fight)
    );
    assert_eq!(level.entity_health(cod), Some(before - 2.));
    assert_eq!(level.mob_target(ax), Some(Some(cod)));
    level.current_tick = (2..1000)
        .find(|&tick| coord_hash(tick, ax, 1, 17).is_multiple_of(3))
        .unwrap() as u64;
    assert!(level.hurt(ax, Some(1), zcraft::api::DamageKind::Melee, 3.));
    let hurt = level.entity_health(ax).unwrap();
    level.tick().await;
    assert_eq!(level.mob_target(ax), Some(None));
    assert_eq!(
        level.mob_brain_activity(ax),
        Some(zcraft::entity::Activity::PlayDead)
    );
    assert_eq!(level.entity_health(ax), Some(hurt + 1.));
    assert!(
        level
            .entity_to_nbt(ax)
            .unwrap()
            .get_long("ZCraftHuntingCooldown")
            .unwrap()
            > 0
    );
}

fn filled_pot(name: &str, level: &str) -> u32 {
    BlockStateTable::global()
        .state_id_from_str_pairs(name, &[("level", level)])
        .unwrap()
}

#[tokio::test]
async fn cauldrons_extinguish_only_on_contact_and_melt_remaining_snow() {
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Fire");
    level.tick().await;
    level.set_weather(false, false, 400);
    level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
    let snow = filled_pot("minecraft:powder_snow_cauldron", "2");
    level.set_world_block(OUTPUT, snow).await;
    level.set_entity_position(1, Vec3::new(1.5, 70.95, 0.5));
    level.with_living_mut(1, |l| l.fire_ticks = 99);
    level.tick().await;
    assert!(level.entity_living(1).unwrap().fire_ticks > 0);
    assert_eq!(level.get_world_block(OUTPUT).await, snow);
    for expected in [
        filled_pot("minecraft:water_cauldron", "1"),
        block("minecraft:cauldron"),
    ] {
        level.set_entity_position(1, Vec3::new(1.5, 70.25, 0.5));
        level.with_living_mut(1, |l| l.fire_ticks = 99);
        level.tick().await;
        assert_eq!(level.entity_living(1).unwrap().fire_ticks, 0);
        assert_eq!(level.get_world_block(OUTPUT).await, expected);
    }
    level
        .set_world_block(OUTPUT, block("minecraft:lava_cauldron"))
        .await;
    level.tick().await;
    assert!(level.entity_living(1).unwrap().fire_ticks > 0);
    assert_eq!(
        level.get_world_block(OUTPUT).await,
        block("minecraft:lava_cauldron")
    );
}

#[tokio::test]
async fn wash_dye_banner_and_shulker_preserves_other_components() {
    use zcraft::nbt::{NbtCompound, NbtTag};
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Wash");
    level.tick().await;
    level.set_entity_position(1, Vec3::new(2.5, 70., 0.5));
    let full = filled_pot("minecraft:water_cauldron", "3");
    level.set_world_block(OUTPUT, full).await;
    equip_bucket(&mut level, "minecraft:leather_helmet");
    click_top(&mut level, &handle, OUTPUT).await;
    assert_eq!(level.get_world_block(OUTPUT).await, full);
    level.with_player_mut(1, |p| {
        p.inventory.get_mut(36).unwrap().components_mut().dyed_color = Some(0xabcdef)
    });
    let helmet = click_top(&mut level, &handle, OUTPUT).await;
    assert_eq!(helmet.components().dyed_color, None);
    assert_eq!(
        level.get_world_block(OUTPUT).await,
        filled_pot("minecraft:water_cauldron", "2")
    );
    equip_bucket(&mut level, "minecraft:white_banner");
    let mut tag = NbtCompound::new();
    let layers = ["minecraft:cross", "minecraft:circle"].map(|pattern| {
        let mut layer = NbtCompound::new();
        layer.insert("pattern", NbtTag::String(pattern.into()));
        layer.insert("color", NbtTag::String("red".into()));
        NbtTag::Compound(layer)
    });
    tag.insert("minecraft:banner_patterns", NbtTag::List(layers.to_vec()));
    level.with_player_mut(1, |p| {
        p.inventory
            .get_mut(36)
            .unwrap()
            .set_components(zcraft::entity::ItemComponents::from_nbt(&tag))
    });
    let banner = click_top(&mut level, &handle, OUTPUT).await;
    let saved = banner.components().to_nbt().unwrap();
    assert_eq!(
        saved.get_list("minecraft:banner_patterns").unwrap(),
        &layers[..1]
    );
    assert_eq!(
        level.get_world_block(OUTPUT).await,
        filled_pot("minecraft:water_cauldron", "1")
    );
    equip_bucket(&mut level, "minecraft:red_shulker_box");
    level.with_player_mut(1, |p| {
        p.inventory
            .get_mut(36)
            .unwrap()
            .components_mut()
            .custom_name = Some("Kit".into())
    });
    let box_item = click_top(&mut level, &handle, OUTPUT).await;
    assert_eq!(
        box_item.item_id,
        GameRegistries::global()
            .item_id("minecraft:shulker_box")
            .unwrap()
    );
    assert_eq!(box_item.components().custom_name.as_deref(), Some("Kit"));
    assert_eq!(
        level.get_world_block(OUTPUT).await,
        block("minecraft:cauldron")
    );
}

#[tokio::test]
async fn tadpole_feeding_uses_whole_seconds_and_respects_age_lock() {
    use zcraft::nbt::NbtTag;
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Feed");
    level.tick().await;
    level.set_entity_position(1, Vec3::new(2.5, 70., 0.5));
    let kind = MobKind::from_spawn_egg("minecraft:tadpole_spawn_egg").unwrap();
    let id = level.spawn_mob(kind, Vec3::new(1.5, 70., 0.5)).unwrap();
    let mut tag = level.entity_to_nbt(id).unwrap();
    level.remove_entity(id);
    for (id, locked, expected) in [(900, 0, 4194), (901, 1, 2013)] {
        tag.insert("Age", NbtTag::Int(2013));
        tag.insert("AgeLocked", NbtTag::Byte(locked));
        assert!(level.spawn_entity_from_nbt(id, &tag));
        equip_bucket(&mut level, "minecraft:slime_ball");
        handle.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
        level.tick().await;
        assert_eq!(
            level.entity_to_nbt(id).unwrap().get_int("Age"),
            Some(expected)
        );
        assert_eq!(
            level.with_player(1, |p| p.inventory.get(36).is_empty()),
            Some(locked == 0)
        );
        level.remove_entity(id);
    }
}

#[tokio::test]
async fn fish_dry_out_and_restore_air_while_axolotls_can_use_rain() {
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Air");
    level.tick().await;
    level.set_weather(false, false, 1000);
    level.set_entity_position(1, Vec3::new(2.5, 70., 0.5));
    level
        .set_world_block(OUTPUT.offset(0, -1, 0), block("minecraft:stone"))
        .await;
    let kind = MobKind::from_spawn_egg("minecraft:cod_spawn_egg").unwrap();
    let cod = level.spawn_mob(kind, Vec3::new(1.5, 70., 0.5)).unwrap();
    level.with_living_mut(cod, |l| l.air_supply = -19);
    let tag = level.entity_to_nbt(cod).unwrap();
    level.remove_entity(cod);
    assert!(level.spawn_entity_from_nbt(900, &tag));
    let hp = level.entity_health(900).unwrap();
    level.tick().await;
    assert_eq!(level.entity_health(900), Some(hp - 2.));
    assert_eq!(level.entity_living(900).unwrap().air_supply, 0);
    level
        .set_world_block(OUTPUT, block("minecraft:water"))
        .await;
    level.tick().await;
    assert_eq!(level.entity_living(900).unwrap().air_supply, 300);
    level.remove_entity(900);
    level.set_weather(true, false, 500);
    let ax = level
        .spawn_mob(
            MobKind::from_spawn_egg("minecraft:axolotl_spawn_egg").unwrap(),
            Vec3::new(4.5, 70., 0.5),
        )
        .unwrap();
    assert_eq!(level.entity_living(ax).unwrap().air_supply, 6000);
    level.with_living_mut(ax, |l| l.air_supply = 10);
    level.tick().await;
    assert_eq!(level.entity_living(ax).unwrap().air_supply, 6000);
    level
        .set_world_block(BlockPos::new(4, 73, 0), block("minecraft:stone"))
        .await;
    level.tick().await;
    assert_eq!(level.entity_living(ax).unwrap().air_supply, 5999);
}

#[tokio::test]
async fn axolotl_assist_rewards_only_nearby_player_and_caps_regeneration() {
    for nearby in [true, false] {
        let (mut level, handle) = make_level();
        let _rx = join(&handle, 1, "Help");
        level.tick().await;
        level.set_entity_position(1, Vec3::new(2.5, 70., 0.5));
        level
            .set_world_block(OUTPUT, block("minecraft:water"))
            .await;
        let ax = level
            .spawn_mob(
                MobKind::from_spawn_egg("minecraft:axolotl_spawn_egg").unwrap(),
                Vec3::new(1.5, 70., 0.5),
            )
            .unwrap();
        let cod = level
            .spawn_mob(
                MobKind::from_spawn_egg("minecraft:cod_spawn_egg").unwrap(),
                Vec3::new(1.75, 70., 0.5),
            )
            .unwrap();
        for _ in 0..25 {
            level.set_entity_position(ax, Vec3::new(1.5, 70., 0.5));
            level.set_entity_position(cod, Vec3::new(1.75, 70., 0.5));
            level.tick().await;
            if level.mob_target(ax) == Some(Some(cod)) {
                break;
            }
        }
        assert_eq!(level.mob_target(ax), Some(Some(cod)));
        if !nearby {
            level.set_entity_position(1, Vec3::new(30., 70., 0.5));
        }
        level.apply_effect(1, "minecraft:regeneration", 2350, 0);
        level.apply_effect(1, "minecraft:mining_fatigue", 300, 1);
        level.with_living_mut(cod, |l| l.invulnerable_ticks = 0);
        assert!(level.hurt(cod, Some(1), zcraft::api::DamageKind::Melee, 10.));
        level
            .with_player(1, |p| {
                assert_eq!(
                    zcraft::entity::has_effect(&p.effects, "minecraft:mining_fatigue"),
                    !nearby
                );
                assert_eq!(p.effects[0].duration, if nearby { 2400 } else { 2350 });
            })
            .unwrap();
    }
}

#[tokio::test]
async fn frog_tongue_delays_the_kill_and_selects_one_variant_drop() {
    use zcraft::nbt::NbtTag;
    for (variant, food, drop) in [
        (
            "minecraft:cold",
            "magma_cube",
            "minecraft:verdant_froglight",
        ),
        (
            "minecraft:warm",
            "magma_cube",
            "minecraft:pearlescent_froglight",
        ),
        (
            "minecraft:temperate",
            "magma_cube",
            "minecraft:ochre_froglight",
        ),
        ("minecraft:cold", "slime", "minecraft:slime_ball"),
    ] {
        let (mut level, handle) = make_level();
        let _rx = join(&handle, 1, "Tongue");
        level.tick().await;
        level.set_entity_position(1, Vec3::new(8.5, 70., 1.5));
        for x in 0..7 {
            set(&mut level, x, 69, 1, block("minecraft:stone")).await;
        }
        let frog = level
            .spawn_mob(
                MobKind::from_spawn_egg("minecraft:frog_spawn_egg").unwrap(),
                Vec3::new(3.5, 70., 1.5),
            )
            .unwrap();
        let mut tag = level.entity_to_nbt(frog).unwrap();
        level.remove_entity(frog);
        tag.insert("variant", NbtTag::String(variant.into()));
        assert!(level.spawn_entity_from_nbt(900, &tag));
        assert!(level.set_mob_brain_memory(
            900,
            zcraft::entity::MemoryModuleType::LongJumpCooldownTicks,
            zcraft::entity::MemoryValue::Int(100),
        ));
        let prey = level
            .spawn_mob(
                MobKind::from_spawn_egg(&format!("minecraft:{food}_spawn_egg")).unwrap(),
                Vec3::new(4.5, 70., 1.5),
            )
            .unwrap();
        assert!(level.set_mob_no_ai(prey, true));
        let mut tongue_started = false;
        for _ in 0..200 {
            level.tick().await;
            if level.entity_velocity(prey).is_some_and(|v| v.x < 0.) {
                tongue_started = true;
                break;
            }
        }
        assert!(tongue_started, "frog tongue must pull prey toward it");
        assert_eq!(level.mob_target(900), Some(Some(prey)));
        for _ in 0..6 {
            level.tick().await;
        }
        assert!(level.has_entity(prey), "tongue must delay the kill");
        for _ in 0..200 {
            level.tick().await;
            if !level.has_entity(prey) {
                break;
            }
        }
        assert!(!level.has_entity(prey));
        let expected = GameRegistries::global().item_id(drop).unwrap();
        assert!(
            level.any_item_entity(|e| e.stack.item_id == expected && e.stack.count == 1),
            "{drop}"
        );
        assert!(!level.any_item_entity(|e| e.stack.item_id != expected));
        for _ in 0..200 {
            level.tick().await;
            if level.mob_target(900) == Some(None) {
                break;
            }
        }
        assert_eq!(level.mob_target(900), Some(None));
    }
}

#[tokio::test]
async fn frog_ignores_large_cubes_and_food_behind_a_wall() {
    use zcraft::nbt::NbtTag;
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Large");
    level.tick().await;
    level.set_entity_position(1, Vec3::new(8.5, 70., 1.5));
    let frog = level
        .spawn_mob(
            MobKind::from_spawn_egg("minecraft:frog_spawn_egg").unwrap(),
            Vec3::new(3.5, 70., 1.5),
        )
        .unwrap();
    let prey = level
        .spawn_mob(MobKind::MagmaCube, Vec3::new(4.5, 70., 1.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(prey).unwrap();
    level.remove_entity(prey);
    tag.insert("Size", NbtTag::Int(1));
    assert!(level.spawn_entity_from_nbt(900, &tag));
    assert_eq!(level.entity_to_nbt(900).unwrap().get_int("Size"), Some(1));
    assert_eq!(level.entity_living(900).unwrap().max_health, 4.);
    set(&mut level, 2, 70, 1, block("minecraft:stone")).await;
    level
        .spawn_mob(MobKind::MagmaCube, Vec3::new(1.5, 70., 1.5))
        .unwrap();
    level.tick().await;
    assert_eq!(level.mob_target(frog), Some(None));
    assert!(level.has_entity(900));
}

#[tokio::test]
async fn a7_tropical_fish_rejoins_school_after_bucket_release() {
    let (mut level, handle) = make_level();
    let _rx = join(&handle, 1, "Tropical");
    level.tick().await;
    level.set_entity_position(1, Vec3::new(1.5, 70., 0.5));
    level.with_player_mut(1, |p| p.game_mode = GameMode::Creative);
    let kind = MobKind::by_name("tropical_fish").unwrap();
    for x in 0..=6 {
        for y in 69..=71 {
            for z in -1..=1 {
                let wet = y == 70 && z == 0 && (1..=5).contains(&x);
                level
                    .set_world_block(
                        BlockPos::new(x, y, z),
                        block(if wet {
                            "minecraft:water"
                        } else {
                            "minecraft:stone"
                        }),
                    )
                    .await;
            }
        }
    }
    for x in [2.5, 4.5] {
        level.spawn_mob(kind, Vec3::new(x, 70., 0.5)).unwrap();
    }
    for _ in 0..230 {
        level.tick().await;
    }
    let follower = level
        .find_mobs_by_kind(kind)
        .into_iter()
        .find(|&id| level.fish_school(id).unwrap().0.is_some())
        .unwrap();
    let head = level.fish_school(follower).unwrap().0.unwrap();
    level.set_entity_position(follower, Vec3::new(2.5, 70., 0.5));
    equip_bucket(&mut level, "minecraft:water_bucket");
    handle.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: follower,
        hand: 0,
    });
    level.tick().await;
    assert!(!level.has_entity(follower));
    assert_eq!(level.fish_school(head), Some((None, 1)));
    level.set_world_block(OUTPUT, 0).await;
    let bucket = click_top(&mut level, &handle, OUTPUT.offset(0, -1, 0)).await;
    assert_eq!(bucket, ItemStack::from_name("minecraft:bucket", 1).unwrap());
    let released = level
        .find_mobs_by_kind(kind)
        .into_iter()
        .find(|&id| id != head)
        .unwrap();
    assert_eq!(
        level
            .entity_to_nbt(released)
            .unwrap()
            .get_byte("FromBucket"),
        Some(1)
    );
    assert_eq!(level.fish_school(released), Some((None, 1)));
    level.with_player_mut(1, |p| p.game_mode = GameMode::Creative);
    for _ in 0..230 {
        level.tick().await;
    }
    assert!(
        level.fish_school(released).unwrap().0 == Some(head)
            || level.fish_school(head).unwrap().0 == Some(released)
    );
}
