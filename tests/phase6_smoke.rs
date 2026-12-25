//! Phase 6 end-to-end integration tests:
//! - Starlight skylight incremental `LightUpdate`
//! - Creeper swell + MC 26.3 `SectionBlocksUpdate` (86) + `Explode` (36)
//! - Skeleton ranged arrow shooting, Piglin gold armor neutrality & bartering, Zombie daylight burn
//! - Natural despawn sphere (> 128 blocks immediate removal)
//! - Ender Dragon boss fight, End Crystal backlash, `BossEvent` (9), exit `end_portal` & `dragon_egg`

use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use zcraft::api::DamageKind;
use zcraft::core::{BlockPos, BlockStateTable, ChunkPos, GameRegistries, Vec3};
use zcraft::entity::ai::MobGoal;
use zcraft::entity::{DragonPhase, EntityKind, GameMode, ItemStack, MobKind, ProjectileKind};
use zcraft::protocol::packets::ids;
use zcraft::server::config::EntityActivationConfig;
use zcraft::server::level::{
    DimensionRuntime, DimensionWorld, END_SPAWN_POS, LevelAction, OutboundPacket, ServerLevel,
};
use zcraft::server::tick::TickMetrics;
use zcraft::world::{
    ChunkManager, DIM_THE_END, DimensionNoiseSettings, DimensionTypeDef, EndChunkGenerator,
    GameplayDataPack, SuperflatGenerator,
};

fn make_level() -> (ServerLevel, zcraft::server::level::LevelHandle) {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let (shutdown_tx, _) = watch::channel(false);
    let (mut level, handle) = ServerLevel::new(
        chunks,
        Arc::new(TickMetrics::default()),
        Arc::new(AtomicI32::new(100)),
        shutdown_tx,
    );
    level.set_gameplay_data(Arc::new(GameplayDataPack::embedded()));
    level.natural_spawning_enabled = false;
    (level, handle)
}

async fn join(
    level: &mut ServerLevel,
    handle: &zcraft::server::level::LevelHandle,
    id: i32,
    name: &str,
) -> mpsc::UnboundedReceiver<OutboundPacket> {
    let (tx, rx) = mpsc::unbounded_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: id,
        uuid: Uuid::new_v4(),
        name: name.to_owned(),
        properties: vec![],
        view_distance: 2,
        tx,
    });
    level.tick().await;
    rx
}

fn drain(rx: &mut mpsc::UnboundedReceiver<OutboundPacket>) -> Vec<OutboundPacket> {
    let mut out = Vec::new();
    while let Ok(pkt) = rx.try_recv() {
        out.push(pkt);
    }
    out
}

#[tokio::test]
async fn zombie_chases_player_beyond_eight_blocks() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    let player_pos = Vec3::new(12.5, -48.0, 8.5);
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(player_pos, None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let start = Vec3::new(1.5, -48.0, 8.5);
    let zombie = level.spawn_mob(MobKind::Zombie, start).unwrap();
    for _ in 0..25 {
        level.tick().await;
    }
    let end = level.entities[&zombie].transform.position;
    assert!(
        end.distance_squared(player_pos) < start.distance_squared(player_pos),
        "zombie did not chase across the old eight-block boundary: {end:?}"
    );
}

#[tokio::test]
async fn mob_repaths_when_waypoint_becomes_blocked() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level.entities.get_mut(&1).unwrap().set_transform(
        Vec3::new(12.5, -48.0, 8.5),
        None,
        None,
        true,
    );
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    let waypoint = level.entities[&zombie].mob.as_ref().unwrap().path[0];
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    level.set_world_block(waypoint, stone).await;
    level.tick().await;
    let mob = level.entities[&zombie].mob.as_ref().unwrap();
    assert!(
        mob.path.is_empty(),
        "blocked waypoint must invalidate the path"
    );
    assert_eq!(mob.repath_cooldown, 0);
}

#[tokio::test]
async fn zombie_routes_around_glass_collision() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(6.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let glass = GameRegistries::global()
        .block_state_id("minecraft:glass")
        .unwrap();
    let obstacle = BlockPos::new(3, -48, 8);
    level.set_world_block(obstacle, glass).await;
    level.set_world_block(obstacle.offset(0, 1, 0), glass).await;
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    let path = &level.entities[&zombie].mob.as_ref().unwrap().path;
    assert!(!path.is_empty());
    assert!(
        !path.contains(&obstacle),
        "glass collision must block the route"
    );
}

