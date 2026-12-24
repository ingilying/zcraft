use std::sync::{Arc, atomic::AtomicI32};

use tokio::sync::{mpsc, watch};
use uuid::Uuid;
use zcraft::core::{BlockPos, Direction, GameRegistries, Vec3};
use zcraft::entity::{GameMode, ItemStack, OFFHAND_SLOT};
use zcraft::server::config::EntityActivationConfig;
use zcraft::server::level::{
    DimensionRuntime, DimensionWorld, END_SPAWN_POS, LevelAction, LevelHandle, OutboundPacket,
    ServerLevel,
};
use zcraft::server::tick::TickMetrics;
use zcraft::world::end_portal::{frame_ring, frame_state, match_ring};
use zcraft::world::{
    ChunkManager, DIM_OVERWORLD, DIM_THE_END, DimensionTypeDef, SuperflatGenerator,
};

const INTERIOR: BlockPos = BlockPos::new(15, -48, 15);
const LAST: BlockPos = BlockPos::new(15, -48, 14);

fn manager(region: &std::path::Path) -> Arc<ChunkManager> {
    Arc::new(
        ChunkManager::with_region_dir(
            region.to_path_buf(),
            Arc::new(SuperflatGenerator::default()),
        )
        .unwrap(),
    )
}

fn level(chunks: Arc<ChunkManager>) -> (ServerLevel, LevelHandle) {
    let (shutdown, _) = watch::channel(false);
    let (mut level, handle) = ServerLevel::new(
        chunks,
        Arc::new(TickMetrics::default()),
        Arc::new(AtomicI32::new(10)),
        shutdown,
    );
    level.set_gameplay_data(Arc::new(zcraft::world::GameplayDataPack::embedded()));
    (level, handle)
}

fn join(handle: &LevelHandle, entity_id: i32) -> mpsc::UnboundedReceiver<OutboundPacket> {
    let (tx, rx) = mpsc::unbounded_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id,
        uuid: Uuid::new_v4(),
        name: format!("Player{entity_id}"),
        properties: Vec::new(),
        view_distance: 1,
        tx,
    });
    rx
}

fn click(handle: &LevelHandle, entity_id: i32, hand: i32, pos: BlockPos, sequence: i32) {
    handle.send(LevelAction::PlayerPlaceBlock {
        entity_id,
        hand,
        pos,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 0.8,
        click_z: 0.5,
        inside: false,
        sequence,
    });
}

#[test]
fn only_a_complete_inward_facing_ring_matches() {
    let full: std::collections::HashMap<_, _> = frame_ring(INTERIOR)
        .map(|(pos, facing)| (pos, frame_state(facing, true).unwrap()))
        .collect();
    let other = LAST.offset(1, 0, 0);
    for clicked in full.keys() {
        assert_eq!(
            match_ring(*clicked, |pos| full.get(&pos).copied().unwrap_or(1)),
            Some(INTERIOR)
        );
    }
    for invalid in [
        0,
        frame_state(Direction::South, false).unwrap(),
        frame_state(Direction::North, true).unwrap(),
    ] {
        assert_eq!(
            match_ring(LAST, |pos| if pos == other {
                invalid
            } else {
                full.get(&pos).copied().unwrap_or(1)
            }),
            None
        );
    }
}

