//! P4 entity movement, projectile hit selection and gravity-entity audit checks.

use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::watch;
use uuid::Uuid;

use zcraft::core::{BlockPos, BlockStateTable, GameRegistries, GameplayTables, Vec3};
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

fn block(name: &str) -> u32 {
    GameRegistries::global()
        .block_state_id(name)
        .unwrap_or_else(|| panic!("missing {name}"))
}

async fn set(level: &mut ServerLevel, x: i32, y: i32, z: i32, state: u32) {
    level.set_world_block(BlockPos::new(x, y, z), state).await;
}

#[tokio::test]
async fn projectile_margin_is_time_based_and_arrow_margin_stops_at_walls() {
    let (mut level, _handle) = make_level();
    let target = level
        .spawn_mob(MobKind::Zombie, Vec3::new(5.5, 80.0, 0.5))
        .unwrap();
    let hp = level.entity_health(target).unwrap();
    let arrow = level
        .spawn_projectile_in(
            DIM_OVERWORLD,
            0,
            ProjectileKind::Arrow,
            Vec3::new(4.89, 80.5, 0.0),
            Vec3::new(0.02, 0.0, 0.0),
        )
        .unwrap();

    for tick in 1..=8 {
        level.set_entity_position(arrow, Vec3::new(4.89, 80.5, 0.0));
        level.set_entity_velocity(arrow, Vec3::new(0.02, 0.0, 0.0));
        level.tick_projectiles().await;
        if tick < 8 {
            assert!(
                level.has_entity(arrow),
                "margin must be below the grazing offset before tick 8 (tick {tick})"
            );
        } else {
            assert!(!level.has_entity(arrow), "margin reaches 0.3 on tick 8");
            assert!(level.entity_health(target).unwrap() < hp);
        }
    }

    // A wall between the grazing hit point and the target surface blocks the margin hit.
    set(&mut level, 5, 80, 0, block("minecraft:stone")).await;
    let arrow = level
        .spawn_projectile_in(
            DIM_OVERWORLD,
            0,
            ProjectileKind::Arrow,
            Vec3::new(4.89, 80.5, 0.0),
            Vec3::new(0.02, 0.0, 0.0),
        )
        .unwrap();
    for _ in 0..8 {
        level.set_entity_position(arrow, Vec3::new(4.89, 80.5, 0.0));
        level.set_entity_velocity(arrow, Vec3::new(0.02, 0.0, 0.0));
        level.tick_projectiles().await;
    }
    assert!(
        level.has_entity(arrow),
        "arrow grazing the target from behind a wall must not hit"
    );
}

#[tokio::test]
async fn experience_orb_uses_water_buoyancy_and_matches_air_gravity() {
    let (mut level, _handle) = make_level();
    for x in 7..=9 {
        for z in 7..=9 {
            set(&mut level, x, 79, z, block("minecraft:stone")).await;
            if x == 8 && z == 8 {
                set(&mut level, x, 80, z, block("minecraft:water")).await;
            } else {
                set(&mut level, x, 80, z, block("minecraft:stone")).await;
            }
        }
    }
    let wet = level.spawn_experience_orbs(DIM_OVERWORLD, Vec3::new(8.5, 80.1, 8.5), 1)[0];
    level.set_entity_velocity(wet, Vec3::ZERO);
    let dry = level.spawn_experience_orbs(DIM_OVERWORLD, Vec3::new(12.5, 80.5, 8.5), 1)[0];
    level.set_entity_velocity(dry, Vec3::ZERO);
    let wet_start = level.entity_position(wet).unwrap();
    let dry_start = level.entity_position(dry).unwrap();

    level.tick().await;
    let wet_pos = level.entity_position(wet).unwrap();
    let wet_vel = level.entity_velocity(wet).unwrap();
    let dry_pos = level.entity_position(dry).unwrap();
    let dry_vel = level.entity_velocity(dry).unwrap();
    assert!(
        wet_pos.y > wet_start.y,
        "orb in water must rise: {wet_pos:?}"
    );
    assert!(
        (wet_pos.y - wet_start.y - f64::from(0.0005_f32)).abs() < 1e-9,
        "water buoyancy step: {}",
        wet_pos.y - wet_start.y
    );
    assert!(
        (wet_vel.y - f64::from(0.0005_f32) * f64::from(0.98_f32)).abs() < 1e-9,
        "water drag: {wet_vel:?}"
    );
    assert!((dry_pos.y - (dry_start.y - 0.03)).abs() < 1e-9);
    assert!((dry_vel.y - (-0.03 * f64::from(0.98_f32))).abs() < 1e-9);
}