#[tokio::test]
async fn zombie_uses_slab_top_as_a_walkable_surface() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(5.5, -47.5, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let slab = GameRegistries::global()
        .block_state_id("minecraft:stone_slab")
        .unwrap();
    for x in 3..=5 {
        level.set_world_block(BlockPos::new(x, -48, 8), slab).await;
    }
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    let path = &level.entities[&zombie].mob.as_ref().unwrap().path;
    assert!(
        path.contains(&BlockPos::new(5, -47, 8)),
        "slab-top target was unreachable: {path:?}"
    );
}

#[tokio::test]
async fn spider_can_path_up_a_wall() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level.day_time = 18_000;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(3.5, -45.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(3, y, 8), stone).await;
    }
    let spider = level
        .spawn_mob(MobKind::Spider, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    let path = &level.entities[&spider].mob.as_ref().unwrap().path;
    assert!(
        path.iter().any(|p| p.y > -48),
        "spider did not find a climb: {path:?}"
    );
    for _ in 0..20 {
        level.tick().await;
    }
    assert!(level.entities[&spider].transform.position.y > -47.5);
}

#[tokio::test]
async fn spider_targets_golem_in_dark_and_retaliates_in_daylight() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let spider = level
        .spawn_mob(MobKind::Spider, Vec3::new(4.5, -48.0, 8.5))
        .unwrap();
    let golem = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(11.5, -48.0, 8.5))
        .unwrap();
    level.entities.get_mut(&golem).unwrap().active = false;
    level.day_time = 6_000;
    level.tick().await;
    assert_eq!(
        level.entities[&spider].mob.as_ref().unwrap().target_entity,
        None
    );
    level.day_time = 18_000;
    level.tick().await;
    assert_eq!(
        level.entities[&spider].mob.as_ref().unwrap().target_entity,
        Some(golem)
    );

    level.day_time = 6_000;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(8.5, -48.0, 8.5), None, None, true);
    assert!(level.hurt(spider, Some(1), DamageKind::Melee, 1.0));
    level.tick().await;
    assert_eq!(
        level.entities[&spider].mob.as_ref().unwrap().target_entity,
        Some(1)
    );
}

#[tokio::test]
async fn zombie_prefers_detour_over_magma_floor() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(6.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let magma = GameRegistries::global()
        .block_state_id("minecraft:magma_block")
        .unwrap();
    level.set_world_block(BlockPos::new(3, -49, 8), magma).await;
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    let path = &level.entities[&zombie].mob.as_ref().unwrap().path;
    assert!(!path.is_empty());
    assert!(
        !path.contains(&BlockPos::new(3, -48, 8)),
        "magma cost should favor a dry detour"
    );
}

#[tokio::test]
async fn zombie_does_not_enter_rail_from_off_rail() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(6.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let rail = GameRegistries::global()
        .block_state_id("minecraft:rail")
        .unwrap();
    let rail_pos = BlockPos::new(3, -48, 8);
    level.set_world_block(rail_pos, rail).await;
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    let path = &level.entities[&zombie].mob.as_ref().unwrap().path;
    assert!(!path.is_empty());
    assert!(
        !path.contains(&rail_pos),
        "zombie entered rail from off-rail: {path:?}"
    );
}