#[tokio::test]
async fn cross_chunk_portal_activation_consumes_one_eye_and_survives_reload() {
    let path = std::env::temp_dir().join(format!("zcraft_end_portal_{}", Uuid::new_v4()));
    let chunks = manager(&path);
    let (mut level, handle) = level(Arc::clone(&chunks));
    let _first = join(&handle, 1);
    let _second = join(&handle, 2);
    level.tick().await;
    for player_id in [1, 2] {
        let entity = level.entities.get_mut(&player_id).unwrap();
        entity.set_transform(Vec3::new(15.5, -48.0, 13.5), None, None, true);
        let player = entity.player.as_mut().unwrap();
        player.game_mode = GameMode::Survival;
        player
            .inventory
            .set(36, ItemStack::from_name("minecraft:ender_eye", 2).unwrap());
        player.inventory.set(
            OFFHAND_SLOT,
            ItemStack::from_name("minecraft:ender_eye", 2).unwrap(),
        );
    }
    for (pos, facing) in frame_ring(INTERIOR) {
        level
            .set_world_block(pos, frame_state(facing, pos != LAST).unwrap())
            .await;
    }
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    let planks = GameRegistries::global()
        .block_state_id("minecraft:oak_planks")
        .unwrap();
    let corner = INTERIOR.offset(-1, 0, -1);
    level.set_world_block(corner, stone).await;
    level.set_world_block(INTERIOR, planks).await;
    click(&handle, 1, 0, corner, 1);
    click(&handle, 1, 0, LAST.offset(1, 0, 0), 2);
    level.tick().await;
    assert_eq!(
        level.entities[&1]
            .player
            .as_ref()
            .unwrap()
            .inventory
            .get(36)
            .count,
        2
    );

    click(&handle, 1, 1, LAST, 3);
    click(&handle, 2, 0, LAST, 4);
    click(&handle, 1, 1, LAST, 3);
    level.tick().await;
    let p1 = level.entities[&1].player.as_ref().unwrap();
    assert_eq!(
        (
            p1.inventory.get(OFFHAND_SLOT).count,
            p1.inventory.get(36).count
        ),
        (1, 2)
    );
    assert_eq!(
        level.entities[&2]
            .player
            .as_ref()
            .unwrap()
            .inventory
            .get(36)
            .count,
        2
    );
    assert_eq!(level.get_world_block(corner).await, stone);
    assert!(
        level
            .entities
            .values()
            .any(|entity| entity.item.as_ref().is_some_and(
                |item| item.stack == ItemStack::from_name("minecraft:oak_planks", 1).unwrap()
            ))
    );

    level.register_dimension(DimensionWorld {
        id: DIM_THE_END.to_owned(),
        dimension_type: DimensionTypeDef::end_default(),
        dimension_type_id: 2,
        sea_level: 0,
        is_flat: false,
        spawn_pos: END_SPAWN_POS,
        chunks: Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        ))),
        entity_activation: EntityActivationConfig::default(),
        chunk_unload_delay_secs: 60,
        runtime: DimensionRuntime::default(),
    });
    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: Vec3::new(15.5, -48.0, 15.5),
        yaw: None,
        pitch: None,
        on_ground: true,
    });
    level.tick().await;
    assert_eq!(level.entity_dimension(1), DIM_THE_END);
    assert_eq!(level.entity_dimension(2), DIM_OVERWORLD);

    assert_eq!(
        level
            .get_world_block_in(DIM_THE_END, BlockPos::new(100, 48, 0))
            .await,
        GameRegistries::global()
            .block_state_id("minecraft:obsidian")
            .unwrap()
    );

    let bed = BlockPos::new(8, -48, 8);
    level
        .set_world_block(
            bed,
            GameRegistries::global()
                .block_state_id("minecraft:red_bed")
                .unwrap(),
        )
        .await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .respawn_point = Some((DIM_OVERWORLD.to_owned(), bed, 90.0));

    // Combat positioning is a fixture. Damage and the victory transition go through player attacks.
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .living
        .as_mut()
        .unwrap()
        .invulnerable_ticks = 200;
    let crystals = level.dragon_fight.crystals.clone();
    for crystal in crystals {
        let player_position = Vec3::new(crystal.pos.x + 5.0, crystal.pos.y, crystal.pos.z);
        level
            .entities
            .get_mut(&1)
            .unwrap()
            .set_transform(player_position, None, None, true);
        handle.send(LevelAction::PlayerAttack {
            attacker_id: 1,
            target_id: crystal.entity_id,
        });
        level.tick().await;
        assert!(
            !level
                .dragon_fight
                .crystals
                .iter()
                .find(|c| c.entity_id == crystal.entity_id)
                .unwrap()
                .alive
        );
    }
    let dragon = level.dragon_fight.dragon_entity_id.unwrap();
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .inventory
        .set(
            36,
            ItemStack::from_name("minecraft:diamond_sword", 1).unwrap(),
        );
    for _ in 0..40 {
        let pos = level.dragon_fight.pos;
        let entity = level.entities.get_mut(&1).unwrap();
        entity.set_transform(Vec3::new(pos.x + 3.5, pos.y, pos.z), None, None, true);
        entity.player.as_mut().unwrap().ticks_since_last_attack = 20;
        handle.send(LevelAction::PlayerAttack {
            attacker_id: 1,
            target_id: dragon + 1,
        });
        level.tick().await;
        if level.level_data.dragon_killed {
            break;
        }
    }
    assert!(level.level_data.dragon_killed);
    let player = level.entities.get_mut(&1).unwrap();
    assert_eq!(player.player.as_ref().unwrap().total_xp, 12_000);
    assert!(!player.living.as_ref().unwrap().dead);
    player.set_transform(Vec3::new(1.5, 63.0, 1.5), None, None, true);
    player.player.as_mut().unwrap().portal_cooldown = 0;
    let exit = Vec3::new(1.55, 63.0, 1.5);
    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: exit,
        yaw: None,
        pitch: None,
        on_ground: true,
    });
    level.tick().await;
    assert_eq!(level.entity_dimension(1), DIM_OVERWORLD);
    assert_eq!(
        level.entities[&1].transform.position,
        Vec3::new(9.5, -48.0, 8.5)
    );

    assert!(
        level
            .transfer_player_dimension(2, DIM_THE_END, Some(exit))
            .await
    );
    let player = level.entities.get_mut(&2).unwrap().player.as_mut().unwrap();
    player.respawn_point = Some((DIM_OVERWORLD.to_owned(), bed.offset(1, 0, 0), 0.0));
    player.portal_cooldown = 0;
    handle.send(LevelAction::PlayerMove {
        entity_id: 2,
        position: exit,
        yaw: None,
        pitch: None,
        on_ground: true,
    });
    level.tick().await;
    assert_eq!(level.entity_dimension(2), DIM_OVERWORLD);
    assert_eq!(
        level.entities[&2].transform.position,
        level.overworld_spawn_pos()
    );

    let metadata_path = path.join("level.dat");
    level.save_level_data();
    level.level_data.save(&metadata_path).unwrap();
    assert!(
        zcraft::world::LevelData::load(metadata_path)
            .unwrap()
            .dragon_killed
    );

    assert!(chunks.save_dirty_chunks().await.unwrap() >= 4);
    drop(level);
    drop(chunks);

    let chunks = manager(&path);
    let (reloaded, _) = self::level(chunks);
    let portal = GameRegistries::global()
        .block_state_id("minecraft:end_portal")
        .unwrap();
    for (pos, facing) in frame_ring(INTERIOR) {
        assert_eq!(
            reloaded.get_world_block(pos).await,
            frame_state(facing, true).unwrap()
        );
    }
    for x in 0..3 {
        for z in 0..3 {
            assert_eq!(
                reloaded.get_world_block(INTERIOR.offset(x, 0, z)).await,
                portal
            );
        }
    }
    drop(reloaded);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn eye_flight_distinguishes_near_and_far_targets_and_expiry_outcomes() {
    use zcraft::entity::projectile::EnderEyeFlight;
    let origin = Vec3::new(-18.0, 64.0, -16.0);
    let item = ItemStack::from_name("minecraft:ender_eye", 1).unwrap();
    let far = EnderEyeFlight::new(origin, Vec3::new(-18.0, 0.0, -128.0), 0, item.clone());
    let near = EnderEyeFlight::new(origin, Vec3::new(-18.0, 0.0, -18.0), 1, item);
    assert_eq!(far.target, Vec3::new(-18.0, 72.0, -28.0));
    assert_eq!(near.target, Vec3::new(-18.0, 0.0, -18.0));
    let far_velocity = far.next_velocity(origin, Vec3::ZERO);
    let near_velocity = near.next_velocity(origin, Vec3::ZERO);
    assert!(far_velocity.z < 0.0 && far_velocity.y > 0.0);
    assert!(near_velocity.z < 0.0 && near_velocity.y < 0.0);
    assert!(!far.survives);
    assert!(near.survives);
}