#[tokio::test]
async fn falling_anvil_damages_entities_and_sand_drops_on_torch() {
    let (mut level, _handle) = make_level();
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    level.set_entity_active(zombie, false);
    let hp = level.entity_health(zombie).unwrap();
    set(&mut level, 8, -40, 8, block("minecraft:anvil")).await;
    for _ in 0..40 {
        level.tick().await;
    }
    assert_eq!(
        GameRegistries::global()
            .block_name_from_state(
                level.get_world_block_sync(DIM_OVERWORLD, BlockPos::new(8, -48, 8))
            )
            .as_deref(),
        Some("minecraft:anvil")
    );
    assert_eq!(
        level.entity_health(zombie),
        Some(hp - 14.0),
        "8-block anvil fall deals ceil(8-1)*2 damage"
    );

    let torch = block("minecraft:torch");
    let sand = block("minecraft:sand");
    set(&mut level, 4, -48, 4, torch).await;
    set(&mut level, 4, -44, 4, sand).await;
    for _ in 0..50 {
        level.tick().await;
    }
    assert_eq!(
        level.get_world_block_sync(DIM_OVERWORLD, BlockPos::new(4, -48, 4)),
        torch,
        "torch remains when sand drops as an item"
    );
    assert!(
        level
            .any_item_entity(|item| item.stack.item_id
                == ItemStack::from_name("minecraft:sand", 1).unwrap().item_id),
        "sand falling onto a torch must drop as an item"
    );
}

#[tokio::test]
async fn primed_tnt_lands_on_slab_top_and_passes_through_torch() {
    let (mut level, _handle) = make_level();
    let slab = BlockStateTable::global()
        .state_id(
            "minecraft:stone_slab",
            &[("type".to_owned(), "bottom".to_owned())],
        )
        .unwrap();
    set(&mut level, 4, -48, 4, slab).await;
    let on_slab = level
        .prime_tnt(DIM_OVERWORLD, BlockPos::new(4, -44, 4), None, 100)
        .await;
    let torch = block("minecraft:torch");
    set(&mut level, 6, -48, 6, torch).await;
    let on_torch = level
        .prime_tnt(DIM_OVERWORLD, BlockPos::new(6, -44, 6), None, 100)
        .await;
    for _ in 0..50 {
        level.tick().await;
    }
    let slab_pos = level.entity_transform(on_slab).unwrap();
    let torch_pos = level.entity_transform(on_torch).unwrap();
    assert!((slab_pos.position.y - (-47.5)).abs() < 1e-6, "{slab_pos:?}");
    assert!(slab_pos.on_ground);
    assert!(
        (torch_pos.position.y - (-48.0)).abs() < 1e-6,
        "{torch_pos:?}"
    );
    assert!(torch_pos.on_ground);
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

#[tokio::test]
async fn melee_knockback_matches_paper_default_and_sprint_impulse() {
    let (mut level, handle) = make_level();
    let _rx = join_player(&handle, 1, "Attacker");
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(0, -48, 0).chunk_pos())
        .await
        .unwrap();
    level.tick().await;
    level.set_entity_transform(1, Vec3::new(0.5, -48., 0.5), None, None, true);
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.ticks_since_last_attack = 20;
        let slot = p.inventory.selected_slot_index();
        p.inventory.set(
            slot,
            ItemStack::from_name("minecraft:iron_sword", 1).unwrap(),
        );
    });
    let target = level
        .spawn_mob(MobKind::Pig, Vec3::new(2.5, -48., 0.5))
        .unwrap();
    level.set_entity_on_ground(target, true);
    level.set_entity_velocity(target, Vec3::ZERO);
    assert!(level.hurt(target, Some(1), zcraft::api::DamageKind::Melee, 1.0));
    let default = level.entity_velocity(target).unwrap();
    assert!((default.x - 0.4).abs() < 1e-9, "{default:?}");
    assert!((default.y - 0.4).abs() < 1e-9, "{default:?}");
    assert_eq!(default.z, 0.);

    let (mut level, handle) = make_level();
    let mut rx = join_player(&handle, 1, "Sprinter");
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(0, -48, 0).chunk_pos())
        .await
        .unwrap();
    level.tick().await;
    level.set_entity_transform(1, Vec3::new(0.5, -48., 0.5), None, None, true);
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.ticks_since_last_attack = 20;
        p.sprinting = true;
        let slot = p.inventory.selected_slot_index();
        p.inventory.set(
            slot,
            ItemStack::from_name("minecraft:iron_sword", 1).unwrap(),
        );
    });
    let target = level
        .spawn_mob(MobKind::Pig, Vec3::new(2.5, -48., 0.5))
        .unwrap();
    level.set_entity_on_ground(target, true);
    level.set_entity_velocity(target, Vec3::ZERO);
    handle.send(LevelAction::PlayerAttack {
        attacker_id: 1,
        target_id: target,
    });
    level.tick().await;
    let mut sprint = None;
    while let Ok(pkt) = rx.try_recv() {
        if pkt.id != zcraft::protocol::packets::ids::PLAY_CB_SET_ENTITY_MOTION {
            continue;
        }
        let mut r = zcraft::protocol::PacketReader::new(&pkt.body);
        if r.read_varint().unwrap() == target {
            sprint = Some(r.read_lp_vec3().unwrap());
        }
    }
    let sprint = sprint.expect("missing target knockback packet");
    // Default hit (0.4 along +X) then the attacker-facing +Z extra 0.5.
    assert!((sprint.x - 0.2).abs() < 1e-3, "{sprint:?}");
    assert!((sprint.y - 0.4).abs() < 1e-3, "{sprint:?}");
    assert!((sprint.z - 0.5).abs() < 1e-3, "{sprint:?}");
    assert_eq!(
        level.with_player(1, |p| p.sprinting),
        Some(false),
        "sprint hit must clear the attacker's sprinting state"
    );
}