#[tokio::test]
async fn piglin_paths_through_and_opens_wooden_door() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(6.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for z in 6..=10 {
        if z != 8 {
            for y in -48..=-47 {
                level.set_world_block(BlockPos::new(3, y, z), stone).await;
            }
        }
    }
    let states = BlockStateTable::global();
    let lower = states
        .state_id("minecraft:oak_door", &[("half".into(), "lower".into())])
        .unwrap();
    let upper = states
        .state_id("minecraft:oak_door", &[("half".into(), "upper".into())])
        .unwrap();
    let door = BlockPos::new(3, -48, 8);
    level.set_world_block(door, lower).await;
    level.set_world_block(door.offset(0, 1, 0), upper).await;
    let piglin = level
        .spawn_mob(MobKind::Piglin, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    let path = &level.entities[&piglin].mob.as_ref().unwrap().path;
    assert!(
        path.contains(&door),
        "piglin did not route through wooden door: {path:?}"
    );
    let mut saw_open = false;
    for _ in 0..35 {
        level.tick().await;
        let lower_props =
            states.properties(level.get_world_block_sync("minecraft:overworld", door));
        saw_open |= lower_props
            .iter()
            .any(|(key, value)| key == "open" && value == "true");
    }
    let closed = states.properties(level.get_world_block_sync("minecraft:overworld", door));
    let upper_closed =
        states.properties(level.get_world_block_sync("minecraft:overworld", door.offset(0, 1, 0)));
    assert!(saw_open, "piglin never opened the door");
    assert!(
        closed
            .iter()
            .any(|(key, value)| key == "open" && value == "false")
            && upper_closed
                .iter()
                .any(|(key, value)| key == "open" && value == "false"),
        "piglin did not close both door halves after passing"
    );
    assert!(
        level.entities[&piglin].transform.position.x > 3.2,
        "piglin opened the door but did not cross it"
    );
}

#[tokio::test]
async fn zombie_finds_a_three_block_drop() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(6.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for x in 1..=2 {
        level.set_world_block(BlockPos::new(x, -46, 8), stone).await;
    }
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(1.5, -45.0, 8.5))
        .unwrap();
    level.tick().await;
    let path = &level.entities[&zombie].mob.as_ref().unwrap().path;
    assert!(
        path.iter().any(|p| p.y == -48),
        "zombie could not descend: {path:?}"
    );
}

#[tokio::test]
async fn zombie_takes_fall_damage_after_a_four_block_path_drop() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level.day_time = 18_000;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(6.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for x in 1..=2 {
        level.set_world_block(BlockPos::new(x, -45, 8), stone).await;
    }
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(1.5, -44.0, 8.5))
        .unwrap();
    let initial_health = level.entities[&zombie].living.unwrap().health;
    level.tick().await;
    assert!(
        level.entities[&zombie]
            .mob
            .as_ref()
            .unwrap()
            .path
            .iter()
            .any(|p| p.y == -48)
    );
    for _ in 0..20 {
        level.tick().await;
    }
    assert!(level.entities[&zombie].transform.position.y <= -48.0);
    assert_eq!(
        level.entities[&zombie].living.unwrap().health,
        initial_health - 1.0
    );
}

#[tokio::test]
async fn panic_preempts_temptation_and_stroll() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Farmer").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(8.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(2.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    assert!(
        level.entities[&cow]
            .mob
            .as_ref()
            .unwrap()
            .goal_selector
            .is_running(MobGoal::RandomStroll)
    );

    let wheat = ItemStack::from_name("minecraft:wheat", 1).unwrap();
    let player = level.entities.get_mut(&1).unwrap().player.as_mut().unwrap();
    let slot = player.inventory.selected_slot_index();
    player.inventory.set(slot, wheat);
    level.tick().await;
    assert!(
        level.entities[&cow]
            .mob
            .as_ref()
            .unwrap()
            .goal_selector
            .is_running(MobGoal::TemptAndBreed)
    );

    level
        .entities
        .get_mut(&cow)
        .unwrap()
        .mob
        .as_mut()
        .unwrap()
        .panic_ticks = 80;
    level.tick().await;
    let selector = &level.entities[&cow].mob.as_ref().unwrap().goal_selector;
    assert!(selector.is_running(MobGoal::Panic));
    assert!(!selector.is_running(MobGoal::TemptAndBreed));
}

#[tokio::test]
async fn iron_golem_attacks_nearby_zombie() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Builder").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let _golem = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(9.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    assert!(level.entities[&zombie].living.unwrap().health < 20.0);
}

#[tokio::test]
async fn zombie_prefers_villager_target_over_nearer_golem() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Builder").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let golem = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(7.5, -48.0, 8.5))
        .unwrap();
    level.entities.get_mut(&golem).unwrap().active = false;
    let villager = level
        .spawn_mob(MobKind::Villager, Vec3::new(10.5, -48.0, 8.5))
        .unwrap();
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    assert_eq!(
        level.entities[&zombie].mob.as_ref().unwrap().target_entity,
        Some(villager)
    );
    for _ in 0..4 {
        level.tick().await;
    }
    assert!(level.entities[&zombie].mob.as_ref().unwrap().aggressive);
}