#[tokio::test]
async fn using_an_eye_spawns_the_guiding_entity_and_resolves_both_expiry_paths() {
    use zcraft::core::ChunkPos;
    use zcraft::world::{Chunk, ChunkGenerator};

    struct FixtureGenerator;
    impl ChunkGenerator for FixtureGenerator {
        fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
            SuperflatGenerator::default().generate_chunk(pos)
        }

        fn nearest_stronghold(&self, origin: BlockPos) -> Option<BlockPos> {
            (origin.x < 8).then_some(BlockPos::new(-160, 0, -160))
        }
    }

    let (mut level, handle) = level(Arc::new(ChunkManager::in_memory(Arc::new(
        FixtureGenerator,
    ))));
    let _packets = join(&handle, 1);
    level.tick().await;
    let entity = level.entities.get_mut(&1).unwrap();
    let player = entity.player.as_mut().unwrap();
    player.game_mode = GameMode::Survival;
    player
        .inventory
        .set(36, ItemStack::from_name("minecraft:ender_eye", 3).unwrap());
    entity.set_transform(Vec3::new(8.5, -48.0, 0.5), None, None, true);
    let use_eye = |sequence| {
        handle.send(LevelAction::PlayerUseItem {
            entity_id: 1,
            hand: 0,
            sequence,
            y_rot: 0.0,
            x_rot: 0.0,
        })
    };
    use_eye(1);
    level.tick().await;
    assert_eq!(
        level.entities[&1]
            .player
            .as_ref()
            .unwrap()
            .inventory
            .get(36)
            .count,
        3
    );
    assert_eq!(level.entities.len(), 1);

    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(0.5, -48.0, 0.5), None, None, true);
    use_eye(2);
    use_eye(3);
    level.tick().await;
    assert_eq!(
        level.entities[&1]
            .player
            .as_ref()
            .unwrap()
            .inventory
            .get(36)
            .count,
        1
    );
    let mut eyes: Vec<_> = level
        .entities
        .values_mut()
        .filter(|entity| {
            entity
                .projectile
                .as_ref()
                .is_some_and(|data| data.ender_eye.is_some())
        })
        .collect();
    assert_eq!(eyes.len(), 2);
    eyes.sort_unstable_by_key(|eye| eye.id);
    for (i, entity) in eyes.into_iter().enumerate() {
        assert!(entity.velocity.x < 0.0 && entity.velocity.z < 0.0);
        let projectile = entity.projectile.as_mut().unwrap();
        projectile.age = 80;
        projectile.ender_eye.as_mut().unwrap().survives = i == 0;
    }
    level.tick().await;
    assert_eq!(
        level
            .entities
            .values()
            .filter(|entity| entity.item.as_ref().is_some_and(
                |item| item.stack == ItemStack::from_name("minecraft:ender_eye", 1).unwrap()
            ))
            .count(),
        1
    );
    assert!(
        level
            .entities
            .values()
            .all(|entity| entity.projectile.is_none())
    );
}