#[tokio::test]
async fn knockback_enchantment_adds_extra_knockback_without_sprint() {
    let (mut level, handle) = make_level();
    let mut rx = join_player(&handle, 1, "Enchanter");
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(0, -48, 0).chunk_pos())
        .await
        .unwrap();
    level.tick().await;
    level.set_entity_transform(1, Vec3::new(0.5, -48., 0.5), None, None, true);
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.ticks_since_last_attack = 20;
        let slot = p.inventory.selected_slot_index();
        let mut sword = ItemStack::from_name("minecraft:iron_sword", 1).unwrap();
        let kb = GameplayTables::global()
            .enchantment_id("minecraft:knockback")
            .unwrap() as u16;
        sword.components_mut().enchantments.push((kb, 1));
        p.inventory.set(slot, sword);
    });
    let target = level
        .spawn_mob(MobKind::Pig, Vec3::new(2.5, -48., 0.5))
        .unwrap();
    level.set_entity_on_ground(target, true);
    level.set_entity_velocity(target, Vec3::ZERO);
    handle.send(LevelAction::PlayerAttack {
        attacker_id: 1,
        target_id: target,
    });
    level.tick().await;
    let mut motion = None;
    while let Ok(pkt) = rx.try_recv() {
        if pkt.id != zcraft::protocol::packets::ids::PLAY_CB_SET_ENTITY_MOTION {
            continue;
        }
        let mut r = zcraft::protocol::PacketReader::new(&pkt.body);
        if r.read_varint().unwrap() == target {
            motion = Some(r.read_lp_vec3().unwrap());
        }
    }
    let motion = motion.expect("missing target knockback packet");
    // Default hit (0.4 along +X) then Knockback I (+0.5 along attacker facing +Z).
    assert!((motion.x - 0.2).abs() < 1e-3, "{motion:?}");
    assert!((motion.y - 0.4).abs() < 1e-3, "{motion:?}");
    assert!((motion.z - 0.5).abs() < 1e-3, "{motion:?}");
}