#[tokio::test]
async fn hurt_zombie_retaliates_and_alerts_nearby_zombies() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Attacker").await;
    let _rx2 = join(&mut level, &handle, 2, "Closer").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    for (id, x) in [(1, 12.5), (2, 5.5)] {
        let entity = level.entities.get_mut(&id).unwrap();
        entity.player.as_mut().unwrap().game_mode = GameMode::Survival;
        entity.set_transform(Vec3::new(x, -48.0, 8.5), None, None, true);
    }
    let victim = level
        .spawn_mob(MobKind::Zombie, Vec3::new(6.5, -48.0, 8.5))
        .unwrap();
    let ally = level
        .spawn_mob(MobKind::Zombie, Vec3::new(7.5, -48.0, 8.5))
        .unwrap();
    let skeleton = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    assert!(level.hurt(victim, Some(1), DamageKind::Melee, 1.0));
    assert_eq!(
        level.entities[&ally].mob.as_ref().unwrap().hurt_by_target,
        Some(1)
    );
    assert_eq!(
        level.entities[&skeleton]
            .mob
            .as_ref()
            .unwrap()
            .hurt_by_target,
        None
    );
    level.tick().await;
    assert_eq!(
        level.entities[&victim].mob.as_ref().unwrap().target_entity,
        Some(1)
    );
    assert_eq!(
        level.entities[&ally].mob.as_ref().unwrap().target_entity,
        Some(1)
    );
}

#[tokio::test]
async fn zombie_kill_infects_villager_only_at_eligible_difficulty() {
    for difficulty in [1_u8, 3] {
        let (mut level, handle) = make_level();
        let _rx = join(&mut level, &handle, 1, "Builder").await;
        level.level_data.difficulty = difficulty;
        level.day_time = 18_000;
        level
            .chunks
            .encode_chunk_cached(ChunkPos::ZERO)
            .await
            .unwrap();
        let zombie = level
            .spawn_mob(MobKind::Zombie, Vec3::new(6.5, -48.0, 8.5))
            .unwrap();
        let villager = level
            .spawn_mob(MobKind::Villager, Vec3::new(7.5, -48.0, 8.5))
            .unwrap();
        {
            let mob = level
                .entities
                .get_mut(&villager)
                .unwrap()
                .mob
                .as_mut()
                .unwrap();
            mob.villager_profession = 5;
            mob.villager_level = 3;
            mob.villager_xp = 72;
            mob.trade_uses = vec![2, 4];
            mob.is_baby = true;
        }
        assert!(level.hurt(villager, Some(zombie), DamageKind::Melee, 100.0));
        assert!(!level.entities.contains_key(&villager));
        let converted: Vec<_> = level
            .entities
            .values()
            .filter(|entity| {
                entity
                    .mob
                    .as_ref()
                    .is_some_and(|mob| mob.mob_kind == MobKind::ZombieVillager)
            })
            .collect();
        if difficulty == 3 {
            assert_eq!(converted.len(), 1);
            let mob = converted[0].mob.as_ref().unwrap();
            assert_eq!(
                (mob.villager_profession, mob.villager_level, mob.villager_xp),
                (5, 3, 72)
            );
            assert_eq!(mob.trade_uses, vec![2, 4]);
            assert!(mob.is_baby);
            assert_eq!(
                GameRegistries::global()
                    .entity_types
                    .get_key_by_id(converted[0].entity_type_id)
                    .unwrap()
                    .to_string(),
                "minecraft:zombie_villager"
            );
        } else {
            assert!(converted.is_empty());
        }
    }
}

#[tokio::test]
async fn skeleton_targets_golem_and_uses_hard_difficulty_bow_interval() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Builder").await;
    level.day_time = 18_000;
    level.level_data.difficulty = 3;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let golem = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(2.5, -48.0, 8.5))
        .unwrap();
    level.entities.get_mut(&golem).unwrap().active = false;
    let skeleton = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(12.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    assert_eq!(
        level.entities[&skeleton]
            .mob
            .as_ref()
            .unwrap()
            .target_entity,
        Some(golem)
    );
    for _ in 0..19 {
        level.tick().await;
    }
    assert_eq!(
        level.entities[&skeleton]
            .mob
            .as_ref()
            .unwrap()
            .ranged_cooldown,
        20
    );
    assert!(level.entities[&skeleton].mob.as_ref().unwrap().aggressive);
    assert_ne!(level.entities[&skeleton].transform.position.z, 8.5);
    assert!(
        level
            .entities
            .values()
            .any(|entity| entity.kind == EntityKind::Projectile)
    );
}