#[tokio::test]
async fn lit_nether_portal_has_a_safe_landing_and_returns_to_the_source_portal() {
    use zcraft::world::DIM_THE_NETHER;

    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let (mut level, handle) = level(chunks);
    level.register_dimension(DimensionWorld {
        id: DIM_THE_NETHER.to_owned(),
        dimension_type: DimensionTypeDef::nether_default(),
        dimension_type_id: 1,
        sea_level: 32,
        is_flat: false,
        spawn_pos: Vec3::new(0.5, 64.0, 0.5),
        chunks: Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        ))),
        entity_activation: EntityActivationConfig::default(),
        chunk_unload_delay_secs: 60,
        runtime: DimensionRuntime::default(),
    });
    let _packets = join(&handle, 1);
    level.tick().await;
    let player = level.entities.get_mut(&1).unwrap().player.as_mut().unwrap();
    player.game_mode = GameMode::Survival;
    player.inventory.set(
        36,
        ItemStack::from_name("minecraft:flint_and_steel", 1).unwrap(),
    );
    let obsidian = GameRegistries::global()
        .block_state_id("minecraft:obsidian")
        .unwrap();
    for x in 0..=3 {
        for y in -49..=-45 {
            if x == 0 || x == 3 || y == -49 || y == -45 {
                level
                    .set_world_block(BlockPos::new(x, y, 0), obsidian)
                    .await;
            }
        }
    }
    click(&handle, 1, 0, BlockPos::new(1, -49, 0), 1);
    level.tick().await;
    let v = Vec3::new(1.5, -48.0, 0.5);
    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: v,
        yaw: None,
        pitch: None,
        on_ground: true,
    });
    level.tick().await;
    assert_eq!(level.entity_dimension(1), DIM_THE_NETHER);
    let landed = level.entities[&1].transform.position;
    let hub = landed.block_pos();
    assert_eq!(
        level
            .get_world_block_in(DIM_THE_NETHER, hub.offset(0, -1, 0))
            .await,
        obsidian
    );
    let portal = |state| {
        GameRegistries::global()
            .block_name_from_state(state)
            .as_deref()
            == Some("minecraft:nether_portal")
    };
    assert!(portal(level.get_world_block_in(DIM_THE_NETHER, hub).await));
    assert!(portal(
        level
            .get_world_block_in(DIM_THE_NETHER, hub.offset(0, 1, 0))
            .await
    ));

    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .portal_cooldown = 0;
    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: Vec3::new(landed.x + 0.05, landed.y, landed.z),
        yaw: None,
        pitch: None,
        on_ground: true,
    });
    level.tick().await;
    assert_eq!(level.entity_dimension(1), DIM_OVERWORLD);
    let returned = level.entities[&1].transform.position.block_pos();
    assert_eq!(returned.y, -48);
    assert_eq!(returned.z, 0);
    assert!((1..=2).contains(&returned.x));
}

