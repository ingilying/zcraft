//! P5 vehicle, rail and moving-piston checks.

use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::watch;
use uuid::Uuid;

use zcraft::core::{BlockPos, BlockStateTable, GameRegistries, Vec3};
use zcraft::entity::{GameMode, MobKind, VehicleKind};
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

fn join_player(handle: &LevelHandle, entity_id: i32, name: &str) -> OutboundReceiver {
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

async fn set(level: &mut ServerLevel, x: i32, y: i32, z: i32, state: u32) {
    level.set_world_block(BlockPos::new(x, y, z), state).await;
}

fn state(name: &str, props: &[(&str, &str)]) -> u32 {
    BlockStateTable::global()
        .state_id(
            name,
            &props
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect::<Vec<_>>(),
        )
        .unwrap()
}

#[tokio::test]
async fn boat_paddles_float_bubbles_and_uses_ice_friction() {
    let (mut level, handle) = make_level();
    let _rx = join_player(&handle, 1, "Rower");
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(4, -48, 4).chunk_pos())
        .await
        .unwrap();
    level.tick().await;
    // Ice vs stone land friction.
    let ice = block("minecraft:ice");
    for x in 2..=6 {
        for z in 1..=7 {
            set(&mut level, x, -49, z, ice).await;
        }
    }
    let ice_boat = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, Vec3::new(4.5, -48., 4.5));
    level.set_entity_velocity(ice_boat, Vec3::new(1., 0., 0.));
    level.set_entity_on_ground(ice_boat, true);
    level.tick().await;
    let ice_moved = level.entity_position(ice_boat).unwrap().x - 4.5;
    assert!((ice_moved - 0.98).abs() < 1e-6, "ice friction {ice_moved}");
    level.remove_entity(ice_boat);

    // Paddling both sides drives the boat forward along its yaw.
    let paddled = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, Vec3::new(4.5, -48., 4.5));
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.riding_vehicle_id = Some(paddled);
    });
    if let Some(v) = level
        .entities
        .query_one_mut::<&mut zcraft::entity::VehicleData>(paddled)
    {
        v.passenger_id = Some(1);
    }
    level.set_entity_transform(1, Vec3::new(4.5, -48., 4.5), Some(0.), Some(0.), true);
    handle.send(LevelAction::PlayerPaddleBoat {
        entity_id: 1,
        left: true,
        right: true,
    });
    level.tick().await;
    assert!(
        level.entity_position(paddled).unwrap().z > 4.5,
        "both paddles push forward"
    );
    level.remove_entity(paddled);
    level.with_player_mut(1, |p| p.riding_vehicle_id = None);

    // Bubble column launches an unoccupied boat after 60 ticks.
    let bubble = state("minecraft:bubble_column", &[("drag", "false")]);
    let water = block("minecraft:water");
    set(&mut level, 8, -49, 8, block("minecraft:soul_sand")).await;
    for x in 7..=9 {
        for z in 7..=9 {
            set(
                &mut level,
                x,
                -48,
                z,
                if x == 8 && z == 8 { bubble } else { water },
            )
            .await;
        }
    }
    let bubbled = level.spawn_vehicle(
        DIM_OVERWORLD,
        VehicleKind::Boat,
        Vec3::new(8.5, -47.55, 8.5),
    );
    let start_y = level.entity_position(bubbled).unwrap().y;
    let mut max_y = start_y;
    for _ in 0..70 {
        level.tick().await;
        max_y = max_y.max(level.entity_position(bubbled).unwrap().y);
    }
    assert!(max_y > start_y + 0.1, "bubble launch {start_y} -> {max_y}");
}

#[tokio::test]
async fn horse_controls_jump_charges_and_dismounts_to_free_space() {
    let (mut level, handle) = make_level();
    let _rx = join_player(&handle, 1, "Rider");
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(4, -48, 4).chunk_pos())
        .await
        .unwrap();
    level.tick().await;
    level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
    let horse = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Horse, Vec3::new(4.5, -48., 4.5));
    level.set_entity_on_ground(horse, true);
    assert!(level.mount_vehicle(1, horse));
    level.set_entity_transform(1, Vec3::new(4.5, -48., 4.5), Some(0.), Some(0.), true);
    handle.send(LevelAction::PlayerInput {
        entity_id: 1,
        flags: 0x01, // forward
    });
    let z0 = level.entity_position(horse).unwrap().z;
    level.tick().await;
    assert!(level.entity_position(horse).unwrap().z > z0);
    handle.send(LevelAction::PlayerInput {
        entity_id: 1,
        flags: 0,
    });
    handle.send(LevelAction::PlayerCommandState {
        entity_id: 1,
        action: 3,
        data: 90,
    });
    level.tick().await;
    let tf = level.entity_transform(horse).unwrap();
    assert!(tf.position.y > -48.0, "horse jump {}", tf.position.y);
    assert!(level.entity_velocity(horse).unwrap().y > 0.0);

    // Wall on the east forces dismount to the free west side.
    let stone = block("minecraft:stone");
    set(&mut level, 5, -48, 4, stone).await;
    set(&mut level, 5, -47, 4, stone).await;
    let horse_pos = Vec3::new(4.5, -48., 4.5);
    level.set_entity_position(horse, horse_pos);
    level.set_entity_velocity(horse, Vec3::ZERO);
    level.dismount_vehicle(1);
    let ppos = level.entity_position(1).unwrap();
    assert!(ppos.x < horse_pos.x, "dismount to free side {ppos:?}");
}