#[tokio::test]
async fn skeleton_switches_between_melee_and_bow_when_equipped() {
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Target").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(8.5, -48.0, 8.5), None, None, true);
    let skeleton = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(7.5, -48.0, 8.5))
        .unwrap();
    assert!(level.set_mob_main_hand(
        skeleton,
        ItemStack::from_name("minecraft:stone_sword", 1).unwrap()
    ));
    level.tick().await;
    let mob = level.entities[&skeleton].mob.as_ref().unwrap();
    assert!(mob.goal_selector.is_running(MobGoal::MeleeChase));
    assert!(!mob.goal_selector.is_running(MobGoal::RangedBow));
    assert!(level.entities[&1].living.unwrap().health < 20.0);
    assert!(
        !level
            .entities
            .values()
            .any(|entity| entity.kind == EntityKind::Projectile)
    );
    assert!(level.set_mob_main_hand(skeleton, ItemStack::from_name("minecraft:bow", 1).unwrap()));
    level.tick().await;
    let mob = level.entities[&skeleton].mob.as_ref().unwrap();
    assert!(mob.goal_selector.is_running(MobGoal::RangedBow));
    assert!(!mob.goal_selector.is_running(MobGoal::MeleeChase));
    for _ in 0..19 {
        level.tick().await;
    }
    assert!(
        level.entities[&skeleton]
            .mob
            .as_ref()
            .unwrap()
            .ranged_cooldown
            > 0
    );
    assert!(
        drain(&mut rx)
            .iter()
            .filter(|packet| packet.id == ids::PLAY_CB_SET_EQUIPMENT)
            .count()
            >= 3
    );
}

#[tokio::test]
async fn wither_skeleton_targets_piglin_with_paper_melee_damage() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Builder").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let piglin = level
        .spawn_mob(MobKind::Piglin, Vec3::new(7.5, -48.0, 8.5))
        .unwrap();
    level.entities.get_mut(&piglin).unwrap().active = false;
    let skeleton = level
        .spawn_mob(MobKind::WitherSkeleton, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    assert_eq!(
        level.entities[&skeleton]
            .mob
            .as_ref()
            .unwrap()
            .target_entity,
        Some(piglin)
    );
    assert_eq!(MobKind::WitherSkeleton.attack_damage(), 4.0);
}