#[tokio::test]
async fn pouring_a_water_bucket_onto_a_lava_source_makes_mineable_obsidian() {
    use zcraft::protocol::packets::ServerboundPlayerAction;

    let (mut level, handle) = level(Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    ))));
    let _packets = join(&handle, 1);
    level.tick().await;
    let regs = GameRegistries::global();
    let lava = BlockPos::new(2, -48, 2);
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    for dir in [
        Direction::North,
        Direction::East,
        Direction::South,
        Direction::West,
    ] {
        level.set_world_block(lava.relative(dir), stone).await;
    }
    level
        .set_world_block(lava, regs.block_state_id("minecraft:lava").unwrap())
        .await;
    level.set_world_block(lava.offset(-1, 1, 0), stone).await;
    let entity = level.entities.get_mut(&1).unwrap();
    entity.set_transform(Vec3::new(0.5, -48.0, 2.5), None, None, true);
    let player = entity.player.as_mut().unwrap();
    player.game_mode = GameMode::Survival;
    player.inventory.set(
        36,
        ItemStack::from_name("minecraft:water_bucket", 1).unwrap(),
    );
    handle.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: lava.offset(-1, 1, 0),
        direction: Direction::East,
        click_x: 1.0,
        click_y: 0.5,
        click_z: 0.5,
        inside: false,
        sequence: 1,
    });
    for _ in 0..7 {
        level.tick().await;
    }
    let obsidian = regs.block_state_id("minecraft:obsidian").unwrap();
    assert_eq!(level.get_world_block(lava).await, obsidian);

    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .inventory
        .set(
            36,
            ItemStack::from_name("minecraft:diamond_pickaxe", 1).unwrap(),
        );
    handle.send(LevelAction::PlayerBreakBlock {
        entity_id: 1,
        action: ServerboundPlayerAction::START_DESTROY_BLOCK,
        pos: lava,
        sequence: 2,
    });
    for _ in 0..250 {
        level.tick().await;
    }
    handle.send(LevelAction::PlayerBreakBlock {
        entity_id: 1,
        action: ServerboundPlayerAction::STOP_DESTROY_BLOCK,
        pos: lava,
        sequence: 3,
    });
    level.tick().await;
    assert_ne!(level.get_world_block(lava).await, obsidian);
    assert!(level.entities.values().any(|e| {
        e.item.as_ref().is_some_and(|item| {
            item.stack == ItemStack::from_name("minecraft:obsidian", 1).unwrap()
        })
    }));
}