#[tokio::test]
async fn knockback_resistance_reduces_or_eliminates_horizontal_knockback() {
    let (mut level, handle) = make_level();
    let _rx = join_player(&handle, 1, "Attacker");
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(0, -48, 0).chunk_pos())
        .await
        .unwrap();
    level.tick().await;
    level.set_entity_transform(1, Vec3::new(0.5, -48., 0.5), None, None, true);
    let golem = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(2.5, -48., 0.5))
        .unwrap();
    level.set_entity_on_ground(golem, true);
    level.set_entity_velocity(golem, Vec3::ZERO);
    assert!(level.hurt(golem, Some(1), zcraft::api::DamageKind::Melee, 1.0));
    let golem_vel = level.entity_velocity(golem).unwrap();
    assert!(golem_vel.x.abs() < 1e-9, "{golem_vel:?}");
    assert!(golem_vel.z.abs() < 1e-9, "{golem_vel:?}");

    let hoglin = level
        .spawn_mob(
            MobKind::from_spawn_egg("minecraft:hoglin_spawn_egg").unwrap(),
            Vec3::new(4.5, -48., 0.5),
        )
        .unwrap();
    level.set_entity_on_ground(hoglin, true);
    level.set_entity_velocity(hoglin, Vec3::ZERO);
    assert!(level.hurt(hoglin, Some(1), zcraft::api::DamageKind::Melee, 1.0));
    let hoglin_vel = level.entity_velocity(hoglin).unwrap();
    // Hoglin resistance 0.6 -> 0.4 * (1 - 0.6) = 0.16.
    assert!((hoglin_vel.x - 0.16).abs() < 1e-6, "{hoglin_vel:?}");
    assert!((hoglin_vel.y - 0.16).abs() < 1e-6, "{hoglin_vel:?}");
}

#[tokio::test]
async fn arrow_knockback_follows_projectile_motion_not_shooter_position() {
    let (mut level, handle) = make_level();
    let _rx = join_player(&handle, 1, "Archer");
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(0, -48, 0).chunk_pos())
        .await
        .unwrap();
    level.tick().await;
    // Shooter sits to the +Z side so radial knockback would point -Z.
    level.set_entity_transform(1, Vec3::new(5.5, 80.0, 5.5), None, None, true);
    let target = level
        .spawn_mob(MobKind::Zombie, Vec3::new(5.5, 80.0, 0.5))
        .unwrap();
    level.set_entity_on_ground(target, true);
    level.set_entity_velocity(target, Vec3::ZERO);
    let hp = level.entity_health(target).unwrap();
    level
        .spawn_projectile_in(
            DIM_OVERWORLD,
            1,
            ProjectileKind::Arrow,
            Vec3::new(5.0, 80.5, 0.5),
            Vec3::new(0.6, 0.0, 0.0),
        )
        .unwrap();
    level.tick_projectiles().await;
    assert!(
        level.entity_health(target).unwrap() < hp,
        "arrow must hit target"
    );
    let vel = level.entity_velocity(target).unwrap();
    assert!(
        (vel.x - 0.4).abs() < 1e-6,
        "expected +X projectile knockback: {vel:?}"
    );
    assert!(
        vel.z.abs() < 1e-6,
        "expected no shooter-radial Z knockback: {vel:?}"
    );
    assert!((vel.y - 0.4).abs() < 1e-6, "{vel:?}");
}