#[tokio::test]
async fn drowned_ignores_dry_player_in_daylight_but_targets_at_night() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(5.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let drowned = level
        .spawn_mob(MobKind::Drowned, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    level.day_time = 6_000;
    level.tick().await;
    assert_eq!(
        level.entities[&drowned].mob.as_ref().unwrap().target_entity,
        None
    );
    level.day_time = 18_000;
    level.tick().await;
    assert_eq!(
        level.entities[&drowned].mob.as_ref().unwrap().target_entity,
        Some(1)
    );
}

#[tokio::test]
async fn witch_throws_potion_instead_of_arrow() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(8.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .spawn_mob(MobKind::Witch, Vec3::new(8.5, -48.0, 0.5))
        .unwrap();
    level.tick().await;
    assert!(level.entities.values().any(|e| {
        e.projectile.as_ref().is_some_and(|p| {
            p.kind == ProjectileKind::SplashPotion
                && p.potion_name.as_deref() == Some("minecraft:poison")
        })
    }));
}

#[tokio::test]
async fn tamed_wolf_follows_owner() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Owner").await;
    let owner_uuid = level.entities[&1].uuid;
    let owner_pos = Vec3::new(14.5, -48.0, 8.5);
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(owner_pos, None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let start = Vec3::new(2.5, -48.0, 8.5);
    let wolf = level.spawn_mob(MobKind::Wolf, start).unwrap();
    level
        .entities
        .get_mut(&wolf)
        .unwrap()
        .mob
        .as_mut()
        .unwrap()
        .owner_uuid = Some(owner_uuid);
    for _ in 0..20 {
        level.tick().await;
    }
    assert!(
        level.entities[&wolf]
            .transform
            .position
            .distance_squared(owner_pos)
            < start.distance_squared(owner_pos)
    );
}

#[tokio::test]
async fn guardian_beam_charges_then_damages_player() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(8.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let guardian = level
        .spawn_mob(MobKind::Guardian, Vec3::new(8.5, -48.0, 0.5))
        .unwrap();
    for _ in 0..79 {
        level.tick().await;
    }
    assert_eq!(level.entities[&1].living.unwrap().health, 20.0);
    assert_eq!(
        level.entities[&guardian]
            .mob
            .as_ref()
            .unwrap()
            .guardian_beam_ticks,
        79
    );
    level.tick().await;
    assert!(level.entities[&1].living.unwrap().health < 20.0);
}

#[tokio::test]
async fn creeper_swells_and_detonates_with_explode_and_section_blocks_update() {
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(8.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    drain(&mut rx);

    let creeper_id = level
        .spawn_mob(MobKind::Creeper, Vec3::new(9.5, -48.0, 8.5))
        .expect("spawn creeper");

    // Tick 32 times -> Creeper swells (30 ticks) and detonates
    for _ in 0..32 {
        level.tick().await;
    }

    assert!(
        !level.entities.contains_key(&creeper_id),
        "creeper must despawn on detonation"
    );
    let packets = drain(&mut rx);
    assert!(
        packets.iter().any(|p| p.id == ids::PLAY_CB_SET_ENTITY_DATA),
        "expected creeper swell metadata update"
    );
    assert!(
        packets
            .iter()
            .any(|p| p.id == ids::PLAY_CB_SECTION_BLOCKS_UPDATE),
        "expected SectionBlocksUpdate (86) for crater blocks"
    );
    assert!(
        packets.iter().any(|p| p.id == ids::PLAY_CB_EXPLODE),
        "expected MC 26.3 Explode (36) packet"
    );
    // Floor stone right beneath creeper (9, -49, 8) should be destroyed
    let crater_block = level.get_world_block(BlockPos::new(9, -49, 8)).await;
    assert_eq!(crater_block, 0, "creeper blast should carve crater");
    // Survival player took explosion damage
    let hp = level.entities[&1].living.unwrap().health;
    assert!(hp < 20.0, "expected explosion damage, hp={hp}");
}

#[tokio::test]
async fn creeper_loses_swell_without_sight_and_lightning_doubles_blast_radius() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(8.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let creeper = level
        .spawn_mob(MobKind::Creeper, Vec3::new(10.5, -48.0, 8.5))
        .unwrap();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(9, y, 8), stone).await;
    }
    {
        let mob = level
            .entities
            .get_mut(&creeper)
            .unwrap()
            .mob
            .as_mut()
            .unwrap();
        mob.creeper_swell_dir = 1;
        mob.creeper_fuse = 15;
    }
    level.tick().await;
    let mob = level.entities[&creeper].mob.as_ref().unwrap();
    assert_eq!(mob.creeper_swell_dir, -1);
    assert_eq!(mob.creeper_fuse, 14);

    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(9, y, 8), 0).await;
    }
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(5.5, -48.0, 8.5), None, None, true);
    let before = level.entities[&creeper].transform.position;
    {
        let mob = level
            .entities
            .get_mut(&creeper)
            .unwrap()
            .mob
            .as_mut()
            .unwrap();
        mob.creeper_swell_dir = 1;
        mob.creeper_fuse = 15;
    }
    level.tick().await;
    assert_eq!(level.entities[&creeper].transform.position, before);
    assert_eq!(
        level.entities[&creeper].mob.as_ref().unwrap().creeper_fuse,
        16
    );

    level.entities.remove(&creeper);
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(8.5, -48.0, 8.5), None, None, true);
    let charged = level
        .spawn_mob(MobKind::Creeper, Vec3::new(9.5, -48.0, 8.5))
        .unwrap();
    level.strike_lightning(zcraft::world::DIM_OVERWORLD, Vec3::new(9.5, -48.0, 8.5));
    assert!(
        level.entities[&charged]
            .mob
            .as_ref()
            .unwrap()
            .creeper_powered
    );
    let mut late_rx = join(&mut level, &handle, 2, "Observer").await;
    assert!(drain(&mut late_rx).iter().any(|packet| {
        packet.id == ids::PLAY_CB_SET_ENTITY_DATA
            && zcraft::protocol::entity_data::decode_set_entity_data(&packet.body).is_ok_and(
                |(id, metadata)| {
                    id == charged
                        && metadata.contains(&(
                            zcraft::protocol::entity_data::DATA_CREEPER_IS_POWERED,
                            zcraft::protocol::entity_data::EntityDataValue::Boolean(true),
                        ))
                },
            )
    }));
    assert!(
        zcraft::entity::Entity::from_nbt(999, &level.entities[&charged].to_nbt())
            .unwrap()
            .mob
            .unwrap()
            .creeper_powered
    );
    for _ in 0..32 {
        level.tick().await;
    }
    assert!(!level.entities.contains_key(&charged));
    assert_eq!(level.get_world_block(BlockPos::new(13, -49, 8)).await, 0);
}