#[tokio::test]
async fn old_minecart_follows_curves_slopes_derails_and_collides() {
    let (mut level, handle) = make_level();
    let _rx = join_player(&handle, 1, "Observer");
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(10, -48, 10).chunk_pos())
        .await
        .unwrap();
    level.tick().await;
    // Ascending rail lifts the cart onto the slope.
    let slope = state("minecraft:rail", &[("shape", "ascending_east")]);
    set(&mut level, 10, -48, 10, slope).await;
    let slope_cart = level.spawn_vehicle(
        DIM_OVERWORLD,
        VehicleKind::Minecart,
        Vec3::new(10.5, -48., 10.5),
    );
    level.set_entity_velocity(slope_cart, Vec3::new(0.2, 0., 0.));
    level.tick().await;
    assert!(level.entity_position(slope_cart).unwrap().y > -47.9);

    // Curved rail: velocity is projected onto the diagonal exit axis.
    let curve = state("minecraft:rail", &[("shape", "south_east")]);
    set(&mut level, 12, -48, 10, curve).await;
    let curve_cart = level.spawn_vehicle(
        DIM_OVERWORLD,
        VehicleKind::Minecart,
        Vec3::new(12.5, -48., 10.5),
    );
    level.set_entity_velocity(curve_cart, Vec3::new(0.2, 0., 0.1));
    level.tick().await;
    let ctf = level.entity_transform(curve_cart).unwrap();
    assert!(ctf.position.x > 12.5 || ctf.position.z != 10.5);

    // Derailed cart stays limited by land speed and slows down.
    let derailed = level.spawn_vehicle(
        DIM_OVERWORLD,
        VehicleKind::Minecart,
        Vec3::new(14.5, -48., 10.5),
    );
    level.set_entity_on_ground(derailed, true);
    level.set_entity_velocity(derailed, Vec3::new(0.8, 0., 0.));
    level.tick().await;
    let dv = level.entity_velocity(derailed).unwrap();
    assert!(dv.x.abs() <= 0.2 + 1e-6, "derail clamp {dv:?}");

    // Moving cart pushes a nearby pig.
    let rail = state("minecraft:rail", &[("shape", "east_west")]);
    for x in 18..=19 {
        set(&mut level, x, -48, 10, rail).await;
    }
    let cart = level.spawn_vehicle(
        DIM_OVERWORLD,
        VehicleKind::Minecart,
        Vec3::new(18.5, -48., 10.5),
    );
    level.set_entity_velocity(cart, Vec3::new(0.3, 0., 0.));
    let pig = level
        .spawn_mob(MobKind::Pig, Vec3::new(19.0, -48., 10.5))
        .unwrap();
    level.set_entity_active(pig, false);
    level.set_entity_velocity(pig, Vec3::ZERO);
    level.tick().await;
    assert!(level.entity_velocity(pig).unwrap().x > 0.0);
}

#[tokio::test]
async fn distant_mount() {
    let (mut level, h) = make_level();
    let _rx = join_player(&h, 1, "rider");
    level.tick().await;
    level.set_entity_position(1, Vec3::new(2., -48., 2.));
    let boat = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, Vec3::new(100., -48., 2.));
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: boat,
        hand: 0,
    });
    level.tick().await;

    assert!(level.entity_position(1).unwrap().x < 10.);
}
#[tokio::test]
async fn client_mount_requires_same_dimension_and_allows_nearby_boat() {
    let (mut level, h) = make_level();
    let _rx = join_player(&h, 1, "rider");
    level.tick().await;
    let pos = Vec3::new(2., -48., 2.);
    level.set_entity_position(1, pos);
    let boat = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, pos);
    let interact = || LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: boat,
        hand: 0,
    };
    level.set_entity_dimension(boat, zcraft::world::DIM_THE_NETHER);
    h.send(interact());
    level.tick().await;
    assert_eq!(level.with_player(1, |p| p.riding_vehicle_id), Some(None));
    level.set_entity_dimension(boat, DIM_OVERWORLD);
    h.send(interact());
    level.tick().await;
    assert_eq!(
        level.with_player(1, |p| p.riding_vehicle_id),
        Some(Some(boat))
    );
}