#[tokio::test]
async fn sweep_attack_adds_facing_knockback_to_nearby_entities() {
    let (mut level, handle) = make_level();
    let mut rx = join_player(&handle, 1, "Sweeper");
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(0, -48, 0).chunk_pos())
        .await
        .unwrap();
    level.tick().await;
    level.set_entity_transform(1, Vec3::new(0.5, -48., 0.5), None, None, true);
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.ticks_since_last_attack = 20;
        let slot = p.inventory.selected_slot_index();
        p.inventory.set(
            slot,
            ItemStack::from_name("minecraft:iron_sword", 1).unwrap(),
        );
    });
    let target = level
        .spawn_mob(MobKind::Pig, Vec3::new(2.5, -48., 0.5))
        .unwrap();
    let nearby = level
        .spawn_mob(MobKind::Pig, Vec3::new(2.5, -48., 1.5))
        .unwrap();
    for id in [target, nearby] {
        level.set_entity_on_ground(id, true);
        level.set_entity_velocity(id, Vec3::ZERO);
    }
    handle.send(LevelAction::PlayerAttack {
        attacker_id: 1,
        target_id: target,
    });
    level.tick().await;
    let mut motion = None;
    while let Ok(pkt) = rx.try_recv() {
        if pkt.id != zcraft::protocol::packets::ids::PLAY_CB_SET_ENTITY_MOTION {
            continue;
        }
        let mut r = zcraft::protocol::PacketReader::new(&pkt.body);
        if r.read_varint().unwrap() == nearby {
            motion = Some(r.read_lp_vec3().unwrap());
        }
    }
    let vel = motion.expect("missing nearby sweep knockback packet");
    // Default radial knockback (0.4 * (2,1)/sqrt(5)) is halved by the extra
    // facing +Z knockback (0.4), matching Player.doSweepAttack.
    assert!((vel.x - 0.4 / 5.0_f64.sqrt()).abs() < 1e-3, "{vel:?}");
    assert!(
        (vel.z - (0.2 / 5.0_f64.sqrt() + 0.4)).abs() < 1e-3,
        "{vel:?}"
    );
}

#[tokio::test]
async fn gliding_wall_impact_uses_paper_fly_into_wall_damage() {
    let (mut level, handle) = make_level();
    let _rx = join_player(&handle, 1, "Glider");
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(0, -42, 0).chunk_pos())
        .await
        .unwrap();
    level.tick().await;
    set(&mut level, 7, -42, 0, block("minecraft:stone")).await;
    set(&mut level, 7, -41, 0, block("minecraft:stone")).await;
    level.set_entity_transform(1, Vec3::new(5.5, -42., 0.5), None, None, false);
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.fall_flying = true;
        p.inventory
            .set(6, ItemStack::from_name("minecraft:elytra", 1).unwrap());
    });
    // A boost pointing at a wall cannot cause damage before contact.
    level.set_entity_velocity(1, Vec3::new(1.5, 0., 0.));
    level.tick().await;
    assert_eq!(level.entity_health(1), Some(20.));
    let movement = |x, flags| LevelAction::PlayerMovePacket {
        entity_id: 1,
        position: Vec3::new(x, -42., 0.5),
        yaw: None,
        pitch: None,
        flags,
    };
    level.set_entity_position(1, Vec3::new(4., -42., 0.5));
    handle.send(movement(5.5, 0));
    level.tick().await;
    assert_eq!(level.entity_health(1), Some(20.));
    handle.send(movement(6.699999, 2));
    level.tick().await;
    let health = level.entity_health(1).unwrap();
    assert!(
        (health - 8.0).abs() < 1e-6,
        "expected 12 fly-into-wall damage, health={health}"
    );
    assert_eq!(level.entity_velocity(1).unwrap().x, 0.0);
}

#[tokio::test]
async fn explosion_pushes_non_living_entities_and_uses_species_eye_height() {
    let (mut level, handle) = make_level();
    let _rx = join_player(&handle, 1, "Observer");
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(8, 80, 8).chunk_pos())
        .await
        .unwrap();
    level.tick().await;
    level.set_entity_transform(1, Vec3::new(80., 80., 80.), None, None, false);
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Spectator;
    });
    let item = level
        .spawn_item_entity(
            ItemStack::from_name("minecraft:stone", 1).unwrap(),
            Vec3::new(9.5, 80.5, 8.5),
            32767,
        )
        .unwrap();
    level.set_entity_velocity(item, Vec3::ZERO);
    let boat = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, Vec3::new(6.5, 80.5, 8.5));
    level.set_entity_velocity(boat, Vec3::ZERO);
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(8.5, 80.0, 9.0))
        .unwrap();
    level
        .trigger_explosion(DIM_OVERWORLD, None, Vec3::new(8.0, 81.25, 8.0), 1.0, false)
        .await;
    assert!(
        level.entity_velocity(item).unwrap().x > 0.0,
        "item must receive explosion impulse"
    );
    assert!(
        level.entity_velocity(boat).unwrap().x < 0.0,
        "boat must receive explosion impulse"
    );
    // Cow eye height is 1.3 above Y=80, above the Y=81.25 blast center.
    assert!(
        level.entity_velocity(cow).unwrap().y > 0.0,
        "species eye height must place cow eye above blast center"
    );
}