#[tokio::test]
async fn skeleton_shoots_arrows_and_zombie_burns_in_daylight() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level.day_time = 6000; // noon
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(2.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();

    let _skeleton = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(12.5, -48.0, 8.5))
        .expect("spawn skeleton");
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(14.5, -48.0, 2.5))
        .expect("spawn zombie");

    // Paper's bow goal draws for 20 visible ticks before firing.
    level.tick().await;
    level.tick().await;
    assert!(
        !level
            .entities
            .values()
            .any(|e| e.kind == EntityKind::Projectile)
    );
    for _ in 0..18 {
        level.tick().await;
    }
    let has_arrow = level
        .entities
        .values()
        .any(|e| e.kind == EntityKind::Projectile);
    assert!(
        has_arrow,
        "skeleton should shoot an arrow at survival player"
    );

    for _ in 0..23 {
        level.tick().await;
    }

    let player_hp = level.entities[&1].living.unwrap().health;
    assert!(
        player_hp < 20.0,
        "skeleton arrow should hit survival player, hp={player_hp}"
    );

    let zombie_hp = level.entities[&zombie].living.unwrap().health;
    assert!(
        zombie_hp < 20.0,
        "zombie in open daytime sky should take fire damage, hp={zombie_hp}"
    );
}

#[tokio::test]
async fn piglin_gold_armor_neutrality_and_bartering() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    let regs = GameRegistries::global();
    let gold_boots = regs.item_id("minecraft:golden_boots").unwrap();
    let gold_ingot = regs.item_id("minecraft:gold_ingot").unwrap();
    let ender_pearl = regs.item_id("minecraft:ender_pearl").unwrap();

    {
        let player = level.entities.get_mut(&1).unwrap().player.as_mut().unwrap();
        player.game_mode = GameMode::Survival;
        player.inventory.set(8, ItemStack::new(gold_boots, 1)); // boots slot
        let main = player.inventory.selected_slot_index();
        player.inventory.set(main, ItemStack::new(gold_ingot, 2));
    }
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(8.5, -48.0, 8.5), None, None, true);

    let piglin = level
        .spawn_mob(MobKind::Piglin, Vec3::new(9.5, -48.0, 8.5))
        .expect("spawn piglin");

    // Tick 25 times: wearing gold boots keeps Piglin neutral (zero damage)
    for _ in 0..25 {
        level.tick().await;
    }
    assert_eq!(level.entities[&1].living.unwrap().health, 20.0);

    // Right-click Piglin with gold ingot -> drops ender_pearl
    handle.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: piglin,
        hand: 0,
    });
    level.tick().await;

    let dropped_pearl = level.entities.values().any(|e| {
        e.item
            .as_ref()
            .is_some_and(|i| i.stack.item_id == ender_pearl)
    });
    assert!(dropped_pearl, "piglin barter should drop an ender pearl");
}

#[tokio::test]
async fn despawn_sphere_immediately_removes_distant_non_persistent_mobs() {
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .player
        .as_mut()
        .unwrap()
        .game_mode = GameMode::Survival;
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(0.5, -48.0, 0.5), None, None, true);

    let far_zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(200.5, -48.0, 0.5))
        .expect("spawn far zombie");
    let near_zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(10.5, -48.0, 0.5))
        .expect("spawn near zombie");
    drain(&mut rx);

    level.tick().await;

    assert!(
        !level.entities.contains_key(&far_zombie),
        "mob > 128 blocks away must despawn immediately"
    );
    assert!(
        level.entities.contains_key(&near_zombie),
        "mob within 32 blocks must stay alive"
    );
    let pkts = drain(&mut rx);
    assert!(pkts.iter().any(|p| p.id == ids::PLAY_CB_REMOVE_ENTITIES));
}