#[tokio::test]
async fn explosion_pushes_mounted_vehicle_and_passenger_together() {
    let (mut level, handle) = make_level();
    let _rx = join_player(&handle, 1, "Rider");
    let _ = level
        .chunks
        .get_or_load_chunk(BlockPos::new(8, 80, 8).chunk_pos())
        .await
        .unwrap();
    level.tick().await;
    let pos = Vec3::new(5.5, 80.0, 8.5);
    level.set_entity_transform(1, pos, None, None, true);
    level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
    let boat = level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, pos);
    assert!(level.mount_vehicle(1, boat));
    level.set_entity_velocity(1, Vec3::ZERO);
    level.set_entity_velocity(boat, Vec3::ZERO);
    level
        .trigger_explosion(DIM_OVERWORLD, None, Vec3::new(8.5, 80.0, 8.5), 2.0, false)
        .await;
    assert!(level.entity_velocity(boat).unwrap().x < 0.0);
    assert!(level.entity_velocity(1).unwrap().x < 0.0);
    assert_eq!(
        level.with_player(1, |p| p.riding_vehicle_id),
        Some(Some(boat))
    );
}

#[tokio::test]
async fn wind_charge_hits_once_and_bursts_without_damaging_bystanders() {
    let (mut level, _h) = make_level();
    let target = level
        .spawn_mob(MobKind::Zombie, Vec3::new(4., 80., 0.))
        .unwrap();
    let other = level
        .spawn_mob(MobKind::Zombie, Vec3::new(4., 80., 1.))
        .unwrap();
    let wind = level
        .spawn_projectile_in(
            DIM_OVERWORLD,
            0,
            ProjectileKind::WindCharge,
            Vec3::new(1., 81., 0.),
            Vec3::new(1.5, 0., 0.),
        )
        .unwrap();
    level.tick_projectiles().await;
    assert_eq!(level.entity_position(wind), Some(Vec3::new(2.5, 81., 0.)));
    level.tick_projectiles().await;
    assert!(!level.has_entity(wind));
    assert_eq!(level.entity_health(target), Some(19.));
    assert_eq!(level.entity_health(other), Some(20.));
    assert!(level.entity_velocity(target).unwrap().x > 0.);
    assert!(level.entity_velocity(other).unwrap().z > 0.);
}

#[tokio::test]
async fn wind_burst_uses_hit_face_and_preserves_the_wall() {
    let (mut level, _h) = make_level();
    let stone = block("minecraft:stone");
    set(&mut level, 4, 80, 0, stone).await;
    let mob = level
        .spawn_mob(MobKind::Pig, Vec3::new(3., 80., 1.5))
        .unwrap();
    let wind = level
        .spawn_projectile_in(
            DIM_OVERWORLD,
            0,
            ProjectileKind::WindCharge,
            Vec3::new(3., 80.5, 0.5),
            Vec3::new(1.5, 0., 0.),
        )
        .unwrap();
    level.tick_projectiles().await;
    assert!(!level.has_entity(wind));
    assert_eq!(
        level.get_world_block_sync(DIM_OVERWORLD, BlockPos::new(4, 80, 0)),
        stone
    );
    let vel = level.entity_velocity(mob).unwrap();
    assert!(vel.z > 0. && (vel.x / vel.z + 0.75).abs() < 1e-6);
}

#[tokio::test]
async fn arrow_damage_uses_impact_speed_and_arrow_damage_kind() {
    use zcraft::api::{DamageKind, EntityDamageEvent, EventPriority};
    for (speed, damage) in [(0.6, 2.), (1.5, 3.), (2.1, 5.)] {
        let (mut level, _h) = make_level();
        level
            .events
            .register::<EntityDamageEvent, _>(EventPriority::Normal, false, move |ev| {
                assert_eq!(ev.kind, DamageKind::Arrow);
                assert_eq!(ev.amount, damage);
            });
        let target = level
            .spawn_mob(MobKind::Zombie, Vec3::new(4., 80., 0.))
            .unwrap();
        level
            .spawn_projectile_in(
                DIM_OVERWORLD,
                0,
                ProjectileKind::Arrow,
                Vec3::new(3.5, 81., 0.),
                Vec3::new(speed, 0., 0.),
            )
            .unwrap();
        level.tick_projectiles().await;
        assert_eq!(level.entity_health(target), Some(20. - damage));
    }
}

#[tokio::test]
async fn glide_collision_flag_requires_an_accepted_wall_contact() {
    let (mut level, handle) = make_level();
    let _rx = join_player(&handle, 1, "Glider");
    level.tick().await;
    set(&mut level, 7, 80, 0, block("minecraft:stone")).await;
    level.set_entity_transform(1, Vec3::new(2., 80., 0.5), None, None, false);
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.fall_flying = true;
        p.inventory
            .set(6, ItemStack::from_name("minecraft:elytra", 1).unwrap());
    });
    for x in [3.5, 5., 7.5] {
        handle.send(LevelAction::PlayerMovePacket {
            entity_id: 1,
            position: Vec3::new(x, 80., 0.5),
            yaw: None,
            pitch: None,
            flags: 2,
        });
        level.tick().await;
        assert_eq!(level.entity_health(1), Some(20.));
    }
    assert_eq!(level.entity_position(1).unwrap().x, 5.);
}

#[tokio::test]
async fn wind_interacts_once_with_unpowered_mechanisms_without_breaking_them() {
    let (mut level, _) = make_level();
    let table = BlockStateTable::global();
    set(&mut level, 4, 80, 0, block("minecraft:stone")).await;
    let lever = table.with_property(block("minecraft:lever"), "facing", "east");
    let locked = table.with_property(block("minecraft:oak_trapdoor"), "powered", "true");
    for (x, y, z, state) in [
        (3, 80, 1, lever),
        (3, 81, 0, block("minecraft:stone_button")),
        (3, 80, -1, block("minecraft:oak_trapdoor")),
        (3, 79, 0, locked),
        (4, 81, 0, block("minecraft:iron_trapdoor")),
    ] {
        set(&mut level, x, y, z, state).await;
    }
    level
        .spawn_projectile_in(
            DIM_OVERWORLD,
            0,
            ProjectileKind::WindCharge,
            Vec3::new(3., 80.5, 0.5),
            Vec3::new(1.5, 0., 0.),
        )
        .unwrap();
    level.tick_projectiles().await;
    let get = |x, y, z| level.get_world_block_sync(DIM_OVERWORLD, BlockPos::new(x, y, z));
    assert_eq!(get(3, 80, 1), table.with_property(lever, "powered", "true"));
    assert!(table.has_property(get(3, 81, 0), "powered", "true"));
    assert!(table.has_property(get(3, 80, -1), "open", "true"));
    assert_eq!(get(3, 79, 0), locked);
    assert_eq!(get(4, 81, 0), block("minecraft:iron_trapdoor"));
}

#[tokio::test]
async fn piercing_arrows_hit_each_target_once_up_to_their_limit_and_stop_at_walls() {
    for (piercing, wall) in [(1, false), (4, true)] {
        let (mut level, _) = make_level();
        if wall {
            set(&mut level, 5, 80, 0, block("minecraft:stone")).await;
        }
        let [a, b, c] = [2., 4., 6.].map(|x| {
            level
                .spawn_mob(MobKind::Pig, Vec3::new(x, 80., 0.5))
                .unwrap()
        });
        let arrow = level
            .spawn_projectile_in(
                DIM_OVERWORLD,
                0,
                ProjectileKind::Arrow,
                Vec3::new(0., 80.4, 0.5),
                Vec3::new(7., 0., 0.),
            )
            .unwrap();
        let data = level
            .entities
            .query_one_mut::<&mut zcraft::entity::ProjectileData>(arrow)
            .unwrap();
        data.damage = 0.5;
        data.arrow.piercing = piercing;
        data.arrow.punch = 1;
        data.arrow.burning = true;
        let health = level.entity_health(a).unwrap();
        level.tick_projectiles().await;
        for target in [a, b] {
            assert_eq!(level.entity_health(target), Some(health - 4.));
            assert_eq!(level.entities.living(target).unwrap().fire_ticks, 100);
            assert!(level.entity_velocity(target).unwrap().x >= 0.6);
        }
        assert_eq!(level.entity_health(c), Some(health));
        assert!(!level.has_entity(arrow));
    }
}