#[tokio::test]
async fn end_dragon_fight_crystals_boss_bar_and_exit_portal_activation() {
    let (mut level, handle) = make_level();
    let end_gen = Arc::new(EndChunkGenerator::new(
        42,
        &DimensionTypeDef::end_default(),
        &DimensionNoiseSettings::end_default(),
    ));
    level.register_dimension(DimensionWorld {
        id: DIM_THE_END.to_owned(),
        dimension_type: DimensionTypeDef::end_default(),
        dimension_type_id: 2,
        sea_level: 0,
        is_flat: false,
        spawn_pos: END_SPAWN_POS,
        chunks: Arc::new(ChunkManager::in_memory(end_gen)),
        entity_activation: EntityActivationConfig::default(),
        chunk_unload_delay_secs: 60,
        runtime: DimensionRuntime::default(),
    });

    let mut rx = join(&mut level, &handle, 1, "DragonSlayer").await;
    level.entities.get_mut(&1).unwrap().dimension = DIM_THE_END.to_owned();
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(END_SPAWN_POS, None, None, true);
    drain(&mut rx);

    // Tick once -> dragon + 10 end crystals spawn and BossEvent(Add) is sent
    level.tick().await;
    assert!(level.dragon_fight.active);
    assert_eq!(level.dragon_fight.crystals.len(), 10);
    let pkts = drain(&mut rx);
    assert!(
        pkts.iter().any(|p| p.id == ids::PLAY_CB_BOSS_EVENT),
        "expected BossEvent(Add) on entering the_end"
    );

    // Link crystal 0 and destroy it -> backlash damage (10.0) + crystal explosion
    let c0 = level.dragon_fight.crystals[0].entity_id;
    level.dragon_fight.healing_crystal = Some(c0);
    assert!(level.destroy_end_crystal(c0).await);
    assert!((level.dragon_fight.health - 190.0).abs() < 0.01);

    // Sitting dragon is immune to arrows
    level.dragon_fight.phase = DragonPhase::SittingFlaming;
    assert!(!level.damage_ender_dragon(Some(1), 20.0, true).await);

    // Melee kills the dragon -> dragon_killed=true, end_portal + dragon_egg placed, XP awarded
    assert!(level.damage_ender_dragon(Some(1), 500.0, false).await);
    assert!(level.level_data.dragon_killed);
    assert!(!level.dragon_fight.active);

    let regs = GameRegistries::global();
    assert_eq!(
        level
            .get_world_block_in(DIM_THE_END, BlockPos::new(1, 63, 0))
            .await,
        regs.block_state_id("minecraft:end_portal").unwrap()
    );
    assert_eq!(
        level
            .get_world_block_in(DIM_THE_END, BlockPos::new(0, 67, 0))
            .await,
        regs.block_state_id("minecraft:dragon_egg").unwrap()
    );
    assert!(level.entities[&1].player.as_ref().unwrap().total_xp >= 12_000);
}

#[tokio::test]
async fn nether_end_anvil_roundtrip_preserves_16_sections_and_no_skylight() {
    let dir = std::env::temp_dir().join(format!(
        "zcraft_p6_multidim_anvil_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let dim_types = zcraft::world::DimensionTypeRegistry::embedded();
    let nether_type = dim_types.nether();
    let nether_gen = Arc::new(zcraft::world::NetherChunkGenerator::new(
        1337,
        &nether_type,
        &DimensionNoiseSettings::nether_default(),
    ));
    let mgr = zcraft::world::ChunkManager::with_region_dir_layout(
        dir.clone(),
        Arc::clone(&nether_gen) as Arc<dyn zcraft::world::ChunkGenerator>,
        nether_type.section_count(),
        nether_type.has_skylight,
    )
    .unwrap();

    let cpos = ChunkPos::new(0, 0);
    {
        let h = mgr.get_or_load_chunk(cpos).await.unwrap();
        let mut c = h.write().unwrap();
        c.set_block(
            2,
            65,
            2,
            GameRegistries::global()
                .block_state_id("minecraft:stone")
                .unwrap(),
        );
    }
    mgr.save_dirty_chunks().await.unwrap();
    drop(mgr);

    // Reload from disk in a fresh ChunkManager with Nether dimension layout
    let mgr2 = zcraft::world::ChunkManager::with_region_dir_layout(
        dir.clone(),
        nether_gen as Arc<dyn zcraft::world::ChunkGenerator>,
        nether_type.section_count(),
        nether_type.has_skylight,
    )
    .unwrap();
    let reloaded = mgr2.get_or_load_chunk(cpos).await.unwrap();
    let guard = reloaded.read().unwrap();
    assert_eq!(
        guard.sections().len(),
        16,
        "Nether chunk must stay 16 sections"
    );
    assert!(
        !guard.has_skylight(),
        "Nether chunk must keep has_skylight=false"
    );
    assert_eq!(
        guard.get_block(2, 65, 2),
        GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap()
    );
    drop(guard);
    let _ = std::fs::remove_dir_all(&dir);
}