#[test]
fn arrow_enchantments_are_captured_at_launch_and_crit_bonus_is_bounded() {
    use zcraft::entity::projectile::ArrowEffects;
    let mut bow = ItemStack::from_name("minecraft:bow", 1).unwrap();
    for (name, lvl) in [("minecraft:flame", 1), ("minecraft:punch", 2)] {
        let id = GameplayTables::global().enchantment_id(name).unwrap();
        bow.components_mut().enchantments.push((id as u16, lvl));
    }
    let effects = ArrowEffects::from_weapon(&bow, true);
    assert!(effects.burning && effects.critical);
    assert_eq!(effects.punch, 2);
    for _ in 0..64 {
        assert!((6.0..=10.).contains(&effects.damage(2., 3.)));
    }
    assert_eq!(ArrowEffects::from_weapon(&bow, false).damage(2., 3.), 6.);
}

#[tokio::test]
async fn attached_firework_blends_momentum_tracks_turns_and_expires() {
    let (mut level, h) = make_level();
    let _rx = join_player(&h, 1, "Glider");
    level.tick().await;
    let start = Vec3::new(2., 80., 2.);
    level.set_entity_transform(1, start, Some(0.), Some(0.), false);
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.fall_flying = true;
        p.inventory
            .set(6, ItemStack::from_name("minecraft:elytra", 1).unwrap());
        let mut rocket = ItemStack::from_name("minecraft:firework_rocket", 2).unwrap();
        let mut data = zcraft::nbt::NbtCompound::new();
        data.insert("flight_duration", zcraft::nbt::NbtTag::Byte(3));
        rocket.components_mut().fireworks = Some(Box::new(data));
        p.inventory.set(p.inventory.selected_slot_index(), rocket);
    });
    level.set_entity_velocity(1, Vec3::new(0.4, -0.2, 0.));
    h.send(LevelAction::PlayerUseItem {
        entity_id: 1,
        hand: 0,
        sequence: 3,
        y_rot: 0.,
        x_rot: 0.,
    });
    level.tick().await;
    assert_eq!(level.entity_velocity(1), Some(Vec3::new(0.2, -0.1, 0.85)));
    assert_eq!(
        level.with_player(1, |p| p.inventory.held_item().count),
        Some(1)
    );
    level.set_entity_transform(1, start, Some(-90.), Some(0.), false);
    level.tick().await;
    let v = level.entity_velocity(1).unwrap();
    assert!(
        (v.x - 0.95).abs() < 1e-7 && (v.z - 0.425).abs() < 1e-7,
        "{v:?}"
    );
    for _ in 2..40 {
        level.tick().await;
    }
    level.set_entity_velocity(1, Vec3::ZERO);
    level.tick().await;
    assert!(level.entity_velocity(1).unwrap().x > 0.8);
    for _ in 41..52 {
        level.tick().await;
    }
    level.set_entity_velocity(1, Vec3::ZERO);
    level.tick().await;
    assert_eq!(level.entity_velocity(1), Some(Vec3::ZERO));
    assert_eq!(level.entity_position(1), Some(start));
}

#[tokio::test]
async fn glancing_wall_impact_keeps_measured_tangential_speed() {
    let (mut level, h) = make_level();
    let _rx = join_player(&h, 1, "Glider");
    level.tick().await;
    set(&mut level, 7, 80, 2, block("minecraft:stone")).await;
    level.set_entity_transform(1, Vec3::new(5., 80., 1.), None, None, false);
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.fall_flying = true;
        p.inventory
            .set(6, ItemStack::from_name("minecraft:elytra", 1).unwrap());
    });
    for (x, z, flags) in [(6.2, 1.9, 0), (6.699999, 2.4, 2)] {
        h.send(LevelAction::PlayerMovePacket {
            entity_id: 1,
            position: Vec3::new(x, 80., z),
            yaw: None,
            pitch: None,
            flags,
        });
        level.tick().await;
    }
    // Horizontal speed 1.5 -> 0.5 along the wall, losing 1.0 for seven damage.
    assert_eq!(level.entity_health(1), Some(13.));
}
