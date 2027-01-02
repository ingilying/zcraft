//! Phase 6 end-to-end integration tests:
//! - Starlight skylight incremental `LightUpdate`
//! - Creeper swell + MC 26.3 `SectionBlocksUpdate` (86) + `Explode` (36)
//! - Skeleton ranged arrow shooting, Piglin gold armor neutrality & bartering, Zombie daylight burn
//! - Natural despawn sphere (> 128 blocks immediate removal)
//! - Ender Dragon boss fight, End Crystal backlash, `BossEvent` (9), exit `end_portal` & `dragon_egg`

use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::watch;
use uuid::Uuid;

use zcraft::api::DamageKind;
use zcraft::core::{BlockPos, BlockStateTable, ChunkPos, GameRegistries, Vec3};
use zcraft::entity::ai::MobGoal;
use zcraft::entity::{
    Activity, DragonPhase, EntityKind, GameMode, GlobalPos, ItemStack, MemoryModuleType,
    MemoryValue, MobKind, ProjectileKind,
};
use zcraft::protocol::packets::ids;
use zcraft::server::config::EntityActivationConfig;
use zcraft::server::level::{
    DimensionRuntime, DimensionWorld, END_SPAWN_POS, LevelAction, OutboundPacket, OutboundReceiver,
    ServerLevel, outbound_channel,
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
) -> OutboundReceiver {
    let (tx, rx) = outbound_channel();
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

fn drain(rx: &mut OutboundReceiver) -> Vec<OutboundPacket> {
    let mut out = Vec::new();
    while let Ok(pkt) = rx.try_recv() {
        out.push(pkt);
    }
    out
}

/// Paper `NearestAttackableTargetGoal.canUse` returns false while
/// `nextInt(reducedTickDelay(randomInterval)) != 0`, so a fresh Nearest target
/// needs several selector passes before it is acquired.
const ACQUIRE_TICK_BOUND: usize = 300;

async fn tick_until_target(level: &mut ServerLevel, mob: i32, target: i32) {
    for _ in 0..ACQUIRE_TICK_BOUND {
        if level.mob_target(mob) == Some(Some(target)) {
            return;
        }
        level.tick().await;
    }
    panic!(
        "mob {mob} never acquired target {target}: {:?}",
        level.mob_target(mob)
    );
}

async fn tick_until_goal(level: &mut ServerLevel, mob: i32, goal: MobGoal) {
    for _ in 0..24 {
        if level.mob_is_goal_running(mob, goal) {
            return;
        }
        level.tick().await;
    }
    panic!("mob {mob} never started goal {goal:?}");
}

async fn tick_until_no_target(level: &mut ServerLevel, mob: i32) {
    for _ in 0..ACQUIRE_TICK_BOUND {
        if level.mob_target(mob) == Some(None) {
            return;
        }
        level.tick().await;
    }
    panic!(
        "mob {mob} never dropped its target: {:?}",
        level.mob_target(mob)
    );
}

/// Ticks until `mob` stops targeting `stale`; a cleared target must invalidate the path.
async fn tick_until_target_dropped(level: &mut ServerLevel, mob: i32, stale: i32) {
    for _ in 0..ACQUIRE_TICK_BOUND {
        level.tick().await;
        match level.mob_target(mob) {
            None => panic!("mob {mob} disappeared while targeting {stale}"),
            Some(Some(id)) if id == stale => {}
            other => {
                if other == Some(None) {
                    assert!(
                        level.mob_path(mob).unwrap().is_empty(),
                        "a cleared target must invalidate the path"
                    );
                }
                return;
            }
        }
    }
    panic!("mob {mob} kept stale target {stale}");
}

async fn tick_until_path(level: &mut ServerLevel, mob: i32) -> Vec<BlockPos> {
    for _ in 0..ACQUIRE_TICK_BOUND {
        let path = level.mob_path(mob).unwrap();
        if !path.is_empty() && level.mob_target(mob) == Some(Some(1)) {
            return path;
        }
        level.tick().await;
    }
    panic!("mob {mob} never computed a path");
}

#[tokio::test]
async fn zombie_chases_player_beyond_eight_blocks() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    let player_pos = Vec3::new(12.5, -48.0, 8.5);
    level.set_entity_transform(1, player_pos, None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let start = Vec3::new(1.5, -48.0, 8.5);
    let zombie = level.spawn_mob(MobKind::Zombie, start).unwrap();
    tick_until_target(&mut level, zombie, 1).await;
    for _ in 0..25 {
        level.tick().await;
    }
    let end = level.entity_position(zombie).unwrap();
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
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(12.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    let waypoint = tick_until_path(&mut level, zombie).await[0];
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    level.set_world_block(waypoint, stone).await;
    level.tick().await;
    assert!(
        level.mob_path(zombie).unwrap().is_empty(),
        "blocked waypoint must invalidate the path"
    );
    assert_eq!(level.mob_repath_cooldown(zombie), Some(0));
}

#[tokio::test]
async fn zombie_routes_around_glass_collision() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(6.5, -48.0, 8.5), None, None, true);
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
    assert_eq!(
        level.mob_target(zombie),
        Some(None),
        "glass blocks initial sight"
    );
    assert!(level.hurt(zombie, Some(1), DamageKind::Melee, 1.0));
    level.tick().await;
    assert_eq!(
        level.mob_target(zombie),
        Some(Some(1)),
        "retaliation ignores sight"
    );
    tick_until_goal(&mut level, zombie, MobGoal::MeleeChase).await;
    let path = level.mob_path(zombie).unwrap();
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
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(5.5, -47.5, 8.5), None, None, true);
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
    let path = tick_until_path(&mut level, zombie).await;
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
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(3.5, -45.0, 8.5), None, None, true);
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
    let path = tick_until_path(&mut level, spider).await;
    assert!(
        path.iter().any(|p| p.y > -48),
        "spider did not find a climb: {path:?}"
    );
    for _ in 0..20 {
        level.tick().await;
    }
    assert!(level.entity_position(spider).unwrap().y > -47.5);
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
    level.set_entity_active(golem, false);
    level.day_time = 6_000;
    level.tick().await;
    assert_eq!(level.mob_target(spider), Some(None));
    level.day_time = 18_000;
    tick_until_target(&mut level, spider, golem).await;

    level.day_time = 6_000;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    assert!(level.hurt(spider, Some(1), DamageKind::Melee, 1.0));
    level.tick().await;
    // ID 100, age 3 only ticks existing goals. Retaliation starts on age 4.
    assert_eq!(level.mob_target(spider), Some(Some(golem)));
    level.tick().await;
    assert_eq!(level.mob_target(spider), Some(Some(1)));
}

#[tokio::test]
async fn zombie_prefers_detour_over_magma_floor() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(6.5, -48.0, 8.5), None, None, true);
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
    let path = tick_until_path(&mut level, zombie).await;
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
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(6.5, -48.0, 8.5), None, None, true);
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
    let path = tick_until_path(&mut level, zombie).await;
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
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(6.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for z in 0..=15 {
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
    assert!(level.hurt(piglin, Some(1), DamageKind::Melee, 1.0));
    let path = tick_until_path(&mut level, piglin).await;
    assert!(
        path.contains(&door),
        "piglin did not route through wooden door: {path:?}"
    );
    let mut saw_open = false;
    for _ in 0..60 {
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
        level.entity_position(piglin).unwrap().x > 3.2,
        "piglin opened the door but did not cross it"
    );
}

#[tokio::test]
async fn zombie_finds_a_three_block_drop() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(6.5, -48.0, 8.5), None, None, true);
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
    let path = tick_until_path(&mut level, zombie).await;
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
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(6.5, -48.0, 8.5), None, None, true);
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
    let initial_health = level.entity_health(zombie).unwrap();
    let path = tick_until_path(&mut level, zombie).await;
    assert!(path.iter().any(|p| p.y == -48));
    // Real gravity needs enough ticks to walk off the ledge and fall four blocks.
    for _ in 0..40 {
        level.tick().await;
    }
    assert!(level.entity_position(zombie).unwrap().y <= -48.0);
    assert_eq!(level.entity_health(zombie).unwrap(), initial_health - 1.0);
}

#[tokio::test]
async fn panic_preempts_temptation_and_stroll() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Farmer").await;
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(2.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    assert!(level.mob_is_goal_running(cow, MobGoal::RandomStroll));

    let wheat = ItemStack::from_name("minecraft:wheat", 1).unwrap();
    level
        .with_player_mut(1, |player| {
            let slot = player.inventory.selected_slot_index();
            player.inventory.set(slot, wheat);
        })
        .unwrap();
    level.tick().await;
    assert!(level.mob_is_goal_running(cow, MobGoal::TemptFood));

    level.set_mob_panic_ticks(cow, 80);
    level.tick().await;
    assert!(level.mob_is_goal_running(cow, MobGoal::TemptFood));
    assert!(!level.mob_is_goal_running(cow, MobGoal::Panic));
    // DefaultRandomPos can reject all ten samples on a flat surface.
    for _ in 0..20 {
        level.tick().await;
        if level.mob_is_goal_running(cow, MobGoal::Panic) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(cow, MobGoal::Panic));
    assert!(!level.mob_is_goal_running(cow, MobGoal::TemptFood));
}

#[tokio::test]
async fn iron_golem_attacks_nearby_zombie() {
    let (mut level, handle) = make_level();
    // The second draw (hostile mobs after players) succeeds at bound 3.
    level.level_data.seed = 2;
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
    assert!(level.entity_health(zombie).unwrap() < 20.0);
}

#[tokio::test]
async fn dead_attacker_cannot_finish_a_queued_melee_hit() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Builder").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let golem = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(9.5, -48.0, 8.5))
        .unwrap();
    for id in [golem, zombie] {
        level
            .with_living_mut(id, |stats| stats.health = 1.0)
            .unwrap();
    }
    level.tick().await;
    let survivors = [golem, zombie]
        .into_iter()
        .filter(|&id| level.entity_health(id).is_some_and(|hp| hp > 0.))
        .count();
    assert_eq!(survivors, 1);
}

#[tokio::test]
async fn no_ai_and_unaware_mobs_roundtrip_with_distinct_travel_rules() {
    use zcraft::nbt::NbtTag;
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 18_000;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    let start = Vec3::new(5.5, -44.0, 8.5);
    let source = level.spawn_mob(MobKind::Zombie, start).unwrap();
    let mut tag = level.entity_to_nbt(source).unwrap();
    level.remove_entity(source);
    tag.insert("NoAI", NbtTag::Byte(1));
    assert!(level.spawn_entity_from_nbt(201, &tag));
    tag.insert("NoAI", NbtTag::Byte(0));
    tag.insert("Bukkit.Aware", NbtTag::Byte(0));
    assert!(level.spawn_entity_from_nbt(202, &tag));
    level.set_entity_position(202, Vec3::new(10.5, start.y, start.z));
    for _ in 0..4 {
        level.tick().await;
    }
    for id in [201, 202] {
        assert_eq!(level.mob_target(id), Some(None));
        assert!(!level.mob_is_goal_running(id, MobGoal::MeleeChase));
    }
    let mut observer = join(&mut level, &handle, 2, "Observer").await;
    assert!(drain(&mut observer).iter().any(|packet| {
        use zcraft::protocol::entity_data::{
            DATA_MOB_FLAGS, EntityDataValue, decode_set_entity_data,
        };
        packet.id == ids::PLAY_CB_SET_ENTITY_DATA
            && decode_set_entity_data(&packet.body).is_ok_and(|(id, metadata)| {
                id == 201 && metadata.contains(&(DATA_MOB_FLAGS, EntityDataValue::Byte(1)))
            })
    }));
    assert_eq!(level.entity_position(201), Some(start));
    assert!(level.entity_position(202).unwrap().y < start.y);
    let frozen = level.entity_to_nbt(201).unwrap();
    assert_eq!(frozen.get_byte("NoAI"), Some(1));
    assert_eq!(frozen.get_byte("Bukkit.Aware"), Some(1));
    let unaware = level.entity_to_nbt(202).unwrap();
    assert_eq!(unaware.get_byte("NoAI"), None);
    assert_eq!(unaware.get_byte("Bukkit.Aware"), Some(0));
}

#[tokio::test]
async fn target_selector_retains_equal_priority_and_invalidates_before_attacking() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 18_000;
    // The randomInterval gate delays acquisition; keep the scene static meanwhile.
    level.ai_budget.max_path_searches = 0;
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(3.5, -48.0, 8.5))
        .unwrap();
    let golem = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(12.5, -48.0, 8.5))
        .unwrap();
    level.set_entity_active(golem, false);
    tick_until_target(&mut level, zombie, golem).await;
    let villager = level
        .spawn_mob(MobKind::Villager, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    level.set_entity_active(villager, false);
    level.tick().await;
    assert_eq!(level.mob_target(zombie), Some(Some(golem)));
    tick_until_goal(&mut level, zombie, MobGoal::MeleeChase).await;
    assert!(level.mob_is_goal_running(zombie, MobGoal::MeleeChase));
    level.remove_entity(golem);
    tick_until_target_dropped(&mut level, zombie, golem).await;
    tick_until_target(&mut level, zombie, villager).await;
    level.set_entity_transform(1, Vec3::new(11.5, -48.0, 8.5), None, None, true);
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.tick().await;
    assert_eq!(level.mob_target(zombie), Some(Some(villager)));
    tick_until_target(&mut level, zombie, 1).await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    tick_until_target_dropped(&mut level, zombie, 1).await;
    tick_until_target(&mut level, zombie, villager).await;
    assert!(level.set_entity_dimension(villager, zcraft::world::DIM_THE_NETHER));
    tick_until_no_target(&mut level, zombie).await;
    assert!(level.mob_path(zombie).unwrap().is_empty());
}

#[tokio::test]
async fn zombie_prefers_villager_target_over_nearer_golem() {
    let (mut level, handle) = make_level();
    // Both the villager and golem rolls would succeed, so registration order decides.
    level.level_data.seed = 3;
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
    assert!(level.set_mob_no_ai(golem, true));
    let villager = level
        .spawn_mob(MobKind::Villager, Vec3::new(10.5, -48.0, 8.5))
        .unwrap();
    assert!(level.set_mob_no_ai(villager, true));
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    assert_eq!(level.mob_target(zombie), Some(Some(villager)));
    for _ in 0..4 {
        level.tick().await;
    }
    assert_eq!(level.mob_is_aggressive(zombie), Some(true));
    level.remove_entity(villager);
    tick_until_target(&mut level, zombie, golem).await;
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
        level
            .with_player_mut(id, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(id, Vec3::new(x, -48.0, 8.5), None, None, true);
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
    assert_eq!(level.mob_hurt_by_target(ally), Some(None));
    assert_eq!(level.mob_hurt_by_target(skeleton), Some(None));
    level.tick().await;
    assert_eq!(level.mob_target(victim), Some(Some(1)));
    assert_eq!(level.mob_hurt_by_target(ally), Some(Some(1)));
    tick_until_target(&mut level, ally, 1).await;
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
        level.set_mob_villager_info(villager, 5, 3, 72, vec![2, 4]);
        level.set_mob_baby(villager, true);
        assert!(level.hurt(villager, Some(zombie), DamageKind::Melee, 100.0));
        assert!(!level.has_entity(villager));
        let converted = level.find_mobs_by_kind(MobKind::ZombieVillager);
        if difficulty == 3 {
            assert_eq!(converted.len(), 1);
            let zv = converted[0];
            let (prof, vlevel, vxp, uses) = level.mob_villager_info(zv).unwrap();
            assert_eq!((prof, vlevel, vxp), (5, 3, 72));
            assert_eq!(uses, vec![2, 4]);
            assert_eq!(level.mob_is_baby(zv), Some(true));
            assert_eq!(
                GameRegistries::global()
                    .entity_types
                    .get_key_by_id(level.entity_type_id(zv).unwrap())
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
    level.set_entity_active(golem, false);
    let skeleton = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(12.5, -48.0, 8.5))
        .unwrap();
    tick_until_target(&mut level, skeleton, golem).await;
    // Tick 0 starts drawing; tick 20 completes pullTime == 20 and fires with Hard interval 20.
    for _ in 0..20 {
        level.tick().await;
    }
    assert_eq!(level.mob_ranged_cooldown(skeleton), Some(20));
    assert_eq!(level.mob_is_aggressive(skeleton), Some(true));
    assert_ne!(level.entity_position(skeleton).unwrap().z, 8.5);
    assert!(level.has_entity_of_kind(EntityKind::Projectile));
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
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    let skeleton = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(7.5, -48.0, 8.5))
        .unwrap();
    assert!(level.set_mob_main_hand(
        skeleton,
        ItemStack::from_name("minecraft:stone_sword", 1).unwrap()
    ));
    tick_until_target(&mut level, skeleton, 1).await;
    assert!(level.mob_is_goal_running(skeleton, MobGoal::MeleeChase));
    assert!(!level.mob_is_goal_running(skeleton, MobGoal::RangedBow));
    for _ in 0..20 {
        level.tick().await;
    }
    assert!(level.entity_health(1).unwrap() < 20.0);
    assert!(!level.has_entity_of_kind(EntityKind::Projectile));
    assert!(level.set_mob_main_hand(skeleton, ItemStack::from_name("minecraft:bow", 1).unwrap()));
    for _ in 0..ACQUIRE_TICK_BOUND {
        if level.mob_is_goal_running(skeleton, MobGoal::RangedBow) {
            break;
        }
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(skeleton, MobGoal::RangedBow));
    assert!(!level.mob_is_goal_running(skeleton, MobGoal::MeleeChase));
    // Tick 0 begins drawing; tick 20 completes pullTime == 20 and fires.
    for _ in 0..20 {
        level.tick().await;
    }
    assert!(level.mob_ranged_cooldown(skeleton).unwrap() > 0);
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
    // A nearby player can reactivate the piglin. Disable its AI so that
    // it cannot draw from the stream before the skeleton.
    assert!(level.set_mob_no_ai(piglin, true));
    let skeleton = level
        .spawn_mob(MobKind::WitherSkeleton, Vec3::new(1.5, -48.0, 8.5))
        .unwrap();
    // Seed zero succeeds on the first scan only. Registering the inherited
    // player or golem goal before piglins would spend that draw.
    level.tick().await;
    assert_eq!(level.mob_target(skeleton), Some(Some(piglin)));
    assert_eq!(MobKind::WitherSkeleton.attack_damage(), 4.0);
}

#[tokio::test]
async fn drowned_ignores_dry_player_in_daylight_but_targets_at_night() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(5.5, -48.0, 8.5), None, None, true);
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
    assert_eq!(level.mob_target(drowned), Some(None));
    level.day_time = 18_000;
    tick_until_target(&mut level, drowned, 1).await;
}

#[tokio::test]
async fn witch_throws_potion_instead_of_arrow() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let witch = level
        .spawn_mob(MobKind::Witch, Vec3::new(8.5, -48.0, 0.5))
        .unwrap();
    tick_until_target(&mut level, witch, 1).await;
    let mut threw = false;
    for _ in 0..ACQUIRE_TICK_BOUND {
        threw = level.any_projectile(|p| {
            p.kind == ProjectileKind::SplashPotion
                && p.potion_name.as_deref() == Some("minecraft:poison")
        });
        if threw {
            break;
        }
        level.tick().await;
    }
    assert!(threw, "witch never threw a poison splash potion");
}

#[tokio::test]
async fn tamed_wolf_follows_owner() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Owner").await;
    let owner_uuid = level.entity_uuid(1).unwrap();
    let owner_pos = Vec3::new(14.5, -48.0, 8.5);
    level.set_entity_transform(1, owner_pos, None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let start = Vec3::new(2.5, -48.0, 8.5);
    let wolf = level.spawn_mob(MobKind::Wolf, start).unwrap();
    level.set_mob_owner_uuid(wolf, Some(owner_uuid));
    for _ in 0..20 {
        level.tick().await;
    }
    assert!(
        level
            .entity_position(wolf)
            .unwrap()
            .distance_squared(owner_pos)
            < start.distance_squared(owner_pos)
    );
}

#[tokio::test]
async fn guardian_beam_charges_then_damages_player() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let guardian = level
        .spawn_mob(MobKind::Guardian, Vec3::new(8.5, -48.0, 0.5))
        .unwrap();
    tick_until_target(&mut level, guardian, 1).await;
    for _ in 0..ACQUIRE_TICK_BOUND {
        if level.mob_guardian_beam_ticks(guardian) == Some(79) {
            break;
        }
        assert_eq!(level.entity_health(1), Some(20.0));
        level.tick().await;
    }
    assert_eq!(level.mob_guardian_beam_ticks(guardian), Some(79));
    assert_eq!(level.entity_health(1), Some(20.0));
    level.tick().await;
    assert!(level.entity_health(1).unwrap() < 20.0);
}

#[tokio::test]
async fn creeper_swells_and_detonates_with_explode_and_section_blocks_update() {
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    drain(&mut rx);

    let creeper_id = level
        .spawn_mob(MobKind::Creeper, Vec3::new(9.5, -48.0, 8.5))
        .expect("spawn creeper");
    tick_until_target(&mut level, creeper_id, 1).await;

    // Tick 32 times -> Creeper swells (30 ticks) and detonates
    for _ in 0..32 {
        level.tick().await;
    }

    assert!(
        !level.has_entity(creeper_id),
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
    let hp = level.entity_health(1).unwrap();
    assert!(hp < 20.0, "expected explosion damage, hp={hp}");
}

#[tokio::test]
async fn creeper_loses_swell_without_sight_and_lightning_doubles_blast_radius() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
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
    level.set_mob_creeper_swell(creeper, 1, 15);
    level.tick().await;
    let (fuse, swell_dir, _) = level.mob_creeper_state(creeper).unwrap();
    assert_eq!(swell_dir, -1);
    // Creeper.tick first advances the old direction. The goal reverses it for the next tick.
    assert_eq!(fuse, 16);
    level.tick().await;
    assert_eq!(level.mob_creeper_state(creeper).unwrap().0, 15);

    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(9, y, 8), 0).await;
    }
    level.set_entity_transform(1, Vec3::new(5.5, -48.0, 8.5), None, None, true);
    // The randomInterval gate delays acquisition; keep the creeper in place meanwhile.
    level.ai_budget.max_path_searches = 0;
    tick_until_target(&mut level, creeper, 1).await;
    // CreeperSwell only starts while the creeper is already swelling, so arm the
    // fuse and keep it from detonating until a full selector pass starts the goal.
    let mut swelling = false;
    for _ in 0..ACQUIRE_TICK_BOUND {
        level.set_mob_creeper_swell(creeper, 1, 15);
        if level.mob_is_goal_running(creeper, MobGoal::CreeperSwell) {
            swelling = true;
            break;
        }
        level.tick().await;
    }
    assert!(swelling, "creeper never started its swell goal");
    let before = level.entity_position(creeper).unwrap();
    level.set_mob_creeper_swell(creeper, 1, 15);
    level.tick().await;
    assert_eq!(level.entity_position(creeper).unwrap(), before);
    assert_eq!(level.mob_creeper_state(creeper).unwrap().0, 16);

    level.remove_entity(creeper);
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    let charged = level
        .spawn_mob(MobKind::Creeper, Vec3::new(9.5, -48.0, 8.5))
        .unwrap();
    level.strike_lightning(zcraft::world::DIM_OVERWORLD, Vec3::new(9.5, -48.0, 8.5));
    assert!(level.mob_creeper_state(charged).unwrap().2);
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
    let charged_nbt = level.entity_to_nbt(charged).unwrap();
    assert!(level.spawn_entity_from_nbt(999, &charged_nbt));
    assert!(level.mob_creeper_state(999).unwrap().2);
    level.remove_entity(999);
    tick_until_target(&mut level, charged, 1).await;
    for _ in 0..32 {
        level.tick().await;
    }
    assert!(!level.has_entity(charged));
    assert_eq!(level.get_world_block(BlockPos::new(13, -49, 8)).await, 0);
}

#[tokio::test]
async fn skeleton_shoots_arrows_and_zombie_burns_in_daylight() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level.day_time = 6000; // noon
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(2.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();

    // Keep the hit test inside the arrow spread envelope. Long shots can miss.
    level.level_data.difficulty = 3;
    let skeleton = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(7.5, -48.0, 8.5))
        .expect("spawn skeleton");
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(14.5, -48.0, 2.5))
        .expect("spawn zombie");
    tick_until_target(&mut level, skeleton, 1).await;

    // Paper's bow goal draws for 20 visible ticks before firing.
    level.tick().await;
    level.tick().await;
    assert!(!level.has_entity_of_kind(EntityKind::Projectile));
    for _ in 0..18 {
        level.tick().await;
    }
    let has_arrow = level.has_entity_of_kind(EntityKind::Projectile);
    assert!(
        has_arrow,
        "skeleton should shoot an arrow at survival player"
    );

    for _ in 0..23 {
        level.tick().await;
    }

    let player_hp = level.entity_health(1).unwrap();
    assert!(
        player_hp < 20.0,
        "skeleton arrow should hit survival player, hp={player_hp}"
    );

    // Daylight ignition is sampled each tick. Isolate fire damage from combat.
    level.remove_entity(skeleton);
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    for _ in 0..400 {
        if level.entity_health(zombie).unwrap() < 20.0 {
            break;
        }
        level.tick().await;
    }
    let zombie_hp = level.entity_health(zombie).unwrap();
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

    level
        .with_player_mut(1, |player| {
            player.game_mode = GameMode::Survival;
            player.inventory.set(8, ItemStack::new(gold_boots, 1)); // boots slot
            let main = player.inventory.selected_slot_index();
            player.inventory.set(main, ItemStack::new(gold_ingot, 2));
        })
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);

    let piglin = level
        .spawn_mob(MobKind::Piglin, Vec3::new(9.5, -48.0, 8.5))
        .expect("spawn piglin");

    // Tick 25 times: wearing gold boots keeps Piglin neutral (zero damage)
    for _ in 0..25 {
        level.tick().await;
    }
    assert_eq!(level.entity_health(1), Some(20.0));

    // Right-click Piglin with gold ingot -> admires in offhand for 119 ticks then barters an item.
    handle.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: piglin,
        hand: 0,
    });
    level.tick().await;
    assert!(level.mob_brain_has_memory(piglin, MemoryModuleType::AdmiringItem));
    assert!(!level.any_item_entity(|_| true));
    for _ in 0..125 {
        level.tick().await;
    }
    assert!(!level.mob_brain_has_memory(piglin, MemoryModuleType::AdmiringItem));
    assert!(
        level.any_item_entity(|i| i.stack.item_id != gold_ingot),
        "piglin barter should drop a bartered item after 119 ticks"
    );
    let _ = ender_pearl;
}

#[tokio::test]
async fn despawn_sphere_immediately_removes_distant_non_persistent_mobs() {
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(0.5, -48.0, 0.5), None, None, true);

    let far_zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(200.5, -48.0, 0.5))
        .expect("spawn far zombie");
    let near_zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(10.5, -48.0, 0.5))
        .expect("spawn near zombie");
    drain(&mut rx);

    level.tick().await;

    assert!(
        !level.has_entity(far_zombie),
        "mob > 128 blocks away must despawn immediately"
    );
    assert!(
        level.has_entity(near_zombie),
        "mob within 32 blocks must stay alive"
    );
    // Steve never observed `far_zombie` (outside 64-block tracking range), so he must not receive
    // a spurious `RemoveEntities` for it.
    let pkts = drain(&mut rx);
    assert!(!pkts.iter().any(|p| p.id == ids::PLAY_CB_REMOVE_ENTITIES));

    // Moving the observed `near_zombie` beyond the 128-block despawn sphere removes it and sends
    // `RemoveEntities` to Steve because he was observing it.
    level.set_entity_position(near_zombie, Vec3::new(200.5, -48.0, 0.5));
    level.tick().await;
    assert!(
        !level.has_entity(near_zombie),
        "observed mob moved > 128 blocks away must despawn immediately"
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
    level.set_entity_dimension(1, DIM_THE_END);
    level.set_entity_transform(1, END_SPAWN_POS, None, None, true);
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
    assert!(level.with_player(1, |p| p.total_xp).unwrap() >= 12_000);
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

#[tokio::test]
async fn path_budget_spreads_bursts_without_stopping_combat_or_active_paths() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    let target = Vec3::new(12.5, -48.0, 8.5);
    level.set_entity_transform(1, target, None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let zombies: Vec<_> = (7..=9)
        .map(|z| {
            level
                .spawn_mob(MobKind::Zombie, Vec3::new(1.5, -48.0, f64::from(z) + 0.5))
                .unwrap()
        })
        .collect();
    // Acquire the player first (the Paper randomInterval gate delays acquisition),
    // and let MeleeAttackGoal's 20-tick canUse cooldown expire so all three queue paths.
    level.ai_budget.max_path_searches = 0;
    for &zombie in &zombies {
        tick_until_target(&mut level, zombie, 1).await;
        tick_until_goal(&mut level, zombie, MobGoal::MeleeChase).await;
    }
    level.ai_budget.max_path_searches = 1;
    for started in 1..=3 {
        level.tick().await;
        assert_eq!(level.ai_work().path_searches, 1);
        assert_eq!(level.ai_work().paths_deferred, 3 - started);
        // The acquisition warm-up already queued every request, so the oldest
        // deferred request is older than the three measured ticks.
        assert_eq!(
            level.ai_work().oldest_path_ticks > 0,
            started < 3,
            "a deferred request must age every tick"
        );
        assert_eq!(
            zombies
                .iter()
                .filter(|&&id| !level.mob_path(id).unwrap().is_empty())
                .count(),
            started
        );
    }
    // Move the target >= 1 block so Paper's MeleeAttackGoal repath gate triggers
    // for all three chasing zombies while the path budget is exhausted.
    level.set_entity_transform(1, Vec3::new(14.0, -48.0, 8.5), None, None, true);
    level.ai_budget.max_path_searches = 0;
    let creeper = level
        .spawn_mob(MobKind::Creeper, Vec3::new(13.5, -48.0, 8.5))
        .unwrap();
    // HurtByTargetGoal is never gated by randomInterval, so retaliation gives
    // the creeper its target without waiting for a gated Nearest pass.
    assert!(level.hurt(creeper, Some(1), DamageKind::Melee, 1.0));
    tick_until_target(&mut level, creeper, 1).await;
    level.set_mob_creeper_swell(creeper, 1, 1);
    for _ in 0..14 {
        level.tick().await;
    }
    assert_eq!(level.ai_work().path_searches, 0);
    assert_eq!(level.ai_work().paths_deferred, 3);
    assert_eq!(level.mob_creeper_state(creeper).unwrap().0, 15);
    let before = level.entity_position(zombies[0]).unwrap();
    level.tick_rate.set_frozen(true);
    level.tick().await;
    assert_eq!(level.ai_work(), Default::default());
    assert_eq!(level.entity_position(zombies[0]), Some(before));
    level.tick_rate.set_frozen(false);
    level.ai_budget = zcraft::server::level::AiBudget::UNLIMITED;
    level.tick().await;
    assert_eq!(level.ai_work().path_searches, 3);
    assert_eq!(level.ai_work().paths_deferred, 0);
    let mut closer = false;
    for _ in 0..20 {
        if level
            .entity_position(zombies[0])
            .unwrap()
            .distance_squared(target)
            < before.distance_squared(target)
        {
            closer = true;
            break;
        }
        level.tick().await;
    }
    assert!(closer, "unfreezing must resume combat movement");
}

#[tokio::test]
async fn idle_strolls_have_an_independent_start_budget() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let pigs = [5, 6, 7].map(|x| {
        level
            .spawn_mob(MobKind::Pig, Vec3::new(f64::from(x) + 0.5, -48.0, 8.5))
            .unwrap()
    });
    // Hold all successful random starts until every pig has a reservation.
    level.ai_budget.max_stroll_starts = 0;
    for _ in 0..1000 {
        level.tick().await;
        if level.ai_work().strolls_deferred == 3 {
            break;
        }
    }
    assert_eq!(level.ai_work().strolls_deferred, 3);
    assert!(
        pigs.iter()
            .all(|&id| level.mob_path(id).unwrap().is_empty())
    );
    level.ai_budget.max_stroll_starts = 1;
    level.ai_budget.max_path_searches = 0;
    let mut started = 0;
    for _ in 0..8 {
        level.tick().await;
        let work = level.ai_work();
        assert!(work.stroll_starts <= 1);
        started += work.stroll_starts;
        assert_eq!(work.strolls_deferred, 3 - started);
        assert_eq!(work.path_searches, 0);
        if started == 3 {
            break;
        }
    }
    assert_eq!(started, 3);
    assert_eq!(level.ai_work().paths_deferred, 3);
    level.ai_budget.max_path_searches = 1;
    let mut moving = std::collections::HashSet::new();
    for _ in 0..10 {
        level.tick().await;
        assert!(level.ai_work().path_searches <= 1);
        for id in pigs {
            if !level.mob_path(id).unwrap().is_empty() {
                moving.insert(id);
            }
        }
        if moving.len() == 3 {
            break;
        }
    }
    assert_eq!(moving.len(), 3);
}

#[tokio::test]
async fn natural_spider_packs_spread_without_overlapping_or_loading_chunks() {
    use zcraft::entity::{Collider, EntityIdentity, MobCore, Transform};
    use zcraft::world::{BiomeSpawnTable, MobCategory, SpawnEntry};

    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Observer").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    let player = level.entity_position(1).unwrap();
    level.day_time = 18000;
    let mut table = BiomeSpawnTable::default();
    table.by_biome.entry(0).or_default().insert(
        MobCategory::Monster,
        vec![SpawnEntry {
            entity_type: "minecraft:spider".into(),
            weight: 1,
            min_count: 4,
            max_count: 4,
        }],
    );
    level.set_spawn_table(Arc::new(table));
    for x in -5..=5 {
        for z in -4..=4 {
            level
                .chunks
                .get_or_load_chunk(ChunkPos::new(x, z))
                .await
                .unwrap();
        }
    }
    let loaded = level.chunks.loaded_chunk_count_sync();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Spectator)
        .unwrap();
    level.run_natural_spawn_pass(MobCategory::Monster).await;
    assert!(level.find_mobs_by_kind(MobKind::Spider).is_empty());
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    // No AI ticks between passes: the spawner itself must provide separation.
    for seed in 0..8 {
        level.level_data.seed = seed;
        level.run_natural_spawn_pass(MobCategory::Monster).await;
    }
    assert_eq!(level.chunks.loaded_chunk_count_sync(), loaded);
    let mut boxes = Vec::new();
    for (id, tf, collider, mob) in level
        .entities
        .query::<(&EntityIdentity, &Transform, &Collider, &MobCore)>()
        .iter()
    {
        assert_eq!(mob.mob_kind, MobKind::Spider);
        assert!((24.0 * 24.0..=128.0 * 128.0).contains(&tf.position.distance_squared(player)));
        assert_eq!(tf.position.y, -48.);
        let bounds = collider.bounding_box(tf.position);
        assert!(
            boxes.iter().all(|other| !bounds.intersects(other)),
            "overlap at {:?} for {}",
            tf.position,
            id.id
        );
        boxes.push(bounds);
    }
    assert!(boxes.len() >= 4);
    assert!(boxes.len() <= MobCategory::Monster.cap_for_chunks(loaded));
}

#[tokio::test]
async fn land_mobs_jump_onto_a_full_block_when_chasing() {
    for kind in [MobKind::Zombie, MobKind::Drowned] {
        let (mut level, handle) = make_level();
        let _rx = join(&mut level, &handle, 1, "Target").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.day_time = 18000;
        level.set_entity_transform(1, Vec3::new(7.5, -47., 8.5), None, None, true);
        for x in 4..=9 {
            for z in 5..=11 {
                level.set_world_block(BlockPos::new(x, -48, z), 1).await;
            }
        }
        let id = level.spawn_mob(kind, Vec3::new(2.5, -48., 8.5)).unwrap();
        for _ in 0..80 {
            level.tick().await;
            if level.entity_position(id).unwrap().x > 4.5 {
                break;
            }
        }
        let pos = level.entity_position(id).unwrap();
        assert!(
            pos.x > 4.5 && pos.y >= -47.001,
            "{kind:?} stopped at {pos:?}"
        );
    }
}

#[tokio::test]
async fn fall_immunity_and_baby_metadata_apply_to_live_mobs() {
    use zcraft::protocol::entity_data::{
        DATA_AGEABLE_BABY, DATA_PIGLIN_BABY, EntityDataValue, encode_set_entity_data,
    };
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Observer").await;
    for kind in [
        MobKind::IronGolem,
        MobKind::Cat,
        MobKind::Chicken,
        MobKind::MagmaCube,
    ] {
        let id = level.spawn_mob(kind, Vec3::new(4.5, -48., 4.5)).unwrap();
        let before = level.entity_health(id);
        assert!(!level.hurt(id, None, DamageKind::Fall, 8.));
        assert_eq!(level.entity_health(id), before);
    }
    for (kind, index) in [
        (MobKind::Chicken, DATA_AGEABLE_BABY),
        (MobKind::Piglin, DATA_PIGLIN_BABY),
    ] {
        let id = level.spawn_mob(kind, Vec3::new(4.5, -48., 4.5)).unwrap();
        drain(&mut rx);
        for baby in [true, false] {
            assert!(level.set_mob_baby(id, baby));
            let expected =
                encode_set_entity_data(id, &[(index, EntityDataValue::Boolean(baby))]).unwrap();
            assert!(
                drain(&mut rx)
                    .iter()
                    .any(|packet| packet.id == ids::PLAY_CB_SET_ENTITY_DATA
                        && packet.body[..] == expected[..])
            );
        }
    }
}

#[tokio::test]
async fn zombie_tracks_across_cells_and_uses_full_range_after_acquisition() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    // Keep the zombie active independently of the default 32-block wake radius.
    let _observer = join(&mut level, &handle, 2, "Observer").await;
    level
        .with_player_mut(2, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.set_entity_transform(2, Vec3::new(31.5, -48., 12.5), None, None, true);
    level.day_time = 18_000;
    for x in 1..=4 {
        level
            .chunks
            .encode_chunk_cached(ChunkPos::new(x, 0))
            .await
            .unwrap();
    }
    let origin = Vec3::new(31.5, -48., 8.5);
    let target = Vec3::new(66.5, -48., 8.5);
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.sneaking = true;
        })
        .unwrap();
    level.set_entity_transform(1, target, None, None, true);
    let zombie = level.spawn_mob(MobKind::Zombie, origin).unwrap();
    level.tick().await;
    assert_eq!(level.mob_target(zombie), Some(None));
    level.with_player_mut(1, |p| p.sneaking = false).unwrap();
    tick_until_target(&mut level, zombie, 1).await;
    tick_until_goal(&mut level, zombie, MobGoal::MeleeChase).await;
    // Paper `PathFinder.findPath` checks `neighbor.walkedDistance < maxPathLength` (35.0):
    // from x=31 to x=66 (exact distance 35.0), the initial partial path reaches x=65 (34 blocks)
    // and completes to x=66 once the zombie closes inside 35 blocks.
    let initial_path = level.mob_path(zombie).unwrap();
    assert_eq!(initial_path.len(), 34);
    assert_eq!(initial_path.last(), Some(&BlockPos::new(65, -48, 8)));
    level.apply_effect(1, "minecraft:invisibility", 80, 0);
    level.tick().await;
    level.tick().await;
    assert_eq!(level.mob_target(zombie), Some(Some(1)));
    level.set_entity_transform(1, Vec3::new(70., -48., 8.5), None, None, true);
    tick_until_no_target(&mut level, zombie).await;
}

#[tokio::test]
async fn invisible_players_use_armor_cover_and_a_two_block_floor() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 18_000;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48., 8.5), None, None, true);
    level.apply_effect(1, "minecraft:invisibility", 80, 0);
    let near = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(6.5, -48., 8.5))
        .unwrap();
    let far = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(11., -48., 8.5))
        .unwrap();
    tick_until_target(&mut level, near, 1).await;
    assert_eq!(level.mob_target(far), Some(None));
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(8, ItemStack::from_name("minecraft:iron_boots", 1).unwrap());
        })
        .unwrap();
    tick_until_target(&mut level, far, 1).await;
}

#[tokio::test]
async fn target_memory_resets_on_sight_and_expires_after_thirty_failed_checks() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level.day_time = 18_000;
    level.ai_budget.max_path_searches = 0;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48., 8.5), None, None, true);
    let spawn_tick = level.current_tick;
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(3.5, -48., 8.5))
        .unwrap();
    tick_until_target(&mut level, zombie, 1).await;
    let glass = GameRegistries::global()
        .block_state_id("minecraft:glass")
        .unwrap();
    let wall = BlockPos::new(5, -47, 8);
    level.set_world_block(wall, glass).await;
    for _ in 0..10 {
        level.tick().await;
    }
    level.set_world_block(wall, 0).await;
    for _ in 0..3 {
        level.tick().await;
    }
    assert_eq!(
        level.mob_target(zombie),
        Some(Some(1)),
        "sight must reset the unseen counter"
    );
    level.set_world_block(wall, glass).await;
    // Acquisition can happen on either parity on the first AI tick. After
    // the reset, count only full passes using age and entity ID.
    let mut failed_checks = 0;
    while failed_checks < 31 {
        level.tick().await;
        let age = level.current_tick - spawn_tick;
        if age % 2 == (zombie as u64) % 2 {
            failed_checks += 1;
        }
        assert_eq!(
            level.mob_target(zombie),
            Some((failed_checks <= 30).then_some(1)),
            "unexpected target after {failed_checks} failed checks"
        );
    }
}

#[tokio::test]
async fn allied_player_does_not_mask_an_enemy_and_team_change_stops_pursuit() {
    use zcraft::server::level::{CollisionRule, CollisionTeam};
    let (mut level, handle) = make_level();
    let _a = join(&mut level, &handle, 1, "Ally").await;
    let _b = join(&mut level, &handle, 2, "Enemy").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    for id in [1, 2] {
        level
            .with_player_mut(id, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(
            id,
            Vec3::new(4.5 * f64::from(id), -48., 8.5),
            None,
            None,
            true,
        );
    }
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(1.5, -48., 8.5))
        .unwrap();
    let team = CollisionTeam {
        id: 7,
        rule: CollisionRule::Always,
    };
    assert!(level.set_entity_team(1, Some(team)));
    assert!(level.set_entity_team(zombie, Some(team)));
    tick_until_target(&mut level, zombie, 2).await;
    assert!(level.set_entity_team(2, Some(team)));
    tick_until_no_target(&mut level, zombie).await;
    assert!(level.set_entity_team(1, None));
    tick_until_target(&mut level, zombie, 1).await;
}

#[tokio::test]
async fn remembered_target_cannot_be_hit_through_a_pane() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level.day_time = 18_000;
    level.ai_budget.max_path_searches = 0;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48., 8.5), None, None, true);
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(3.8, -48., 8.5))
        .unwrap();
    tick_until_target(&mut level, zombie, 1).await;
    let pane = GameRegistries::global()
        .block_state_id("minecraft:glass_pane")
        .unwrap();
    let wall = BlockPos::new(4, -47, 8);
    level.set_world_block(wall, pane).await;
    level.set_entity_transform(1, Vec3::new(5.2, -48., 8.5), None, None, true);
    level.tick().await;
    assert_eq!(level.mob_target(zombie), Some(Some(1)));
    assert_eq!(level.entity_health(1), Some(20.0));
    level.set_world_block(wall, 0).await;
    level.tick().await;
    assert!(level.entity_health(1).unwrap() < 20.0);
}

#[tokio::test]
async fn giant_summon_has_no_goals_and_does_not_chase_or_stroll() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Summoner").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(3.5, -48.0, 8.5), None, None, true);

    // Giant is 3.6 blocks wide (half-width 1.8), so place 3 blocks away to avoid entity push overlap.
    let start = Vec3::new(6.5, -48.0, 8.5);
    let giant = level.spawn_mob(MobKind::Giant, start).unwrap();
    for _ in 0..20 {
        level.tick().await;
    }
    assert_eq!(level.mob_target(giant), Some(None));
    assert_eq!(level.entity_health(1), Some(20.0));
    let after = level.entity_position(giant).unwrap();
    assert!((after.x - start.x).abs() < 1e-6);
    assert!((after.z - start.z).abs() < 1e-6);

    // Hurt retaliation also stays inert because Giant registers no HurtByTargetGoal.
    assert!(level.hurt(giant, Some(1), zcraft::api::DamageKind::Melee, 4.0));
    for _ in 0..10 {
        level.tick().await;
    }
    assert_eq!(level.mob_target(giant), Some(None));
    assert_eq!(level.entity_health(1), Some(20.0));
}

#[tokio::test]
async fn ender_dragon_unifies_fight_entity_store_and_nbt_roundtrip() {
    let make_end_level = || {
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
        (level, handle)
    };

    let (mut level, handle) = make_end_level();
    let _rx = join(&mut level, &handle, 1, "DragonObserver").await;
    level.set_entity_dimension(1, DIM_THE_END);
    level.set_entity_transform(1, END_SPAWN_POS, None, None, true);
    level.tick().await;

    let dragon_id = level.dragon_fight.dragon_entity_id.expect("fight dragon");
    assert!(
        level.has_entity(dragon_id),
        "fight dragon must exist in EntityStore"
    );
    assert!(level.damage_ender_dragon(Some(1), 35.0, false).await);
    level.dragon_fight.phase = DragonPhase::SittingScanning;
    level.tick().await;

    let saved = level.entity_to_nbt(dragon_id).expect("dragon nbt");
    assert_eq!(saved.get_string("id"), Some("minecraft:ender_dragon"));
    assert_eq!(
        saved.get_int("DragonPhase"),
        Some(DragonPhase::SittingScanning as i32)
    );

    // Reload the persisted dragon into `the_end` before the fight starts and ensure the fight
    // adopts it instead of spawning a duplicate dragon.
    let (mut restored_level, restored_handle) = make_end_level();
    assert!(restored_level.spawn_entity_from_nbt(500, &saved));
    restored_level.set_entity_dimension(500, DIM_THE_END);
    let _rx2 = join(&mut restored_level, &restored_handle, 1, "DragonObserver").await;
    restored_level.set_entity_dimension(1, DIM_THE_END);
    restored_level.set_entity_transform(1, END_SPAWN_POS, None, None, true);
    restored_level.tick().await;

    assert_eq!(restored_level.dragon_fight.dragon_entity_id, Some(500));
    assert!((restored_level.dragon_fight.health - 165.0).abs() < 0.01);
    assert_eq!(
        restored_level.dragon_fight.phase,
        DragonPhase::SittingScanning
    );
    let dragon_kind = MobKind::by_name("ender_dragon").unwrap();
    assert_eq!(restored_level.find_mobs_by_kind(dragon_kind).len(), 1);
}

#[tokio::test]
async fn creeper_avoids_ocelot_and_cat_with_equal_priority_and_sight_gate() {
    use zcraft::entity::AvoidSpecies;
    use zcraft::entity::ai::MobGoal;

    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Observer").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -44.0, 8.5), None, None, false);

    let creeper = level
        .spawn_mob(MobKind::Creeper, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    let ocelot_kind = MobKind::by_name("minecraft:ocelot").unwrap();
    let ocelot = level
        .spawn_mob(ocelot_kind, Vec3::new(5.5, -48.0, 8.5))
        .unwrap();
    level.set_mob_no_ai(ocelot, true);

    // There is no guarantee that the first ten samples contain a viable
    // destination. Hold admission so we can test priority before moving.
    for x in -1..=1 {
        for z in -1..=1 {
            level
                .chunks
                .get_or_load_chunk(ChunkPos::new(x, z))
                .await
                .unwrap();
        }
    }
    let ocelot_goal = MobGoal::AvoidEntity(AvoidSpecies::Ocelot);
    let cat_goal = MobGoal::AvoidEntity(AvoidSpecies::Cat);
    level.remove_mob_goal(creeper, MobGoal::RandomStroll);
    level.ai_budget.max_path_searches = 0;
    for _ in 0..120 {
        level.tick().await;
        if level.mob_is_goal_running(creeper, ocelot_goal) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(creeper, ocelot_goal));
    assert!(level.mob_path(creeper).unwrap().is_empty());
    let cat = level
        .spawn_mob(MobKind::Cat, Vec3::new(8.5, -48., 6.5))
        .unwrap();
    level.set_mob_no_ai(cat, true);
    for _ in 0..4 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(creeper, ocelot_goal));
    assert!(!level.mob_is_goal_running(creeper, cat_goal));
    level.ai_budget.max_path_searches = 1;
    for _ in 0..2 {
        level.tick().await;
    }
    let path = level.mob_path(creeper).unwrap();
    let end = path.last().expect("deferred escape should receive a path");
    assert!((end.x - 5).pow(2) + (end.z - 8).pow(2) > 9);
    // Paper retains the original path after sight or range is lost.
    level.set_entity_position(ocelot, Vec3::new(-40., -48., 8.5));
    for _ in 0..2 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(creeper, ocelot_goal));
    assert!(!level.mob_is_goal_running(creeper, cat_goal));
    for _ in 0..200 {
        level.tick().await;
        if !level.mob_is_goal_running(creeper, ocelot_goal) {
            break;
        }
    }
    assert!(!level.mob_is_goal_running(creeper, ocelot_goal));
    // Reset the scene to test the sight requirement for a fresh cat path.
    level.remove_mob_goal(creeper, cat_goal);
    level.restore_mob_goals(creeper);
    level.remove_mob_goal(creeper, MobGoal::RandomStroll);
    level.set_entity_transform(creeper, Vec3::new(8.5, -48., 8.5), None, None, true);
    level.set_entity_velocity(creeper, Vec3::ZERO);
    level.set_entity_position(cat, Vec3::new(8.5, -48., 5.5));
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(8, y, 7), stone).await;
    }
    for _ in 0..40 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(creeper, cat_goal));
    }
    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(8, y, 7), 0).await;
    }
    for _ in 0..120 {
        level.tick().await;
        if level.mob_is_goal_running(creeper, cat_goal) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(creeper, cat_goal));
    assert!(!level.mob_path(creeper).unwrap().is_empty());
}

#[tokio::test]
async fn mounted_mobs_and_pig_riders_toggle_control_flags_and_handover() {
    use zcraft::entity::VehicleKind;
    use zcraft::entity::ai::{GOAL_JUMP, GOAL_LOOK, GOAL_MOVE, MobGoal};

    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Rider").await;
    let _rx2 = join(&mut level, &handle, 2, "Tempter").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.set_entity_transform(1, Vec3::new(4.5, -48.0, 4.5), None, None, true);
    level.set_entity_transform(2, Vec3::new(10.5, -48.0, 4.5), None, None, true);
    level
        .with_player_mut(2, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:carrot", 1).unwrap());
        })
        .unwrap();

    // 1. Pig tempted by Tempter's carrot until Rider mounts with carrot_on_a_stick.
    let pig = level
        .spawn_mob(MobKind::Pig, Vec3::new(5.0, -48.0, 4.5))
        .unwrap();
    level.tick().await;
    assert!(level.mob_is_goal_running(pig, MobGoal::TemptFood));

    level
        .with_player_mut(1, |p| {
            p.inventory.set(
                36,
                ItemStack::from_name("minecraft:carrot_on_a_stick", 1).unwrap(),
            );
        })
        .unwrap();
    level.set_entity_transform(1, Vec3::new(4.5, -48.0, 4.5), Some(180.0), Some(0.0), true);
    assert!(level.mount_entity(1, pig));
    assert_eq!(
        level.mob_disabled_goal_flags(pig),
        Some(GOAL_MOVE | GOAL_LOOK | GOAL_JUMP)
    );
    assert!(!level.mob_is_goal_running(pig, MobGoal::TemptFood));
    let pig_z_before = level.entity_position(pig).unwrap().z;
    level.tick().await;
    // Yaw 180 steers Pig north (-Z) instead of east (+X) toward Tempter.
    assert!(level.entity_position(pig).unwrap().z < pig_z_before);

    // The rider still holds the stick. Its separate registration can start
    // immediately while the interrupted food goal is cooling down.
    assert!(level.dismount_entity(1));
    assert_eq!(level.mob_disabled_goal_flags(pig), Some(0));
    level.set_entity_transform(1, Vec3::new(10.5, -48., 4.5), None, None, true);
    let pig_x_before = level.entity_position(pig).unwrap().x;
    level.tick().await;
    level.tick().await;
    assert!(level.mob_is_goal_running(pig, MobGoal::TemptStick));
    assert!(!level.mob_is_goal_running(pig, MobGoal::TemptFood));
    assert!(level.entity_position(pig).unwrap().x > pig_x_before);

    // 2. Mob in a Boat disables only GOAL_JUMP; Mob jockey on Spider disables MOVE|LOOK|JUMP on mount.
    let boat = level.spawn_vehicle(
        zcraft::world::DIM_OVERWORLD,
        VehicleKind::Boat,
        Vec3::new(2.5, -48.0, 12.5),
    );
    let passenger_zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(2.5, -48.0, 12.5))
        .unwrap();
    assert!(level.mount_entity(passenger_zombie, boat));
    assert_eq!(
        level.mob_disabled_goal_flags(passenger_zombie),
        Some(GOAL_JUMP)
    );

    let spider = level
        .spawn_mob(MobKind::Spider, Vec3::new(12.5, -48.0, 12.5))
        .unwrap();
    let jockey = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(12.5, -48.0, 12.5))
        .unwrap();
    assert!(level.mount_entity(jockey, spider));
    assert_eq!(
        level.mob_disabled_goal_flags(spider),
        Some(GOAL_MOVE | GOAL_LOOK | GOAL_JUMP)
    );
}

#[tokio::test]
async fn inactive_mobs_tick_selectors_every_third_tick_and_age_babies() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Survivor").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .chunks
        .encode_chunk_cached(ChunkPos::new(2, 0))
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(0.5, -48.0, 8.5), None, None, true);

    // Zombie at 34 blocks: outside default 32-block monster activation range, inside 35-block follow_range.
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(34.5, -48.0, 8.5))
        .unwrap();
    level.set_entity_active(zombie, false);

    // Baby cow far outside animal activation range with 2 ticks left until adulthood.
    let baby_cow = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            MobKind::Cow,
            Vec3::new(80.5, -48.0, 8.5),
        )
        .unwrap();
    level.set_entity_active(baby_cow, false);
    let mut cow_tag = level.entity_to_nbt(baby_cow).unwrap();
    cow_tag.insert("Age", zcraft::nbt::NbtTag::Int(-2));
    assert!(level.spawn_entity_from_nbt(777, &cow_tag));
    level.set_entity_active(777, false);

    // Inactive ticks 1 and 2: selector curRate = 1, 2 -> target not acquired yet, baby ages -2 -> -1 -> 0!
    level.tick().await;
    assert_eq!(level.mob_target(zombie), Some(None));
    assert_eq!(level.mob_is_baby(777), Some(true));

    level.tick().await;
    assert_eq!(level.mob_target(zombie), Some(None));
    assert_eq!(
        level.mob_is_baby(777),
        Some(false),
        "AgeableMob.inactiveTick must mature baby at Age == 0"
    );

    // Inactive tick 3: selector curRate = 3 -> targetSelector ticks; the Paper
    // randomInterval gate still delays the actual acquisition.
    level.tick().await;
    tick_until_target(&mut level, zombie, 1).await;
    assert!(
        !level.mob_is_goal_running(zombie, MobGoal::MeleeChase),
        "inactive goalSelector must run before the selector that acquires the player"
    );
    let before_wake_x = level.entity_position(zombie).unwrap().x;
    for _ in 0..20 {
        level.tick().await;
    }
    assert!(level.entity_position(zombie).unwrap().x < before_wake_x);
}

/// Paper `NearestAttackableTargetGoal.canUse` gates acquisition behind
/// `reducedTickDelay(randomInterval)`; a running goal is never dropped by it.
#[tokio::test]
async fn nearest_acquisition_is_gated_by_random_interval_and_keeps_running_goals() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level.day_time = 18_000;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(4.5, -48.0, 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let mut delayed = 0;
    for index in 0..8 {
        // Every zombie spawns within follow range of an attackable player.
        let zombie = level
            .spawn_mob(
                MobKind::Zombie,
                Vec3::new(2.5, -48.0, f64::from(index) + 0.5),
            )
            .unwrap();
        let mut ticks = 0;
        while level.mob_target(zombie) != Some(Some(1)) {
            level.tick().await;
            ticks += 1;
            assert!(
                ticks <= ACQUIRE_TICK_BOUND,
                "zombie {zombie} never acquired the adjacent player"
            );
        }
        if ticks > 1 {
            delayed += 1;
        }
        // A running target goal must survive further gated selector passes.
        for _ in 0..20 {
            level.tick().await;
        }
        assert_eq!(
            level.mob_target(zombie),
            Some(Some(1)),
            "the gate dropped a running target goal"
        );
        level.remove_entity(zombie);
    }
    assert!(
        delayed > 0,
        "acquisition must not happen on every selector pass"
    );
}

#[tokio::test]
async fn replacing_an_invalid_player_requires_a_fresh_target_scan() {
    let (mut level, handle) = make_level();
    let _first = join(&mut level, &handle, 1, "Steve").await;
    let _second = join(&mut level, &handle, 2, "Alex").await;
    level.day_time = 18_000;
    level.ai_budget.max_path_searches = 0;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    for id in [1, 2] {
        level
            .with_player_mut(id, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(
            id,
            Vec3::new(6.5 + f64::from(id), -48.0, 8.5),
            None,
            None,
            true,
        );
    }
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(2.5, -48.0, 8.5))
        .unwrap();
    // Isolate target scans from melee, village and stroll draws on the shared stream.
    level.level_data.seed = 0;
    for &goal in zcraft::entity::ai::goals_for_mob(MobKind::Zombie) {
        level.remove_mob_goal(zombie, goal);
    }
    tick_until_target(&mut level, zombie, 1).await;
    // With seed zero, the first player scan succeeds and the next one
    // fails. Holding the target must not consume any intervening draws.
    for _ in 0..4 {
        level.tick().await;
        assert_eq!(level.mob_target(zombie), Some(Some(1)));
    }
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.tick().await;
    level.tick().await;
    assert_eq!(level.mob_target(zombie), Some(None));
    tick_until_target(&mut level, zombie, 2).await;
}

#[tokio::test]
async fn phantom_scans_after_ten_then_thirty_failed_can_use_checks() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Steve").await;
    level.day_time = 18_000;
    level.ai_budget.max_path_searches = 0;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.time_since_rest = 72_000;
        })
        .unwrap();
    let spawn_tick = level.current_tick;
    let phantom = level
        .spawn_mob(MobKind::Phantom, Vec3::new(3.5, -47., 8.5))
        .unwrap();
    let mut passes = 0;
    while passes < 42 {
        level.tick().await;
        let age = level.current_tick - spawn_tick;
        if age != 1 && age % 2 != (phantom as u64) % 2 {
            continue;
        }
        passes += 1;
        let expected = matches!(passes, 11 | 42).then_some(1);
        assert_eq!(level.mob_target(phantom), Some(expected), "pass {passes}");
        // Invalidate the first lock. The next canUse decrements the timer on
        // the very pass that releases the target.
        if matches!(passes, 11 | 12) {
            level
                .with_player_mut(1, |p| {
                    p.game_mode = if passes == 11 {
                        GameMode::Creative
                    } else {
                        GameMode::Survival
                    }
                })
                .unwrap();
        }
    }
}

#[tokio::test]
async fn retaliation_respects_tame_owner_and_inherited_team() {
    use zcraft::server::level::{CollisionRule, CollisionTeam};
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Owner").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48., 8.5), None, None, true);
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(3.5, -48., 8.5))
        .unwrap();
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(7.5, -48., 8.5))
        .unwrap();
    let team = CollisionTeam {
        id: 7,
        rule: CollisionRule::Always,
    };
    assert!(level.set_entity_team(1, Some(team)));
    assert!(level.set_entity_team(zombie, Some(team)));
    assert!(level.set_mob_owner_uuid(wolf, level.entity_uuid(1)));
    assert!(level.hurt(zombie, Some(wolf), DamageKind::Melee, 1.0));
    level.tick().await;
    assert_eq!(level.mob_target(zombie), Some(None));
    assert!(level.set_entity_team(1, None));
    tick_until_target(&mut level, zombie, wolf).await;
    assert!(level.set_mob_owner_uuid(wolf, level.entity_uuid(zombie)));
    tick_until_no_target(&mut level, zombie).await;
}

#[tokio::test]
async fn wolf_prioritizes_owner_defense_then_assist_then_retaliation() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Owner").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(4.5, -48., 8.5), None, None, true);
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(3.5, -48., 8.5))
        .unwrap();
    assert!(level.set_mob_owner_uuid(wolf, level.entity_uuid(1)));
    let attacker = level
        .spawn_mob(MobKind::Cow, Vec3::new(7.5, -48., 8.5))
        .unwrap();
    let victim = level
        .spawn_mob(MobKind::Cow, Vec3::new(8.5, -48., 8.5))
        .unwrap();
    let rival = level
        .spawn_mob(MobKind::Cow, Vec3::new(9.5, -48., 8.5))
        .unwrap();
    assert!(level.hurt(wolf, Some(rival), DamageKind::Melee, 1.0));
    assert!(level.hurt(victim, Some(1), DamageKind::Melee, 1.0));
    assert!(level.hurt(1, Some(attacker), DamageKind::Melee, 1.0));
    let wall = [-48, -47, -46].map(|y| BlockPos::new(5, y, 8));
    let glass = GameRegistries::global()
        .block_state_id("minecraft:glass")
        .unwrap();
    for pos in wall {
        level.set_world_block(pos, glass).await;
    }
    level.tick().await;
    // Owner goals require sight to start. A blocked attempt must not spend
    // either owner event, and direct retaliation can start behind glass.
    assert_eq!(level.mob_target(wolf), Some(Some(rival)));
    for pos in wall {
        level.set_world_block(pos, 0).await;
    }
    tick_until_target(&mut level, wolf, attacker).await;
    // A temporarily out-of-range attacker must not consume the same event twice.
    level.set_entity_transform(attacker, Vec3::new(55.5, -48., 8.5), None, None, true);
    tick_until_target(&mut level, wolf, victim).await;
    level.set_entity_transform(attacker, Vec3::new(7.5, -48., 8.5), None, None, true);
    level.remove_entity(victim);
    // The first hit from the rival was already consumed before preemption.
    for _ in 0..12 {
        level.tick().await;
    }
    assert_eq!(level.mob_target(wolf), Some(None));
    assert!(level.hurt(wolf, Some(rival), DamageKind::Melee, 1.0));
    tick_until_target(&mut level, wolf, rival).await;
    for _ in 0..4 {
        level.tick().await;
    }
    assert_eq!(level.mob_target(wolf), Some(Some(rival)));
}

#[tokio::test]
async fn tame_wolf_ignores_owner_attack_on_creeper_and_owner_friendly_fire() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Owner").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(4.5, -48., 8.5), None, None, true);
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(3.5, -48., 8.5))
        .unwrap();
    level.set_mob_owner_uuid(wolf, level.entity_uuid(1));
    let creeper = level
        .spawn_mob(MobKind::Creeper, Vec3::new(12.5, -48., 8.5))
        .unwrap();
    assert!(level.hurt(wolf, Some(1), DamageKind::Melee, 1.0));
    assert!(level.hurt(creeper, Some(1), DamageKind::Melee, 1.0));
    for _ in 0..12 {
        level.tick().await;
        assert_eq!(level.mob_target(wolf), Some(None));
    }
}

#[tokio::test]
async fn wolf_alerts_only_idle_packmates_with_the_same_owner() {
    let (mut level, handle) = make_level();
    let _a = join(&mut level, &handle, 1, "Owner").await;
    let _b = join(&mut level, &handle, 2, "Other").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let [source, packmate, stranger] = [3.5, 4.5, 5.5].map(|x| {
        level
            .spawn_mob(MobKind::Wolf, Vec3::new(x, -48., 8.5))
            .unwrap()
    });
    for (id, owner) in [(source, 1), (packmate, 1), (stranger, 2)] {
        level.set_mob_owner_uuid(id, level.entity_uuid(owner));
    }
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(10.5, -48., 8.5))
        .unwrap();
    assert!(level.hurt(source, Some(cow), DamageKind::Melee, 1.0));
    assert_eq!(level.mob_hurt_by_target(packmate), Some(None));
    tick_until_target(&mut level, source, cow).await;
    tick_until_target(&mut level, packmate, cow).await;
    assert_eq!(level.mob_hurt_by_target(stranger), Some(None));
    assert_eq!(level.mob_target(stranger), Some(None));
}

#[tokio::test]
async fn neutral_anger_survives_reload_without_targeting_a_closer_bystander() {
    let (mut level, handle) = make_level();
    let _a = join(&mut level, &handle, 1, "Attacker").await;
    let _b = join(&mut level, &handle, 2, "Bystander").await;
    level.day_time = 18_000;
    level.ai_budget.max_path_searches = 0;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    for (id, x) in [(1, 10.5), (2, 5.5)] {
        level
            .with_player_mut(id, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(id, Vec3::new(x, -48., 8.5), None, None, true);
    }
    for kind in [
        MobKind::ZombifiedPiglin,
        MobKind::Enderman,
        MobKind::IronGolem,
        MobKind::Wolf,
    ] {
        let mob = level.spawn_mob(kind, Vec3::new(2.5, -48., 8.5)).unwrap();
        assert!(level.hurt(mob, Some(1), DamageKind::Melee, 1.0));
        level.tick().await;
        assert_eq!(level.mob_target(mob), Some(Some(1)), "{kind:?}");
        let mut tag = level.entity_to_nbt(mob).unwrap();
        let remaining = tag.get_long("anger_end_time").unwrap() - level.current_tick as i64;
        assert!((400..=780).contains(&remaining));
        assert!(tag.get("angry_at").is_some());
        level.remove_entity(mob);
        assert!(level.spawn_entity_from_nbt(mob, &tag));
        for _ in 0..ACQUIRE_TICK_BOUND {
            level.tick().await;
            assert_ne!(level.mob_target(mob), Some(Some(2)), "{kind:?}");
            if level.mob_target(mob) == Some(Some(1)) {
                break;
            }
        }
        assert_eq!(level.mob_target(mob), Some(Some(1)), "{kind:?}");
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.tick().await;
        assert_eq!(level.mob_target(mob), Some(None));
        assert!(level.entity_to_nbt(mob).unwrap().get("angry_at").is_none());
        level.remove_entity(mob);
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        tag.insert(
            "anger_end_time",
            zcraft::nbt::NbtTag::Long(level.current_tick as i64),
        );
        assert!(level.spawn_entity_from_nbt(mob, &tag));
        for _ in 0..10 {
            level.tick().await;
        }
        assert_eq!(level.mob_target(mob), Some(None));
        assert_eq!(
            level.entity_to_nbt(mob).unwrap().get_long("anger_end_time"),
            Some(-1)
        );
        level.remove_entity(mob);
    }
}

#[tokio::test]
async fn pig_tempt_registrations_keep_priority_and_separate_cooldowns() {
    let (mut level, handle) = make_level();
    level.ai_budget.max_stroll_starts = 0;
    let _stick = join(&mut level, &handle, 1, "Stick").await;
    let _food = join(&mut level, &handle, 2, "Food").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let stick = ItemStack::from_name("minecraft:carrot_on_a_stick", 1).unwrap();
    let food = ItemStack::from_name("minecraft:potato", 1).unwrap();
    level.set_entity_transform(1, Vec3::new(1.5, -48., 8.5), None, None, true);
    level.set_entity_transform(2, Vec3::new(12.5, -48., 8.5), None, None, true);
    level
        .with_player_mut(1, |p| {
            p.inventory.set(zcraft::entity::OFFHAND_SLOT, stick.clone())
        })
        .unwrap();
    level
        .with_player_mut(2, |p| p.inventory.set(36, food))
        .unwrap();
    let pig = level
        .spawn_mob(MobKind::Pig, Vec3::new(8.5, -48., 8.5))
        .unwrap();
    level.tick().await;
    assert!(level.mob_is_goal_running(pig, MobGoal::TemptStick));
    assert!(level.entity_position(pig).unwrap().x < 8.5);
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(zcraft::entity::OFFHAND_SLOT, ItemStack::empty())
        })
        .unwrap();
    level.tick().await;
    assert!(level.mob_is_goal_running(pig, MobGoal::TemptFood));
    level
        .with_player_mut(1, |p| p.inventory.set(36, stick))
        .unwrap();
    for _ in 0..4 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(pig, MobGoal::TemptFood));
    level
        .with_player_mut(2, |p| p.inventory.set(36, ItemStack::empty()))
        .unwrap();
    // Age 2 spent one of 50 checks when the stick stopped. Ages 4 and
    // 6 were locked by food. The remaining 49 checks run at ages 8..104.
    for _ in 0..99 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(pig, MobGoal::TemptStick));
    }
    level.tick().await;
    assert!(level.mob_is_goal_running(pig, MobGoal::TemptStick));
}

#[tokio::test]
async fn breeding_preempts_food_and_requires_thirty_full_checks() {
    for (kind, food) in [
        (MobKind::Cow, "wheat"),
        (MobKind::by_name("mooshroom").unwrap(), "wheat"),
        (MobKind::Sheep, "wheat"),
        (MobKind::Pig, "carrot"),
        (MobKind::Chicken, "wheat_seeds"),
    ] {
        let (mut level, handle) = make_level();
        let _rx = join(&mut level, &handle, 1, "Farmer").await;
        level
            .chunks
            .encode_chunk_cached(ChunkPos::ZERO)
            .await
            .unwrap();
        level.set_entity_transform(1, Vec3::new(8.5, -48., 6.5), None, None, true);
        level
            .with_player_mut(1, |p| {
                p.inventory.set(
                    36,
                    ItemStack::from_name(&format!("minecraft:{food}"), 4).unwrap(),
                )
            })
            .unwrap();
        let parents = [7.5, 9.5].map(|x| level.spawn_mob(kind, Vec3::new(x, -48., 8.5)).unwrap());
        for target_id in parents {
            handle.send(LevelAction::PlayerInteract {
                entity_id: 1,
                target_id,
                hand: 0,
            });
        }
        // Entity 100 runs on age 1, 2, 4, ..., 58. Entity 101 runs on 1, 3, ..., 59.
        for age in 1..58 {
            level.tick().await;
            assert_eq!(level.find_mobs_by_kind(kind).len(), 2, "{kind:?} age {age}");
            assert!(
                level.mob_is_goal_running(parents[0], MobGoal::Breed),
                "{kind:?} age {age}"
            );
            assert!(!level.mob_is_goal_running(parents[0], MobGoal::TemptFood));
        }
        level.tick().await;
        let family = level.find_mobs_by_kind(kind);
        assert_eq!(family.len(), 3, "{kind:?}");
        let child = *family.iter().find(|id| !parents.contains(id)).unwrap();
        assert_eq!(level.mob_is_baby(child), Some(true));
        for parent in parents {
            let tag = level.entity_to_nbt(parent).unwrap();
            assert!((5999..=6000).contains(&tag.get_int("Age").unwrap()));
            assert_eq!(tag.get_int("InLove").unwrap_or_default(), 0);
        }
        level.tick().await;
        assert_eq!(level.find_mobs_by_kind(kind).len(), 3);
    }
}

#[tokio::test]
async fn summon_applies_spawn_bonus_but_spawn_mob_keeps_species_base() {
    use zcraft::entity::MobCore;

    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Summoner").await;
    level.set_entity_transform(1, Vec3::new(8.5, -48., 8.5), None, None, true);
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    zcraft::server::execute_command(&mut level, 1, "/summon zombie").await;
    let summoned = level.find_mobs_by_kind(MobKind::Zombie)[0];
    let summoned_range = level
        .entities
        .get_comp::<MobCore>(summoned)
        .unwrap()
        .follow_range;
    let base = MobKind::Zombie.follow_range();
    assert_ne!(summoned_range, base);

    let plain = level
        .spawn_mob(MobKind::Zombie, Vec3::new(10.5, -48., 8.5))
        .unwrap();
    assert_eq!(
        level
            .entities
            .get_comp::<MobCore>(plain)
            .unwrap()
            .follow_range,
        base
    );

    let tag = level.entity_to_nbt(summoned).unwrap();
    let attributes = tag.get_list("attributes").expect("attributes");
    let zcraft::nbt::NbtTag::Compound(attribute) = &attributes[0] else {
        panic!("attribute compound");
    };
    assert_eq!(attribute.get_string("id"), Some("minecraft:follow_range"));
    let modifiers = attribute.get_list("modifiers").unwrap();
    let zcraft::nbt::NbtTag::Compound(modifier) = &modifiers[0] else {
        panic!("modifier compound");
    };
    assert_eq!(
        modifier.get_string("id"),
        Some("minecraft:random_spawn_bonus")
    );
    assert_eq!(
        modifier.get_string("operation"),
        Some("add_multiplied_base")
    );

    assert!(level.spawn_entity_from_nbt(300, &tag));
    let restored_range = level
        .entities
        .get_comp::<MobCore>(300)
        .unwrap()
        .follow_range;
    assert!((restored_range - summoned_range).abs() < 1e-12);
}

async fn acquire_zombie_at_distance(level: &mut ServerLevel, zombie: i32) -> Option<Option<i32>> {
    let player_pos = Vec3::new(33.5, -48.0, 8.5);
    let zombie_pos = Vec3::new(0.5, -48.0, 8.5);
    let mut target = None;
    for _ in 0..ACQUIRE_TICK_BOUND {
        level.set_entity_transform(1, player_pos, None, None, true);
        level.set_entity_transform(zombie, zombie_pos, None, None, true);
        level.tick().await;
        target = level.mob_target(zombie);
        if target == Some(Some(1)) {
            break;
        }
    }
    target
}

#[tokio::test]
async fn pinned_follow_range_controls_zombie_player_acquisition() {
    use zcraft::entity::MobCore;
    use zcraft::world::DIM_OVERWORLD;

    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    for cx in 1..=2 {
        level
            .chunks
            .encode_chunk_cached(ChunkPos::new(cx, 0))
            .await
            .unwrap();
    }
    level.day_time = 18_000;
    level.ai_budget.max_path_searches = 0;
    level.ai_budget.max_stroll_starts = 0;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level
        .dimensions
        .get_mut(DIM_OVERWORLD)
        .unwrap()
        .entity_activation
        .monsters = 64;
    let base = MobKind::Zombie.follow_range();
    let spread = MobCore::RANDOM_SPAWN_BONUS_SPREAD;

    let negative = level
        .spawn_mob(MobKind::Zombie, Vec3::new(0.5, -48.0, 8.5))
        .unwrap();
    level
        .entities
        .get_comp_mut::<MobCore>(negative)
        .unwrap()
        .follow_range = base * (1.0 - spread);
    assert_ne!(
        acquire_zombie_at_distance(&mut level, negative).await,
        Some(Some(1))
    );
    level.remove_entity(negative);

    let positive = level
        .spawn_mob(MobKind::Zombie, Vec3::new(0.5, -48.0, 8.5))
        .unwrap();
    level
        .entities
        .get_comp_mut::<MobCore>(positive)
        .unwrap()
        .follow_range = base * (1.0 + spread);
    assert_eq!(
        acquire_zombie_at_distance(&mut level, positive).await,
        Some(Some(1))
    );
}

#[tokio::test]
async fn dynamic_goal_removal_stops_once_and_clears_residual_inputs() {
    use zcraft::entity::{MoveIntent, SkeletonRangedState};

    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level.day_time = 18_000;
    level.ai_budget.max_stroll_starts = 0;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(10.5, -48.0, 8.5), None, None, true);

    // 1. Removing MeleeChase from an actively chasing zombie clears its path, MoveIntent, and aggressive flag.
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(2.5, -48.0, 8.5))
        .unwrap();
    tick_until_target(&mut level, zombie, 1).await;
    for _ in 0..6 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(zombie, MobGoal::MeleeChase));
    assert!(!level.mob_path(zombie).unwrap().is_empty());
    assert!(level.mob_is_aggressive(zombie) == Some(true));

    assert!(level.remove_mob_goal(zombie, MobGoal::MeleeChase));
    assert!(!level.mob_is_goal_running(zombie, MobGoal::MeleeChase));
    assert!(level.mob_path(zombie).unwrap().is_empty());
    assert_eq!(
        level
            .entities
            .get_comp::<MoveIntent>(zombie)
            .unwrap()
            .velocity,
        Vec3::ZERO
    );
    assert_eq!(level.mob_is_aggressive(zombie), Some(false));

    // Subsequent ticks do not restart the removed goal until restored.
    for _ in 0..4 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(zombie, MobGoal::MeleeChase));
    }
    assert!(level.restore_mob_goals(zombie));
    tick_until_goal(&mut level, zombie, MobGoal::MeleeChase).await;
    assert!(level.mob_is_goal_running(zombie, MobGoal::MeleeChase));
    level.remove_entity(zombie);

    // 2. Removing CreeperSwell mid-swell resets swell_dir to -1 immediately.
    let creeper = level
        .spawn_mob(MobKind::Creeper, Vec3::new(9.0, -48.0, 8.5))
        .unwrap();
    tick_until_target(&mut level, creeper, 1).await;
    for _ in 0..4 {
        level.tick().await;
        if level.mob_is_goal_running(creeper, MobGoal::CreeperSwell) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(creeper, MobGoal::CreeperSwell));
    assert_eq!(level.mob_creeper_state(creeper).unwrap().1, 1);
    assert!(level.remove_mob_goal(creeper, MobGoal::CreeperSwell));
    assert!(!level.mob_is_goal_running(creeper, MobGoal::CreeperSwell));
    assert_eq!(level.mob_creeper_state(creeper).unwrap().1, -1);
    level.remove_entity(creeper);

    // 3. Skeleton bow->sword swap mid-draw immediately clears bow draw/see/strafe ticks and MoveIntent.
    let skeleton = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(3.5, -48.0, 8.5))
        .unwrap();
    tick_until_target(&mut level, skeleton, 1).await;
    for _ in 0..10 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(skeleton, MobGoal::RangedBow));
    let ranged_before = *level
        .entities
        .get_comp::<SkeletonRangedState>(skeleton)
        .unwrap();
    assert!(ranged_before.bow_draw_ticks > 0 || ranged_before.bow_see_ticks > 0);
    assert!(level.set_mob_main_hand(
        skeleton,
        ItemStack::from_name("minecraft:stone_sword", 1).unwrap()
    ));
    assert!(!level.mob_is_goal_running(skeleton, MobGoal::RangedBow));
    let ranged_after = *level
        .entities
        .get_comp::<SkeletonRangedState>(skeleton)
        .unwrap();
    assert_eq!(ranged_after.bow_draw_ticks, 0);
    assert_eq!(ranged_after.bow_see_ticks, 0);
    assert_eq!(ranged_after.bow_strafe_ticks, -1);
    assert_eq!(ranged_after.bow_attack_time, -1);
    assert!(!ranged_after.bow_using);
    assert_eq!(
        level
            .entities
            .get_comp::<MoveIntent>(skeleton)
            .unwrap()
            .velocity,
        Vec3::ZERO
    );
    let controls = level.mob_controls(skeleton).unwrap();
    assert_eq!(
        controls.move_control.operation,
        zcraft::entity::MoveOperation::Wait
    );
    assert_eq!(controls.look_control.look_at_cooldown, 0);
    assert!(!controls.jump_control.jump);

    // A controlling passenger can interrupt a new draw without an equipment change.
    assert!(level.set_mob_main_hand(skeleton, ItemStack::from_name("minecraft:bow", 1).unwrap()));
    tick_until_goal(&mut level, skeleton, MobGoal::RangedBow).await;
    level.tick().await;
    assert!(
        level
            .entities
            .get_comp::<SkeletonRangedState>(skeleton)
            .unwrap()
            .bow_using
    );
    let rider = level
        .spawn_mob(MobKind::Zombie, Vec3::new(3.5, -48.0, 8.5))
        .unwrap();
    assert!(level.mount_entity(rider, skeleton));
    assert!(!level.mob_is_goal_running(skeleton, MobGoal::RangedBow));
    let stopped = level
        .entities
        .get_comp::<SkeletonRangedState>(skeleton)
        .unwrap();
    assert!(!stopped.bow_using);
    assert_eq!(stopped.bow_draw_ticks, 0);
    assert_eq!(stopped.bow_strafe_ticks, -1);
    assert_eq!(stopped.bow_attack_time, -1);
}

#[tokio::test]
async fn look_control_tracks_head_and_pitch_independently_and_broadcasts_head_rotation() {
    use zcraft::entity::MoveOperation;

    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Tempter").await;
    level.ai_budget.max_stroll_starts = 0;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    // Place player 1.5 blocks east and 1.5 blocks above the pig (dist^2 = 4.5 < 6.25 = 2.5^2,
    // so the pig stays stationary and rotates only its head/pitch via LookControl!).
    level.set_entity_transform(1, Vec3::new(10.0, -46.5, 8.5), None, None, false);
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:carrot", 1).unwrap());
        })
        .unwrap();

    let pig = level
        .spawn_mob(MobKind::Pig, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    let _ = drain(&mut rx);

    // Tick 1 (full AI pass): TemptFood sets look_at (cooldown=2 -> 1), pig stops within 2.5 blocks,
    // body yaw stays 0 while head_yaw rotates toward -90 deg (east) and pitch tilts upward (< 0).
    level.tick().await;
    assert!(level.mob_is_goal_running(pig, MobGoal::TemptFood));
    let tf1 = level.entity_transform(pig).unwrap();
    let ctrl1 = level.mob_controls(pig).unwrap();
    assert_eq!(ctrl1.move_control.operation, MoveOperation::Wait);
    assert_eq!(ctrl1.look_control.look_at_cooldown, 1);
    assert!(
        tf1.yaw.abs() < 1e-4,
        "body yaw must stay stationary: {}",
        tf1.yaw
    );
    assert!(
        (ctrl1.head_yaw + 90.0).abs() < 1.0,
        "head_yaw should face east (-90): {}",
        ctrl1.head_yaw
    );
    assert!(
        tf1.pitch < -20.0,
        "pig should look up at elevated player: {}",
        tf1.pitch
    );
    assert!(
        drain(&mut rx)
            .iter()
            .any(|pkt| pkt.id == ids::PLAY_CB_ROTATE_HEAD),
        "independent head rotation must emit PLAY_CB_ROTATE_HEAD"
    );

    // Remove the carrot and advance to a full pass so TemptFood stops. Once look_at_cooldown
    // expires, LookControl resets pitch to 0 and rotates head_yaw back toward body yaw (0) at 10 deg/tick.
    level
        .with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()))
        .unwrap();
    for _ in 0..4 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(pig, MobGoal::TemptFood));
    let tf_after = level.entity_transform(pig).unwrap();
    let ctrl_after = level.mob_controls(pig).unwrap();
    assert_eq!(tf_after.pitch, 0.0);
    assert!(
        ctrl_after.head_yaw > ctrl1.head_yaw + 5.0,
        "head_yaw should relax back toward body yaw: before={} after={}",
        ctrl1.head_yaw,
        ctrl_after.head_yaw
    );
}

#[tokio::test]
async fn target_death_prevents_double_damage_and_dimension_change_clears_pursuit() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zcraft::api::{EntityDamageEvent, EventPriority};
    use zcraft::world::DIM_THE_NETHER;

    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Victim").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);

    // 1. Two zombies both in melee range of a 1-HP villager in the same tick: the first hit kills
    //    the villager and the second queued hit must be skipped via valid_mob_attack (no double damage).
    let villager = level
        .spawn_mob(MobKind::Villager, Vec3::new(8.5, -48.0, 12.5))
        .unwrap();
    level.with_living_mut(villager, |l| l.health = 1.0).unwrap();
    let z1 = level
        .spawn_mob(MobKind::Zombie, Vec3::new(8.0, -48.0, 12.5))
        .unwrap();
    let z2 = level
        .spawn_mob(MobKind::Zombie, Vec3::new(9.0, -48.0, 12.5))
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();

    let hits_on_villager = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits_on_villager);
    level.events.register(
        EventPriority::Monitor,
        false,
        move |ev: &mut EntityDamageEvent| {
            if ev.victim_id == villager {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        },
    );

    for _ in 0..ACQUIRE_TICK_BOUND {
        level.tick().await;
        if hits_on_villager.load(Ordering::Relaxed) > 0 {
            break;
        }
    }
    assert_eq!(
        hits_on_villager.load(Ordering::Relaxed),
        1,
        "second queued melee hit must not damage an already-dead target"
    );
    level.tick().await;
    level.tick().await;
    assert_eq!(level.mob_target(z1), Some(None));
    assert_eq!(level.mob_target(z2), Some(None));

    // 2. Cross-dimension transfer of a chased player immediately invalidates the target and clears path.
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(14.5, -48.0, 8.5), None, None, true);
    let chaser = level
        .spawn_mob(MobKind::Zombie, Vec3::new(2.5, -48.0, 8.5))
        .unwrap();
    tick_until_target(&mut level, chaser, 1).await;
    tick_until_goal(&mut level, chaser, MobGoal::MeleeChase).await;
    for _ in 0..4 {
        level.tick().await;
    }
    assert!(!level.mob_path(chaser).unwrap().is_empty());

    assert!(level.set_entity_dimension(1, DIM_THE_NETHER));
    level.tick().await;
    assert_eq!(level.mob_target(chaser), Some(None));
    assert!(level.mob_path(chaser).unwrap().is_empty());
}

#[tokio::test]
async fn mob_can_attack_excludes_peaceful_players_ghasts_creepers_for_golems_and_baby_villagers() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "PeacefulPlayer").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);

    // 1. Peaceful difficulty blocks player targeting for regular hostiles (LivingEntity.canAttack).
    level.level_data.difficulty = 0;
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(5.5, -48.0, 8.5))
        .unwrap();
    for _ in 0..16 {
        level.tick().await;
        assert_eq!(level.mob_target(zombie), Some(None));
    }
    level.level_data.difficulty = 2;

    // 2. Mob.canAttack excludes Ghasts even on retaliation; IronGolem.canAttack excludes Creepers.
    let golem = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(4.5, -48.0, 12.5))
        .unwrap();
    let creeper = level
        .spawn_mob(MobKind::Creeper, Vec3::new(6.5, -48.0, 12.5))
        .unwrap();
    let ghast = level
        .spawn_mob(MobKind::Ghast, Vec3::new(6.5, -46.0, 4.5))
        .unwrap();
    level.set_mob_no_ai(creeper, true);
    level.set_mob_no_ai(ghast, true);
    assert!(level.hurt(golem, Some(creeper), DamageKind::Melee, 1.0));
    assert!(level.hurt(zombie, Some(ghast), DamageKind::Melee, 1.0));
    for _ in 0..8 {
        level.tick().await;
        assert_ne!(level.mob_target(golem), Some(Some(creeper)));
        assert_ne!(level.mob_target(zombie), Some(Some(ghast)));
    }

    // 3. AbstractIllager.canAttack ignores baby villagers.
    let baby_villager = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            MobKind::Villager,
            Vec3::new(12.5, -48.0, 4.5),
        )
        .unwrap();
    let illusioner = level
        .spawn_mob(MobKind::Illusioner, Vec3::new(10.5, -48.0, 4.5))
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    for _ in 0..24 {
        level.tick().await;
        assert_ne!(level.mob_target(illusioner), Some(Some(baby_villager)));
    }
}

#[tokio::test]
async fn target_reach_cache_blocks_sealed_target_and_rechecks_after_cooldown() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.set_entity_transform(1, Vec3::new(10.5, -48.0, 8.5), None, None, true);
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    // Seal the player inside a 3x3x3 box so no ground path can reach within 1.5 blocks.
    for x in 8..=12 {
        for z in 6..=10 {
            if x == 8 || x == 12 || z == 6 || z == 10 {
                for y in -48..=-45 {
                    level.set_world_block(BlockPos::new(x, y, z), stone).await;
                }
            }
        }
    }
    let mob = level
        .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48.0, 8.5))
        .unwrap();

    level.day_time = 18000;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.ai_budget.max_path_searches = 0;
    assert!(level.set_mob_retaliation_must_reach(mob, true));
    assert!(level.hurt(mob, Some(1), DamageKind::Melee, 1.));
    level.tick().await;
    assert_eq!(level.ai_work().paths_deferred, 1);
    assert_eq!(level.mob_target(mob), Some(None));
    level.ai_budget.max_path_searches = 1;
    for _ in 0..2 {
        level.tick().await;
        if level.ai_work().path_searches == 1 {
            break;
        }
    }
    assert_eq!(level.ai_work().path_searches, 1);
    assert_eq!(level.mob_target(mob), Some(None));
    // Turning off the optional gate restores Paper's through-wall retaliation.
    assert!(level.set_mob_retaliation_must_reach(mob, false));
    for _ in 0..2 {
        level.tick().await;
    }
    assert_eq!(level.mob_target(mob), Some(Some(1)));

    // First probe fails and caches CANT_REACH for 5..=7 passes.
    assert!(!level.mob_can_reach_target(mob, 1));
    // Open a doorway on the west wall immediately: cached CANT_REACH still returns false while active.
    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(8, y, 8), 0).await;
    }
    let mut still_cached = 0;
    let mut became_reachable = false;
    for _ in 0..10 {
        if level.mob_can_reach_target(mob, 1) {
            became_reachable = true;
            break;
        }
        still_cached += 1;
    }
    assert!(
        (4..=6).contains(&still_cached),
        "expected 4..=6 cached negative checks before expiry, got {still_cached}"
    );
    assert!(
        became_reachable,
        "must become reachable after cache expires"
    );
}

#[tokio::test]
async fn legacy_anger_time_nbt_and_all_neutral_species_restore_anger() {
    let (mut level, handle) = make_level();
    let _a = join(&mut level, &handle, 1, "Attacker").await;
    let _b = join(&mut level, &handle, 2, "Bystander").await;
    level.day_time = 18_000;
    level.ai_budget.max_path_searches = 0;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    for (id, x) in [(1, 10.5), (2, 5.5)] {
        level
            .with_player_mut(id, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(id, Vec3::new(x, -48.0, 8.5), None, None, true);
    }
    let attacker_uuid = level.entity_uuid(1).unwrap();
    let (hi, lo) = attacker_uuid.as_u64_pair();
    let uuid_ints = vec![(hi >> 32) as i32, hi as i32, (lo >> 32) as i32, lo as i32];
    level.current_tick = 500;

    for name in [
        "minecraft:bee",
        "minecraft:polar_bear",
        "minecraft:enderman",
        "minecraft:iron_golem",
        "minecraft:wolf",
        "minecraft:zombified_piglin",
    ] {
        let kind = MobKind::by_name(name).unwrap();
        let seed_mob = level.spawn_mob(kind, Vec3::new(2.5, -48.0, 8.5)).unwrap();
        let mut legacy = level.entity_to_nbt(seed_mob).unwrap();
        level.remove_entity(seed_mob);
        legacy.remove("anger_end_time");
        legacy.remove("angry_at");
        legacy.insert("AngerTime", zcraft::nbt::NbtTag::Int(200));
        legacy.insert("AngryAt", zcraft::nbt::NbtTag::IntArray(uuid_ints.clone()));

        let load_tick = level.current_tick;
        assert!(level.spawn_entity_from_nbt(seed_mob, &legacy), "{name}");
        let saved_immediately = level.entity_to_nbt(seed_mob).unwrap();
        assert_eq!(
            saved_immediately.get_long("anger_end_time"),
            Some((load_tick + 200) as i64),
            "{name} should convert relative AngerTime against current_tick"
        );
        for _ in 0..ACQUIRE_TICK_BOUND {
            level.tick().await;
            assert_ne!(level.mob_target(seed_mob), Some(Some(2)), "{name}");
            if level.mob_target(seed_mob) == Some(Some(1)) {
                break;
            }
        }
        assert_eq!(
            level.mob_target(seed_mob),
            Some(Some(1)),
            "{name} must acquire legacy AngryAt player"
        );
        if name == "minecraft:bee" {
            level.tick().await;
            assert_eq!(
                level
                    .entity_to_nbt(seed_mob)
                    .unwrap()
                    .get_long("anger_end_time"),
                Some((load_tick + 200) as i64)
            );
            level.current_tick = load_tick + 200;
            level.tick().await;
            assert_eq!(level.mob_target(seed_mob), Some(None));
        }
        level.remove_entity(seed_mob);
    }
}

#[tokio::test]
async fn forgive_dead_players_rule_controls_anger_retention_across_respawn() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Victim").await;
    level.day_time = 18_000;
    level.ai_budget.max_path_searches = 0;
    level
        .dimensions
        .get_mut(zcraft::world::DIM_OVERWORLD)
        .unwrap()
        .entity_activation
        .monsters = 64;
    for cx in 0..=2 {
        level
            .chunks
            .encode_chunk_cached(ChunkPos::new(cx, 0))
            .await
            .unwrap();
    }
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    let player_pos = Vec3::new(8.5, -48.0, 8.5);
    level.set_entity_transform(1, player_pos, None, None, true);
    level.level_data.spawn_pos = BlockPos::new(8, -48, 8);

    // Default: forgive_dead_players = true.
    assert!(level.level_data.forgive_dead_players);
    let close_piglin = level
        .spawn_mob(MobKind::ZombifiedPiglin, Vec3::new(4.5, -48.0, 8.5))
        .unwrap();
    // Enderman has follow_range 64, placed 36 blocks away (outside 32-block death notification box).
    let far_enderman = level
        .spawn_mob(MobKind::Enderman, Vec3::new(44.5, -48.0, 8.5))
        .unwrap();
    assert!(level.hurt(close_piglin, Some(1), DamageKind::Melee, 1.0));
    assert!(level.hurt(far_enderman, Some(1), DamageKind::Melee, 1.0));
    level.tick().await;
    assert_eq!(level.mob_target(close_piglin), Some(Some(1)));
    assert_eq!(level.mob_target(far_enderman), Some(Some(1)));

    // Kill player: close neutral mob forgives immediately, far mob (>32 blocks) remembers.
    assert!(level.hurt(1, None, DamageKind::Generic, 100.0));
    assert!(
        level
            .entity_to_nbt(close_piglin)
            .unwrap()
            .get("angry_at")
            .is_none()
    );
    assert!(
        level
            .entity_to_nbt(far_enderman)
            .unwrap()
            .get("angry_at")
            .is_some()
    );
    level.tick().await;
    assert_eq!(level.mob_target(close_piglin), Some(None));
    assert_eq!(level.mob_target(far_enderman), Some(None));

    // Respawn player at the same spot: close piglin stays calm, far enderman re-acquires.
    handle.send(LevelAction::PlayerRespawn { entity_id: 1 });
    level.tick().await;
    level.set_entity_transform(1, player_pos, None, None, true);
    for _ in 0..ACQUIRE_TICK_BOUND {
        level.tick().await;
        assert_ne!(level.mob_target(close_piglin), Some(Some(1)));
        if level.mob_target(far_enderman) == Some(Some(1)) {
            break;
        }
    }
    assert_eq!(level.mob_target(close_piglin), Some(None));
    assert_eq!(level.mob_target(far_enderman), Some(Some(1)));
    level.remove_entity(far_enderman);

    // Non-default: forgive_dead_players = false retains anger even on adjacent neutral mobs.
    level.remove_entity(close_piglin);
    let unforgiving_piglin = level
        .spawn_mob(MobKind::ZombifiedPiglin, Vec3::new(4.5, -48.0, 8.5))
        .unwrap();
    level.level_data.forgive_dead_players = false;
    assert!(level.hurt(unforgiving_piglin, Some(1), DamageKind::Melee, 1.0));
    level.tick().await;
    assert_eq!(level.mob_target(unforgiving_piglin), Some(Some(1)));

    assert!(level.hurt(1, None, DamageKind::Generic, 100.0));
    level.tick().await;
    assert_eq!(level.mob_target(unforgiving_piglin), Some(None));
    assert!(
        level
            .entity_to_nbt(unforgiving_piglin)
            .unwrap()
            .get("angry_at")
            .is_some(),
        "forgive_dead_players=false must retain angry_at while player is dead"
    );

    handle.send(LevelAction::PlayerRespawn { entity_id: 1 });
    level.tick().await;
    level.set_entity_transform(1, player_pos, None, None, true);
    for _ in 0..ACQUIRE_TICK_BOUND {
        level.tick().await;
        if level.mob_target(unforgiving_piglin) == Some(Some(1)) {
            break;
        }
    }
    assert_eq!(
        level.mob_target(unforgiving_piglin),
        Some(Some(1)),
        "forgive_dead_players=false must resume targeting after player respawns"
    );
}

#[tokio::test]
async fn universal_anger_targets_bystanders_and_alerts_same_type_packs() {
    let (mut level, handle) = make_level();
    let _a = join(&mut level, &handle, 1, "Attacker").await;
    let _b = join(&mut level, &handle, 2, "Bystander").await;
    level.day_time = 18_000;
    level.ai_budget.max_path_searches = 0;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    for (id, x) in [(1, 11.5), (2, 5.5)] {
        level
            .with_player_mut(id, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(id, Vec3::new(x, -48.0, 8.5), None, None, true);
    }

    // Default (universal_anger = false): hitting mob targets Attacker (1), never closer Bystander (2).
    assert!(!level.level_data.universal_anger);
    let baseline = level
        .spawn_mob(MobKind::ZombifiedPiglin, Vec3::new(2.5, -48.0, 8.5))
        .unwrap();
    assert!(level.hurt(baseline, Some(1), DamageKind::Melee, 1.0));
    level.tick().await;
    assert_eq!(level.mob_target(baseline), Some(Some(1)));
    level.remove_entity(baseline);

    // Enable universal_anger = true:
    // - Species with alertOthersOfSameType = true (ZombifiedPiglin, Wolf, Bee) alert same-type
    //   packmates, and both mob + packmate attack closer Bystander (2).
    // - Species with alertOthersOfSameType = false (IronGolem, Enderman, PolarBear) become
    //   universally angry and attack closer Bystander (2) without alerting same-type neighbors.
    level.level_data.universal_anger = true;
    for (name, alerts_pack) in [
        ("minecraft:zombified_piglin", true),
        ("minecraft:wolf", true),
        ("minecraft:bee", true),
        ("minecraft:iron_golem", false),
        ("minecraft:enderman", false),
        ("minecraft:polar_bear", false),
    ] {
        let kind = MobKind::by_name(name).unwrap();
        let hit_mob = level.spawn_mob(kind, Vec3::new(2.5, -48.0, 8.5)).unwrap();
        let peer_mob = level.spawn_mob(kind, Vec3::new(2.5, -48.0, 9.5)).unwrap();
        assert!(level.hurt(hit_mob, Some(1), DamageKind::Melee, 1.0));

        for _ in 0..ACQUIRE_TICK_BOUND {
            level.tick().await;
            let hit_ok = level.mob_target(hit_mob) == Some(Some(2));
            let peer_ok = if alerts_pack {
                level.mob_target(peer_mob) == Some(Some(2))
            } else {
                level.mob_target(peer_mob) == Some(None)
            };
            if hit_ok && peer_ok && !alerts_pack {
                // Keep ticking a few extra ticks when !alerts_pack to prove peer stays calm.
                continue;
            }
            if hit_ok && peer_ok && alerts_pack {
                break;
            }
        }
        assert_eq!(
            level.mob_target(hit_mob),
            Some(Some(2)),
            "{name} under universal_anger should target closer bystander (2)"
        );
        if alerts_pack {
            assert_eq!(
                level.mob_target(peer_mob),
                Some(Some(2)),
                "{name} under universal_anger should alert same-type peer to target bystander (2)"
            );
        } else {
            assert_eq!(
                level.mob_target(peer_mob),
                Some(None),
                "{name} under universal_anger must NOT alert same-type peer"
            );
        }
        level.remove_entity(hit_mob);
        level.remove_entity(peer_mob);
    }
}

#[tokio::test]
async fn spawner_nerfed_mobs_should_jump_floats_unaware_mobs_without_moving_no_ai() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Observer").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -45.0, 2.5), None, None, true);
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    // Build a 3-block-deep water pool (y = -48..-46) across x = 4..=12, z = 6..=10.
    for x in 4..=12 {
        for z in 6..=10 {
            for y in -48..=-46 {
                level.set_world_block(BlockPos::new(x, y, z), water).await;
            }
        }
    }

    let spawn_with_flags =
        |level: &mut ServerLevel, id: i32, kind: MobKind, pos: Vec3, aware: bool, no_ai: bool| {
            let seed = level.spawn_mob(kind, pos).unwrap();
            let mut tag = level.entity_to_nbt(seed).unwrap();
            level.remove_entity(seed);
            tag.insert("Bukkit.Aware", zcraft::nbt::NbtTag::Byte(i8::from(aware)));
            tag.insert("NoAI", zcraft::nbt::NbtTag::Byte(i8::from(no_ai)));
            assert!(level.spawn_entity_from_nbt(id, &tag));
        };

    // Default (spawner_nerfed_mobs_should_jump = false): unaware pig sinks instead of floating.
    assert!(
        !level
            .dimensions
            .get(zcraft::world::DIM_OVERWORLD)
            .unwrap()
            .runtime
            .spawner_nerfed_mobs_should_jump
    );
    let start_y = -47.2;
    spawn_with_flags(
        &mut level,
        401,
        MobKind::Pig,
        Vec3::new(6.5, start_y, 8.5),
        false,
        false,
    );
    for _ in 0..20 {
        level.tick().await;
    }
    let default_unaware_y = level.entity_position(401).unwrap().y;
    assert!(
        default_unaware_y < start_y,
        "default spawner_nerfed_mobs_should_jump=false should let unaware pig sink: y={default_unaware_y}"
    );
    level.remove_entity(401);

    // Non-default (spawner_nerfed_mobs_should_jump = true):
    // - unaware pig (registers FloatGoal) floats upward
    // - NoAI pig stays frozen at exact start_y
    // - unaware zombie (does NOT register FloatGoal in Paper) still sinks
    level
        .dimensions
        .get_mut(zcraft::world::DIM_OVERWORLD)
        .unwrap()
        .runtime
        .spawner_nerfed_mobs_should_jump = true;
    spawn_with_flags(
        &mut level,
        402,
        MobKind::Pig,
        Vec3::new(6.5, start_y, 8.5),
        false,
        false,
    );
    spawn_with_flags(
        &mut level,
        403,
        MobKind::Pig,
        Vec3::new(8.5, start_y, 8.5),
        false,
        true,
    );
    spawn_with_flags(
        &mut level,
        404,
        MobKind::Zombie,
        Vec3::new(10.5, start_y, 8.5),
        false,
        false,
    );
    for _ in 0..20 {
        level.tick().await;
    }
    let floating_pig_y = level.entity_position(402).unwrap().y;
    let no_ai_pig_y = level.entity_position(403).unwrap().y;
    let unaware_zombie_y = level.entity_position(404).unwrap().y;
    assert!(
        floating_pig_y > default_unaware_y + 0.5,
        "spawner_nerfed_mobs_should_jump=true should float unaware pig: floating={floating_pig_y} vs default={default_unaware_y}"
    );
    assert!(
        (no_ai_pig_y - start_y).abs() < 1e-6,
        "NoAI pig must stay completely frozen even when spawner_nerfed_mobs_should_jump=true: y={no_ai_pig_y}"
    );
    assert!(
        unaware_zombie_y < start_y,
        "unaware zombie without FloatGoal must still sink: y={unaware_zombie_y}"
    );
}

#[tokio::test]
async fn inactive_mob_goal_selector_throttle_and_villager_toggle_match_paper() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Survivor").await;
    level.day_time = 18_000;
    level.ai_budget.max_path_searches = 0;
    for cx in 0..=4 {
        level
            .chunks
            .encode_chunk_cached(ChunkPos::new(cx, 0))
            .await
            .unwrap();
    }
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(0.5, -48.0, 8.5), None, None, true);

    // 1. Default throttle_rate = None: inactive pig starts RandomStroll (slot 4) on 3rd inactive tick.
    assert_eq!(
        level
            .dimensions
            .get(zcraft::world::DIM_OVERWORLD)
            .unwrap()
            .runtime
            .inactive_mob_goal_selector_throttle_rate,
        None
    );
    let pig_unthrottled = level
        .spawn_mob(MobKind::Pig, Vec3::new(60.5, -48.0, 8.5))
        .unwrap();
    level.set_entity_active(pig_unthrottled, false);
    for _ in 0..3 {
        level.tick().await;
    }
    assert!(
        level.mob_is_goal_running(pig_unthrottled, MobGoal::RandomStroll),
        "unthrottled inactive pig should start RandomStroll on 3rd inactive tick"
    );
    level.remove_entity(pig_unthrottled);

    // 2. Non-default throttle_rate = Some(3): inactive ticks 3, 6, 9 have counter 2, 5, 8 (all % 3 != 0),
    //    so goalSelector is throttled while targetSelector still runs on the 3rd inactive tick.
    level
        .dimensions
        .get_mut(zcraft::world::DIM_OVERWORLD)
        .unwrap()
        .runtime
        .inactive_mob_goal_selector_throttle_rate = Some(3);
    let pig_throttled = level
        .spawn_mob(MobKind::Pig, Vec3::new(60.5, -48.0, 8.5))
        .unwrap();
    level.set_entity_active(pig_throttled, false);
    let zombie_throttled = level
        .spawn_mob(MobKind::Zombie, Vec3::new(34.5, -48.0, 8.5))
        .unwrap();
    level.set_entity_active(zombie_throttled, false);
    assert!(level.hurt(zombie_throttled, Some(1), DamageKind::Melee, 1.0));
    for _ in 0..3 {
        level.tick().await;
    }
    assert!(
        !level.mob_is_goal_running(pig_throttled, MobGoal::RandomStroll),
        "throttled inactive pig must skip goalSelector on counter=2 (2 % 3 != 0)"
    );
    assert_eq!(
        level.mob_target(zombie_throttled),
        Some(Some(1)),
        "inactive_mob_goal_selector_throttle_rate must NOT throttle targetSelector"
    );
    level.remove_entity(pig_throttled);
    level.remove_entity(zombie_throttled);
    level
        .dimensions
        .get_mut(zcraft::world::DIM_OVERWORLD)
        .unwrap()
        .runtime
        .inactive_mob_goal_selector_throttle_rate = None;

    // 3. tick_inactive_villagers: false skips inactive villager Brain.tick while still allowing
    //    baby aging; true (default) runs Brain.tick and updates the scheduled activity.
    level
        .dimensions
        .get_mut(zcraft::world::DIM_OVERWORLD)
        .unwrap()
        .entity_activation
        .tick_inactive_villagers = false;
    let villager_paused = level
        .spawn_mob(MobKind::Villager, Vec3::new(60.5, -48.0, 8.5))
        .unwrap();
    level.set_entity_active(villager_paused, false);
    let baby_villager = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            MobKind::Villager,
            Vec3::new(62.5, -48.0, 8.5),
        )
        .unwrap();
    let mut baby_tag = level.entity_to_nbt(baby_villager).unwrap();
    level.remove_entity(baby_villager);
    baby_tag.insert("Age", zcraft::nbt::NbtTag::Int(-2));
    assert!(level.spawn_entity_from_nbt(778, &baby_tag));
    level.set_entity_active(778, false);
    for _ in 0..6 {
        level.tick().await;
    }
    assert_eq!(
        level.mob_brain_activity(villager_paused),
        Some(zcraft::entity::Activity::Idle),
        "tick_inactive_villagers=false must suppress inactive villager Brain.tick"
    );
    assert_eq!(
        level.mob_is_baby(778),
        Some(false),
        "baby villager aging still runs via AgeableMob.inactiveTick when tick_inactive_villagers=false"
    );

    level
        .dimensions
        .get_mut(zcraft::world::DIM_OVERWORLD)
        .unwrap()
        .entity_activation
        .tick_inactive_villagers = true;
    for _ in 0..3 {
        level.tick().await;
    }
    assert_eq!(
        level.mob_brain_activity(villager_paused),
        Some(zcraft::entity::Activity::Rest),
        "tick_inactive_villagers=true must run inactive villager Brain.tick (day 18000 -> Rest)"
    );
}

#[tokio::test]
async fn frog_brain_activity_priority_matches_paper_order() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Observer").await;
    level.day_time = 6_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(0.5, -48.0, 8.5), None, None, true);

    let frog = level
        .spawn_mob(
            MobKind::by_name("minecraft:frog").unwrap(),
            Vec3::new(5.5, -48.0, 8.5),
        )
        .unwrap();
    // Keep LongJump invalid while checking the lower priorities.
    assert!(level.set_mob_brain_memory(
        frog,
        MemoryModuleType::LongJumpCooldownTicks,
        MemoryValue::Int(100),
    ));
    for _ in 0..30 {
        level.tick().await;
        if level.mob_brain_activity(frog) == Some(Activity::Idle) {
            break;
        }
    }
    assert_eq!(level.mob_brain_activity(frog), Some(Activity::Idle));

    // LongJump invalid + in water -> Swim (above Idle).
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    {
        let chunk = level
            .chunks
            .get_or_load_chunk(ChunkPos::ZERO)
            .await
            .unwrap();
        let mut guard = chunk.write().unwrap();
        guard.set_block(5, -48, 8, water);
        guard.set_block(5, -47, 8, water);
    }
    for _ in 0..30 {
        level.set_entity_transform(frog, Vec3::new(5.5, -48.0, 8.5), None, None, false);
        assert!(level.set_mob_brain_memory(frog, MemoryModuleType::IsInWater, MemoryValue::Unit));
        level.tick().await;
        if level.mob_brain_activity(frog) == Some(Activity::Swim) {
            break;
        }
    }
    assert_eq!(
        level.mob_brain_activity(frog),
        Some(Activity::Swim),
        "IsInWater must select Swim over Idle"
    );

    // Dry + pregnant (LongJump still invalid) -> LaySpawn (above Swim/Idle).
    {
        let chunk = level
            .chunks
            .get_or_load_chunk(ChunkPos::ZERO)
            .await
            .unwrap();
        let mut guard = chunk.write().unwrap();
        guard.set_block(5, -48, 8, 0);
        guard.set_block(5, -47, 8, 0);
    }
    assert!(level.set_mob_brain_memory(frog, MemoryModuleType::IsPregnant, MemoryValue::Unit));
    for _ in 0..30 {
        level.set_entity_transform(frog, Vec3::new(5.5, -48.0, 8.5), None, None, true);
        assert!(level.erase_mob_brain_memory(frog, MemoryModuleType::IsInWater));
        assert!(level.set_mob_brain_memory(frog, MemoryModuleType::IsPregnant, MemoryValue::Unit));
        level.tick().await;
        if level.mob_brain_activity(frog) == Some(Activity::LaySpawn) {
            break;
        }
    }
    assert_eq!(
        level.mob_brain_activity(frog),
        Some(Activity::LaySpawn),
        "IsPregnant must select LaySpawn over Idle"
    );

    // Reachable prey + pregnant -> Tongue wins over LaySpawn.
    let slime = level
        .spawn_mob(
            MobKind::by_name("minecraft:slime").unwrap(),
            Vec3::new(7.5, -48.0, 8.5),
        )
        .unwrap();
    for _ in 0..30 {
        assert!(level.set_mob_brain_memory(
            frog,
            MemoryModuleType::AttackTarget,
            MemoryValue::Entity(slime),
        ));
        level.tick().await;
        if level.mob_brain_activity(frog) == Some(Activity::Tongue) {
            break;
        }
    }
    assert_eq!(
        level.mob_brain_activity(frog),
        Some(Activity::Tongue),
        "AttackTarget must select Tongue over LaySpawn"
    );

    // Tongue cleared, not pregnant, dry, cooldown cleared -> LongJump wins over Idle.
    level.remove_entity(slime);
    assert!(level.erase_mob_brain_memory(frog, MemoryModuleType::AttackTarget));
    assert!(level.erase_mob_brain_memory(frog, MemoryModuleType::IsPregnant));
    assert!(level.erase_mob_brain_memory(frog, MemoryModuleType::LongJumpCooldownTicks));
    for _ in 0..30 {
        level.tick().await;
        if level.mob_brain_activity(frog) == Some(Activity::LongJump) {
            break;
        }
    }
    assert_eq!(
        level.mob_brain_activity(frog),
        Some(Activity::LongJump),
        "valid LongJump must win over Idle"
    );
}

#[tokio::test]
async fn frog_brain_unreachable_tongue_target_is_recorded_and_not_attacked() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Observer").await;
    level.day_time = 6_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(0.5, -48.0, 8.5), None, None, true);

    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    {
        let chunk = level
            .chunks
            .get_or_load_chunk(ChunkPos::ZERO)
            .await
            .unwrap();
        let mut guard = chunk.write().unwrap();
        guard.set_block(9, -47, 8, stone);
        guard.set_block(9, -46, 8, stone);
    }
    let frog = level
        .spawn_mob(
            MobKind::by_name("minecraft:frog").unwrap(),
            Vec3::new(5.5, -48.0, 8.5),
        )
        .unwrap();
    assert!(level.set_mob_brain_memory(
        frog,
        MemoryModuleType::LongJumpCooldownTicks,
        MemoryValue::Int(100),
    ));
    let slime = level
        .spawn_mob(
            MobKind::by_name("minecraft:slime").unwrap(),
            Vec3::new(9.5, -45.0, 8.5),
        )
        .unwrap();
    assert!(level.set_mob_no_ai(slime, true));

    let mut recorded = false;
    for _ in 0..400 {
        level.tick().await;
        if let Some(MemoryValue::UuidList(targets)) =
            level.mob_brain_memory(frog, MemoryModuleType::UnreachableTongueTargets)
            && let Some(slime_uuid) = level.entity_uuid(slime)
            && targets.contains(&slime_uuid)
        {
            recorded = true;
            break;
        }
    }
    assert!(
        recorded,
        "frog must record unreachable slime UUID in UnreachableTongueTargets"
    );
    assert_eq!(
        level.mob_target(frog),
        Some(None),
        "unreachable prey must not remain as AttackTarget"
    );
    assert_eq!(level.mob_frog_pose(frog), Some(0));
    assert_eq!(level.mob_frog_tongue_target(frog), Some(None));
    assert!(level.has_entity(slime), "unreachable prey must survive");
    assert_eq!(
        level.count_item_entities(|item| item.stack.item_id
            == GameRegistries::global()
                .item_id("minecraft:slime_ball")
                .unwrap()),
        0
    );
}

#[tokio::test]
async fn frog_brain_tongue_syncs_pose_target_and_drops_loot_exactly_once() {
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Observer").await;
    level.day_time = 6_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(0.5, -48.0, 8.5), None, None, true);
    let frog = level
        .spawn_mob(
            MobKind::by_name("minecraft:frog").unwrap(),
            Vec3::new(5.5, -48.0, 8.5),
        )
        .unwrap();
    assert!(level.set_mob_brain_memory(
        frog,
        MemoryModuleType::LongJumpCooldownTicks,
        MemoryValue::Int(100),
    ));
    let slime = level
        .spawn_mob(
            MobKind::by_name("minecraft:slime").unwrap(),
            Vec3::new(7.5, -48.0, 8.5),
        )
        .unwrap();
    assert!(level.set_mob_no_ai(slime, true));
    let _ = drain(&mut rx);

    let mut saw_pose = false;
    let mut saw_target = false;
    for _ in 0..400 {
        level.tick().await;
        for pkt in drain(&mut rx) {
            if pkt.id == ids::PLAY_CB_SET_ENTITY_DATA
                && let Ok((id, metadata)) =
                    zcraft::protocol::entity_data::decode_set_entity_data(&pkt.body)
                && id == frog
            {
                if metadata.contains(&(
                    zcraft::protocol::entity_data::DATA_POSE,
                    zcraft::protocol::entity_data::EntityDataValue::Pose(9),
                )) {
                    saw_pose = true;
                }
                if metadata.contains(&(
                    19,
                    zcraft::protocol::entity_data::EntityDataValue::OptionalUnsignedInt(Some(
                        slime,
                    )),
                )) {
                    saw_target = true;
                }
            }
        }
        if saw_pose && saw_target {
            break;
        }
    }
    assert!(saw_pose, "frog must sync Pose.USING_TONGUE (9)");
    assert!(
        saw_target,
        "frog must sync DATA_TONGUE_TARGET_ID while catching prey"
    );
    assert_eq!(level.mob_frog_pose(frog), Some(9));
    assert_eq!(level.mob_frog_tongue_target(frog), Some(Some(slime)));

    let slime_ball = GameRegistries::global()
        .item_id("minecraft:slime_ball")
        .unwrap();
    let mut saw_standing_after_tongue = false;
    for _ in 0..400 {
        level.tick().await;
        if level.mob_frog_pose(frog) == Some(0) {
            saw_standing_after_tongue = true;
        }
        if !level.has_entity(slime) {
            break;
        }
    }
    assert!(
        !level.has_entity(slime),
        "frog tongue must kill size-1 slime"
    );
    for _ in 0..30 {
        level.tick().await;
        if level.mob_frog_pose(frog) == Some(0) {
            saw_standing_after_tongue = true;
        }
    }
    assert_eq!(
        level.count_item_entities(|item| item.stack.item_id == slime_ball),
        1,
        "frog kill must drop the cube loot exactly once"
    );
    assert!(
        saw_standing_after_tongue,
        "tongue behavior stop must restore Standing pose"
    );
    assert_ne!(
        level.mob_frog_pose(frog),
        Some(9),
        "frog must not remain in UsingTongue pose after the animation ends"
    );
    assert_eq!(level.mob_frog_tongue_target(frog), Some(None));
}

#[tokio::test]
async fn villager_brain_crosses_schedules_and_restores_on_reload() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Observer").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(0.5, -48.0, 8.5), None, None, true);

    let composter = GameRegistries::global()
        .block_state_id("minecraft:composter")
        .unwrap();
    {
        let chunk = level
            .chunks
            .get_or_load_chunk(ChunkPos::ZERO)
            .await
            .unwrap();
        chunk.write().unwrap().set_block(6, -49, 8, composter);
    }
    let villager = level
        .spawn_mob(MobKind::Villager, Vec3::new(5.5, -48.0, 8.5))
        .unwrap();
    let job_site = GlobalPos::new("minecraft:overworld", BlockPos::new(6, -49, 8));
    let home = GlobalPos::new("minecraft:overworld", BlockPos::new(4, -49, 8));
    assert!(level.set_mob_brain_memory(
        villager,
        MemoryModuleType::JobSite,
        MemoryValue::GlobalPos(job_site.clone()),
    ));
    assert!(level.set_mob_brain_memory(
        villager,
        MemoryModuleType::Home,
        MemoryValue::GlobalPos(home.clone()),
    ));

    level.day_time = 2_500;
    for _ in 0..25 {
        level.tick().await;
    }
    assert_eq!(
        level.mob_brain_activity(villager),
        Some(Activity::Work),
        "day 2500 with JobSite must schedule Work"
    );

    level.day_time = 13_000;
    for _ in 0..25 {
        level.tick().await;
    }
    assert_eq!(
        level.mob_brain_activity(villager),
        Some(Activity::Rest),
        "day 13000 must schedule Rest"
    );

    // Round-trip through NBT: refreshBrain rebuilds activities/schedule and re-applies
    // the current day_time while preserving serializable memories.
    level.day_time = 2_500;
    let tag = level.entity_to_nbt(villager).unwrap();
    let reloaded = 900;
    assert!(level.spawn_entity_from_nbt(reloaded, &tag));
    assert_eq!(
        level.mob_brain_memory(reloaded, MemoryModuleType::JobSite),
        Some(MemoryValue::GlobalPos(job_site))
    );
    assert_eq!(
        level.mob_brain_memory(reloaded, MemoryModuleType::Home),
        Some(MemoryValue::GlobalPos(home))
    );
    assert_eq!(
        level.mob_brain_activity(reloaded),
        Some(Activity::Work),
        "reloaded villager must re-apply the schedule for current day_time"
    );
    level.tick().await;
    assert_eq!(level.mob_brain_activity(reloaded), Some(Activity::Work));
}

#[tokio::test]
async fn skeleton_trims_sunlit_path_when_shaded_and_pursues_when_already_sunlit() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 6_000;
    level.level_data.raining = false;
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    // Shade roof at y=-45 over x=2..=5, z=6..=10; x=6..=13 is sunlit.
    for x in 2..=5 {
        for z in 6..=10 {
            level.set_world_block(BlockPos::new(x, -45, z), stone).await;
        }
    }
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(11.5, -48.0, 8.5), None, None, true);

    let shaded = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(3.5, -48.0, 8.5))
        .unwrap();
    tick_until_target(&mut level, shaded, 1).await;
    for _ in 0..10 {
        level.tick().await;
    }
    let shaded_path = level.mob_path(shaded).unwrap();
    assert!(
        shaded_path.iter().all(|p| p.x <= 5),
        "Paper GroundPathNavigation.trimPath (avoidSun) must truncate sunlit waypoints when shaded: {shaded_path:?}"
    );
    let shaded_pos = level.entity_position(shaded).unwrap();
    assert!(
        shaded_pos.x < 6.0,
        "shaded skeleton must not walk out into sunlight: {shaded_pos:?}"
    );

    // A skeleton that is ALREADY in sunlight does NOT truncate its path (`trimPath` early return).
    level.remove_entity(shaded);
    let sunlit = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(7.5, -48.0, 8.5))
        .unwrap();
    tick_until_target(&mut level, sunlit, 1).await;
    let sunlit_path = level.mob_path(sunlit).unwrap();
    assert!(
        !sunlit_path.is_empty() && sunlit_path.last().unwrap().x >= 10,
        "already-sunlit skeleton must keep sunlit waypoints: {sunlit_path:?}"
    );
}

#[tokio::test]
async fn unloaded_chunk_boundary_returns_no_path_without_loading_chunk() {
    let (mut level, handle) = make_level();
    // Load only chunk (0, 0) and join an observer with view_distance=0 so chunk (1, 0)
    // is never streamed in by the player's chunk view while testing pathfinding isolation.
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let (tx, _rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::new_v4(),
        name: "Observer".to_owned(),
        properties: vec![],
        view_distance: 0,
        tx,
    });
    level.tick().await;
    level.day_time = 18_000;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(4.5, -48.0, 8.5), None, None, true);
    let _villager = level
        .spawn_mob(MobKind::Villager, Vec3::new(20.5, -48.0, 8.5))
        .unwrap();

    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(12.5, -48.0, 8.5))
        .unwrap();
    for _ in 0..25 {
        level.tick().await;
    }
    assert!(
        !level.chunks.is_loaded_sync(ChunkPos::new(1, 0)),
        "pathfinding must never force-load an unloaded chunk"
    );
    assert!(
        level.mob_path(zombie).unwrap().is_empty(),
        "target in unloaded chunk must produce no path"
    );
}

#[tokio::test]
async fn block_change_triggers_delayed_recompute_and_reroutes_around_new_wall() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 18_000;
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(13.5, -48.0, 8.5), None, None, true);

    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(3.5, -48.0, 8.5))
        .unwrap();
    tick_until_target(&mut level, zombie, 1).await;
    assert!(
        !level.mob_path(zombie).unwrap().is_empty(),
        "zombie should initially path straight east"
    );

    // Build a 3-wide solid wall directly across the zombie's active path at x=8, z=7..=9.
    for z in 7..=9 {
        for y in -48..=-46 {
            level.set_world_block(BlockPos::new(8, y, z), stone).await;
        }
    }

    // Tick enough for delayed recompute (<= 20 ticks) and physical traversal around the wall.
    let mut bypassed_wall = false;
    for _ in 0..140 {
        level.tick().await;
        let pos = level.entity_position(zombie).unwrap();
        if pos.x > 9.5 {
            bypassed_wall = true;
            break;
        }
    }
    assert!(
        bypassed_wall,
        "zombie must recompute after mid-path block placement and navigate around the wall (pos={:?})",
        level.entity_position(zombie)
    );
}

#[tokio::test]
async fn wall_climber_navigation_steers_directly_up_wall_to_perched_target() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 18_000;
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    // 3-block-tall solid wall at x=8, z=6..=10, y=-48..=-46 with a platform behind it at x=9.
    for z in 6..=10 {
        for y in -48..=-46 {
            level.set_world_block(BlockPos::new(8, y, z), stone).await;
            level.set_world_block(BlockPos::new(9, y, z), stone).await;
        }
    }
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    // Player perched on top of the 3-block wall at y=-45.
    level.set_entity_transform(1, Vec3::new(9.5, -45.0, 8.5), None, None, true);

    let spider = level
        .spawn_mob(MobKind::Spider, Vec3::new(5.5, -48.0, 8.5))
        .unwrap();
    tick_until_target(&mut level, spider, 1).await;
    let path = level.mob_path(spider).unwrap();
    assert!(
        path.iter().any(|p| p.y >= -46),
        "WallClimberNavigation must produce vertical climbing nodes along the wall: {path:?}"
    );
}

#[tokio::test]
async fn terrain_step_up_compares_half_slab_and_iron_golem_one_block_step() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 18_000;
    let slab = zcraft::core::BlockStateTable::global()
        .state_id("minecraft:stone_slab", &[("type".into(), "bottom".into())])
        .unwrap();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    // Half-slab ramp at x=6..=10, z=3..=5.
    for x in 6..=10 {
        for z in 3..=5 {
            level.set_world_block(BlockPos::new(x, -48, z), slab).await;
        }
    }
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(9.5, -47.5, 4.5), None, None, true);

    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(3.5, -48.0, 4.5))
        .unwrap();
    tick_until_target(&mut level, zombie, 1).await;
    let initial_nodes = level.mob_path(zombie).unwrap();
    assert!(!initial_nodes.is_empty());

    let mut climbed_slab_tick = None;
    let mut saw_positive_vx = false;
    let mut jumped_on_slab = false;
    for tick in 1..=80 {
        level.tick().await;
        let intent = level.mob_move_intent(zombie).unwrap();
        let vel = level.entity_velocity(zombie).unwrap();
        let pos = level.entity_position(zombie).unwrap();
        if vel.x > 0.05 {
            saw_positive_vx = true;
        }
        if intent.jump {
            jumped_on_slab = true;
        }
        if pos.x >= 7.0 && (pos.y - -47.5).abs() < 0.05 {
            climbed_slab_tick = Some(tick);
            break;
        }
    }
    assert!(saw_positive_vx, "zombie must accelerate east toward slab");
    assert!(
        !jumped_on_slab,
        "0.5-block bottom slab is below Zombie maxUpStep (0.6) so MoveControl must not jump"
    );
    assert!(
        climbed_slab_tick.is_some(),
        "zombie must step smoothly onto half-slab (pos={:?})",
        level.entity_position(zombie)
    );
    level.remove_entity(zombie);

    // Full 1-block stone ledge at x=6..=10, z=9..=13: IronGolem (maxUpStep=1.0) steps up without jumping!
    for x in 6..=10 {
        for z in 9..=13 {
            level.set_world_block(BlockPos::new(x, -48, z), stone).await;
        }
    }
    // Move player away (Creative) and place a hostile Zombie target perched on the 1-block ledge.
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    let bait = level
        .spawn_mob(MobKind::Zombie, Vec3::new(9.5, -47.0, 11.5))
        .unwrap();
    // This test needs a stationary ledge target independent of the shared AI draws.
    assert!(level.set_mob_no_ai(bait, true));
    let golem = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(3.5, -48.0, 11.5))
        .unwrap();
    tick_until_target(&mut level, golem, bait).await;

    let mut golem_stepped_tick = None;
    let mut golem_jumped = false;
    for tick in 1..=90 {
        level.tick().await;
        if let Some(intent) = level.mob_move_intent(golem)
            && intent.jump
        {
            golem_jumped = true;
        }
        let pos = level.entity_position(golem).unwrap();
        if pos.x >= 6.5 && (pos.y - -47.0).abs() < 0.05 {
            golem_stepped_tick = Some(tick);
            break;
        }
    }
    assert!(
        !golem_jumped,
        "IronGolem maxUpStep=1.0 must step up a 1-block ledge without jumping"
    );
    assert!(
        golem_stepped_tick.is_some(),
        "IronGolem must step onto 1-block ledge (pos={:?})",
        level.entity_position(golem)
    );
}

#[tokio::test]
async fn terrain_ice_runway_alters_acceleration_velocity_and_arrival_tick() {
    async fn run_track(use_ice: bool) -> (f64, usize) {
        let (mut level, handle) = make_level();
        let _rx = join(&mut level, &handle, 1, "Target").await;
        level
            .chunks
            .encode_chunk_cached(ChunkPos::ZERO)
            .await
            .unwrap();
        level.day_time = 18_000;
        if use_ice {
            let ice = GameRegistries::global()
                .block_state_id("minecraft:packed_ice")
                .unwrap();
            for x in 1..=14 {
                for z in 6..=10 {
                    level.set_world_block(BlockPos::new(x, -49, z), ice).await;
                }
            }
        }
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(11.5, -48.0, 8.5), None, None, true);
        let zombie = level
            .spawn_mob(MobKind::Zombie, Vec3::new(3.5, -48.0, 8.5))
            .unwrap();
        tick_until_target(&mut level, zombie, 1).await;

        let mut early_vx = 0.0;
        for tick in 1..=120 {
            level.tick().await;
            let vel = level.entity_velocity(zombie).unwrap();
            let pos = level.entity_position(zombie).unwrap();
            if tick == 3 {
                early_vx = vel.x;
            }
            if pos.x >= 9.5 {
                return (early_vx, tick);
            }
        }
        panic!("zombie never arrived on track (use_ice={use_ice})");
    }

    let (stone_early_vx, stone_ticks) = run_track(false).await;
    let (ice_early_vx, ice_ticks) = run_track(true).await;
    assert!(
        ice_early_vx < stone_early_vx,
        "ice friction (0.98) must reduce initial acceleration vs stone (0.6): ice={ice_early_vx}, stone={stone_early_vx}"
    );
    assert!(
        ice_ticks > stone_ticks,
        "ice runway must take more ticks to accelerate across 6 blocks than stone: ice={ice_ticks}, stone={stone_ticks}"
    );
}

#[tokio::test]
async fn terrain_drowned_crosses_water_land_boundary_and_spider_climbs_vertical_wall() {
    // 1. Amphibious Drowned exits a water basin onto dry land to reach a player at night.
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 18_000;
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    // Recessed 1-deep water pool at x=2..=6, z=6..=10, y=-49 (surface at y=-48 dry shoreline at x=7).
    for x in 2..=6 {
        for z in 6..=10 {
            level.set_world_block(BlockPos::new(x, -49, z), water).await;
            level.set_world_block(BlockPos::new(x, -50, z), stone).await;
        }
    }
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(11.5, -48.0, 8.5), None, None, true);
    let drowned = level
        .spawn_mob(MobKind::Drowned, Vec3::new(4.5, -49.0, 8.5))
        .unwrap();
    tick_until_target(&mut level, drowned, 1).await;
    let drowned_nodes = level.mob_path(drowned).unwrap();
    assert!(
        drowned_nodes.iter().any(|p| p.x <= 6) && drowned_nodes.last().unwrap().x >= 10,
        "AmphibiousNodeEvaluator must plan across water/land shoreline: {drowned_nodes:?}"
    );
    let mut exited_water_tick = None;
    for tick in 1..=160 {
        level.tick().await;
        let pos = level.entity_position(drowned).unwrap();
        if pos.x >= 8.0 && pos.y >= -48.05 {
            exited_water_tick = Some(tick);
            break;
        }
    }
    assert!(
        exited_water_tick.is_some(),
        "Drowned must physically exit water onto dry land (pos={:?})",
        level.entity_position(drowned)
    );
    level.remove_entity(drowned);

    // 2. Spider climbs a 3-block vertical stone wall (y=-48..-46) to reach a perched player at y=-45.
    for z in 1..=5 {
        for y in -48..=-46 {
            level.set_world_block(BlockPos::new(8, y, z), stone).await;
            level.set_world_block(BlockPos::new(9, y, z), stone).await;
        }
    }
    level.set_entity_transform(1, Vec3::new(9.5, -45.0, 3.5), None, None, true);
    let spider = level
        .spawn_mob(MobKind::Spider, Vec3::new(5.5, -48.0, 3.5))
        .unwrap();
    tick_until_target(&mut level, spider, 1).await;
    let mut saw_climb_vy = false;
    let mut climbed_wall_tick = None;
    for tick in 1..=140 {
        level.tick().await;
        let vel = level.entity_velocity(spider).unwrap();
        let pos = level.entity_position(spider).unwrap();
        if vel.y >= 0.15 {
            saw_climb_vy = true;
        }
        if pos.y >= -45.15 && pos.x >= 7.5 {
            climbed_wall_tick = Some(tick);
            break;
        }
    }
    assert!(
        saw_climb_vy,
        "Spider must apply vertical climb velocity along wall face"
    );
    assert!(
        climbed_wall_tick.is_some(),
        "Spider must climb physically onto top of 3-block wall (pos={:?})",
        level.entity_position(spider)
    );
}

#[tokio::test]
async fn terrain_flying_mob_and_body_rotation_and_smooth_swimming_controls() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level.ai_budget.max_stroll_starts = 0;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 18_000;
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();

    // 1. BodyRotationControl: stationary pig looked 90 deg east waits 10 ticks then aligns body_yaw
    //    to head_yaw, and snaps body_yaw to tf.yaw as soon as movement resumes.
    level.set_entity_transform(1, Vec3::new(5.0, -47.0, 8.5), None, None, false);
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:carrot", 1).unwrap());
        })
        .unwrap();
    let pig = level
        .spawn_mob(MobKind::Pig, Vec3::new(3.5, -48.0, 8.5))
        .unwrap();
    level.tick().await;
    let ctrl_t1 = level.mob_controls(pig).unwrap();
    assert!(
        (ctrl_t1.head_yaw + 90.0).abs() < 1.0,
        "head should face east: {}",
        ctrl_t1.head_yaw
    );
    assert!(
        (ctrl_t1.body_yaw + 15.0).abs() < 1.5,
        "BodyRotationControl must clamp body within 75 deg of head on tick 1: {}",
        ctrl_t1.body_yaw
    );
    // Tick 1 set head_stable_time = 0. Ticks 2..=11 hold body_yaw for the 10-tick delay.
    for _ in 0..10 {
        level.tick().await;
    }
    let ctrl_t11 = level.mob_controls(pig).unwrap();
    assert!(
        (ctrl_t11.body_yaw + 15.0).abs() < 1.5,
        "BodyRotationControl must hold body during 10-tick delay: {}",
        ctrl_t11.body_yaw
    );
    // Ticks 12..=21 complete the 10-tick linear alignment to head_yaw (-90 deg).
    for _ in 0..10 {
        level.tick().await;
    }
    let ctrl_t21 = level.mob_controls(pig).unwrap();
    assert!(
        (ctrl_t21.body_yaw + 90.0).abs() < 2.0,
        "BodyRotationControl must align body_yaw to head_yaw after 10 alignment ticks: {}",
        ctrl_t21.body_yaw
    );
    // Move tempter 5 blocks north so pig begins walking -> body_yaw snaps to movement tf.yaw!
    level.set_entity_transform(1, Vec3::new(3.5, -48.0, 3.5), None, None, true);
    for _ in 0..6 {
        level.tick().await;
    }
    let tf_move = level.entity_transform(pig).unwrap();
    let ctrl_move = level.mob_controls(pig).unwrap();
    assert_eq!(ctrl_move.body_control.head_stable_time, 0);
    assert!(
        (ctrl_move.body_yaw - tf_move.yaw).abs() < 1.0,
        "moving mob must snap body_yaw to movement yaw: body={}, yaw={}",
        ctrl_move.body_yaw,
        tf_move.yaw
    );
    level.remove_entity(pig);

    // 2. FlyingMoveControl + FlyNodeEvaluator: Blaze acquires target then detours around a solid
    //    mid-air pillar obstacle placed across its flight corridor.
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory.set(36, ItemStack::empty());
        })
        .unwrap();
    level.set_entity_transform(1, Vec3::new(11.5, -46.0, 8.5), None, None, false);
    let blaze = level
        .spawn_mob(MobKind::Blaze, Vec3::new(4.5, -46.0, 8.5))
        .unwrap();
    tick_until_target(&mut level, blaze, 1).await;
    for y in -48..=-44 {
        for z in 7..=9 {
            level.set_world_block(BlockPos::new(7, y, z), stone).await;
        }
    }
    // Capture the detour while steering. Reacquiring sight stops navigation for the volley.
    for _ in 0..25 {
        level.tick().await;
        if !level.mob_path(blaze).unwrap().is_empty()
            && level.mob_controls(blaze).unwrap().no_gravity
        {
            break;
        }
    }
    let blaze_path = level.mob_path(blaze).unwrap();
    assert!(
        !blaze_path.is_empty()
            && blaze_path
                .iter()
                .all(|p| !(p.x == 7 && (-48..=-44).contains(&p.y) && (7..=9).contains(&p.z))),
        "Blaze FlyNodeEvaluator must route cleanly around solid pillar: {blaze_path:?}"
    );
    let blaze_ctrl = level.mob_controls(blaze).unwrap();
    assert!(
        blaze_ctrl.no_gravity,
        "FlyingMoveControl must engage no_gravity while steering in air"
    );
    level.remove_entity(blaze);

    // 3. SmoothSwimmingMoveControl: Dolphin in water receives +0.005 buoyancy impulse.
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    for x in 10..=14 {
        for z in 11..=15 {
            for y in -48..=-45 {
                level.set_world_block(BlockPos::new(x, y, z), water).await;
            }
        }
    }
    let dolphin_kind = MobKind::by_name("minecraft:dolphin").unwrap();
    let dolphin = level
        .spawn_mob(dolphin_kind, Vec3::new(12.5, -47.0, 13.5))
        .unwrap();
    level.tick().await;
    let dolphin_vel = level.entity_velocity(dolphin).unwrap();
    assert!(
        (dolphin_vel.y - (0.005 * 0.9 - 0.005)).abs() < 1e-6,
        "Dolphin travel applies drag and idle sinking after buoyancy {dolphin_vel:?}"
    );
}

#[tokio::test]
async fn ai_budget_default_matches_unlimited_under_normal_density() {
    async fn run_scenario(
        budget: zcraft::server::level::AiBudget,
    ) -> (Vec<Vec<BlockPos>>, Vec<Vec3>, Vec<Option<usize>>, usize) {
        let (mut level, handle) = make_level();
        level.ai_budget = budget;
        let _rx = join(&mut level, &handle, 1, "Target").await;
        // Stroll samples can cross the chunk boundary before target acquisition.
        for x in -1..=1 {
            for z in -1..=1 {
                level
                    .chunks
                    .encode_chunk_cached(ChunkPos::new(x, z))
                    .await
                    .unwrap();
            }
        }
        level
            .chunks
            .encode_chunk_cached(ChunkPos::ZERO)
            .await
            .unwrap();
        level.day_time = 18_000;
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        for y in -48..=-47 {
            for z in 7..=9 {
                level.set_world_block(BlockPos::new(7, y, z), stone).await;
            }
        }
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(12.5, -48.0, 8.5), None, None, true);

        let zombies: Vec<_> = (0..6)
            .map(|i| {
                level
                    .spawn_mob(MobKind::Zombie, Vec3::new(2.5, -48.0, 5.5 + f64::from(i)))
                    .unwrap()
            })
            .collect();
        let mut first_paths = vec![Vec::new(); zombies.len()];
        let mut arrivals = vec![None; zombies.len()];
        let mut total_deferred = 0usize;
        for tick in 1..=80 {
            level.tick().await;
            total_deferred += level.ai_work().paths_deferred;
            for (idx, &z) in zombies.iter().enumerate() {
                if first_paths[idx].is_empty()
                    && let Some(p) = level.mob_path(z)
                    && !p.is_empty()
                {
                    first_paths[idx] = p;
                }
                if arrivals[idx].is_none()
                    && level.entity_position(z).is_some_and(|pos| pos.x >= 9.0)
                {
                    arrivals[idx] = Some(tick);
                }
            }
        }
        let final_positions = zombies
            .iter()
            .map(|&z| level.entity_position(z).unwrap())
            .collect();
        (first_paths, final_positions, arrivals, total_deferred)
    }

    let (unlimited_paths, unlimited_pos, unlimited_arr, unlimited_def) =
        run_scenario(zcraft::server::level::AiBudget::UNLIMITED).await;
    let (default_paths, default_pos, default_arr, default_def) =
        run_scenario(zcraft::server::level::AiBudget::default()).await;

    assert_eq!(unlimited_def, 0);
    assert_eq!(
        default_def, 0,
        "default AiBudget must not defer normal-density mob groups"
    );
    assert_eq!(
        default_paths, unlimited_paths,
        "default AiBudget must produce identical paths to UNLIMITED"
    );
    assert_eq!(
        default_pos, unlimited_pos,
        "default AiBudget must produce identical positions to UNLIMITED"
    );
    assert_eq!(
        default_arr, unlimited_arr,
        "default AiBudget must produce identical arrival ticks to UNLIMITED"
    );
}

#[tokio::test]
async fn ai_budget_drops_stale_queued_requests_on_target_invalidation_and_switch() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Target").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 18_000;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(13.5, -48.0, 8.5), None, None, true);

    let z_invalidated = level
        .spawn_mob(MobKind::Zombie, Vec3::new(2.5, -48.0, 6.5))
        .unwrap();
    let z_switched = level
        .spawn_mob(MobKind::Zombie, Vec3::new(2.5, -48.0, 10.5))
        .unwrap();

    // Exhaust budget so both zombies acquire Player 1 and enter the deferred queue.
    level.ai_budget.max_path_searches = 0;
    tick_until_target(&mut level, z_invalidated, 1).await;
    tick_until_target(&mut level, z_switched, 1).await;
    tick_until_goal(&mut level, z_invalidated, MobGoal::MeleeChase).await;
    tick_until_goal(&mut level, z_switched, MobGoal::MeleeChase).await;
    level.tick().await;
    assert_eq!(level.ai_work().paths_deferred, 2);

    // Target 1 becomes invalid (Creative) while both are queued!
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    // Spawn a Villager closer to `z_switched` so it acquires a new target key while queued.
    let villager = level
        .spawn_mob(MobKind::Villager, Vec3::new(10.5, -48.0, 10.5))
        .unwrap();
    level.tick().await;
    assert!(
        level.ai_work().paths_dropped_stale >= 2,
        "invalidating target while queued must drop stale reservations immediately: {:?}",
        level.ai_work()
    );
    assert!(
        level.mob_path(z_invalidated).unwrap().is_empty(),
        "invalidated queued zombie must never execute a stale path"
    );

    // Open budget to 1 and confirm `z_switched` cleanly paths to the new villager target.
    level.ai_budget.max_path_searches = 1;
    tick_until_target(&mut level, z_switched, villager).await;
    tick_until_goal(&mut level, z_switched, MobGoal::MeleeChase).await;
    let path = level.mob_path(z_switched).unwrap();
    assert!(
        !path.is_empty() && path.last().unwrap().z >= 9,
        "switched zombie must compute fresh path to new villager target: {path:?}"
    );
}

#[tokio::test]
async fn ai_budget_prevents_cross_dimension_starvation_between_overworld_and_nether() {
    use zcraft::server::config::EntityActivationConfig;
    use zcraft::server::level::{DimensionRuntime, DimensionWorld};
    use zcraft::world::{ChunkManager, DIM_THE_NETHER, DimensionTypeDef, SuperflatGenerator};

    let (mut level, handle) = make_level();
    level.register_dimension(DimensionWorld {
        id: DIM_THE_NETHER.to_owned(),
        dimension_type: DimensionTypeDef::nether_default(),
        dimension_type_id: 3,
        sea_level: 31,
        is_flat: true,
        spawn_pos: Vec3::new(8.5, 64.0, 8.5),
        chunks: Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        ))),
        entity_activation: EntityActivationConfig::default(),
        chunk_unload_delay_secs: 60,
        runtime: DimensionRuntime::default(),
    });
    let _rx1 = join(&mut level, &handle, 1, "OverworldPlayer").await;
    let _rx2 = join(&mut level, &handle, 2, "NetherPlayer").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .dimensions
        .get(DIM_THE_NETHER)
        .unwrap()
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    // Build a flat stone platform in the Nether at y=63 so Nether mobs stand and path cleanly.
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    {
        let nether_chunk = level
            .dimensions
            .get(DIM_THE_NETHER)
            .unwrap()
            .chunks
            .get_or_load_chunk(ChunkPos::ZERO)
            .await
            .unwrap();
        let mut guard = nether_chunk.write().unwrap();
        for x in 0..16 {
            for z in 0..16 {
                guard.set_block(x, 63, z, stone);
                for y in 64..68 {
                    guard.set_block(x, y, z, 0);
                }
            }
        }
    }
    level.day_time = 18_000;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(13.5, -48.0, 8.5), None, None, true);
    assert!(level.set_entity_dimension(2, DIM_THE_NETHER));
    level
        .with_player_mut(2, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(2, Vec3::new(13.5, 64.0, 8.5), None, None, true);

    // Spawn 12 Overworld zombies first, then 1 Nether zombie.
    let ow_zombies: Vec<_> = (0..12)
        .map(|i| {
            level
                .spawn_mob(
                    MobKind::Zombie,
                    Vec3::new(2.5, -48.0, 2.5 + f64::from(i % 10)),
                )
                .unwrap()
        })
        .collect();
    let nether_zombie = level
        .spawn_mob_in(DIM_THE_NETHER, MobKind::Zombie, Vec3::new(2.5, 64.0, 8.5))
        .unwrap();

    // Queue all 13 zombies under an exhausted path budget.
    level.ai_budget.max_path_searches = 0;
    for &z in &ow_zombies {
        tick_until_target(&mut level, z, 1).await;
        tick_until_goal(&mut level, z, MobGoal::MeleeChase).await;
    }
    tick_until_target(&mut level, nether_zombie, 2).await;
    tick_until_goal(&mut level, nether_zombie, MobGoal::MeleeChase).await;
    level.tick().await;
    assert_eq!(level.ai_work().paths_deferred, 13);

    // Open budget to 2 searches/tick: round-robin admission must serve 1 Overworld AND the 1 Nether
    // zombie on the VERY FIRST tick instead of letting the 12 Overworld mobs starve the Nether!
    level.ai_budget.max_path_searches = 2;
    level.tick().await;
    assert_eq!(level.ai_work().path_searches, 2);
    assert!(
        !level.mob_path(nether_zombie).unwrap().is_empty(),
        "Nether mob must be admitted on tick 1 via cross-dimension round-robin without starving behind 12 Overworld mobs"
    );
    let ow_pathed = ow_zombies
        .iter()
        .filter(|&&z| !level.mob_path(z).unwrap().is_empty())
        .count();
    assert_eq!(ow_pathed, 1);
}

#[tokio::test]
async fn brain_paths_wait_for_budget_then_apply_speed_after_navigation_and_stop_on_refresh() {
    use zcraft::entity::{BrainPositionTarget, BrainWalkTarget};
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Observer").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 6000;
    let id = level
        .spawn_mob(MobKind::Villager, Vec3::new(3.5, -48., 8.5))
        .unwrap();
    let walk = |x| {
        MemoryValue::WalkTarget(BrainWalkTarget {
            target: BrainPositionTarget::Block(BlockPos::new(x, -48, 8)),
            speed_modifier: 0.45,
            close_enough_dist: 0,
        })
    };
    level.ai_budget.max_path_searches = 0;
    for x in [10, 12] {
        assert!(level.set_mob_brain_memory(id, MemoryModuleType::WalkTarget, walk(x)));
        level.tick().await;
        assert!(level.mob_path(id).unwrap().is_empty());
        assert_eq!(level.ai_work().path_searches, 0);
        assert_eq!(level.ai_work().paths_deferred, 1);
        assert_eq!(
            level.mob_brain_memory(id, MemoryModuleType::WalkTarget),
            Some(walk(x))
        );
    }
    assert_eq!(level.ai_work().paths_dropped_stale, 1);
    level.ai_budget.max_path_searches = 1;
    level.tick().await;
    assert_eq!(level.ai_work().path_searches, 1);
    assert_eq!(level.mob_path(id).unwrap().last().unwrap().x, 12);
    assert_eq!(
        level.mob_controls(id).unwrap().move_control.speed_modifier,
        1.
    );
    level.tick().await;
    assert_eq!(
        level.mob_controls(id).unwrap().move_control.speed_modifier,
        0.45_f32 as f64
    );
    assert!(level.set_mob_baby(id, true));
    assert!(level.mob_path(id).unwrap().is_empty());
    assert!(!level.set_mob_brain_memory(id, MemoryModuleType::Home, MemoryValue::Bool(true)));
}

#[tokio::test]
async fn tongue_probe_waits_for_budget_without_blacklisting_prey() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Observer").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let frog = level
        .spawn_mob(
            MobKind::by_name("minecraft:frog").unwrap(),
            Vec3::new(5.5, -48., 8.5),
        )
        .unwrap();
    let slime = level
        .spawn_mob(
            MobKind::by_name("minecraft:slime").unwrap(),
            Vec3::new(7.5, -48., 8.5),
        )
        .unwrap();
    assert!(level.set_mob_no_ai(slime, true));
    assert!(level.set_mob_brain_memory(
        frog,
        MemoryModuleType::AttackTarget,
        MemoryValue::Entity(slime)
    ));
    level.ai_budget.max_path_searches = 0;
    for _ in 0..4 {
        level.tick().await;
        assert_eq!(level.ai_work().path_searches, 0);
        assert_eq!(level.mob_brain_activity(frog), Some(Activity::Tongue));
        assert_eq!(
            level.mob_brain_memory(frog, MemoryModuleType::UnreachableTongueTargets),
            None
        );
        assert_eq!(level.mob_frog_tongue_target(frog), Some(None));
    }
    assert_eq!(level.ai_work().paths_deferred, 1);
    level.ai_budget.max_path_searches = 1;
    for _ in 0..20 {
        level.tick().await;
        assert!(level.ai_work().path_searches <= 1);
        if level.mob_frog_tongue_target(frog) == Some(Some(slime)) {
            return;
        }
    }
    panic!("frog failed to resume after path admission");
}

#[tokio::test]
async fn a4_float_runs_alongside_movement_and_stops_on_land() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Observer").await;
    level.day_time = 18000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    // Keep the landing above the pool even after scheduled water updates.
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    level.set_world_block(BlockPos::new(3, -45, 8), stone).await;
    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(8, y, 8), water).await;
    }
    for name in [
        "cow",
        "pig",
        "chicken",
        "sheep",
        "mooshroom",
        "creeper",
        "skeleton",
        "zombie",
    ] {
        let start = Vec3::new(8.5, -47.5, 8.5);
        let id = level
            .spawn_mob(MobKind::by_name(name).unwrap(), start)
            .unwrap();
        let floats = !matches!(name, "skeleton" | "zombie");
        let mut jumped = false;
        for _ in 0..6 {
            level.tick().await;
            assert_eq!(
                level.mob_is_goal_running(id, MobGoal::Float),
                floats,
                "{name}"
            );
            // Stroll is random. Float must leave MOVE available on every tick.
            assert_eq!(
                level.mob_disabled_goal_flags(id).unwrap() & zcraft::entity::ai::GOAL_MOVE,
                0
            );
            jumped |= level.mob_move_intent(id).unwrap().jump;
        }
        assert_eq!(jumped, floats, "{name}");
        if floats {
            assert!(level.entity_position(id).unwrap().y > start.y, "{name}");
            let moving = level.mob_is_goal_running(id, MobGoal::RandomStroll);
            assert!(level.remove_mob_goal(id, MobGoal::Float));
            assert!(!level.mob_move_intent(id).unwrap().jump);
            assert_eq!(level.mob_is_goal_running(id, MobGoal::RandomStroll), moving);
            level.tick().await;
            assert!(!level.mob_is_goal_running(id, MobGoal::Float), "{name}");
            assert!(level.restore_mob_goals(id));
            for _ in 0..2 {
                level.tick().await;
            }
            assert!(level.mob_is_goal_running(id, MobGoal::Float));
            level.set_entity_transform(id, Vec3::new(3.5, -44., 8.5), None, None, true);
            for _ in 0..2 {
                level.tick().await;
            }
            assert!(!level.mob_is_goal_running(id, MobGoal::Float), "{name}");
        }
        level.remove_entity(id);
    }
}

#[tokio::test]
async fn mooshroom_inherits_wheat_temptation_and_panic() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Farmer").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48., 8.5), None, None, true);
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:wheat", 1).unwrap())
        })
        .unwrap();
    let mob = level
        .spawn_mob(
            MobKind::by_name("mooshroom").unwrap(),
            Vec3::new(3.5, -48., 8.5),
        )
        .unwrap();
    level.tick().await;
    assert!(level.mob_is_goal_running(mob, MobGoal::TemptFood));
    assert!(level.hurt(mob, Some(1), DamageKind::Melee, 1.));
    for _ in 0..20 {
        level.tick().await;
        if level.mob_is_goal_running(mob, MobGoal::Panic) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(mob, MobGoal::Panic));
    assert!(!level.mob_is_goal_running(mob, MobGoal::TemptFood));
}

#[tokio::test]
async fn mooshroom_shearing_converts_to_cow_and_drops_mushrooms() {
    for baby in [false, true] {
        let (mut level, handle) = make_level();
        level.ai_budget.max_stroll_starts = 0;
        let _rx = join(&mut level, &handle, 1, "Farmer").await;
        level
            .chunks
            .encode_chunk_cached(ChunkPos::ZERO)
            .await
            .unwrap();
        level.set_entity_transform(1, Vec3::new(7.5, -48., 8.5), None, None, true);
        level
            .with_player_mut(1, |p| {
                p.inventory
                    .set(36, ItemStack::from_name("minecraft:shears", 1).unwrap())
            })
            .unwrap();
        let mooshroom = MobKind::by_name("mooshroom").unwrap();
        let pos = Vec3::new(5.5, -48., 8.5);
        let id = if baby {
            level
                .spawn_baby_mob(zcraft::world::DIM_OVERWORLD, mooshroom, pos)
                .unwrap()
        } else {
            level.spawn_mob(mooshroom, pos).unwrap()
        };
        handle.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
        level.tick().await;
        let mushroom = GameRegistries::global()
            .item_id("minecraft:red_mushroom")
            .unwrap();
        if baby {
            assert_eq!(level.mob_kind(id), Some(mooshroom));
            assert_eq!(
                level.count_item_entities(|item| item.stack.item_id == mushroom),
                0
            );
            continue;
        }
        assert!(!level.has_entity(id));
        let cows = level.find_mobs_by_kind(MobKind::Cow);
        assert_eq!(cows.len(), 1);
        assert_eq!(level.entity_position(cows[0]), Some(pos));
        assert_eq!(level.mob_target(cows[0]), Some(None));
        assert_eq!(
            level.count_item_entities(|item| item.stack.item_id == mushroom),
            5
        );
    }
}

#[tokio::test]
async fn follow_parent_does_not_claim_flags_and_yields_to_temptation() {
    use zcraft::entity::ai::{GOAL_MOVE, mob_goal_flags};
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Farmer").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    assert_eq!(
        mob_goal_flags(MobKind::Cow, MobGoal::FollowParent) & GOAL_MOVE,
        0
    );
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:wheat", 1).unwrap())
        })
        .unwrap();
    level.set_entity_transform(1, Vec3::new(3.5, -48., 2.5), None, None, true);
    let baby = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            MobKind::Cow,
            Vec3::new(3.5, -48., 8.5),
        )
        .unwrap();
    let parent = level
        .spawn_mob(MobKind::Cow, Vec3::new(10.5, -48., 8.5))
        .unwrap();
    level.set_mob_no_ai(parent, true);
    level.ai_budget.max_stroll_starts = 0;
    level.ai_budget.max_path_searches = 4;
    level.tick().await;
    assert!(level.mob_is_goal_running(baby, MobGoal::TemptFood));
    assert!(level.mob_is_goal_running(baby, MobGoal::FollowParent));
    let before = level.entity_position(baby).unwrap();
    for _ in 0..20 {
        level.tick().await;
    }
    let after = level.entity_position(baby).unwrap();
    assert!(
        (before.z - after.z) > 0.5 && (after.x - before.x) < 0.5,
        "temptation must drive movement toward the player instead of the parent: {before:?} -> {after:?}"
    );
}

#[tokio::test]
async fn a4_babies_follow_adults_with_budgeted_paths() {
    for name in ["cow", "mooshroom", "pig", "sheep", "chicken"] {
        let (mut level, handle) = make_level();
        let _rx = join(&mut level, &handle, 1, "Observer").await;
        level
            .chunks
            .encode_chunk_cached(ChunkPos::ZERO)
            .await
            .unwrap();
        level.ai_budget.max_stroll_starts = 0;
        level.ai_budget.max_path_searches = 0;
        let kind = MobKind::by_name(name).unwrap();
        let baby = level
            .spawn_baby_mob(
                zcraft::world::DIM_OVERWORLD,
                kind,
                Vec3::new(3.5, -48., 8.5),
            )
            .unwrap();
        let adult = level.spawn_mob(kind, Vec3::new(10.5, -48., 8.5)).unwrap();
        level.set_mob_no_ai(adult, true);
        let other = level
            .spawn_mob(
                if kind == MobKind::Cow {
                    MobKind::Pig
                } else {
                    MobKind::Cow
                },
                Vec3::new(3.5, -48., 6.5),
            )
            .unwrap();
        level.set_mob_no_ai(other, true);
        level.tick().await;
        assert!(
            level.mob_is_goal_running(baby, MobGoal::FollowParent),
            "{name}"
        );
        assert_eq!(level.ai_work().paths_deferred, 1, "{name}");
        assert!(level.mob_path(baby).unwrap().is_empty());
        level.ai_budget.max_path_searches = 1;
        for _ in 0..2 {
            level.tick().await;
        }
        let path = level.mob_path(baby).unwrap();
        assert!(path.last().is_some_and(|p| p.x >= 9), "{name} {path:?}");
        for _ in 0..100 {
            level.tick().await;
            if !level.mob_is_goal_running(baby, MobGoal::FollowParent) {
                break;
            }
        }
        let pos = level.entity_position(baby).unwrap();
        assert!(
            pos.distance_squared(level.entity_position(adult).unwrap()) < 9.,
            "{name} {pos:?}"
        );
        assert!(!level.mob_is_goal_running(baby, MobGoal::FollowParent));
        assert!(level.mob_path(baby).unwrap().is_empty());
    }
}

#[tokio::test]
async fn follow_parent_checks_nearest_before_distance_and_keeps_its_target() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Observer").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.ai_budget.max_path_searches = 0;
    level.ai_budget.max_stroll_starts = 0;
    let baby = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            MobKind::Cow,
            Vec3::new(3.5, -48., 8.5),
        )
        .unwrap();
    let near_pos = Vec3::new(3.5, -48., 6.5);
    let near = level.spawn_mob(MobKind::Cow, near_pos).unwrap();
    let far = level
        .spawn_mob(MobKind::Cow, Vec3::new(11.5, -48., 8.5))
        .unwrap();
    for id in [near, far] {
        level.set_mob_no_ai(id, true);
    }
    level.tick().await;
    assert!(!level.mob_is_goal_running(baby, MobGoal::FollowParent));
    level.set_entity_transform(near, Vec3::new(15.5, -48., 1.5), None, None, true);
    for _ in 0..2 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(baby, MobGoal::FollowParent));
    level.set_entity_transform(near, near_pos, None, None, true);
    for _ in 0..2 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(baby, MobGoal::FollowParent));
    assert_eq!(level.ai_work().paths_deferred, 1);
    assert!(level.remove_entity(far));
    level.ai_budget.max_path_searches = 1;
    let mut dropped = 0;
    for _ in 0..2 {
        level.tick().await;
        dropped += level.ai_work().paths_dropped_stale;
        assert_eq!(level.ai_work().path_searches, 0);
    }
    assert_eq!(dropped, 1);
    assert!(!level.mob_is_goal_running(baby, MobGoal::FollowParent));
    level.set_entity_transform(near, Vec3::new(10.5, -48., 8.5), None, None, true);
    for _ in 0..2 {
        level.tick().await;
    }
    assert!(!level.mob_path(baby).unwrap().is_empty());
    assert!(level.remove_mob_goal(baby, MobGoal::FollowParent));
    assert!(level.mob_path(baby).unwrap().is_empty());
    assert!(!level.mob_is_goal_running(baby, MobGoal::FollowParent));
}

#[tokio::test]
async fn a4_look_goals_track_and_release_players() {
    for name in [
        "pig",
        "sheep",
        "cow",
        "chicken",
        "mooshroom",
        "zombie",
        "creeper",
        "skeleton",
    ] {
        let (mut level, h) = make_level();
        let _rx = join(&mut level, &h, 1, "Observer").await;
        level
            .chunks
            .encode_chunk_cached(ChunkPos::ZERO)
            .await
            .unwrap();
        level.day_time = 18000;
        level
            .with_player_mut(1, |p| p.game_mode = zcraft::entity::GameMode::Creative)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(9.5, -48., 8.5), None, None, true);
        let id = level
            .spawn_mob(MobKind::by_name(name).unwrap(), Vec3::new(4.5, -48., 8.5))
            .unwrap();
        // Exercise the real shared selector stream while keeping the observer in range.
        level.remove_mob_goal(id, MobGoal::RandomStroll);
        for _ in 0..1500 {
            level.tick().await;
            if level.mob_is_goal_running(id, MobGoal::LookAtPlayer) {
                break;
            }
        }
        assert!(
            level.mob_is_goal_running(id, MobGoal::LookAtPlayer),
            "{name}"
        );
        assert_eq!(level.mob_controls(id).unwrap().look_control.wanted.x, 9.5);
        level.set_entity_transform(1, Vec3::new(14.5, -48., 8.5), None, None, true);
        for _ in 0..2 {
            level.tick().await;
        }
        assert!(
            !level.mob_is_goal_running(id, MobGoal::LookAtPlayer),
            "{name}"
        );
        for _ in 0..1500 {
            level.tick().await;
            if level.mob_is_goal_running(id, MobGoal::RandomLookAround) {
                break;
            }
        }
        assert!(
            level.mob_is_goal_running(id, MobGoal::RandomLookAround),
            "{name}"
        );
        assert!(!level.mob_is_goal_running(id, MobGoal::RandomStroll));
    }
}

#[tokio::test]
async fn sheep_regrow_wool_with_and_without_griefing() {
    for (enabled, removed) in [(true, false), (false, false), (true, true)] {
        let (mut level, h) = make_level();
        level.level_data.seed = (0..100000)
            .find(|&seed| {
                zcraft::world::noise::LegacyRandomSource::new(seed).next_u32_bounded(500) == 0
            })
            .unwrap();
        let mut rx = join(&mut level, &h, 1, "Farmer").await;
        level
            .chunks
            .encode_chunk_cached(ChunkPos::ZERO)
            .await
            .unwrap();
        level.level_data.mob_griefing = enabled;
        level.set_entity_transform(1, Vec3::new(7.5, -48., 8.5), None, None, true);
        level
            .with_player_mut(1, |p| {
                p.inventory
                    .set(36, ItemStack::from_name("minecraft:shears", 1).unwrap())
            })
            .unwrap();
        let id = level
            .spawn_mob(MobKind::Sheep, Vec3::new(5.5, -48., 8.5))
            .unwrap();
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
        let pos = BlockPos::new(5, -49, 8);
        let regs = GameRegistries::global();
        let grass = regs.block_state_id("minecraft:grass_block").unwrap();
        level.set_world_block(pos, grass).await;
        level.tick().await;
        assert!(level.mob_is_goal_running(id, MobGoal::EatBlock));
        assert_eq!(
            level.entity_to_nbt(id).unwrap().get_byte("Sheared"),
            Some(1)
        );
        let eat = zcraft::protocol::packets::encode_entity_event(id, 10);
        assert!(
            drain(&mut rx)
                .iter()
                .any(|p| p.id == ids::PLAY_CB_ENTITY_EVENT && p.body[..] == eat)
        );
        if removed {
            level
                .set_world_block(pos, regs.block_state_id("minecraft:dirt").unwrap())
                .await;
        }
        for _ in 0..32 {
            level.tick().await;
        }
        assert_eq!(
            level.entity_to_nbt(id).unwrap().get_byte("Sheared"),
            Some(1)
        );
        level.tick().await;
        let broken = zcraft::protocol::packets::encode_level_event(2001, pos, grass as i32, false);
        assert_eq!(
            drain(&mut rx)
                .iter()
                .filter(|p| p.id == ids::PLAY_CB_LEVEL_EVENT && p.body[..] == broken)
                .count(),
            usize::from(enabled && !removed)
        );
        assert_eq!(
            level.entity_to_nbt(id).unwrap().get_byte("Sheared") == Some(1),
            removed
        );
        assert_eq!(
            level.get_world_block(pos).await,
            if enabled {
                regs.block_state_id("minecraft:dirt").unwrap()
            } else {
                grass
            }
        );
    }
}

#[tokio::test]
async fn undead_target_only_land_baby_turtles() {
    for kind in [MobKind::Zombie, MobKind::Skeleton] {
        let (mut level, h) = make_level();
        let _rx = join(&mut level, &h, 1, "Observer").await;
        level
            .chunks
            .encode_chunk_cached(ChunkPos::ZERO)
            .await
            .unwrap();
        level.day_time = 18000;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.ai_budget.max_stroll_starts = 0;
        let turtle = MobKind::by_name("turtle").unwrap();
        let adult = level.spawn_mob(turtle, Vec3::new(6.5, -48., 5.5)).unwrap();
        let baby = level
            .spawn_baby_mob(
                zcraft::world::DIM_OVERWORLD,
                turtle,
                Vec3::new(10.5, -48., 8.5),
            )
            .unwrap();
        for id in [adult, baby] {
            level.set_mob_no_ai(id, true);
        }
        let water = GameRegistries::global()
            .block_state_id("minecraft:water")
            .unwrap();
        level
            .set_world_block(BlockPos::new(10, -48, 8), water)
            .await;
        let hunter = level.spawn_mob(kind, Vec3::new(3.5, -48., 8.5)).unwrap();
        for _ in 0..16 {
            level.tick().await;
            assert_eq!(level.mob_target(hunter), Some(None), "{kind:?}");
        }
        level.set_entity_transform(baby, Vec3::new(2.5, -48., 2.5), None, None, true);
        tick_until_target(&mut level, hunter, baby).await;
    }
}

#[tokio::test]
async fn skeleton_seeks_shade_and_avoids_wolves() {
    use zcraft::entity::AvoidSpecies;
    let (mut level, h) = make_level();
    let _rx = join(&mut level, &h, 1, "Observer").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.day_time = 6000;
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for x in 9..15 {
        for z in 2..14 {
            level.set_world_block(BlockPos::new(x, -44, z), stone).await;
        }
    }
    let id = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(5.5, -48., 8.5))
        .unwrap();
    level.remove_mob_goal(id, MobGoal::RandomStroll);
    // Both sunlight ignition and shelter selection use random gates.
    for _ in 0..240 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::FleeSun) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(id, MobGoal::RestrictSun));
    assert!(level.mob_is_goal_running(id, MobGoal::FleeSun));
    assert!(!level.mob_path(id).unwrap().is_empty());
    level.day_time = 18000;
    level.remove_mob_goal(id, MobGoal::FleeSun);
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(3.5, -48., 8.5))
        .unwrap();
    level.set_mob_no_ai(wolf, true);
    for _ in 0..120 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::AvoidEntity(AvoidSpecies::Wolf)) {
            break;
        }
    }
    assert!(!level.mob_is_goal_running(id, MobGoal::RestrictSun));
    assert!(level.mob_is_goal_running(id, MobGoal::AvoidEntity(AvoidSpecies::Wolf)));
}

async fn zombie_scene(name: &str) -> (ServerLevel, OutboundReceiver) {
    let (mut level, h) = make_level();
    let rx = join(&mut level, &h, 1, name).await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 18_000;
    (level, rx)
}

fn respawn_zombie(level: &mut ServerLevel, id: i32, can_break_doors: bool) -> i32 {
    use zcraft::nbt::NbtTag;
    let mut tag = level.entity_to_nbt(id).unwrap();
    level.remove_entity(id);
    tag.insert("CanBreakDoors", NbtTag::Byte(i8::from(can_break_doors)));
    assert!(level.spawn_entity_from_nbt(id, &tag));
    assert_eq!(
        level.entity_to_nbt(id).unwrap().get_byte("CanBreakDoors"),
        Some(i8::from(can_break_doors))
    );
    id
}

#[tokio::test]
async fn zombie_door_progress_requires_hard_and_permission() {
    // (difficulty, CanBreakDoors, mobGriefing, configured difficulties) -> door broken
    let cases = [
        (3, true, true, None, true),
        (2, true, true, None, false),
        (3, false, true, None, false),
        (3, true, false, None, false),
        (2, true, true, Some(vec![2]), true),
    ];
    for (difficulty, can_break, griefing, configured, breaks) in cases {
        let (mut level, mut rx) = zombie_scene("Survivor").await;
        level.level_data.difficulty = difficulty;
        level.level_data.mob_griefing = griefing;
        level
            .dimensions
            .get_mut(zcraft::world::DIM_OVERWORLD)
            .unwrap()
            .runtime
            .zombie_door_breaking_difficulties = configured.clone();
        let regs = GameRegistries::global();
        let states = BlockStateTable::global();
        let stone = regs.block_state_id("minecraft:stone").unwrap();
        let door_lower = states
            .state_id(
                "minecraft:oak_door",
                &[
                    ("facing".into(), "east".into()),
                    ("half".into(), "lower".into()),
                ],
            )
            .unwrap();
        let door_upper = states
            .state_id(
                "minecraft:oak_door",
                &[
                    ("facing".into(), "east".into()),
                    ("half".into(), "upper".into()),
                ],
            )
            .unwrap();
        let door = BlockPos::new(6, -48, 8);
        // Without door-aware paths the zombie must stay boxed in beside the door.
        for y in -48..-45 {
            for z in 7..10 {
                level.set_world_block(BlockPos::new(6, y, z), stone).await;
            }
            for (x, z) in [(4, 8), (5, 7), (5, 9)] {
                level.set_world_block(BlockPos::new(x, y, z), stone).await;
            }
        }
        level.set_world_block(door, door_lower).await;
        level
            .set_world_block(door.offset(0, 1, 0), door_upper)
            .await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(9.5, -48., 8.5), None, None, true);
        let spawned = level
            .spawn_mob(MobKind::Zombie, Vec3::new(5.5, -48., 8.5))
            .unwrap();
        let zombie = respawn_zombie(&mut level, spawned, can_break);
        assert!(level.hurt(zombie, Some(1), DamageKind::Melee, 1.0));
        tick_until_target(&mut level, zombie, 1).await;
        let mut started = None;
        for tick in 0..40 {
            level.tick().await;
            if level.mob_is_goal_running(zombie, MobGoal::BreakDoor) {
                started = Some(tick);
                break;
            }
        }
        let label = format!("{difficulty} {can_break} {griefing} {configured:?}");
        assert_eq!(started.is_some(), breaks, "{label}");
        drain(&mut rx);
        let mut progress = 0;
        let mut broken_after = None;
        if breaks {
            for tick in 1..=260 {
                level.tick().await;
                progress += drain(&mut rx)
                    .iter()
                    .filter(|p| p.id == ids::PLAY_CB_BLOCK_DESTRUCTION)
                    .count();
                if level.get_world_block(door).await == 0 {
                    broken_after = Some(tick);
                    break;
                }
            }
            assert!(broken_after.is_some(), "{label}");
            assert!(broken_after.unwrap() >= 200, "{label}: {broken_after:?}");
            assert_eq!(level.get_world_block(door).await, 0, "{label}");
            assert!(progress >= 10, "{label}: {progress}");
        } else {
            for _ in 0..240 {
                level.tick().await;
                progress += drain(&mut rx)
                    .iter()
                    .filter(|p| p.id == ids::PLAY_CB_BLOCK_DESTRUCTION)
                    .count();
            }
            assert_eq!(level.get_world_block(door).await, door_lower, "{label}");
            assert_eq!(
                level.get_world_block(door.offset(0, 1, 0)).await,
                door_upper,
                "{label}"
            );
            assert_eq!(progress, 0, "{label}");
            assert!(!level.mob_is_goal_running(zombie, MobGoal::BreakDoor));
        }
    }
}

#[tokio::test]
async fn zombie_egg_search_respects_world_rules() {
    // (mobGriefing, zombies-target-turtle-eggs) -> egg trampled
    for (griefing, rule, eats) in [
        (true, None, true),
        (false, None, false),
        (true, Some(false), false),
    ] {
        let (mut level, _rx) = zombie_scene("Observer").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.level_data.mob_griefing = griefing;
        level
            .dimensions
            .get_mut(zcraft::world::DIM_OVERWORLD)
            .unwrap()
            .runtime
            .zombies_target_turtle_eggs = rule;
        let egg_state = GameRegistries::global()
            .block_state_id("minecraft:turtle_egg")
            .unwrap();
        let egg = BlockPos::new(9, -48, 8);
        level.set_world_block(egg, egg_state).await;
        let zombie = level
            .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48., 8.5))
            .unwrap();
        let mut running = false;
        for _ in 0..4 {
            level.tick().await;
            running |= level.mob_is_goal_running(zombie, MobGoal::AttackTurtleEgg);
        }
        assert_eq!(running, eats, "{griefing} {rule:?}");
        for _ in 0..300 {
            level.tick().await;
            if level.get_world_block(egg).await == 0 {
                break;
            }
        }
        if eats {
            assert_eq!(level.get_world_block(egg).await, 0);
            let close = level
                .entity_position(zombie)
                .unwrap()
                .distance_squared(Vec3::new(9.5, -48., 8.5));
            assert!(close <= 1.14 * 1.14 + 0.1, "{close}");
        } else {
            assert_eq!(level.get_world_block(egg).await, egg_state);
            assert!(!level.mob_is_goal_running(zombie, MobGoal::AttackTurtleEgg));
        }
    }
}

#[tokio::test]
async fn zombie_switches_spear_and_melee() {
    let (mut level, _rx) = zombie_scene("Survivor").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(10.5, -48., 8.5), None, None, true);
    level.ai_budget.max_path_searches = 0;
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48., 8.5))
        .unwrap();
    assert!(level.set_mob_main_hand(
        zombie,
        ItemStack::from_name("minecraft:iron_spear", 1).unwrap()
    ));
    tick_until_target(&mut level, zombie, 1).await;
    for _ in 0..2 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(zombie, MobGoal::SpearUse));
    assert!(!level.mob_is_goal_running(zombie, MobGoal::MeleeChase));
    assert_eq!(level.mob_is_aggressive(zombie), Some(true));
    assert!(level.set_mob_main_hand(zombie, ItemStack::empty()));
    assert!(!level.mob_is_goal_running(zombie, MobGoal::SpearUse));
    assert_eq!(level.mob_is_aggressive(zombie), Some(false));
    assert!(level.mob_path(zombie).unwrap().is_empty());
    for _ in 0..2 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(zombie, MobGoal::SpearUse));
    assert!(level.mob_is_goal_running(zombie, MobGoal::MeleeChase));
    assert!(level.set_mob_main_hand(
        zombie,
        ItemStack::from_name("minecraft:iron_sword", 1).unwrap()
    ));
    for _ in 0..2 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(zombie, MobGoal::SpearUse));
}

#[tokio::test]
async fn zombie_visits_occupied_village_home_at_night() {
    let (mut level, _rx) = zombie_scene("Observer").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.ai_budget.max_stroll_starts = 0;
    let bed = BlockPos::new(20, -48, 8);
    let bed_state = GameRegistries::global()
        .block_state_id("minecraft:red_bed")
        .unwrap();
    level.set_world_block(bed, bed_state).await;
    // Keep the resident outside attack range during the entire walk.
    let villager = level
        .spawn_mob(MobKind::Villager, Vec3::new(54.5, -48., 2.5))
        .unwrap();
    level.set_mob_no_ai(villager, true);
    assert!(level.set_mob_brain_memory(
        villager,
        MemoryModuleType::Home,
        MemoryValue::GlobalPos(GlobalPos::new("minecraft:overworld", bed)),
    ));
    level.day_time = 6_000;
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48., 8.5))
        .unwrap();
    for _ in 0..4 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(zombie, MobGoal::MoveThroughVillage));
    }
    level.day_time = 18_000;
    let mut started = false;
    for _ in 0..20 {
        level.tick().await;
        if level.mob_is_goal_running(zombie, MobGoal::MoveThroughVillage) {
            started = true;
            break;
        }
    }
    assert!(started);
    assert!(!level.mob_is_goal_running(zombie, MobGoal::RandomStroll));
    let start = level.entity_position(zombie).unwrap().x;
    for _ in 0..40 {
        level.tick().await;
    }
    assert!(level.entity_position(zombie).unwrap().x > start + 1.);
    // Removing the bed prevents a fresh MoveThroughVillageGoal.canUse() from starting.
    level.set_world_block(bed, 0).await;
    let second = level
        .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48., 8.5))
        .unwrap();
    for _ in 0..10 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(second, MobGoal::MoveThroughVillage));
    }
}

#[tokio::test]
async fn creeper_igniters_persist_and_griefing_only_controls_blocks() {
    use zcraft::nbt::NbtTag;
    for (item, griefing) in [
        ("minecraft:flint_and_steel", false),
        ("minecraft:fire_charge", true),
    ] {
        let (mut level, h) = make_level();
        let _rx = join(&mut level, &h, 1, "Igniter").await;
        level
            .chunks
            .encode_chunk_cached(ChunkPos::ZERO)
            .await
            .unwrap();
        level.level_data.mob_griefing = griefing;
        level
            .with_player_mut(1, |p| {
                p.game_mode = GameMode::Survival;
                p.inventory.set(36, ItemStack::from_name(item, 1).unwrap());
            })
            .unwrap();
        let pos = Vec3::new(8.5, -48., 8.5);
        let id = level.spawn_mob(MobKind::Creeper, pos).unwrap();
        level.set_mob_no_ai(id, true);
        level.set_entity_transform(1, Vec3::new(2.5, -48., 1.5), None, None, true);
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
        level.tick().await;
        assert_eq!(
            level.entity_to_nbt(id).unwrap().get_byte("ignited"),
            Some(0)
        );
        level.set_entity_transform(1, Vec3::new(6.5, -48., 8.5), None, None, true);
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
        level.tick().await;
        let mut saved = level.entity_to_nbt(id).unwrap();
        assert_eq!(saved.get_byte("ignited"), Some(1));
        let stack = level
            .with_player(1, |p| p.inventory.get(36).clone())
            .unwrap();
        if griefing {
            assert!(stack.is_empty());
        } else {
            assert_eq!(stack.components().damage, Some(1));
        }
        saved.insert("Fuse", NbtTag::Short(3));
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &saved));
        let floor = BlockPos::new(8, -49, 8);
        for expected in 1..=2 {
            level.tick().await;
            assert_eq!(level.mob_creeper_state(id).unwrap().0, expected);
        }
        level.tick().await;
        assert!(!level.has_entity(id));
        assert_eq!(level.get_world_block(floor).await == 0, griefing);
        assert!(level.entity_health(1).unwrap_or(0.) < 20.);
    }
}

#[tokio::test]
async fn zombie_conversion_counts_eye_submersion_and_resumes_after_reload() {
    use zcraft::nbt::NbtTag;
    let (mut level, _rx) = zombie_scene("Observer").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    let pos = Vec3::new(8.5, -48., 8.5);
    let id = level
        .spawn_baby_mob(zcraft::world::DIM_OVERWORLD, MobKind::Zombie, pos)
        .unwrap();
    level.set_mob_main_hand(id, ItemStack::from_name("minecraft:iron_sword", 1).unwrap());
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(8, y, 8), water).await;
    }
    let mut tag = level.entity_to_nbt(id).unwrap();
    let mut equipment = zcraft::nbt::NbtCompound::new();
    equipment.insert(
        "head",
        NbtTag::Compound(
            ItemStack::from_name("minecraft:iron_helmet", 1)
                .unwrap()
                .to_nbt(),
        ),
    );
    tag.insert("equipment", NbtTag::Compound(equipment));
    tag.insert("InWaterTime", NbtTag::Int(599));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    level.tick().await;
    assert_eq!(
        level
            .entity_to_nbt(id)
            .unwrap()
            .get_int("DrownedConversionTime"),
        Some(300)
    );
    level.set_mob_no_ai(id, true);
    level.tick().await;
    assert_eq!(
        level
            .entity_to_nbt(id)
            .unwrap()
            .get_int("DrownedConversionTime"),
        Some(300)
    );
    level.set_mob_no_ai(id, false);
    level.set_entity_transform(id, Vec3::new(3.5, -48., 3.5), None, None, true);
    level.tick().await;
    let dry = level.entity_to_nbt(id).unwrap();
    assert_eq!(dry.get_int("InWaterTime"), Some(-1));
    assert_eq!(dry.get_int("DrownedConversionTime"), Some(-1));
    level.remove_entity(id);
    tag.insert("DrownedConversionTime", NbtTag::Int(1));
    assert!(level.spawn_entity_from_nbt(id, &tag));
    level.tick().await;
    assert_eq!(
        level
            .entity_to_nbt(id)
            .unwrap()
            .get_int("DrownedConversionTime"),
        Some(0)
    );
    level.tick().await;
    assert!(!level.has_entity(id));
    let drowned = level.find_mobs_by_kind(MobKind::Drowned);
    assert_eq!(drowned.len(), 1);
    let out = level.entity_to_nbt(drowned[0]).unwrap();
    assert_eq!(out.get_byte("IsBaby"), Some(1));
    assert_eq!(out.get("HandItems"), tag.get("HandItems"));
    assert_eq!(out.get("equipment"), tag.get("equipment"));
}

fn paper_ai_frames(snapshot: &str, args: &[&str]) -> Vec<serde_json::Value> {
    let frames: Vec<serde_json::Value> = serde_json::from_str(snapshot).unwrap();
    if let Some(jar) = std::env::var_os("ZCRAFT_PAPER_SERVER_JAR") {
        static SERVER: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = SERVER.lock().unwrap_or_else(|e| e.into_inner());
        let probe = std::process::Command::new("python3")
            .arg("tools/paper_a4.py")
            .arg(jar)
            .args(args)
            .output()
            .unwrap();
        assert!(
            probe.status.success(),
            "{}",
            String::from_utf8_lossy(&probe.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<Vec<serde_json::Value>>(&probe.stdout).unwrap(),
            frames
        );
    } else {
        assert!(
            std::env::var_os("ZCRAFT_REQUIRE_PAPER_SERVER").is_none(),
            "Missing ZCRAFT_PAPER_SERVER_JAR"
        );
    }
    frames
}

async fn a4_scene() -> (ServerLevel, OutboundReceiver) {
    a4_scene_with_seed(0).await
}

async fn a4_scene_with_seed(seed: i64) -> (ServerLevel, OutboundReceiver) {
    let (mut level, h) = make_level();
    level.level_data.seed = seed;
    let rx = join(&mut level, &h, 1, "Observer").await;
    level.level_data.mob_griefing = false;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(14., 80., 10.), None, None, true);
    let regs = GameRegistries::global();
    let dirt = regs.block_state_id("minecraft:dirt").unwrap();
    // Leave a full 16-block search radius around the skeleton on both servers.
    // Build the static floor before spawning mobs, without 2304 lighting updates.
    for cx in 0..=2 {
        for cz in -1..=1 {
            let chunk = level
                .chunks
                .get_or_load_chunk(ChunkPos::new(cx, cz))
                .await
                .unwrap();
            let mut floor = chunk.write().unwrap();
            for x in 0..16 {
                for z in 0..16 {
                    floor.set_block(x, 79, z, dirt);
                }
            }
        }
    }
    (level, rx)
}

#[tokio::test]
async fn a4_lifecycle_matches_dedicated_paper() {
    let dirt = GameRegistries::global()
        .block_state_id("minecraft:dirt")
        .unwrap();
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a4_server.json"), &[]);
    let (mut level, _rx) = a4_scene().await;
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    for x in 12..=14 {
        for y in 80..=83 {
            for z in 5..=7 {
                level.set_world_block(BlockPos::new(x, y, z), water).await;
            }
        }
    }
    let creeper = level
        .spawn_mob(MobKind::Creeper, Vec3::new(3.5, 80., 4.5))
        .unwrap();
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(13.5, 80., 6.5))
        .unwrap();
    let skeleton = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(22.5, 80., 6.5))
        .unwrap();
    let wolf_pos = Vec3::new(20.5, 80., 6.5);
    let wolf = level.spawn_mob(MobKind::Wolf, wolf_pos).unwrap();
    level.set_mob_no_ai(wolf, true);
    let mut animals = Vec::new();
    for (i, name) in ["cow", "mooshroom", "sheep", "pig", "chicken"]
        .into_iter()
        .enumerate()
    {
        animals.push(
            level
                .spawn_mob(
                    MobKind::by_name(name).unwrap(),
                    Vec3::new(10.5 + 4. * i as f64, 80., 13.5),
                )
                .unwrap(),
        );
    }
    for id in [creeper, zombie].into_iter().chain(animals.iter().copied()) {
        let mut tag = level.entity_to_nbt(id).unwrap();
        if id == creeper {
            tag.insert("NoAI", NbtTag::Byte(1));
            tag.insert("ignited", NbtTag::Byte(1));
            tag.insert("Fuse", NbtTag::Short(3));
        } else if id == zombie {
            tag.insert("DrownedConversionTime", NbtTag::Int(1));
        } else {
            tag.insert("Age", NbtTag::Int(-2));
        }
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
    }
    let mut previous = 0;
    let mut moved_away = false;
    for frame in frames {
        let tick = frame["tick"].as_u64().unwrap();
        for _ in previous..tick {
            level.tick().await;
        }
        previous = tick;
        let ages: Vec<_> = animals
            .iter()
            .map(|&id| {
                level
                    .entity_to_nbt(id)
                    .unwrap()
                    .get_int("Age")
                    .unwrap_or_default()
            })
            .collect();
        let pos = level.entity_position(skeleton).unwrap();
        moved_away |= (pos.x - wolf_pos.x).powi(2) + (pos.z - wolf_pos.z).powi(2) > 9.;
        let escaped = (tick == 60).then_some(moved_away);
        if level.has_entity(creeper) {
            assert_eq!(
                level.entity_to_nbt(creeper).unwrap().get_byte("ignited"),
                Some(1)
            );
        }
        let actual = serde_json::json!({
            "tick": tick,
            "creeper": level.has_entity(creeper),
            "zombie": level.has_entity(zombie),
            "floor": level.get_world_block(BlockPos::new(3,79,4)).await == dirt,
            "drowned": !level.find_mobs_by_kind(MobKind::Drowned).is_empty(),
            "ages": ages,
            "escaped": escaped
        });
        assert_eq!(actual, frame, "tick {tick}");
    }
}

#[tokio::test]
async fn a4_farm_animals_path_to_food_and_panic_without_a_nearby_player() {
    for (kind, food) in [
        (MobKind::Cow, "wheat"),
        (MobKind::Sheep, "wheat"),
        (MobKind::Chicken, "wheat_seeds"),
        (MobKind::Pig, "carrot"),
        (MobKind::by_name("mooshroom").unwrap(), "wheat"),
    ] {
        let (mut level, _rx) = zombie_scene("Farmer").await;
        level.set_entity_transform(1, Vec3::new(12.5, -48., 8.5), None, None, true);
        level
            .with_player_mut(1, |p| {
                p.inventory.set(
                    36,
                    ItemStack::from_name(&format!("minecraft:{food}"), 1).unwrap(),
                )
            })
            .unwrap();
        let id = level.spawn_mob(kind, Vec3::new(5.5, -48., 8.5)).unwrap();
        level.ai_budget.max_path_searches = 0;
        level.tick().await;
        assert!(
            level.mob_is_goal_running(id, MobGoal::TemptFood),
            "{kind:?}"
        );
        assert!(level.mob_path(id).unwrap().is_empty());
        level.ai_budget.max_path_searches = 1;
        for _ in 0..10 {
            if !level.mob_path(id).unwrap().is_empty() {
                break;
            }
            level.tick().await;
        }
        assert!(!level.mob_path(id).unwrap().is_empty(), "{kind:?}");
        level.set_entity_transform(1, Vec3::new(25.5, -48., 8.5), None, None, true);
        level.set_mob_panic_ticks(id, 80);
        for _ in 0..4 {
            level.tick().await;
        }
        assert!(level.mob_is_goal_running(id, MobGoal::Panic), "{kind:?}");
        assert!(!level.mob_is_goal_running(id, MobGoal::TemptFood));
        for _ in 0..10 {
            if !level.mob_path(id).unwrap().is_empty() {
                break;
            }
            level.tick().await;
        }
        assert!(!level.mob_path(id).unwrap().is_empty(), "{kind:?}");
    }
}

#[tokio::test]
async fn a4_hostiles_acquire_players_and_retaliate() {
    for kind in [MobKind::Creeper, MobKind::Skeleton, MobKind::Zombie] {
        let (mut level, _rx) = zombie_scene("Target").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.level_data.difficulty = 2;
        level.set_entity_transform(1, Vec3::new(13.5, -48., 8.5), None, None, true);
        let id = level.spawn_mob(kind, Vec3::new(3.5, -48., 8.5)).unwrap();
        tick_until_target(&mut level, id, 1).await;
        if kind == MobKind::Creeper {
            assert!(level.mob_is_goal_running(id, MobGoal::MeleeChase));
        }
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        let attacker = level
            .spawn_mob(MobKind::Cow, Vec3::new(7.5, -48., 5.5))
            .unwrap();
        level.set_mob_no_ai(attacker, true);
        assert!(level.hurt(id, Some(attacker), DamageKind::Melee, 1.));
        tick_until_target(&mut level, id, attacker).await;
    }
}

#[tokio::test]
async fn a4_strolls_request_and_release_ground_paths() {
    for name in [
        "cow",
        "pig",
        "chicken",
        "sheep",
        "mooshroom",
        "creeper",
        "zombie",
        "skeleton",
    ] {
        let (mut level, _rx) = zombie_scene("Observer").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(14.5, -48., 14.5), None, None, true);
        let id = level
            .spawn_mob(MobKind::by_name(name).unwrap(), Vec3::new(7.5, -48., 7.5))
            .unwrap();
        for _ in 0..1200 {
            level.tick().await;
            if level.mob_is_goal_running(id, MobGoal::RandomStroll)
                && !level.mob_path(id).unwrap().is_empty()
            {
                break;
            }
        }
        assert!(
            level.mob_is_goal_running(id, MobGoal::RandomStroll),
            "{name}"
        );
        assert!(!level.mob_path(id).unwrap().is_empty(), "{name}");
        assert!(level.remove_mob_goal(id, MobGoal::RandomStroll));
        assert!(level.mob_path(id).unwrap().is_empty());
    }
}

#[tokio::test]
async fn a4_sun_protection_persists_until_helmet_breaks() {
    use zcraft::nbt::{NbtCompound, NbtTag};
    for (kind, breaks) in [
        (MobKind::Skeleton, false),
        (MobKind::Skeleton, true),
        (MobKind::Zombie, false),
    ] {
        let (mut level, _rx) = zombie_scene("Observer").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.day_time = 6000;
        let id = level.spawn_mob(kind, Vec3::new(8.5, -48., 8.5)).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        level.remove_entity(id);
        let mut item = ItemStack::from_name(
            if breaks {
                "minecraft:iron_helmet"
            } else {
                "minecraft:carved_pumpkin"
            },
            1,
        )
        .unwrap();
        if breaks {
            item.components_mut().damage = Some(item.max_damage().unwrap() - 1);
        }
        let mut equipment = NbtCompound::new();
        equipment.insert("head", NbtTag::Compound(item.to_nbt()));
        tag.insert("equipment", NbtTag::Compound(equipment));
        assert!(level.spawn_entity_from_nbt(id, &tag));
        level.remove_mob_goal(id, MobGoal::RandomStroll);
        let equipped = |level: &ServerLevel| {
            level
                .entity_to_nbt(id)
                .unwrap()
                .get_compound("equipment")
                .is_some_and(|e| e.get_compound("head").is_some())
        };
        assert!(equipped(&level));
        for _ in 0..400 {
            level.tick().await;
            if !equipped(&level) {
                break;
            }
            assert!(!level.mob_is_goal_running(id, MobGoal::RestrictSun));
            assert!(!level.mob_is_goal_running(id, MobGoal::FleeSun));
            assert_eq!(level.entity_health(id), Some(20.));
        }
        assert_eq!(equipped(&level), !breaks);
        if breaks {
            for _ in 0..3 {
                level.tick().await;
            }
            assert!(level.mob_is_goal_running(id, MobGoal::RestrictSun));
        }
    }
}

#[tokio::test]
async fn zombie_validates_occupied_job_and_meeting_sites() {
    for (memory, block) in [
        (MemoryModuleType::JobSite, "minecraft:lectern"),
        (MemoryModuleType::MeetingPoint, "minecraft:bell"),
    ] {
        let (mut level, _rx) = zombie_scene("Observer").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        let p = BlockPos::new(12, -48, 8);
        let resident = level
            .spawn_mob(MobKind::Villager, Vec3::new(54.5, -48., 2.5))
            .unwrap();
        level.set_mob_no_ai(resident, true);
        let id = level
            .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48., 8.5))
            .unwrap();
        level.remove_mob_goal(id, MobGoal::RandomStroll);
        assert!(level.set_mob_brain_memory(
            resident,
            memory,
            MemoryValue::GlobalPos(GlobalPos::new("minecraft:overworld", p))
        ));
        for _ in 0..3 {
            level.tick().await;
        }
        assert!(!level.mob_is_goal_running(id, MobGoal::MoveThroughVillage));
        level
            .set_world_block(p, GameRegistries::global().block_state_id(block).unwrap())
            .await;
        let mut started = false;
        for _ in 0..20 {
            level.tick().await;
            if level.mob_is_goal_running(id, MobGoal::MoveThroughVillage) {
                started = true;
                break;
            }
        }
        assert!(started, "{block}");
        level.erase_mob_brain_memory(resident, memory);
        let second = level
            .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48., 8.5))
            .unwrap();
        level.remove_mob_goal(second, MobGoal::RandomStroll);
        for _ in 0..10 {
            level.tick().await;
            assert!(!level.mob_is_goal_running(second, MobGoal::MoveThroughVillage));
        }
    }
}

#[tokio::test]
async fn zombie_routes_to_a_closed_door_and_cancels_progress_on_removal() {
    let (mut level, mut rx) = zombie_scene("Survivor").await;
    level.level_data.difficulty = 3;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(11.5, -48., 8.5), None, None, true);
    let door = BlockPos::new(7, -48, 8);
    let regs = GameRegistries::global();
    let states = BlockStateTable::global();
    let wood_lower = states
        .state_id(
            "minecraft:oak_door",
            &[
                ("facing".into(), "east".into()),
                ("half".into(), "lower".into()),
            ],
        )
        .unwrap();
    let wood_upper = states
        .state_id(
            "minecraft:oak_door",
            &[
                ("facing".into(), "east".into()),
                ("half".into(), "upper".into()),
            ],
        )
        .unwrap();
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    for z in 0..16 {
        for y in -48..=-46 {
            level.set_world_block(BlockPos::new(7, y, z), stone).await;
        }
    }
    level.set_world_block(door, wood_lower).await;
    level
        .set_world_block(door.offset(0, 1, 0), wood_upper)
        .await;
    let id = level
        .spawn_mob(MobKind::Zombie, Vec3::new(3.5, -48., 8.5))
        .unwrap();
    respawn_zombie(&mut level, id, true);
    assert!(level.hurt(id, Some(1), DamageKind::Melee, 1.));
    let path = tick_until_path(&mut level, id).await;
    assert!(path.contains(&door), "{path:?}");
    for _ in 0..80 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::BreakDoor) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(id, MobGoal::BreakDoor));
    assert!(level.entity_position(id).unwrap().x < 7.);
    drain(&mut rx);
    assert!(level.remove_mob_goal(id, MobGoal::BreakDoor));
    assert!(
        drain(&mut rx)
            .iter()
            .any(|p| p.id == ids::PLAY_CB_BLOCK_DESTRUCTION)
    );
    for _ in 0..250 {
        level.tick().await;
    }
    assert_eq!(level.get_world_block(door).await, wood_lower);
    assert_eq!(
        level.get_world_block(door.offset(0, 1, 0)).await,
        wood_upper
    );
    assert!(!level.mob_is_goal_running(id, MobGoal::BreakDoor));
}

#[tokio::test]
async fn zombie_spear_repositions_when_too_close_and_yields_on_swap() {
    let (mut level, _rx) = zombie_scene("Survivor").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    let target = Vec3::new(9.5, -48., 8.5);
    level.set_entity_transform(1, target, None, None, true);
    let id = level
        .spawn_mob(MobKind::Zombie, Vec3::new(8., -48., 8.5))
        .unwrap();
    level.set_mob_main_hand(id, ItemStack::from_name("minecraft:iron_spear", 1).unwrap());
    level.remove_mob_goal(id, MobGoal::RandomStroll);
    level.ai_budget.max_path_searches = 0;
    tick_until_target(&mut level, id, 1).await;
    for _ in 0..6 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(id, MobGoal::SpearUse));
    assert!(level.mob_path(id).unwrap().is_empty());
    level.ai_budget.max_path_searches = 1;
    for _ in 0..60 {
        level.tick().await;
        let path = level.mob_path(id).unwrap();
        if let Some(end) = path.last()
            && (end.x - 9).pow(2) + (end.z - 8).pow(2) > 4
        {
            assert_eq!(level.entity_health(1), Some(20.));
            assert!(level.set_mob_main_hand(id, ItemStack::empty()));
            assert!(level.mob_path(id).unwrap().is_empty());
            assert!(!level.mob_is_goal_running(id, MobGoal::SpearUse));
            return;
        }
    }
    panic!("spear user never planned a retreat from inside its minimum range");
}

#[tokio::test]
async fn a4_families_match_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(
        include_str!("fixtures/ai/a4_families.json"),
        &["--families"],
    );
    let (mut level, _rx) = a4_scene().await;
    let mut families = Vec::new();
    for (i, name) in ["cow", "mooshroom", "sheep", "pig", "chicken"]
        .into_iter()
        .enumerate()
    {
        let kind = MobKind::by_name(name).unwrap();
        let z = i as f64 * 8. - 7.5;
        let parent_pos = Vec3::new(10.5, 80., z);
        let parent = level.spawn_mob(kind, parent_pos).unwrap();
        level.set_mob_no_ai(parent, true);
        for (x, key, value) in [
            (4.5, "Age", -24000),
            (25.5, "InLove", 600),
            (27.5, "InLove", 600),
        ] {
            let id = level.spawn_mob(kind, Vec3::new(x, 80., z)).unwrap();
            let mut tag = level.entity_to_nbt(id).unwrap();
            tag.insert(key, NbtTag::Int(value));
            level.remove_entity(id);
            assert!(level.spawn_entity_from_nbt(id, &tag));
            if key == "Age" {
                families.push((kind, id, parent_pos));
            }
        }
    }
    let mut previous = 0;
    for frame in frames {
        let tick = frame["tick"].as_u64().unwrap();
        for _ in previous..tick {
            level.tick().await;
        }
        previous = tick;
        for (i, &(kind, child, parent)) in families.iter().enumerate() {
            assert_eq!(
                level.find_mobs_by_kind(kind).len(),
                frame["counts"][i].as_u64().unwrap() as usize,
                "{kind:?} tick {tick}"
            );
            if let Some(near) = frame["near"][i].as_bool() {
                let pos = level.entity_position(child).unwrap();
                assert_eq!(
                    (pos.x - parent.x).powi(2) + (pos.z - parent.z).powi(2) <= 16.,
                    near,
                    "{kind:?} tick {tick} {pos:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a4_temptation_range_and_navigation_boundaries() {
    for (distance, running, moving) in [
        (2.499, true, false),
        (2.5, true, true),
        (10., true, true),
        (10.001, false, false),
    ] {
        let (mut level, _rx) = zombie_scene("Farmer").await;
        level.ai_budget.max_stroll_starts = 0;
        level.set_entity_transform(1, Vec3::new(3.5 + distance, -48., 8.5), None, None, true);
        level
            .with_player_mut(1, |p| {
                p.inventory.set(
                    zcraft::entity::OFFHAND_SLOT,
                    ItemStack::from_name("minecraft:wheat", 1).unwrap(),
                )
            })
            .unwrap();
        let cow = level
            .spawn_mob(MobKind::Cow, Vec3::new(3.5, -48., 8.5))
            .unwrap();
        level.tick().await;
        assert_eq!(
            level.mob_is_goal_running(cow, MobGoal::TemptFood),
            running,
            "distance {distance}"
        );
        assert_eq!(
            !level.mob_path(cow).unwrap().is_empty(),
            moving,
            "distance {distance}"
        );
        if moving {
            level
                .with_player_mut(1, |p| {
                    p.inventory
                        .set(zcraft::entity::OFFHAND_SLOT, ItemStack::empty())
                })
                .unwrap();
            for _ in 0..2 {
                level.tick().await;
            }
            assert!(!level.mob_is_goal_running(cow, MobGoal::TemptFood));
            assert!(level.mob_path(cow).unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn creeper_swell_locks_move_before_sight_and_advances_the_previous_direction() {
    let (mut level, _rx) = zombie_scene("Target").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.ai_budget.max_path_searches = 0;
    let start = Vec3::new(10.5, -48., 8.5);
    level.set_entity_transform(1, Vec3::new(5.5, -48., 8.5), None, None, true);
    let id = level.spawn_mob(MobKind::Creeper, start).unwrap();
    tick_until_target(&mut level, id, 1).await;
    assert!(!level.mob_is_goal_running(id, MobGoal::CreeperSwell));
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(9, y, 8), stone).await;
    }
    level.set_entity_transform(1, Vec3::new(8.5, -48., 8.5), None, None, true);
    for _ in 0..2 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(id, MobGoal::CreeperSwell));
    assert_eq!(level.mob_creeper_state(id).unwrap(), (0, -1, false));
    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(9, y, 8), 0).await;
    }
    level.tick().await;
    assert_eq!(level.mob_creeper_state(id).unwrap(), (0, 1, false));
    level.set_entity_transform(1, Vec3::new(3.5, -48., 8.5), None, None, true);
    level.tick().await;
    assert_eq!(level.mob_creeper_state(id).unwrap(), (1, 1, false));
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.tick().await;
    assert_eq!(level.mob_creeper_state(id).unwrap(), (2, -1, false));
    level.tick().await;
    assert_eq!(level.mob_creeper_state(id).unwrap(), (1, -1, false));
}

#[tokio::test]
async fn a4_panic_uses_damage_tags_and_keeps_the_admitted_destination() {
    for name in ["cow", "mooshroom", "pig", "chicken", "sheep"] {
        let (mut level, _rx) = zombie_scene("Farmer").await;
        level.set_entity_transform(1, Vec3::new(2.5, -48., 8.5), None, None, true);
        let id = level
            .spawn_mob(MobKind::by_name(name).unwrap(), Vec3::new(6.5, -48., 8.5))
            .unwrap();
        level.remove_mob_goal(id, MobGoal::RandomStroll);
        assert!(level.hurt(id, Some(1), DamageKind::Generic, 1.));
        for _ in 0..6 {
            level.tick().await;
            assert!(!level.mob_is_goal_running(id, MobGoal::Panic));
        }
        let water = GameRegistries::global()
            .block_state_id("minecraft:water")
            .unwrap();
        level
            .set_world_block(BlockPos::new(11, -48, 8), water)
            .await;
        level
            .with_living_mut(id, |s| {
                s.invulnerable_ticks = 0;
                s.fire_ticks = 115;
            })
            .unwrap();
        level.ai_budget.max_path_searches = 0;
        assert!(level.hurt(id, None, DamageKind::InFire, 1.));
        for _ in 0..2 {
            level.tick().await;
        }
        assert!(level.mob_is_goal_running(id, MobGoal::Panic), "{name}");
        assert!(level.mob_path(id).unwrap().is_empty());
        // A nearer pond and expiry of the damage must not replace the queued route.
        level.with_living_mut(id, |s| s.fire_ticks = 0).unwrap();
        level.set_world_block(BlockPos::new(11, -48, 8), 0).await;
        level.set_world_block(BlockPos::new(4, -49, 8), water).await;
        for _ in 0..42 {
            level.tick().await;
        }
        assert!(level.mob_is_goal_running(id, MobGoal::Panic), "{name}");
        level.ai_budget.max_path_searches = 1;
        for _ in 0..2 {
            level.tick().await;
        }
        let path = level.mob_path(id).unwrap();
        assert!(path.last().is_some_and(|p| p.x >= 10), "{name} {path:?}");
        for _ in 0..100 {
            level.tick().await;
            if !level.mob_is_goal_running(id, MobGoal::Panic) {
                break;
            }
        }
        assert!(
            !level.mob_is_goal_running(id, MobGoal::Panic),
            "{name} {:?} {:?}",
            level.entity_position(id),
            level.mob_path(id)
        );
    }
}

#[tokio::test]
async fn pig_can_stroll_with_a_passive_rider_until_the_rider_takes_control() {
    let (mut level, _rx) = zombie_scene("Rider").await;
    let pos = Vec3::new(7.5, -48., 7.5);
    level.set_entity_transform(1, pos, None, None, true);
    let pig = level.spawn_mob(MobKind::Pig, pos).unwrap();
    assert!(level.mount_entity(1, pig));
    for _ in 0..1200 {
        level.tick().await;
        if level.mob_is_goal_running(pig, MobGoal::RandomStroll)
            && !level.mob_path(pig).unwrap().is_empty()
        {
            break;
        }
    }
    assert!(level.mob_is_goal_running(pig, MobGoal::RandomStroll));
    assert!(!level.mob_path(pig).unwrap().is_empty());
    level
        .with_player_mut(1, |p| {
            p.inventory.set(
                36,
                ItemStack::from_name("minecraft:carrot_on_a_stick", 1).unwrap(),
            )
        })
        .unwrap();
    for _ in 0..2 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(pig, MobGoal::RandomStroll));
    assert!(level.mob_path(pig).unwrap().is_empty());
}

#[tokio::test]
async fn a4_avoid_entity_enforces_aabb_teams_and_sprint_threshold() {
    use zcraft::entity::AvoidSpecies;
    use zcraft::server::level::{CollisionRule, CollisionTeam};
    let (mut level, _rx) = zombie_scene("Observer").await;
    for x in -1..=1 {
        for z in -1..=1 {
            level
                .chunks
                .get_or_load_chunk(ChunkPos::new(x, z))
                .await
                .unwrap();
        }
    }
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -44.0, 8.5), None, None, false);

    let skeleton = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(5.5, -48.0, 8.5))
        .unwrap();
    level.set_mob_no_ai(wolf, true);
    level.remove_mob_goal(skeleton, MobGoal::RandomStroll);
    let avoid_wolf = MobGoal::AvoidEntity(AvoidSpecies::Wolf);

    // Same team: TargetingConditions.forCombat() rejects allied wolves.
    let team = CollisionTeam {
        id: 7,
        rule: CollisionRule::Always,
    };
    assert!(level.set_entity_team(skeleton, Some(team)));
    assert!(level.set_entity_team(wolf, Some(team)));
    for _ in 0..40 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(skeleton, avoid_wolf));
    }
    level.set_entity_team(wolf, None);

    // Vertically outside skeleton AABB (height 1.99) inflated by 3.0 -> max_y = -43.01.
    // At y = -42.9, 3D distance is 5.1 <= 6.0, but boxes do not intersect.
    level.set_entity_position(wolf, Vec3::new(8.5, -42.9, 8.5));
    for _ in 0..40 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(skeleton, avoid_wolf));
    }

    // Back at ground level behind a stone wall: blocked by line of sight.
    level.set_entity_position(wolf, Vec3::new(5.5, -48.0, 8.5));
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(7, y, 8), stone).await;
    }
    for _ in 0..40 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(skeleton, avoid_wolf));
    }

    // Clear the wall: skeleton acquires and flees the wolf.
    for y in -48..=-46 {
        level.set_world_block(BlockPos::new(7, y, 8), 0).await;
    }
    for _ in 0..120 {
        level.tick().await;
        if level.mob_is_goal_running(skeleton, avoid_wolf) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(skeleton, avoid_wolf));
    assert!(!level.mob_path(skeleton).unwrap().is_empty());
}

#[tokio::test]
async fn a4_flee_sun_and_restrict_sun_respect_light_helmet_and_thunder() {
    let (mut level, _rx) = zombie_scene("Observer").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.day_time = 6000;
    let skeleton = level
        .spawn_mob(MobKind::Skeleton, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    level.remove_mob_goal(skeleton, MobGoal::RandomStroll);

    // Clear noon: RestrictSun active.
    level.tick().await;
    assert!(level.mob_is_goal_running(skeleton, MobGoal::RestrictSun));

    // Midday rain (skyDarken = 3 < 4): RestrictSun remains active (still bright outside).
    level.set_weather(true, false, 1200);
    for _ in 0..2 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(skeleton, MobGoal::RestrictSun));

    // Thunderstorm (skyDarken = 5 >= 4): not bright outside -> RestrictSun stops.
    level.set_weather(true, true, 1200);
    for _ in 0..2 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(skeleton, MobGoal::RestrictSun));

    // Clear weather again: RestrictSun resumes, but a sealed dark box (light < 12) is rejected by FleeSun.
    level.set_weather(false, false, 1200);
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    // Build a light-tight dark room at x in 1..4, z in 1..4, y in -48..-45 (sky=0 inside).
    for x in 0..=5 {
        for z in 0..=5 {
            level.set_world_block(BlockPos::new(x, -45, z), stone).await;
            for y in -48..=-46 {
                if x == 0 || x == 5 || z == 0 || z == 5 {
                    level.set_world_block(BlockPos::new(x, y, z), stone).await;
                }
            }
        }
    }
    // Wait until burning in the sun; dark room cannot satisfy Monster.getWalkTargetValue < 0.
    for _ in 0..200 {
        level.tick().await;
        if level.mob_is_goal_running(skeleton, MobGoal::FleeSun) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(skeleton, MobGoal::RestrictSun));
    // Now add an open overhang (sky 13-14 underneath -> walk_target_value < 0.0).
    for x in 10..15 {
        for z in 4..13 {
            level.set_world_block(BlockPos::new(x, -44, z), stone).await;
        }
    }
    for _ in 0..240 {
        level.tick().await;
        if level.mob_is_goal_running(skeleton, MobGoal::FleeSun) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(skeleton, MobGoal::FleeSun));
    assert!(!level.mob_path(skeleton).unwrap().is_empty());
}

#[tokio::test]
async fn a4_melee_attack_enforces_aabb_reach_cooldown_and_zombie_arm_raising() {
    let (mut level, mut rx) = zombie_scene("Fighter").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.ai_budget.max_path_searches = 0;

    // 1. Wide hitbox reach: zombie at x=5.0 reaches iron golem (width 1.4) at x=6.75 (dx=1.75 <= 1.828),
    // even though center-to-center distance > 1.5 blocks.
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(12.5, -48.0, 8.5), None, None, true);
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(5.0, -48.0, 8.5))
        .unwrap();
    let golem = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(6.75, -48.0, 8.5))
        .unwrap();
    level.set_mob_no_ai(golem, true);
    let start_hp = level.entity_health(golem).unwrap();
    for _ in 0..40 {
        level.tick().await;
        if level.entity_health(golem).unwrap() < start_hp {
            break;
        }
    }
    assert!(
        level.entity_health(golem).unwrap() < start_hp,
        "zombie should hit wide iron golem via AABB attack reach"
    );
    // Right after hitting, ticksUntilNextAttack=20 >= 10 -> ZombieAttackGoal lowers arms.
    assert_eq!(level.mob_is_aggressive(zombie), Some(false));
    level.remove_entity(golem);
    level.remove_entity(zombie);

    // 2. Vertical separation: player 2.0 blocks above zombie is outside attack bounding box (no vertical inflation).
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -46.0, 8.5), None, None, true);
    let under = level
        .spawn_mob(MobKind::Zombie, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    let hp_before = level.entity_health(1).unwrap();
    for _ in 0..30 {
        level.tick().await;
    }
    assert_eq!(level.entity_health(1).unwrap(), hp_before);
    level.remove_entity(under);

    // 3. Creeper MeleeAttackGoal sets aggressive without dealing direct melee damage.
    level.set_entity_transform(1, Vec3::new(10.5, -48.0, 8.5), None, None, true);
    let creeper = level
        .spawn_mob(MobKind::Creeper, Vec3::new(6.5, -48.0, 8.5))
        .unwrap();
    level.remove_mob_goal(creeper, MobGoal::CreeperSwell);
    for _ in 0..30 {
        level.tick().await;
        if level.mob_is_goal_running(creeper, MobGoal::MeleeChase) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(creeper, MobGoal::MeleeChase));
    assert_eq!(level.mob_is_aggressive(creeper), Some(true));
    assert_eq!(level.entity_health(1).unwrap(), hp_before);
    let _ = rx.try_recv();
}

#[tokio::test]
async fn a4_skeleton_bow_cadence_los_and_normal_vs_hard_intervals() {
    for (difficulty, expected_cooldown) in [(2_u8, 40_u16), (3_u8, 20_u16)] {
        let (mut level, _rx) = zombie_scene("ArcherTarget").await;
        level.level_data.difficulty = difficulty;
        let golem = level
            .spawn_mob(MobKind::IronGolem, Vec3::new(2.5, -48.0, 8.5))
            .unwrap();
        level.set_entity_active(golem, false);
        let skeleton = level
            .spawn_mob(MobKind::Skeleton, Vec3::new(12.5, -48.0, 8.5))
            .unwrap();
        tick_until_target(&mut level, skeleton, golem).await;
        // Tick 0 begins drawing; tick 19 has not fired yet; tick 20 fires.
        for _ in 0..19 {
            level.tick().await;
        }
        assert!(
            !level.has_entity_of_kind(EntityKind::Projectile),
            "difficulty {difficulty}: bow must not fire before pullTime reaches 20"
        );
        level.tick().await;
        assert!(
            level.has_entity_of_kind(EntityKind::Projectile),
            "difficulty {difficulty}: bow must fire at pullTime == 20"
        );
        assert_eq!(
            level.mob_ranged_cooldown(skeleton),
            Some(expected_cooldown),
            "difficulty {difficulty}: post-shot attackTime must match Paper"
        );
    }
}

#[tokio::test]
async fn a4_zombie_spear_pierces_targets_with_mob_reach_and_contact_cooldown() {
    let (mut level, mut rx) = zombie_scene("SpearObserver").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -45.0, 14.5), None, None, false);

    // Line up two non-overlapping villagers at x=6.4 (1.2 blocks) and x=7.1 (1.9 blocks) ahead of
    // a charging iron-spear zombie at x=5.2, plus a third far villager at x=8.8 (3.6 blocks > mob
    // max reach 2.25).
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(5.2, -48.0, 8.5))
        .unwrap();
    assert!(level.set_mob_main_hand(
        zombie,
        ItemStack::from_name("minecraft:iron_spear", 1).unwrap()
    ));
    let v_near = level
        .spawn_mob(MobKind::Villager, Vec3::new(6.4, -48.0, 8.5))
        .unwrap();
    let v_mid = level
        .spawn_mob(MobKind::Villager, Vec3::new(7.1, -48.0, 8.5))
        .unwrap();
    let v_far = level
        .spawn_mob(MobKind::Villager, Vec3::new(8.8, -48.0, 8.5))
        .unwrap();
    for v in [v_near, v_mid, v_far] {
        level.set_mob_no_ai(v, true);
    }
    level.ai_budget.max_path_searches = 0;
    tick_until_target(&mut level, zombie, v_near).await;
    drain(&mut rx);
    // Charge across the 12-tick iron spear delay with forward velocity > 4.6*0.2/20 = 0.046/tick.
    for _ in 0..16 {
        level.set_entity_transform(
            zombie,
            Vec3::new(5.2, -48.0, 8.5),
            Some(-90.0),
            Some(0.0),
            true,
        );
        level.set_entity_velocity(zombie, Vec3::new(0.12, 0.0, 0.0));
        for (v, x) in [(v_near, 6.4), (v_mid, 7.1), (v_far, 8.8)] {
            level.set_entity_transform(v, Vec3::new(x, -48.0, 8.5), None, None, true);
            level.set_entity_velocity(v, Vec3::ZERO);
        }
        level.tick().await;
    }
    let near_after_first = level.entity_health(v_near).unwrap();
    let mid_after_first = level.entity_health(v_mid).unwrap();
    assert_eq!(
        near_after_first, 15.0,
        "first villager inside mob reach 1.0..2.25 must take 3 + floor(2.4*0.95) = 5 damage once"
    );
    assert_eq!(
        mid_after_first, 15.0,
        "second villager along look ray must also be pierced once in the same charge"
    );
    assert_eq!(
        level.entity_health(v_far).unwrap(),
        20.0,
        "villager at 3.6 blocks exceeds mob effectiveMaxRange (2.25)"
    );
    let events = drain(&mut rx);
    assert_eq!(
        events
            .iter()
            .filter(|p| p.id == ids::PLAY_CB_ENTITY_EVENT)
            .count(),
        1,
        "kinetic spear hit must broadcast EntityEvent.KINETIC_HIT once for the piercing tick"
    );
    // Keep charging past the 10-tick contact cooldown: both targets are pierced a second time.
    for _ in 0..10 {
        level.set_entity_transform(
            zombie,
            Vec3::new(5.2, -48.0, 8.5),
            Some(-90.0),
            Some(0.0),
            true,
        );
        level.set_entity_velocity(zombie, Vec3::new(0.12, 0.0, 0.0));
        for (v, x) in [(v_near, 6.4), (v_mid, 7.1), (v_far, 8.8)] {
            level.set_entity_transform(v, Vec3::new(x, -48.0, 8.5), None, None, true);
            level.set_entity_velocity(v, Vec3::ZERO);
        }
        level.tick().await;
    }
    assert_eq!(
        level.entity_health(v_near).unwrap(),
        10.0,
        "contact cooldown (10 ticks) must expire and allow a second pierce"
    );
    assert_eq!(
        level.entity_health(v_mid).unwrap(),
        10.0,
        "second villager must also be pierced again after the 10-tick contact cooldown"
    );
}

#[tokio::test]
async fn a4_zombie_break_door_requires_collision_and_emits_paper_events() {
    let (mut level, mut rx) = zombie_scene("DoorObserver").await;
    level.level_data.difficulty = 3;
    level.level_data.mob_griefing = true;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(10.5, -48.0, 8.5), None, None, true);

    let regs = GameRegistries::global();
    let states = BlockStateTable::global();
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    let door_lower = states
        .state_id(
            "minecraft:oak_door",
            &[
                ("facing".into(), "east".into()),
                ("half".into(), "lower".into()),
            ],
        )
        .unwrap();
    let door_upper = states
        .state_id(
            "minecraft:oak_door",
            &[
                ("facing".into(), "east".into()),
                ("half".into(), "upper".into()),
            ],
        )
        .unwrap();
    let door_upper_open = states
        .state_id(
            "minecraft:oak_door",
            &[
                ("facing".into(), "east".into()),
                ("half".into(), "upper".into()),
                ("open".into(), "true".into()),
            ],
        )
        .unwrap();
    let door = BlockPos::new(6, -48, 8);
    for y in -48..-45 {
        for z in 7..10 {
            level.set_world_block(BlockPos::new(6, y, z), stone).await;
        }
        for (x, z) in [(4, 8), (5, 7), (5, 9)] {
            level.set_world_block(BlockPos::new(x, y, z), stone).await;
        }
    }
    level.set_world_block(door, door_lower).await;
    level
        .set_world_block(door.offset(0, 1, 0), door_upper)
        .await;

    let spawned = level
        .spawn_mob(MobKind::Zombie, Vec3::new(5.5, -48.0, 8.5))
        .unwrap();
    let zombie = respawn_zombie(&mut level, spawned, true);
    assert!(level.hurt(zombie, Some(1), DamageKind::Melee, 1.0));
    tick_until_target(&mut level, zombie, 1).await;
    // Wait until zombie walks into the door (`horizontalCollision == true`) and starts BreakDoor.
    let mut started = false;
    for _ in 0..40 {
        level.tick().await;
        if level.mob_is_goal_running(zombie, MobGoal::BreakDoor) {
            started = true;
            break;
        }
    }
    assert!(
        started,
        "zombie pressing against 2-block closed wooden door must start BreakDoor"
    );

    // Part 1: opening the upper half mid-break stops BreakDoor immediately and clears destruction.
    drain(&mut rx);
    level
        .set_world_block(door.offset(0, 1, 0), door_upper_open)
        .await;
    for _ in 0..4 {
        level.tick().await;
    }
    assert!(
        !level.mob_is_goal_running(zombie, MobGoal::BreakDoor),
        "opening door must stop BreakDoor via !isOpen()"
    );
    let cancel_pkts = drain(&mut rx);
    assert!(
        cancel_pkts
            .iter()
            .any(|p| p.id == ids::PLAY_CB_BLOCK_DESTRUCTION),
        "stopping BreakDoor must reset block destruction progress"
    );

    // Part 2: close door again, let full 240-tick break complete, and check events + both halves removed.
    level
        .set_world_block(door.offset(0, 1, 0), door_upper)
        .await;
    level.set_entity_transform(zombie, Vec3::new(5.5, -48.0, 8.5), None, None, true);
    let mut restarted = false;
    for _ in 0..40 {
        level.tick().await;
        if level.mob_is_goal_running(zombie, MobGoal::BreakDoor) {
            restarted = true;
            break;
        }
    }
    assert!(restarted, "zombie must restart BreakDoor on closed door");
    drain(&mut rx);
    let mut saw_knock_1019 = false;
    let mut saw_crash_1021 = false;
    let mut saw_destroy_2001 = false;
    let mut saw_swing = false;
    let mut progress_pkts = 0usize;
    for _ in 0..250 {
        level.tick().await;
        for pkt in drain(&mut rx) {
            if pkt.id == ids::PLAY_CB_BLOCK_DESTRUCTION {
                progress_pkts += 1;
            } else if pkt.id == ids::PLAY_CB_ANIMATE {
                saw_swing = true;
            } else if pkt.id == ids::PLAY_CB_LEVEL_EVENT && pkt.body.len() >= 4 {
                let ev = i32::from_be_bytes([pkt.body[0], pkt.body[1], pkt.body[2], pkt.body[3]]);
                if ev == 1019 {
                    saw_knock_1019 = true;
                } else if ev == 1021 {
                    saw_crash_1021 = true;
                } else if ev == 2001 {
                    saw_destroy_2001 = true;
                }
            }
        }
    }
    assert_eq!(
        level.get_world_block(door).await,
        0,
        "lower door half must be removed"
    );
    assert_eq!(
        level.get_world_block(door.offset(0, 1, 0)).await,
        0,
        "upper door half must be removed"
    );
    assert!(
        saw_knock_1019,
        "must emit LevelEvent.SOUND_ZOMBIE_WOODEN_DOOR (1019)"
    );
    assert!(saw_swing, "knock must broadcast PLAY_CB_ANIMATE arm swing");
    assert!(
        saw_crash_1021,
        "break must emit LevelEvent.SOUND_ZOMBIE_DOOR_CRASH (1021)"
    );
    assert!(
        saw_destroy_2001,
        "break must emit LevelEvent.PARTICLES_AND_SOUND_DESTROY_BLOCK (2001)"
    );
    assert!(
        progress_pkts >= 10,
        "expected destruction stages 1..=10 + stop reset, got {progress_pkts}"
    );
    assert!(
        !level.mob_is_goal_running(zombie, MobGoal::BreakDoor),
        "BreakDoor must stop after breakTime exceeds 240"
    );
}

#[tokio::test]
async fn a4_zombie_turtle_egg_uses_paper_spiral_sounds_and_fall_distance() {
    let (mut level, mut rx) = zombie_scene("EggObserver").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.level_data.mob_griefing = true;
    let egg_state = GameRegistries::global()
        .block_state_id("minecraft:turtle_egg")
        .unwrap();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    // Egg at (9, -48, 8) with clear 2-block headroom; closer egg at (6, -48, 9) blocked at above(2).
    let blocked_egg = BlockPos::new(6, -48, 9);
    let clear_egg = BlockPos::new(9, -48, 8);
    level.set_world_block(blocked_egg, egg_state).await;
    level
        .set_world_block(blocked_egg.offset(0, 2, 0), stone)
        .await;
    level.set_world_block(clear_egg, egg_state).await;

    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48.0, 8.5))
        .unwrap();
    let mut started = false;
    for _ in 0..4 {
        level.tick().await;
        if level.mob_is_goal_running(zombie, MobGoal::AttackTurtleEgg) {
            started = true;
            break;
        }
    }
    assert!(started, "zombie must start AttackTurtleEgg on valid egg");
    drain(&mut rx);
    let mut sound_packets = 0usize;
    let mut broke = false;
    for _ in 0..320 {
        level.tick().await;
        sound_packets += drain(&mut rx)
            .iter()
            .filter(|p| p.id == ids::PLAY_CB_SOUND)
            .count();
        if level.get_world_block(clear_egg).await == 0 {
            broke = true;
            break;
        }
    }
    assert!(
        broke,
        "zombie must step onto and trample the valid clear egg"
    );
    assert_eq!(
        level.get_world_block(blocked_egg).await,
        egg_state,
        "egg with non-air at above(2) must not be targeted or broken"
    );
    assert!(
        sound_packets >= 10,
        "stomping and breaking must emit ZOMBIE_DESTROY_EGG (every 6 ticks) + TURTLE_EGG_BREAK, got {sound_packets}"
    );
    // Once egg is gone, next full selector pass stops the goal and sets fallDistance = 1.0.
    for _ in 0..4 {
        level.tick().await;
    }
    assert!(
        !level.mob_is_goal_running(zombie, MobGoal::AttackTurtleEgg),
        "AttackTurtleEgg must stop after egg is broken"
    );
}

#[tokio::test]
async fn a4_zombie_move_through_village_truncates_at_door_and_marks_visited() {
    let (mut level, _rx) = zombie_scene("VillageObserver").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.ai_budget.max_stroll_starts = 0;

    // Part 1: Wall with an east-facing wooden door between zombie (x=4.5) and village bed (x=14).
    let regs = GameRegistries::global();
    let states = BlockStateTable::global();
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    let bed_state = regs.block_state_id("minecraft:red_bed").unwrap();
    let door_lower = states
        .state_id(
            "minecraft:oak_door",
            &[
                ("facing".into(), "east".into()),
                ("half".into(), "lower".into()),
            ],
        )
        .unwrap();
    let door_upper = states
        .state_id(
            "minecraft:oak_door",
            &[
                ("facing".into(), "east".into()),
                ("half".into(), "upper".into()),
            ],
        )
        .unwrap();
    let door = BlockPos::new(9, -48, 8);
    for z in 0..16 {
        for y in -48..=-46 {
            level.set_world_block(BlockPos::new(9, y, z), stone).await;
        }
    }
    level.set_world_block(door, door_lower).await;
    level
        .set_world_block(door.offset(0, 1, 0), door_upper)
        .await;

    let bed = BlockPos::new(14, -48, 8);
    level.set_world_block(bed, bed_state).await;
    let villager = level
        .spawn_mob(MobKind::Villager, Vec3::new(54.5, -48.0, 2.5))
        .unwrap();
    level.set_mob_no_ai(villager, true);
    assert!(level.set_mob_brain_memory(
        villager,
        MemoryModuleType::Home,
        MemoryValue::GlobalPos(GlobalPos::new("minecraft:overworld", bed)),
    ));

    let spawned = level
        .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48.0, 8.5))
        .unwrap();
    let zombie = respawn_zombie(&mut level, spawned, true);
    let mut started = false;
    for _ in 0..20 {
        level.tick().await;
        if level.mob_is_goal_running(zombie, MobGoal::MoveThroughVillage) {
            started = true;
            break;
        }
    }
    assert!(
        started,
        "door-breaking zombie must start MoveThroughVillage"
    );
    let path = level.mob_path(zombie).unwrap();
    assert_eq!(
        path.last().copied(),
        Some(door),
        "MoveThroughVillageGoal must truncate its path at the first wooden door node: {path:?}"
    );

    // Part 2: Open corridor to bed -> stops within bbWidth + 4.0 (4.6) and marks POI visited.
    let (mut level2, _rx2) = zombie_scene("VillageVisited").await;
    level2
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level2.ai_budget.max_stroll_starts = 0;
    let bed2 = BlockPos::new(12, -48, 8);
    level2.set_world_block(bed2, bed_state).await;
    let villager2 = level2
        .spawn_mob(MobKind::Villager, Vec3::new(54.5, -48.0, 2.5))
        .unwrap();
    level2.set_mob_no_ai(villager2, true);
    assert!(level2.set_mob_brain_memory(
        villager2,
        MemoryModuleType::Home,
        MemoryValue::GlobalPos(GlobalPos::new("minecraft:overworld", bed2)),
    ));
    let z2 = level2
        .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48.0, 8.5))
        .unwrap();
    let mut started2 = false;
    for _ in 0..20 {
        level2.tick().await;
        if level2.mob_is_goal_running(z2, MobGoal::MoveThroughVillage) {
            started2 = true;
            break;
        }
    }
    assert!(
        started2,
        "zombie must start MoveThroughVillage toward open bed"
    );
    // Walk until MoveThroughVillage stops upon entering bbWidth + 4.0 (4.6) radius.
    let mut stopped2 = false;
    for _ in 0..120 {
        level2.tick().await;
        if !level2.mob_is_goal_running(z2, MobGoal::MoveThroughVillage) {
            stopped2 = true;
            break;
        }
    }
    assert!(
        stopped2,
        "MoveThroughVillage must stop within bbWidth + 4.0"
    );
    let pos2 = level2.entity_position(z2).unwrap();
    let dist_sq = (bed2.x as f64 + 0.5 - pos2.x).powi(2)
        + (bed2.y as f64 + 0.5 - pos2.y).powi(2)
        + (bed2.z as f64 + 0.5 - pos2.z).powi(2);
    assert!(
        dist_sq < 4.6 * 4.6,
        "stopped outside bbWidth + 4.0 radius: dist_sq={dist_sq}"
    );
    // Move zombie back to x=4.5 and verify it does NOT re-target the already-visited POI (if stopped via nav.isDone or < 4.0).
    // Note: stopping at 4.55 (between 4.0 and 4.6) does NOT add to visited until nav.isDone() or < 4.0,
    // matching Paper stop()! Let's place zombie within 3.5 blocks of bed2 so stop() marks visited.
    level2.set_entity_transform(z2, Vec3::new(9.5, -48.0, 8.5), None, None, true);
    let mut started_again = false;
    for _ in 0..20 {
        level2.tick().await;
        if level2.mob_is_goal_running(z2, MobGoal::MoveThroughVillage) {
            started_again = true;
            break;
        }
    }
    if started_again {
        for _ in 0..10 {
            level2.tick().await;
        }
        assert!(
            !level2.mob_is_goal_running(z2, MobGoal::MoveThroughVillage),
            "starting inside 4.0 radius must stop and mark POI visited"
        );
    }
    // Now move far away (> 5 blocks) and verify bed2 is visited and never re-targeted.
    level2.set_entity_transform(z2, Vec3::new(4.5, -48.0, 8.5), None, None, true);
    for _ in 0..16 {
        level2.tick().await;
        assert!(
            !level2.mob_is_goal_running(z2, MobGoal::MoveThroughVillage),
            "already-visited village POI must not be re-targeted"
        );
    }
}

#[tokio::test]
async fn a4_targeting_eye_rank_villager_must_see_and_hurt_by_alert_aabb() {
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    let bottom_slab = GameRegistries::global()
        .block_state_id("minecraft:oak_slab")
        .unwrap();

    // 1. Eye-height ranking for NearestAttackableTargetGoal(Player):
    //    Player 1 at (4.0, -48.0, 8.5) is closer to zombie feet (4.0 vs 4.546),
    //    while Player 2 at (4.2, -46.26, 8.5) is closer to zombie eye (4.2 vs 4.362).
    {
        let (mut level, h) = make_level();
        let _rx1 = join(&mut level, &h, 1, "FeetCloser").await;
        let _rx2 = join(&mut level, &h, 2, "EyeCloser").await;
        level
            .chunks
            .encode_chunk_cached(ChunkPos::ZERO)
            .await
            .unwrap();
        level.day_time = 18_000;
        level.ai_budget.max_stroll_starts = 0;
        level.ai_budget.max_path_searches = 0;
        for pid in [1, 2] {
            level
                .with_player_mut(pid, |p| p.game_mode = GameMode::Survival)
                .unwrap();
        }
        level.set_entity_transform(1, Vec3::new(4.0, -48.0, 8.5), None, None, true);
        level.set_entity_transform(2, Vec3::new(4.2, -46.26, 8.5), None, None, true);
        let z = level
            .spawn_mob(MobKind::Zombie, Vec3::new(0.0, -48.0, 8.5))
            .unwrap();
        let mut target = None;
        for _ in 0..80 {
            level.set_entity_transform(2, Vec3::new(4.2, -46.26, 8.5), None, None, true);
            level.tick().await;
            if let Some(t) = level.mob_target(z).expect("live mob") {
                target = Some(t);
                break;
            }
        }
        assert_eq!(
            target,
            Some(2),
            "NearestAttackableTargetGoal must rank players from mob eye height"
        );
    }

    // 2. Zombie -> Villager (mustSee=false):
    //    canUse() STILL checks LOS (TargetingConditions.forCombat()),
    //    while canContinueToUse() never drops an unseen villager in follow range.
    for villager in [
        MobKind::Villager,
        MobKind::by_name("minecraft:wandering_trader").unwrap(),
    ] {
        let (mut level, _rx) = zombie_scene("Watcher").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.ai_budget.max_stroll_starts = 0;
        level.ai_budget.max_path_searches = 0;
        for dz in -1..=1 {
            for y in -48..=-45 {
                level
                    .set_world_block(BlockPos::new(7, y, 8 + dz), stone)
                    .await;
            }
        }
        let z = level
            .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48.0, 8.5))
            .unwrap();
        let v = level
            .spawn_mob(villager, Vec3::new(10.5, -48.0, 8.5))
            .unwrap();
        level.set_mob_no_ai(v, true);
        for _ in 0..40 {
            level.tick().await;
            assert_eq!(
                level.mob_target(z).expect("live mob"),
                None,
                "Villager target must require line of sight in canUse()"
            );
        }
        // Open wall -> Zombie acquires Villager.
        for dz in -1..=1 {
            for y in -48..=-45 {
                level.set_world_block(BlockPos::new(7, y, 8 + dz), 0).await;
            }
        }
        tick_until_target(&mut level, z, v).await;
        // Close wall again -> Zombie keeps Villager past 70 selector passes (> 30 mustSee limit).
        for dz in -1..=1 {
            for y in -48..=-45 {
                level
                    .set_world_block(BlockPos::new(7, y, 8 + dz), stone)
                    .await;
            }
        }
        for _ in 0..140 {
            level.tick().await;
            assert_eq!(
                level.mob_target(z).expect("live mob"),
                Some(v),
                "mustSee=false Villager target must not expire while unseen in follow range"
            );
        }
    }

    // 3. Zombie HurtByTargetGoal:
    //    canUse() ignores follow_range & LOS, alerts peers inside
    //    unitCubeFromLowerCorner(pos).inflate(follow_range, 10, follow_range)
    //    including ZombieVillager/Drowned, excludes ZombifiedPiglin and out-of-box peers,
    //    then canContinueToUse() drops the out-of-range attacker on source zombie.
    {
        let (mut level, _rx) = zombie_scene("Observer").await;
        for cx in 1..=3 {
            level
                .chunks
                .encode_chunk_cached(ChunkPos::new(cx, 0))
                .await
                .unwrap();
        }
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(22.0, -48.0, 8.5), None, None, true);
        level.ai_budget.max_stroll_starts = 0;
        level.ai_budget.max_path_searches = 0;
        // Platform for z_in at (40.1, -37.5, 8.5): dx=35.6 > 35.0, dy=10.5 > 10.0,
        // yet inside unitCube(4.5,-48,8.5).inflate(35,10,35) = [-30.5,-58,-26.5]..[40.5,-37,44.5]!
        level
            .set_world_block(BlockPos::new(40, -39, 8), stone)
            .await;
        level
            .set_world_block(BlockPos::new(40, -38, 8), bottom_slab)
            .await;
        let z_src = level
            .spawn_mob(MobKind::Zombie, Vec3::new(4.5, -48.0, 8.5))
            .unwrap();
        let z_in = level
            .spawn_mob(MobKind::Zombie, Vec3::new(40.1, -37.5, 8.5))
            .unwrap();
        let zv_in = level
            .spawn_mob(MobKind::ZombieVillager, Vec3::new(20.5, -48.0, 8.5))
            .unwrap();
        let z_out = level
            .spawn_mob(MobKind::Zombie, Vec3::new(40.9, -48.0, 8.5))
            .unwrap();
        let zpig = level
            .spawn_mob(MobKind::ZombifiedPiglin, Vec3::new(18.5, -48.0, 8.5))
            .unwrap();
        // Far attacker at x=45.0 (> 35.0 follow_range from z_src, but within 35.0 of z_in and zv_in).
        let attacker = level
            .spawn_mob(MobKind::Skeleton, Vec3::new(45.0, -48.0, 8.5))
            .unwrap();
        level.set_mob_no_ai(attacker, true);
        // Settle one tick so everyone is active.
        level.tick().await;
        // Hurt z_src by far attacker.
        assert!(level.hurt(z_src, Some(attacker), DamageKind::Generic, 1.0));
        let mut saw_z_in = false;
        let mut saw_zv_in = false;
        for _ in 0..8 {
            level.tick().await;
            saw_z_in |= level.mob_target(z_in).expect("live mob") == Some(attacker);
            saw_zv_in |= level.mob_target(zv_in).expect("live mob") == Some(attacker);
            assert_eq!(
                level.mob_target(z_out).expect("live mob"),
                None,
                "Zombie outside unitCube.inflate(35,10,35) must not be alerted"
            );
            assert_eq!(
                level.mob_target(zpig).expect("live mob"),
                None,
                "ZombifiedPiglin must be excluded from Zombie alertOthers"
            );
        }
        assert!(
            saw_z_in,
            "Zombie at upper corner (dx=35.6, dy=10.5) inside unitCube.inflate(35,10,35) must be alerted"
        );
        assert!(
            saw_zv_in,
            "ZombieVillager inside alert AABB must be alerted by Zombie"
        );
        // Source zombie must have dropped out-of-range attacker on canContinueToUse() and not re-target.
        for _ in 0..4 {
            level.tick().await;
        }
        assert_eq!(
            level.mob_target(z_src).expect("live mob"),
            None,
            "source Zombie must drop out-of-range HurtBy target in canContinueToUse()"
        );
    }
}

#[tokio::test]
async fn a4_creeper_skeleton_zombie_target_priorities_golems_and_turtles() {
    use zcraft::nbt::NbtTag;
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    let goat_kind = MobKind::by_name("goat").unwrap();
    let turtle_kind = MobKind::by_name("turtle").unwrap();

    // 1. Creeper: ignores Goat retaliation, retaliates against Skeleton without alerting peer Creeper,
    //    and priority-1 NearestPlayer preempts active priority-2 HurtBy.
    {
        let (mut level, _rx) = zombie_scene("Hero").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(10.5, -48.0, 8.5), None, None, true);
        level.ai_budget.max_stroll_starts = 0;
        level.ai_budget.max_path_searches = 0;
        let c1 = level
            .spawn_mob(MobKind::Creeper, Vec3::new(4.5, -48.0, 8.5))
            .unwrap();
        let c2 = level
            .spawn_mob(MobKind::Creeper, Vec3::new(6.5, -48.0, 8.5))
            .unwrap();
        let goat = level
            .spawn_mob(goat_kind, Vec3::new(4.5, -48.0, 11.5))
            .unwrap();
        level.set_mob_no_ai(goat, true);
        let skel = level
            .spawn_mob(MobKind::Skeleton, Vec3::new(4.5, -48.0, 5.5))
            .unwrap();
        level.set_mob_no_ai(skel, true);

        assert!(level.hurt(c1, Some(goat), DamageKind::Generic, 1.0));
        for _ in 0..20 {
            level.tick().await;
            assert_eq!(
                level.mob_target(c1).expect("live mob"),
                None,
                "Creeper must ignore Goat"
            );
        }

        assert!(level.hurt(c1, Some(skel), DamageKind::Generic, 1.0));
        tick_until_target(&mut level, c1, skel).await;
        for _ in 0..6 {
            level.tick().await;
            assert_eq!(
                level.mob_target(c2).expect("live mob"),
                None,
                "Creeper HurtByTargetGoal must not alert peer Creepers"
            );
        }

        // Switch Player 1 to Survival -> priority-1 NearestPlayer preempts priority-2 HurtBy!
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        tick_until_target(&mut level, c1, 1).await;
    }

    // 2. Skeleton: HurtBy does not alert peer Skeleton; acquires IronGolem (mustSee=true -> forgets
    //    after 30 unseen checks = 60 ticks) while HurtBy survives past 40 unseen checks;
    //    targets baby Turtle on land only (ignores adult turtle and baby turtle in water).
    {
        let (mut level, _rx) = zombie_scene("Spectator").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
        level.ai_budget.max_stroll_starts = 0;
        level.ai_budget.max_path_searches = 0;
        let s1 = level
            .spawn_mob(MobKind::Skeleton, Vec3::new(4.5, -48.0, 8.5))
            .unwrap();
        let s2 = level
            .spawn_mob(MobKind::Skeleton, Vec3::new(5.5, -48.0, 8.5))
            .unwrap();
        let golem = level
            .spawn_mob(MobKind::IronGolem, Vec3::new(10.5, -48.0, 8.5))
            .unwrap();
        level.set_mob_no_ai(golem, true);
        tick_until_target(&mut level, s1, golem).await;
        // Put wall between s1 and golem -> s1 must drop golem after 30 unseen selector passes (~62 ticks).
        for dz in -1..=1 {
            for y in -48..=-45 {
                level
                    .set_world_block(BlockPos::new(7, y, 8 + dz), stone)
                    .await;
            }
        }
        let mut dropped_at = None;
        for t in 1..=80 {
            level.tick().await;
            if level.mob_target(s1).expect("live mob").is_none() {
                dropped_at = Some(t);
                break;
            }
        }
        assert!(
            dropped_at.is_some_and(|t| (58..=66).contains(&t)),
            "Skeleton Nearest(IronGolem) must forget unseen target near 60 ticks, dropped at {dropped_at:?}"
        );

        // Hurt s1 by golem behind wall -> HurtBy starts without LOS, does NOT alert s2,
        // and remembers past 80 ticks (unseenMemoryTicks=300 -> 150 checks).
        let _ = level.remove_entity(s2);
        let s_peer = level
            .spawn_mob(MobKind::Skeleton, Vec3::new(5.5, -48.0, 8.5))
            .unwrap();
        assert!(level.hurt(s1, Some(golem), DamageKind::Generic, 1.0));
        tick_until_target(&mut level, s1, golem).await;
        for _ in 0..80 {
            level.tick().await;
            assert_eq!(
                level.mob_target(s_peer).expect("live mob"),
                None,
                "Skeleton HurtByTargetGoal must not alert peer Skeletons"
            );
            assert_eq!(
                level.mob_target(s1).expect("live mob"),
                Some(golem),
                "Skeleton HurtByTargetGoal must retain unseen target past 80 ticks (300-tick memory)"
            );
        }
    }

    // 3. Skeleton & Zombie: Nearest(IronGolem) and Nearest(BabyTurtle) with Turtle.BABY_ON_LAND_SELECTOR.
    for mob_kind in [MobKind::Skeleton, MobKind::Zombie] {
        let (mut level, _rx) = zombie_scene("Beach").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.ai_budget.max_stroll_starts = 0;
        level.ai_budget.max_path_searches = 0;
        let hunter = level
            .spawn_mob(mob_kind, Vec3::new(4.5, -48.0, 8.5))
            .unwrap();
        // Adult turtle on land + baby turtle in water -> neither may be targeted!
        let adult_turtle = level
            .spawn_mob(turtle_kind, Vec3::new(8.5, -48.0, 8.5))
            .unwrap();
        level.set_mob_no_ai(adult_turtle, true);
        level
            .set_world_block(BlockPos::new(8, -49, 10), water)
            .await;
        let wet_baby = level
            .spawn_mob(turtle_kind, Vec3::new(8.5, -49.0, 10.5))
            .unwrap();
        let mut tag = level.entity_to_nbt(wet_baby).unwrap();
        tag.insert("Age", NbtTag::Int(-24000));
        level.remove_entity(wet_baby);
        assert!(level.spawn_entity_from_nbt(wet_baby, &tag));
        level.set_mob_no_ai(wet_baby, true);

        for _ in 0..40 {
            level.tick().await;
            assert_eq!(
                level.mob_target(hunter).expect("live mob"),
                None,
                "{mob_kind:?} must ignore adult turtle and wet baby turtle"
            );
        }

        // The source sits in a one-block depression so it cannot flood this candidate.
        assert_eq!(level.get_world_block(BlockPos::new(8, -48, 6)).await, 0);
        let dry_baby = level
            .spawn_mob(turtle_kind, Vec3::new(8.5, -48.0, 6.5))
            .unwrap();
        let mut tag2 = level.entity_to_nbt(dry_baby).unwrap();
        tag2.insert("Age", NbtTag::Int(-24000));
        level.remove_entity(dry_baby);
        assert!(level.spawn_entity_from_nbt(dry_baby, &tag2));
        level.set_mob_no_ai(dry_baby, true);
        tick_until_target(&mut level, hunter, dry_baby).await;

        // Spawn IronGolem (higher/equal priority than BabyTurtle) after removing dry_baby -> acquired!
        level.remove_entity(dry_baby);
        let golem = level
            .spawn_mob(MobKind::IronGolem, Vec3::new(9.5, -48.0, 8.5))
            .unwrap();
        level.set_mob_no_ai(golem, true);
        tick_until_target(&mut level, hunter, golem).await;
    }
}

#[tokio::test]
async fn a5_endermite_lifetime_survives_reload_and_persistence_pauses_only_aging() {
    use zcraft::nbt::NbtTag;
    let (mut level, _rx) = zombie_scene("Observer").await;
    let id = level
        .spawn_mob(MobKind::Endermite, Vec3::new(6.5, -48., 8.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(id).unwrap();
    assert_eq!(tag.get_int("Lifetime"), Some(0));
    level.remove_entity(id);
    tag.insert("Lifetime", NbtTag::Int(2398));
    tag.insert("NoAI", NbtTag::Byte(1));
    tag.insert("PersistenceRequired", NbtTag::Byte(1));
    assert!(level.spawn_entity_from_nbt(id, &tag));
    for _ in 0..4 {
        level.tick().await;
    }
    tag = level.entity_to_nbt(id).unwrap();
    assert_eq!(tag.get_int("Lifetime"), Some(2398));
    level.remove_entity(id);
    tag.insert("PersistenceRequired", NbtTag::Byte(0));
    assert!(level.spawn_entity_from_nbt(id, &tag));
    level.tick().await;
    tag = level.entity_to_nbt(id).unwrap();
    assert_eq!(tag.get_int("Lifetime"), Some(2399));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    level.tick().await;
    assert!(!level.has_entity(id));
    tag.insert("Lifetime", NbtTag::Int(2400));
    tag.insert("PersistenceRequired", NbtTag::Byte(1));
    assert!(level.spawn_entity_from_nbt(id, &tag));
    level.tick().await;
    assert!(!level.has_entity(id));
}

#[tokio::test]
async fn a5_endermite_combat() {
    let (mut level, _rx) = zombie_scene("Guest").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(4.5, -48., 8.5), None, None, true);
    let id = level
        .spawn_mob(MobKind::Endermite, Vec3::new(7.5, -48., 8.5))
        .unwrap();
    tick_until_target(&mut level, id, 1).await;
    for _ in 0..60 {
        level.tick().await;
        if level.entity_health(1).unwrap() < 20. {
            break;
        }
    }
    assert_eq!(level.entity_health(1), Some(18.));
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    tick_until_no_target(&mut level, id).await;
    let peer = level
        .spawn_mob(MobKind::Endermite, Vec3::new(10.5, -48., 8.5))
        .unwrap();
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(12.5, -48., 8.5))
        .unwrap();
    level.set_mob_no_ai(cow, true);
    assert!(level.hurt(id, Some(cow), zcraft::api::DamageKind::Melee, 1.));
    tick_until_target(&mut level, id, cow).await;
    tick_until_target(&mut level, peer, cow).await;
    level.remove_entity(cow);
    tick_until_no_target(&mut level, id).await;
    tick_until_no_target(&mut level, peer).await;
}

#[tokio::test]
async fn a5_endermite_jump() {
    for (block, roof, expected) in [
        ("powder_snow", "air", Some(MobGoal::ClimbPowderSnow)),
        ("powder_snow", "powder_snow", Some(MobGoal::ClimbPowderSnow)),
        ("powder_snow", "stone", None),
        ("water", "water", Some(MobGoal::Float)),
    ] {
        let (mut level, _rx) = zombie_scene("Observer").await;
        for (y, name) in [(-48, block), (-47, roof)] {
            let state = GameRegistries::global()
                .block_state_id(&format!("minecraft:{name}"))
                .unwrap();
            level.set_world_block(BlockPos::new(8, y, 8), state).await;
        }
        let pos = Vec3::new(8.5, -48., 8.5);
        let id = level.spawn_mob(MobKind::Endermite, pos).unwrap();
        level.set_entity_transform(id, pos, None, None, true);
        level.tick().await;
        for goal in [MobGoal::ClimbPowderSnow, MobGoal::Float] {
            assert_eq!(
                level.mob_is_goal_running(id, goal),
                expected == Some(goal),
                "{block} {roof} {goal:?}"
            );
        }
        if expected == Some(MobGoal::ClimbPowderSnow) {
            assert!(level.entity_position(id).unwrap().y > pos.y);
        }
        level.set_entity_transform(id, Vec3::new(3.5, -48., 8.5), None, None, true);
        for _ in 0..6 {
            level.tick().await;
        }
        assert!(!level.mob_is_goal_running(id, MobGoal::ClimbPowderSnow));
        assert!(!level.mob_is_goal_running(id, MobGoal::Float));
    }
}

#[tokio::test]
async fn a5_endermite_idle() {
    let (mut level, _rx) = zombie_scene("Observer").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(4.5, -48., 8.5), None, None, true);
    let id = level
        .spawn_mob(MobKind::Endermite, Vec3::new(8.5, -48., 8.5))
        .unwrap();
    for goal in [
        MobGoal::LookAtPlayer,
        MobGoal::RandomLookAround,
        MobGoal::RandomStroll,
    ] {
        for _ in 0..1200 {
            if goal == MobGoal::LookAtPlayer {
                // Keep the observer within sight even if RandomStroll starts first.
                let mut observer = level.entity_position(id).unwrap();
                observer.x -= 4.0;
                level.set_entity_transform(1, observer, None, None, true);
            }
            level.tick().await;
            if level.mob_is_goal_running(id, goal) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(id, goal), "{goal:?}");
        assert!(level.remove_mob_goal(id, goal));
        assert!(!level.mob_is_goal_running(id, goal));
    }
}

#[tokio::test]
async fn a5_endermite_and_giant_match_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(
        include_str!("fixtures/ai/a5_endermite.json"),
        &["--endermites"],
    );
    let (mut level, _rx) = a4_scene().await;
    let mut mites = Vec::new();
    for (name, x, life, persistent) in [
        ("aging", 4.5, 2398, 0),
        ("paused", 8.5, 2398, 1),
        ("expired", 12.5, 2400, 1),
    ] {
        let id = level
            .spawn_mob(MobKind::Endermite, Vec3::new(x, 80., 4.5))
            .unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        level.remove_entity(id);
        tag.insert("NoAI", NbtTag::Byte(1));
        tag.insert("Lifetime", NbtTag::Int(life));
        tag.insert("PersistenceRequired", NbtTag::Byte(persistent));
        assert!(level.spawn_entity_from_nbt(id, &tag));
        mites.push((name, id));
    }
    let start = Vec3::new(28.5, 80., 4.5);
    let giant = level.spawn_mob(MobKind::Giant, start).unwrap();
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(34.5, 80., 4.5))
        .unwrap();
    level.set_mob_no_ai(cow, true);
    assert!(level.hurt(giant, Some(cow), zcraft::api::DamageKind::Generic, 4.));
    let mut tick = 0;
    for frame in frames {
        while tick < frame["tick"].as_u64().unwrap() {
            level.tick().await;
            tick += 1;
            assert_eq!(level.mob_target(giant), Some(None));
        }
        for &(name, id) in &mites {
            let life = level
                .entity_to_nbt(id)
                .map(|tag| tag.get_int("Lifetime").unwrap())
                .unwrap_or(-1);
            assert_eq!(frame[name], life, "{name} tick {tick}");
        }
        let pos = level.entity_position(giant).unwrap();
        assert_eq!(
            frame["giant_stationary"],
            (pos.x - start.x).abs() + (pos.z - start.z).abs() < 1e-6,
            "tick {tick}"
        );
        assert_eq!(
            frame["health"].as_f64().unwrap(),
            f64::from(level.entity_health(giant).unwrap())
        );
    }
}

async fn phantom_test_level() -> (ServerLevel, OutboundReceiver) {
    let (mut level, handle) = make_level();
    let rx = join(&mut level, &handle, 1, "Steve").await;
    level.day_time = 18_000;
    level.ai_budget.max_path_searches = 0;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.time_since_rest = 72_000;
        })
        .unwrap();
    (level, rx)
}

async fn a5_witch_scene() -> (ServerLevel, OutboundReceiver) {
    let (mut level, handle) = make_level();
    let rx = join(&mut level, &handle, 1, "Steve").await;
    level.day_time = 18_000;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.set_entity_transform(1, Vec3::new(14.5, -48.0, 14.5), None, None, true);
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    (level, rx)
}

#[tokio::test]
async fn a5_witch_goals_potions_drinking_and_raider_heal() {
    // Idle goals run and float is registered at its Witch priority.
    let (mut level, mut rx) = a5_witch_scene().await;
    let witch = level
        .spawn_mob(MobKind::Witch, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    // Idle goals run; FloatGoal only admits in fluid.
    let mut saw_idle = false;
    for _ in 0..400 {
        level.tick().await;
        if level.mob_is_goal_running(witch, MobGoal::RandomStroll)
            || level.mob_is_goal_running(witch, MobGoal::LookAtPlayer)
            || level.mob_is_goal_running(witch, MobGoal::RandomLookAround)
        {
            saw_idle = true;
            break;
        }
    }
    assert!(saw_idle, "witch idle goals should run");

    // Water breathing drinking and effect apply.
    let regs = GameRegistries::global();
    let water = regs.block_state_id("minecraft:water").unwrap();
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    for x in 7..=9 {
        for z in 7..=9 {
            if x != 8 || z != 8 {
                for y in -48..=-42 {
                    level.set_world_block(BlockPos::new(x, y, z), stone).await;
                }
            }
        }
    }
    for y in -48..=-42 {
        level.set_world_block(BlockPos::new(8, y, 8), water).await;
    }
    for _ in 0..5 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(witch, MobGoal::Float));
    let mut saw_drinking = false;
    for _ in 0..400 {
        level.tick().await;
        if let Some((true, time, potion, ..)) = level.mob_witch_state(witch) {
            saw_drinking = true;
            assert!(time > 0);
            assert_eq!(potion.as_deref(), Some("minecraft:water_breathing"));
            break;
        }
    }
    assert!(saw_drinking, "witch should drink water breathing");
    for _ in 0..40 {
        level.tick().await;
    }
    assert!(level.has_effect(witch, "minecraft:water_breathing"));
    assert_eq!(
        level.mob_witch_state(witch).map(|s| s.0),
        Some(false),
        "finished drinking clears using item"
    );

    use zcraft::protocol::entity_data::{
        DATA_WITCH_USING_ITEM, EntityDataValue, decode_set_entity_data,
    };
    let drinking_updates: Vec<_> = drain(&mut rx)
        .iter()
        .filter(|packet| packet.id == ids::PLAY_CB_SET_ENTITY_DATA)
        .filter_map(|packet| decode_set_entity_data(&packet.body).ok())
        .filter(|(id, _)| *id == witch)
        .flat_map(|(_, data)| data)
        .filter_map(|entry| match entry {
            (DATA_WITCH_USING_ITEM, EntityDataValue::Boolean(value)) => Some(value),
            _ => None,
        })
        .collect();
    assert!(
        drinking_updates.ends_with(&[true, false]),
        "{drinking_updates:?}"
    );

    // Potion throw selection and hurt-by raider ignore.
    let (mut level, _rx) = a5_witch_scene().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    let witch = level
        .spawn_mob(MobKind::Witch, Vec3::new(8.5, -48.0, -1.5))
        .unwrap();
    tick_until_target(&mut level, witch, 1).await;
    // Damage from a raider is ignored by HurtByTargetGoal (Raider.class ignore).
    let vind = level
        .spawn_mob(
            MobKind::by_name("minecraft:vindicator").unwrap(),
            Vec3::new(9.5, -48.0, -2.5),
        )
        .unwrap();
    assert!(level.hurt(witch, Some(vind), DamageKind::Melee, 1.0));
    for _ in 0..4 {
        level.tick().await;
    }
    assert_eq!(level.mob_target(witch), Some(Some(1)));

    // Relocate to test close-range poison selection and heal raider.
    level.remove_entity(witch);
    level.remove_entity(vind);
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    let witch = level
        .spawn_mob(MobKind::Witch, Vec3::new(8.5, -48.0, 2.5))
        .unwrap();
    tick_until_target(&mut level, witch, 1).await;
    let mut potion = None;
    for _ in 0..120 {
        level.tick().await;
        if level.any_projectile(|p| {
            if p.kind == ProjectileKind::SplashPotion {
                potion = p.potion_name.clone();
                true
            } else {
                false
            }
        }) {
            break;
        }
    }
    assert_eq!(potion.as_deref(), Some("minecraft:poison"));

    // Heal injured raider during active raid, then attackPlayers disabled by cooldown.
    let (mut level, _rx) = a5_witch_scene().await;
    let witch = level
        .spawn_mob(MobKind::Witch, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    let vind = level
        .spawn_mob(
            MobKind::by_name("minecraft:vindicator").unwrap(),
            Vec3::new(6.5, -48.0, 8.5),
        )
        .unwrap();
    level.set_mob_no_ai(vind, true);
    let hp = level.entity_health(vind).unwrap();
    assert!(level.hurt(vind, None, DamageKind::Generic, hp - 2.0));
    assert!(level.set_mob_witch_raid_active(witch, true));
    let mut healed = false;
    for _ in 0..160 {
        level.tick().await;
        if level.any_projectile(|p| {
            p.kind == ProjectileKind::SplashPotion
                && p.potion_name.as_deref() == Some("minecraft:healing")
        }) {
            healed = true;
            break;
        }
    }
    assert!(healed, "witch should throw healing at injured raider");
    let cooldown = level.mob_witch_state(witch).unwrap().3;
    assert!(cooldown > 0);
    assert_eq!(level.mob_target(witch), Some(None));
}

#[tokio::test]
async fn a5_witch_heal_raider_cooldown_and_magic_resistance() {
    let (mut level, _rx) = a5_witch_scene().await;
    let witch = level
        .spawn_mob(MobKind::Witch, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    level.set_mob_no_ai(witch, true);
    assert_eq!(level.entity_health(witch), Some(26.0));
    assert!(level.hurt(witch, None, DamageKind::Magic, 10.0));
    assert_eq!(level.entity_health(witch), Some(24.5));
    for _ in 0..21 {
        level.tick().await;
    }
    assert!(level.hurt(witch, None, DamageKind::Melee, 4.0));
    assert_eq!(level.entity_health(witch), Some(20.5));
    let before = level.entity_health(witch);
    assert!(!level.hurt(witch, Some(witch), DamageKind::Magic, 10.0));
    assert_eq!(level.entity_health(witch), before);

    // Cooldown blocks attackPlayers acquisition until it reaches zero.
    let (mut level, _rx) = a5_witch_scene().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48.0, 8.5), None, None, true);
    let witch = level
        .spawn_mob(MobKind::Witch, Vec3::new(8.5, -48.0, 1.5))
        .unwrap();
    assert!(level.set_mob_witch_raid_active(witch, true));
    let vind = level
        .spawn_mob(
            MobKind::by_name("minecraft:vindicator").unwrap(),
            Vec3::new(6.5, -48.0, 1.5),
        )
        .unwrap();
    level.set_mob_no_ai(vind, true);
    let hp = level.entity_health(vind).unwrap();
    assert!(level.hurt(vind, None, DamageKind::Generic, hp - 2.0));
    let mut saw_heal_target = false;
    for _ in 0..100 {
        level.tick().await;
        if level.mob_target(witch) == Some(Some(vind)) {
            saw_heal_target = true;
            break;
        }
    }
    assert!(saw_heal_target, "active raid should target injured raider");
    assert!(level.mob_witch_state(witch).unwrap().3 > 0);
    // Remove raider; while cooldown is active Witch does not acquire the player.
    level.remove_entity(vind);
    let mut blocked = 0;
    for _ in 0..20 {
        level.tick().await;
        if level.mob_target(witch) == Some(None) {
            blocked += 1;
        }
    }
    assert!(blocked > 0, "attackPlayers blocked during heal cooldown");
}

#[tokio::test]
async fn a5_witch_matches_dedicated_paper() {
    let frames = paper_ai_frames(include_str!("fixtures/ai/a5_witch.json"), &["--witch"]);
    let expected = &frames[0];
    let (mut level, _rx) = a5_witch_scene().await;
    let regs = GameRegistries::global();
    let water = regs.block_state_id("minecraft:water").unwrap();
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    for x in 7..=9 {
        for z in 7..=9 {
            if x != 8 || z != 8 {
                for y in -48..=-42 {
                    level.set_world_block(BlockPos::new(x, y, z), stone).await;
                }
            }
        }
    }
    for y in -48..=-42 {
        level.set_world_block(BlockPos::new(8, y, 8), water).await;
    }
    let witch = level
        .spawn_mob(MobKind::Witch, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    level.set_mob_no_ai(witch, true);
    for _ in 0..160 {
        level.tick().await;
        if level.mob_witch_state(witch).unwrap().0 {
            break;
        }
    }
    let hand = |level: &ServerLevel| {
        level
            .entities
            .get_comp::<zcraft::entity::HandEquipment>(witch)
            .unwrap()
            .main_hand
            .clone()
    };
    assert_eq!(
        hand(&level).components().potion_id.as_deref(),
        Some("minecraft:water_breathing")
    );
    assert_eq!(
        level.witch_movement_speed(witch),
        expected["drinking_speed"].as_f64()
    );
    for _ in 0..32 {
        level.tick().await;
    }
    assert_eq!(expected["holding_after_32"], !hand(&level).is_empty());
    assert_eq!(level.mob_witch_state(witch).unwrap().1, 0);
    assert!(!level.has_effect(witch, "minecraft:water_breathing"));
    level.tick().await;
    assert_eq!(expected["holding_after_33"], !hand(&level).is_empty());
    assert_eq!(level.witch_movement_speed(witch), Some(0.25));
    let air = level.entity_living(witch).unwrap().air_supply;
    for _ in 0..5 {
        level.tick().await;
    }
    assert_eq!(
        expected["air_change"],
        level.entity_living(witch).unwrap().air_supply - air
    );
    assert_eq!(
        expected["drinks_water_breathing"],
        level.has_effect(witch, "minecraft:water_breathing")
    );

    let (mut level, _rx) = a5_witch_scene().await;
    let resist = level
        .spawn_mob(MobKind::Witch, Vec3::new(8.5, -48.0, 8.5))
        .unwrap();
    level.set_mob_no_ai(resist, true);
    assert!(level.hurt(resist, None, DamageKind::Magic, 10.0));
    assert_eq!(
        expected["magic_resistance_15pct"],
        level.entity_health(resist) == Some(24.5)
    );
    assert_eq!(
        expected["movement_speed_matches"],
        (MobKind::Witch.move_speed() - 0.25).abs() < 1e-9
    );
}

#[tokio::test]
async fn a5_phantom_target_scan_insomnia_and_config() {
    let (mut level, _rx) = phantom_test_level().await;
    level.with_player_mut(1, |p| p.time_since_rest = 0).unwrap();
    let phantom = level
        .spawn_mob(MobKind::Phantom, Vec3::new(8.5, -30.0, 8.5))
        .unwrap();
    for _ in 0..80 {
        level.tick().await;
    }
    assert_eq!(level.mob_target(phantom), Some(None));
    level
        .with_player_mut(1, |p| p.time_since_rest = 72_000)
        .unwrap();
    let mut targeted = false;
    for _ in 0..80 {
        level.tick().await;
        if level.mob_target(phantom) == Some(Some(1)) {
            targeted = true;
            break;
        }
    }
    assert!(targeted, "insomniac player should be targeted");
    let (mut level, _rx) = phantom_test_level().await;
    level.with_player_mut(1, |p| p.time_since_rest = 0).unwrap();
    level
        .dimensions
        .get_mut(zcraft::world::DIM_OVERWORLD)
        .unwrap()
        .runtime
        .phantoms_only_attack_insomniacs = Some(false);
    let phantom = level
        .spawn_mob(MobKind::Phantom, Vec3::new(8.5, -30.0, 8.5))
        .unwrap();
    let mut targeted = false;
    for _ in 0..80 {
        level.tick().await;
        if level.mob_target(phantom) == Some(Some(1)) {
            targeted = true;
            break;
        }
    }
    assert!(targeted, "config-disabled insomniac gate should target");
}

#[tokio::test]
async fn a5_phantom_circle_swoop_bite_cat_and_relocation() {
    // 1. Swoop and bite a survival insomniac player (size 2 => 8 damage).
    let (mut level, _rx) = phantom_test_level().await;
    let phantom = level
        .spawn_mob(MobKind::Phantom, Vec3::new(8.5, -35.0, 8.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(phantom).unwrap();
    tag.insert("size", zcraft::nbt::NbtTag::Int(2));
    tag.insert("anchor_pos", zcraft::nbt::NbtTag::IntArray(vec![8, -30, 8]));
    level.remove_entity(phantom);
    assert!(level.spawn_entity_from_nbt(phantom, &tag));
    let mut first_hit = None;
    for _ in 0..300 {
        level.tick().await;
        let hp = level.entity_health(1).unwrap();
        if hp < 20.0 {
            first_hit = Some(hp);
            break;
        }
    }
    assert_eq!(
        first_hit,
        Some(12.0),
        "size 2 phantom bite should deal 8 damage"
    );

    // 2. Cat nearby interrupts the swoop before the bite.
    let (mut level, _rx) = phantom_test_level().await;
    for dx in [-8.0, 0.0, 8.0] {
        for dz in [-8.0, 0.0, 8.0] {
            let cat = level
                .spawn_mob(MobKind::Cat, Vec3::new(8.5 + dx, -48.0, 8.5 + dz))
                .unwrap();
            level.set_mob_no_ai(cat, true);
        }
    }
    level
        .spawn_mob_finalized_in(
            zcraft::world::DIM_OVERWORLD,
            MobKind::Phantom,
            Vec3::new(8.5, -35.0, 8.5),
        )
        .unwrap();
    for tick in 0..200 {
        level.tick().await;
        if level.entity_health(1) != Some(20.0) {
            eprintln!("tick {tick} hp {:?}", level.entity_health(1));
            break;
        }
    }
    assert_eq!(level.entity_health(1), Some(20.0), "cat scares phantom");

    // 3. Without target circle around anchor and NBT anchor/size/burn flag roundtrip.
    let (mut level, _rx) = phantom_test_level().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    let phantom = level
        .spawn_mob(MobKind::Phantom, Vec3::new(8.5, -35.0, 8.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(phantom).unwrap();
    tag.insert("anchor_pos", zcraft::nbt::NbtTag::IntArray(vec![8, -35, 8]));
    tag.insert("Paper.ShouldBurnInDay", zcraft::nbt::NbtTag::Byte(0));
    level.remove_entity(phantom);
    assert!(level.spawn_entity_from_nbt(phantom, &tag));
    let start = level.entity_position(phantom).unwrap();
    for _ in 0..60 {
        level.tick().await;
    }
    let moved = level.entity_position(phantom).unwrap();
    assert!(
        (moved.x - start.x).hypot(moved.z - start.z) > 2.0,
        "phantom should circle around anchor"
    );
    assert!(moved.y > -47.0, "circling phantom should stay airborne");
    let saved = level.entity_to_nbt(phantom).unwrap();
    assert!(saved.get("anchor_pos").is_some());
    assert_eq!(saved.get_int("size"), Some(0));
    assert_eq!(saved.get_byte("Paper.ShouldBurnInDay"), Some(0));

    // 4. Daylight burn respects Paper.ShouldBurnInDay=false.
    level.day_time = 6000;
    let burning = level
        .spawn_mob(MobKind::Phantom, Vec3::new(-20.5, -35.0, -20.5))
        .unwrap();
    for _ in 0..250 {
        level.tick().await;
    }
    assert_eq!(
        level.entity_health(burning),
        Some(20.0),
        "ShouldBurnInDay=false must block daylight ignition"
    );
}

#[tokio::test]
async fn a5_phantom_matches_dedicated_paper() {
    let frames = paper_ai_frames(include_str!("fixtures/ai/a5_phantom.json"), &["--phantom"]);
    let expected = &frames[0];
    let (mut level, _rx) = phantom_test_level().await;
    let phantom = level
        .spawn_mob(MobKind::Phantom, Vec3::new(8.5, -35.0, 8.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(phantom).unwrap();
    tag.insert("size", zcraft::nbt::NbtTag::Int(2));
    tag.insert("anchor_pos", zcraft::nbt::NbtTag::IntArray(vec![8, -30, 8]));
    tag.insert("Paper.ShouldBurnInDay", zcraft::nbt::NbtTag::Byte(0));
    level.remove_entity(phantom);
    assert!(level.spawn_entity_from_nbt(phantom, &tag));
    let nbt = level.entity_to_nbt(phantom).unwrap();
    assert_eq!(expected["size_nbt"], nbt.get_int("size") == Some(2));
    assert_eq!(
        expected["anchor_nbt"],
        matches!(nbt.get("anchor_pos"), Some(zcraft::nbt::NbtTag::IntArray(v)) if v == &vec![8, -30, 8])
    );
    assert_eq!(
        expected["should_burn_flag"],
        nbt.get_byte("Paper.ShouldBurnInDay") == Some(0)
    );

    // Attack damage attribute 6 + size = 8, observed through a bite.
    let mut hit = None;
    for _ in 0..300 {
        level.tick().await;
        let hp = level.entity_health(1).unwrap();
        if hp < 20.0 {
            hit = Some(hp);
            break;
        }
    }
    assert_eq!(expected["attack_damage_size_scaled"], hit == Some(12.0));

    // Circle from explicit anchor stays airborne and moves horizontally.
    let (mut level, _rx) = phantom_test_level().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    let phantom = level
        .spawn_mob(MobKind::Phantom, Vec3::new(8.5, -35.0, 8.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(phantom).unwrap();
    tag.insert("anchor_pos", zcraft::nbt::NbtTag::IntArray(vec![8, -30, 8]));
    tag.insert("Paper.ShouldBurnInDay", zcraft::nbt::NbtTag::Byte(0));
    level.remove_entity(phantom);
    assert!(level.spawn_entity_from_nbt(phantom, &tag));
    let start = level.entity_position(phantom).unwrap();
    for _ in 0..80 {
        level.tick().await;
    }
    let moved = level.entity_position(phantom).unwrap();
    assert_eq!(
        expected["circle_moves"],
        (moved.x - start.x).hypot(moved.z - start.z) > 0.5 && moved.y > -46.0
    );

    // Daylight burn flag.
    level.day_time = 6000;
    let dark = level
        .spawn_mob(MobKind::Phantom, Vec3::new(2.5, -35.0, 2.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(dark).unwrap();
    tag.insert("Paper.ShouldBurnInDay", zcraft::nbt::NbtTag::Byte(0));
    level.remove_entity(dark);
    assert!(level.spawn_entity_from_nbt(dark, &tag));
    let burn = level
        .spawn_mob(MobKind::Phantom, Vec3::new(12.5, -35.0, 2.5))
        .unwrap();
    for _ in 0..250 {
        level.tick().await;
    }
    assert_eq!(
        expected["dark_stays_unburned"],
        level.entity_health(dark) == Some(20.0)
    );
    assert_eq!(
        expected["default_burns_in_day"],
        level.entity_health(burn).is_some_and(|hp| hp < 20.0)
    );
}

#[tokio::test]
async fn a5_enderman_goals_block_carry_and_endermite_target() {
    use zcraft::nbt::NbtCompound;
    use zcraft::nbt::NbtTag;
    let regs = GameRegistries::global();
    let dirt = regs.block_state_id("minecraft:dirt").unwrap();
    let water = regs.block_state_id("minecraft:water").unwrap();

    // 1. FloatGoal runs in water and stops once the Enderman is on dry land.
    let (mut level, _rx) = a4_scene().await;
    for x in 3..=5 {
        for z in 3..=5 {
            level.set_world_block(BlockPos::new(x, 80, z), water).await;
        }
    }
    let swimmer = level
        .spawn_mob(MobKind::Enderman, Vec3::new(4.5, 80., 4.5))
        .unwrap();
    level.tick().await;
    assert!(
        level.mob_is_goal_running(swimmer, MobGoal::Float),
        "Enderman must float in water"
    );
    assert!(level.remove_mob_goal(swimmer, MobGoal::Float));
    assert!(!level.mob_is_goal_running(swimmer, MobGoal::Float));

    // 2. Idle goals: RandomStroll, LookAtPlayer and RandomLookAround.
    let (mut level, _rx) = a4_scene().await;
    let idle = level
        .spawn_mob(MobKind::Enderman, Vec3::new(10.5, 80., 10.5))
        .unwrap();
    level.set_entity_transform(1, Vec3::new(14., 80., 10.), None, None, true);
    for goal in [
        MobGoal::RandomStroll,
        MobGoal::LookAtPlayer,
        MobGoal::RandomLookAround,
    ] {
        level.set_entity_transform(idle, Vec3::new(10.5, 80., 10.5), None, None, true);
        for _ in 0..1200 {
            level.tick().await;
            if level.mob_is_goal_running(idle, goal) {
                break;
            }
        }
        assert!(
            level.mob_is_goal_running(idle, goal),
            "Enderman must run {goal:?}"
        );
        assert!(level.remove_mob_goal(idle, goal));
        assert!(!level.mob_is_goal_running(idle, goal));
    }

    // 3. EndermanTakeBlock carries a holdable dirt block only when mob_griefing is on.
    let (mut level, _rx) = a4_scene().await;
    level.level_data.mob_griefing = true;
    for x in 2..=6 {
        for y in 80..=82 {
            for z in 2..=6 {
                if (x, z) != (4, 4) {
                    level.set_world_block(BlockPos::new(x, y, z), dirt).await;
                }
            }
        }
    }
    let taker = level
        .spawn_mob(MobKind::Enderman, Vec3::new(4.5, 80., 4.5))
        .unwrap();
    for goal in [
        MobGoal::RandomStroll,
        MobGoal::LookAtPlayer,
        MobGoal::RandomLookAround,
    ] {
        level.remove_mob_goal(taker, goal);
    }
    let mut saw_take = false;
    let mut carried_name = None;
    for _ in 0..1200 {
        level.tick().await;
        saw_take |= level.mob_is_goal_running(taker, MobGoal::EndermanTakeBlock);
        carried_name = level
            .entity_to_nbt(taker)
            .and_then(|tag| tag.get_compound("carriedBlockState").cloned())
            .and_then(|c| c.get_string("Name").map(str::to_owned));
        if carried_name.is_some() {
            break;
        }
    }
    assert!(saw_take, "EndermanTakeBlock must run");
    assert_eq!(carried_name.as_deref(), Some("minecraft:dirt"));

    // 4. EndermanLeaveBlock places the carried block and clears carriedBlockState.
    let seed = (0..1_000_000)
        .find(|&seed| {
            let mut rng = zcraft::world::noise::LegacyRandomSource::new(seed);
            rng.next_u32_bounded(2000) == 0 && {
                rng.next_f64();
                rng.next_f64() < 0.5
            }
        })
        .unwrap();
    let (mut level, _rx) = a4_scene_with_seed(seed).await;
    level.level_data.mob_griefing = true;
    let leaver = level
        .spawn_mob(MobKind::Enderman, Vec3::new(8.5, 80., 8.5))
        .unwrap();
    for goal in [
        MobGoal::RandomStroll,
        MobGoal::LookAtPlayer,
        MobGoal::RandomLookAround,
    ] {
        level.remove_mob_goal(leaver, goal);
    }
    let mut tag = level.entity_to_nbt(leaver).unwrap();
    let mut carried = NbtCompound::new();
    carried.insert("Name", NbtTag::String("minecraft:dirt".into()));
    tag.insert("carriedBlockState", NbtTag::Compound(carried));
    level.remove_entity(leaver);
    assert!(level.spawn_entity_from_nbt(leaver, &tag));
    for goal in [
        MobGoal::RandomStroll,
        MobGoal::LookAtPlayer,
        MobGoal::RandomLookAround,
    ] {
        level.remove_mob_goal(leaver, goal);
    }
    assert!(
        level
            .entity_to_nbt(leaver)
            .unwrap()
            .get_compound("carriedBlockState")
            .is_some()
    );
    let mut saw_leave = false;
    for _ in 0..30000 {
        level.tick().await;
        if level.mob_is_goal_running(leaver, MobGoal::EndermanLeaveBlock) {
            saw_leave = true;
            if level
                .entity_to_nbt(leaver)
                .unwrap()
                .get_compound("carriedBlockState")
                .is_none()
            {
                break;
            }
        }
    }
    assert!(saw_leave, "EndermanLeaveBlock must run");
    assert!(
        level
            .entity_to_nbt(leaver)
            .unwrap()
            .get_compound("carriedBlockState")
            .is_none(),
        "carried block must be placed"
    );
    let mut placed = false;
    for x in 6..=11 {
        for y in 80..=82 {
            for z in 6..=11 {
                placed |= level
                    .get_world_block_sync(zcraft::world::DIM_OVERWORLD, BlockPos::new(x, y, z))
                    == dirt;
            }
        }
    }
    assert!(placed, "a dirt block must be placed near the Enderman");

    // 5. mob_griefing=false blocks both take and leave.
    let (mut level, _rx) = a4_scene().await;
    level.level_data.mob_griefing = false;
    for x in 2..=6 {
        for y in 80..=82 {
            for z in 2..=6 {
                if (x, z) != (4, 4) {
                    level.set_world_block(BlockPos::new(x, y, z), dirt).await;
                }
            }
        }
    }
    let quiet = level
        .spawn_mob(MobKind::Enderman, Vec3::new(4.5, 80., 4.5))
        .unwrap();
    for goal in [
        MobGoal::RandomStroll,
        MobGoal::LookAtPlayer,
        MobGoal::RandomLookAround,
    ] {
        level.remove_mob_goal(quiet, goal);
    }
    let mut quiet_tag = level.entity_to_nbt(quiet).unwrap();
    let mut quiet_carried = NbtCompound::new();
    quiet_carried.insert("Name", NbtTag::String("minecraft:dirt".into()));
    quiet_tag.insert("carriedBlockState", NbtTag::Compound(quiet_carried));
    level.remove_entity(quiet);
    assert!(level.spawn_entity_from_nbt(quiet, &quiet_tag));
    for goal in [
        MobGoal::RandomStroll,
        MobGoal::LookAtPlayer,
        MobGoal::RandomLookAround,
    ] {
        level.remove_mob_goal(quiet, goal);
    }
    for _ in 0..120 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(quiet, MobGoal::EndermanTakeBlock));
        assert!(!level.mob_is_goal_running(quiet, MobGoal::EndermanLeaveBlock));
    }
    assert!(
        level
            .entity_to_nbt(quiet)
            .unwrap()
            .get_compound("carriedBlockState")
            .is_some()
    );

    // 6. NearestEndermite targets an Endermite without requiring player provocation.
    let (mut level, _rx) = a4_scene().await;
    level.level_data.mob_griefing = false;
    let enderman = level
        .spawn_mob(MobKind::Enderman, Vec3::new(8.5, 80., 8.5))
        .unwrap();
    let endermite = level
        .spawn_mob(MobKind::Endermite, Vec3::new(11.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(endermite, true);
    level.remove_mob_goal(enderman, MobGoal::MeleeChase);
    tick_until_target(&mut level, enderman, endermite).await;
    assert_eq!(level.mob_target(enderman), Some(Some(endermite)));
}

#[tokio::test]
async fn a5_enderman_stare_pumpkin_freeze_and_teleport() {
    fn aim_player(level: &mut ServerLevel, player_pos: Vec3, target_eye: Vec3) {
        let player_eye = Vec3::new(player_pos.x, player_pos.y + 1.62, player_pos.z);
        let dx = target_eye.x - player_eye.x;
        let dy = target_eye.y - player_eye.y;
        let dz = target_eye.z - player_eye.z;
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        let yaw = -dx.atan2(dz).to_degrees();
        let pitch = -(dy / dist).asin().to_degrees();
        assert!(level.set_entity_transform(
            1,
            player_pos,
            Some(yaw as f32),
            Some(pitch as f32),
            true
        ));
    }

    let player_pos = Vec3::new(14.5, 80., 10.5);
    let mob_pos = Vec3::new(9.5, 80., 10.5);
    let mob_eye = Vec3::new(
        mob_pos.x,
        mob_pos.y + MobKind::Enderman.eye_height(),
        mob_pos.z,
    );

    // 1. Staring at an Enderman starts EndermanLookForPlayer, then freezes it.
    let (mut level, _rx) = a4_scene().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    aim_player(&mut level, player_pos, mob_eye);
    let stared = level.spawn_mob(MobKind::Enderman, mob_pos).unwrap();
    tick_until_target(&mut level, stared, 1).await;
    tick_until_goal(&mut level, stared, MobGoal::EndermanFreezeWhenLookedAt).await;
    assert_eq!(level.mob_target(stared), Some(Some(1)));
    assert!(!level.mob_is_goal_running(stared, MobGoal::MeleeChase));

    // 2. A carved pumpkin blocks stare detection; removing it restores the goal.
    let (mut level, _rx) = a4_scene().await;
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory.set(
                5,
                ItemStack::from_name("minecraft:carved_pumpkin", 1).unwrap(),
            );
        })
        .unwrap();
    aim_player(&mut level, player_pos, mob_eye);
    let disguised = level.spawn_mob(MobKind::Enderman, mob_pos).unwrap();
    for goal in [
        MobGoal::RandomStroll,
        MobGoal::LookAtPlayer,
        MobGoal::RandomLookAround,
    ] {
        level.remove_mob_goal(disguised, goal);
    }
    for _ in 0..80 {
        level.tick().await;
        assert_eq!(level.mob_target(disguised), Some(None));
        assert!(!level.mob_is_goal_running(disguised, MobGoal::EndermanFreezeWhenLookedAt));
    }
    level
        .with_player_mut(1, |p| p.inventory.set(5, ItemStack::empty()))
        .unwrap();
    tick_until_target(&mut level, disguised, 1).await;
    tick_until_goal(&mut level, disguised, MobGoal::EndermanFreezeWhenLookedAt).await;

    // 3. Provoked Enderman targets the player and runs MeleeChase while not stared at.
    let (mut level, _rx) = a4_scene().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, player_pos, Some(180.0), Some(0.0), true);
    let provoked = level.spawn_mob(MobKind::Enderman, mob_pos).unwrap();
    assert!(level.hurt(provoked, Some(1), DamageKind::Melee, 1.0));
    tick_until_target(&mut level, provoked, 1).await;
    tick_until_goal(&mut level, provoked, MobGoal::MeleeChase).await;
    assert!(!level.mob_is_goal_running(provoked, MobGoal::EndermanFreezeWhenLookedAt));

    // 4. Arrow immunity repeatedly teleports without dealing damage.
    let (mut level, _rx) = a4_scene().await;
    let shooter = level
        .spawn_mob(MobKind::Enderman, Vec3::new(24.5, 80., 8.5))
        .unwrap();
    let start = level.entity_position(shooter).unwrap();
    assert_eq!(level.entity_health(shooter), Some(40.0));
    assert!(!level.hurt(shooter, Some(1), DamageKind::Arrow, 4.0));
    assert_eq!(level.entity_health(shooter), Some(40.0));
    let moved = level.entity_position(shooter).unwrap();
    assert!(
        moved.distance_squared(start) > 1.0,
        "arrow must trigger teleport: {start:?} -> {moved:?}"
    );

    // 5. Water deals damage and teleports the Enderman out.
    let (mut level, _rx) = a4_scene().await;
    enderman_landing_floor(
        &mut level,
        GameRegistries::global()
            .block_state_id("minecraft:dirt")
            .unwrap(),
    )
    .await;
    for x in 3..=5 {
        for z in 3..=5 {
            level
                .set_world_block(BlockPos::new(x, 80, z), water_state())
                .await;
        }
    }
    let wet = level
        .spawn_mob(MobKind::Enderman, Vec3::new(4.5, 80., 4.5))
        .unwrap();
    let start = level.entity_position(wet).unwrap();
    let mut escaped = false;
    for _ in 0..80 {
        level.tick().await;
        let hp = level.entity_health(wet).unwrap_or(40.0);
        let pos = level.entity_position(wet).unwrap();
        if hp < 40.0 && (pos.x - start.x).powi(2) + (pos.z - start.z).powi(2) > 2.0 {
            escaped = true;
            break;
        }
    }
    assert!(escaped, "water must hurt and teleport the Enderman");
}

fn water_state() -> u32 {
    GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap()
}

/// a4_scene uses SuperflatGenerator, which also has ground at y = -48. Add an
/// intermediate floor so Enderman random teleports below y = 79 stay near the
/// probe area instead of landing 128 blocks down and despawning.
async fn enderman_landing_floor(level: &mut ServerLevel, block: u32) {
    for cpos in level.chunks.loaded_positions().await {
        let chunk = level.chunks.get_or_load_chunk(cpos).await.unwrap();
        let mut chunk = chunk.write().unwrap();
        for x in 0..16 {
            for z in 0..16 {
                chunk.set_block(x, 47, z, block);
            }
        }
    }
}

fn a5_spiders() -> [MobKind; 2] {
    [
        MobKind::Spider,
        MobKind::by_name("minecraft:cave_spider").unwrap(),
    ]
}

#[tokio::test]
async fn a5_spider_light_retaliation_and_disengagement() {
    for kind in a5_spiders() {
        let (mut level, _rx) = zombie_scene("Observer").await;
        level.day_time = 6000;
        level.ai_budget.max_path_searches = 0;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(2.5, -48., 8.5), None, None, true);
        let spider = level.spawn_mob(kind, Vec3::new(11.5, -48., 8.5)).unwrap();
        level.remove_mob_goal(spider, MobGoal::RandomStroll);
        // Bright light blocks SpiderTargetGoal acquisition.
        for _ in 0..60 {
            level.tick().await;
            assert_eq!(level.mob_target(spider), Some(None));
        }
        // Daytime retaliation via HurtByTargetGoal latches targetMob and restores the
        // attacker even if SpiderAttackGoal drops target in sunlight.
        assert!(level.hurt(spider, Some(1), zcraft::api::DamageKind::Generic, 1.));
        tick_until_target(&mut level, spider, 1).await;
        tick_until_goal(&mut level, spider, MobGoal::MeleeChase).await;
        let mut saw_brief_drop = false;
        for _ in 0..600 {
            level.tick().await;
            if level.mob_target(spider) == Some(None) {
                saw_brief_drop = true;
                level.tick().await;
                level.tick().await;
                assert_eq!(
                    level.mob_target(spider),
                    Some(Some(1)),
                    "{kind:?} HurtByTargetGoal must restore targetMob"
                );
                break;
            }
        }
        assert!(
            saw_brief_drop,
            "{kind:?} should roll sunlight disengage check"
        );
        // Switching to Creative drops HurtByTargetGoal cleanly on the next full selector pass.
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        tick_until_no_target(&mut level, spider).await;
        level.tick().await;
        level.tick().await;
        // Nighttime acquisition via SpiderTargetGoal (no targetMob), followed by dawn,
        // permanently disengages once SpiderAttackGoal rolls 1/100 in bright light.
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.day_time = 18000;
        tick_until_target(&mut level, spider, 1).await;
        tick_until_goal(&mut level, spider, MobGoal::MeleeChase).await;
        level.day_time = 6000;
        for _ in 0..1600 {
            level.tick().await;
            if level.mob_target(spider) == Some(None) {
                break;
            }
        }
        assert_eq!(
            level.mob_target(spider),
            Some(None),
            "{kind:?} must permanently disengage after night acquisition in sunlight"
        );
        for _ in 0..10 {
            level.tick().await;
            assert_eq!(level.mob_target(spider), Some(None));
        }
        assert!(!level.mob_is_goal_running(spider, MobGoal::MeleeChase));
        // Nighttime IronGolem targeting and isVehicle guard on SpiderAttackGoal.
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.day_time = 18000;
        let golem = level
            .spawn_mob(MobKind::IronGolem, Vec3::new(4.5, -48., 8.5))
            .unwrap();
        level.set_mob_no_ai(golem, true);
        // Passive player passenger does not disable MOVE, yet SpiderAttackGoal.canUse
        // checks !mob.isVehicle().
        assert!(level.mount_entity(1, spider));
        tick_until_target(&mut level, spider, golem).await;
        for _ in 0..50 {
            level.tick().await;
            assert!(
                !level.mob_is_goal_running(spider, MobGoal::MeleeChase),
                "{kind:?} must not start SpiderAttackGoal while carrying a passenger"
            );
        }
        assert!(level.dismount_entity(1));
        tick_until_goal(&mut level, spider, MobGoal::MeleeChase).await;
    }
}

#[tokio::test]
async fn a5_spider_leaps_only_in_range_and_lands() {
    for kind in a5_spiders() {
        let (mut level, _rx) = zombie_scene("Observer").await;
        let pos = Vec3::new(8.5, -48., 8.5);
        let spider = level.spawn_mob(kind, pos).unwrap();
        for goal in [MobGoal::MeleeChase, MobGoal::RandomStroll] {
            level.remove_mob_goal(spider, goal);
        }
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        // Too far (> 4.0) and too close (< 2.0) must not trigger LeapAtTargetGoal.
        for x in [13.0, 10.0] {
            level.set_entity_transform(1, Vec3::new(x, -48., 8.5), None, None, true);
            tick_until_target(&mut level, spider, 1).await;
            for _ in 0..30 {
                level.tick().await;
                assert!(!level.mob_is_goal_running(spider, MobGoal::LeapAtTarget));
            }
        }
        level.set_entity_transform(1, Vec3::new(12.5, -48., 8.5), None, None, true);
        for _ in 0..120 {
            level.tick().await;
            if level.mob_is_goal_running(spider, MobGoal::LeapAtTarget) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(spider, MobGoal::LeapAtTarget));
        let moved = level.entity_position(spider).unwrap();
        assert!(
            (moved.x - pos.x - 0.4).abs() < 1e-5 && (moved.y - pos.y - 0.4).abs() < 1e-5,
            "{kind:?} {moved:?}"
        );
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        for _ in 0..20 {
            level.tick().await;
        }
        assert!(!level.mob_is_goal_running(spider, MobGoal::LeapAtTarget));
        assert!((level.entity_position(spider).unwrap().y - pos.y).abs() < 1e-6);
    }
}

#[tokio::test]
async fn a5_spider_and_wither_skeleton_hit_effects() {
    let cave = a5_spiders()[1];
    for (kind, difficulty, effect) in [
        (MobKind::Spider, 3, None),
        (cave, 1, None),
        (cave, 2, Some(("minecraft:poison", 140))),
        (cave, 3, Some(("minecraft:poison", 300))),
        (MobKind::WitherSkeleton, 2, Some(("minecraft:wither", 200))),
    ] {
        let (mut level, _rx) = zombie_scene("Victim").await;
        level.level_data.difficulty = difficulty;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(7.5, -48., 8.5), None, None, true);
        let attacker = level.spawn_mob(kind, Vec3::new(8.6, -48., 8.5)).unwrap();
        level.remove_mob_goal(attacker, MobGoal::RandomStroll);
        for _ in 0..120 {
            level.tick().await;
            if level.entity_health(1).unwrap() < 20. {
                break;
            }
        }
        assert!(
            level.entity_health(1).unwrap() < 20.,
            "{kind:?} {difficulty}"
        );
        level
            .with_player(1, |p| {
                if let Some((name, duration)) = effect {
                    let expected =
                        zcraft::entity::ActiveEffect::from_name(name, duration, 0).unwrap();
                    assert_eq!(p.effects, vec![expected], "{kind:?} {difficulty}");
                } else {
                    assert!(p.effects.is_empty());
                }
            })
            .unwrap();
    }
    // Paper `entities.mob-effects.spiders-immune-to-poison-effect` default (true) vs false.
    for kind in a5_spiders() {
        let (mut level, mut rx) = zombie_scene("Observer").await;
        let spider = level.spawn_mob(kind, Vec3::new(8.5, -48., 8.5)).unwrap();
        drain(&mut rx);
        level.apply_effect(spider, "minecraft:poison", 100, 0);
        assert!(
            !drain(&mut rx)
                .iter()
                .any(|p| p.id == ids::PLAY_CB_UPDATE_MOB_EFFECT),
            "{kind:?} must be immune to poison by default"
        );
        level
            .dimensions
            .get_mut(zcraft::world::DIM_OVERWORLD)
            .unwrap()
            .runtime
            .spiders_immune_to_poison_effect = Some(false);
        level.apply_effect(spider, "minecraft:poison", 100, 0);
        assert!(
            drain(&mut rx)
                .iter()
                .any(|p| p.id == ids::PLAY_CB_UPDATE_MOB_EFFECT),
            "{kind:?} must receive poison when immunity config is disabled"
        );
    }
}

#[tokio::test]
async fn a5_spiders_avoid_only_idle_armadillos() {
    use zcraft::entity::ai::AvoidSpecies;
    use zcraft::nbt::NbtTag;
    for kind in a5_spiders() {
        let (mut level, _rx) = zombie_scene("Observer").await;
        let spider = level.spawn_mob(kind, Vec3::new(8.5, -48., 8.5)).unwrap();
        level.remove_mob_goal(spider, MobGoal::RandomStroll);
        let arm = level
            .spawn_mob(
                MobKind::by_name("minecraft:armadillo").unwrap(),
                Vec3::new(5.5, -48., 8.5),
            )
            .unwrap();
        level.set_mob_no_ai(arm, true);
        let mut tag = level.entity_to_nbt(arm).unwrap();
        let goal = MobGoal::AvoidEntity(AvoidSpecies::Armadillo);
        for state in ["rolling", "scared", "unrolling", "idle"] {
            level.remove_entity(arm);
            tag.insert("state", NbtTag::String(state.to_owned()));
            assert!(level.spawn_entity_from_nbt(arm, &tag));
            assert_eq!(
                level.entity_to_nbt(arm).unwrap().get_string("state"),
                Some(state)
            );
            for _ in 0..100 {
                level.tick().await;
                if level.mob_is_goal_running(spider, goal) {
                    break;
                }
            }
            assert_eq!(
                level.mob_is_goal_running(spider, goal),
                state == "idle",
                "{kind:?} {state}"
            );
        }
    }
}

#[tokio::test]
async fn a5_spiders_float_idle_climb_and_ignore_cobwebs() {
    let regs = GameRegistries::global();
    let water = regs.block_state_id("minecraft:water").unwrap();
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    let cobweb = regs.block_state_id("minecraft:cobweb").unwrap();

    for kind in a5_spiders() {
        // FloatGoal in deep water + dynamic removal.
        let (mut level, _rx) = zombie_scene("Observer").await;
        for x in 6..=10 {
            for z in 6..=10 {
                for y in -48..=-47 {
                    level.set_world_block(BlockPos::new(x, y, z), water).await;
                }
            }
        }
        let swimmer = level.spawn_mob(kind, Vec3::new(8.5, -48., 8.5)).unwrap();
        tick_until_goal(&mut level, swimmer, MobGoal::Float).await;
        assert!(level.remove_mob_goal(swimmer, MobGoal::Float));
        assert!(!level.mob_is_goal_running(swimmer, MobGoal::Float));

        // Idle goals: LookAtPlayer, RandomLookAround, RandomStroll.
        for goal in [
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::RandomStroll,
        ] {
            let (mut level, _rx) = zombie_scene("Observer").await;
            level.set_entity_transform(1, Vec3::new(10.5, -48., 8.5), None, None, true);
            let id = level.spawn_mob(kind, Vec3::new(8.5, -48., 8.5)).unwrap();
            for other in [
                MobGoal::LookAtPlayer,
                MobGoal::RandomLookAround,
                MobGoal::RandomStroll,
            ] {
                if other != goal {
                    level.remove_mob_goal(id, other);
                }
            }
            for _ in 0..400 {
                level.tick().await;
                if level.mob_is_goal_running(id, goal) {
                    break;
                }
            }
            assert!(level.mob_is_goal_running(id, goal), "{kind:?} {goal:?}");
            assert!(level.remove_mob_goal(id, goal));
            assert!(!level.mob_is_goal_running(id, goal));
        }

        // Cobweb immunity: spiders fall straight through cobweb while zombies stick.
        let (mut level, _rx) = zombie_scene("Observer").await;
        for x in 3..=5 {
            for z in 3..=5 {
                level
                    .set_world_block(BlockPos::new(x, -47, z), cobweb)
                    .await;
                level
                    .set_world_block(BlockPos::new(x + 6, -47, z), cobweb)
                    .await;
            }
        }
        let sp = level.spawn_mob(kind, Vec3::new(4.5, -46.2, 4.5)).unwrap();
        let zm = level
            .spawn_mob(MobKind::Zombie, Vec3::new(10.5, -46.2, 4.5))
            .unwrap();
        for _ in 0..8 {
            level.tick().await;
        }
        assert!(
            level.entity_position(sp).unwrap().y < -47.9,
            "{kind:?} must ignore cobweb"
        );
        assert!(
            level.entity_position(zm).unwrap().y > -47.5,
            "zombie must stick in cobweb"
        );

        // Wall climb and DATA_SPIDER_FLAGS metadata broadcast + late join sync.
        let (mut level, mut rx) = zombie_scene("Observer").await;
        for z in 6..=10 {
            for y in -48..=-47 {
                level.set_world_block(BlockPos::new(10, y, z), stone).await;
            }
        }
        let golem = level
            .spawn_mob(MobKind::IronGolem, Vec3::new(10.5, -46., 8.5))
            .unwrap();
        level.set_mob_no_ai(golem, true);
        let climber = level.spawn_mob(kind, Vec3::new(8.5, -48., 8.5)).unwrap();
        drain(&mut rx);
        let mut saw_climb_flag = false;
        let mut max_y = -48.0_f64;
        for _ in 0..80 {
            level.tick().await;
            max_y = max_y.max(level.entity_position(climber).unwrap().y);
            for pkt in drain(&mut rx) {
                use zcraft::protocol::entity_data::{
                    DATA_SPIDER_FLAGS, EntityDataValue, decode_set_entity_data,
                };
                if pkt.id == ids::PLAY_CB_SET_ENTITY_DATA
                    && decode_set_entity_data(&pkt.body).is_ok_and(|(id, metadata)| {
                        id == climber
                            && metadata.contains(&(DATA_SPIDER_FLAGS, EntityDataValue::Byte(1)))
                    })
                {
                    saw_climb_flag = true;
                }
            }
            if saw_climb_flag && max_y > -47.0 {
                break;
            }
        }
        assert!(
            saw_climb_flag,
            "{kind:?} must broadcast DATA_SPIDER_FLAGS=1"
        );
        assert!(max_y > -47.0, "{kind:?} must climb wall: {max_y}");
    }
}

#[tokio::test]
async fn a5_spiders_match_dedicated_paper() {
    let frames = paper_ai_frames(include_str!("fixtures/ai/a5_spiders.json"), &["--spiders"]);
    let expected = &frames[0];
    let regs = GameRegistries::global();
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    let cobweb = regs.block_state_id("minecraft:cobweb").unwrap();

    // 1. Poison immunity + cobweb drop.
    let (mut level, mut rx) = a4_scene().await;
    level.day_time = 18_000;
    for x in 3..=5 {
        for z in 3..=5 {
            level.set_world_block(BlockPos::new(x, 81, z), cobweb).await;
            level
                .set_world_block(BlockPos::new(x + 6, 81, z), cobweb)
                .await;
            level
                .set_world_block(BlockPos::new(x + 12, 81, z), cobweb)
                .await;
        }
    }
    let sp = level
        .spawn_mob(MobKind::Spider, Vec3::new(4.5, 81.8, 4.5))
        .unwrap();
    let cs = level
        .spawn_mob(a5_spiders()[1], Vec3::new(10.5, 81.8, 4.5))
        .unwrap();
    let zm = level
        .spawn_mob(MobKind::Zombie, Vec3::new(16.5, 81.8, 4.5))
        .unwrap();
    drain(&mut rx);
    level.apply_effect(sp, "minecraft:poison", 200, 0);
    let sp_immune = !drain(&mut rx)
        .iter()
        .any(|p| p.id == ids::PLAY_CB_UPDATE_MOB_EFFECT);
    level.apply_effect(cs, "minecraft:poison", 200, 0);
    let cs_immune = !drain(&mut rx)
        .iter()
        .any(|p| p.id == ids::PLAY_CB_UPDATE_MOB_EFFECT);
    assert_eq!(expected["poison_immune"]["spider_poison"], sp_immune);
    assert_eq!(expected["poison_immune"]["cave_poison"], cs_immune);
    for _ in 0..8 {
        level.tick().await;
    }
    assert_eq!(
        expected["cobweb_landed"]["spider"],
        level.entity_position(sp).unwrap().y < 80.1
    );
    assert_eq!(
        expected["cobweb_landed"]["cave"],
        level.entity_position(cs).unwrap().y < 80.1
    );
    assert_eq!(
        expected["cobweb_landed"]["zombie"],
        level.entity_position(zm).unwrap().y < 80.1
    );

    // 2. CaveSpider poison duration across Easy / Normal / Hard.
    let poison_id = zcraft::core::GameplayTables::global()
        .mob_effect_id("minecraft:poison")
        .unwrap();
    for (diff, name) in [(1_u8, "easy"), (2, "normal"), (3, "hard")] {
        let (mut level, mut rx) = a4_scene().await;
        level.day_time = 18_000;
        level.level_data.difficulty = diff;
        let _cave = level
            .spawn_mob(a5_spiders()[1], Vec3::new(8.5, 80., 8.5))
            .unwrap();
        let golem = level
            .spawn_mob(MobKind::IronGolem, Vec3::new(9.5, 80., 8.5))
            .unwrap();
        level.set_mob_no_ai(golem, true);
        drain(&mut rx);
        let mut poison_dur = -1_i32;
        for _ in 0..60 {
            level.tick().await;
            for pkt in drain(&mut rx) {
                if pkt.id == ids::PLAY_CB_UPDATE_MOB_EFFECT {
                    let mut r = zcraft::protocol::codec::PacketReader::new(&pkt.body);
                    let eid = r.read_varint().unwrap();
                    let eff = r.read_varint().unwrap();
                    let _amp = r.read_varint().unwrap();
                    let dur = r.read_varint().unwrap();
                    if eid == golem && eff == poison_id as i32 {
                        poison_dur = dur;
                    }
                }
            }
        }
        let exp = &expected["cave_spider_poison"][name];
        assert_eq!(exp["hurt"], level.entity_health(golem).unwrap() < 100.0);
        assert_eq!(exp["poisoned"], poison_dur > 0, "{name}");
        assert_eq!(exp["duration_gt_100"], poison_dur > 100, "{name}");
        assert_eq!(exp["duration_gt_200"], poison_dur > 200, "{name}");
    }

    // 3. Mounted vs unmounted spider + wall climb.
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 18_000;
    let s_mounted = level
        .spawn_mob(MobKind::Spider, Vec3::new(6.5, 80., 14.5))
        .unwrap();
    let pig = level
        .spawn_mob(MobKind::Pig, Vec3::new(6.5, 80., 14.5))
        .unwrap();
    level.set_mob_no_ai(pig, true);
    assert!(level.mount_entity(pig, s_mounted));
    let g_mounted = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(8.2, 80., 14.5))
        .unwrap();
    level.set_mob_no_ai(g_mounted, true);
    let s_free = level
        .spawn_mob(MobKind::Spider, Vec3::new(16.5, 80., 14.5))
        .unwrap();
    let _ = s_free;
    let g_free = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(18.2, 80., 14.5))
        .unwrap();
    level.set_mob_no_ai(g_free, true);
    for z in 11..=17 {
        for y in 80..=81 {
            level.set_world_block(BlockPos::new(28, y, z), stone).await;
        }
    }
    let g_climb = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(28.5, 82., 14.5))
        .unwrap();
    level.set_mob_no_ai(g_climb, true);
    let s_climb = level
        .spawn_mob(MobKind::Spider, Vec3::new(26.5, 80., 14.5))
        .unwrap();
    let mut max_y = 80.0_f64;
    for _ in 0..80 {
        level.tick().await;
        max_y = max_y.max(level.entity_position(s_climb).unwrap().y);
    }
    assert_eq!(
        expected["mounted_golem_untouched"],
        level.entity_health(g_mounted).unwrap() == 100.0
    );
    assert_eq!(
        expected["unmounted_golem_hurt"],
        level.entity_health(g_free).unwrap() < 100.0
    );
    assert_eq!(expected["climbed_wall"], max_y > 81.0);
}

fn a5_skeleton_variants() -> [MobKind; 4] {
    [
        MobKind::by_name("minecraft:bogged").unwrap(),
        MobKind::by_name("minecraft:stray").unwrap(),
        MobKind::by_name("minecraft:parched").unwrap(),
        MobKind::WitherSkeleton,
    ]
}

#[tokio::test]
async fn a5_skeleton_variants_bow_intervals_arrows_and_melee_swap() {
    let [bogged, stray, parched, wither] = a5_skeleton_variants();
    // 1. Bow cadence (Normal vs Hard) and arrow effects for all 4 variants.
    for (kind, normal_iv, hard_iv, effect, burns) in [
        (
            bogged,
            70_u16,
            50_u16,
            Some(("minecraft:poison", 100)),
            false,
        ),
        (stray, 40, 20, Some(("minecraft:slowness", 600)), false),
        (parched, 70, 50, Some(("minecraft:weakness", 600)), false),
        (wither, 40, 20, None, true),
    ] {
        for (diff, expected_iv) in [(2_u8, normal_iv), (3, hard_iv)] {
            let (mut level, _rx) = zombie_scene("Victim").await;
            level.level_data.difficulty = diff;
            level
                .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
                .unwrap();
            level.set_entity_transform(1, Vec3::new(6.5, -48., 8.5), None, None, true);
            let skel = level.spawn_mob(kind, Vec3::new(10.5, -48., 8.5)).unwrap();
            if kind == wither {
                level.set_mob_main_hand(skel, ItemStack::from_name("minecraft:bow", 1).unwrap());
            }
            level.remove_mob_goal(skel, MobGoal::RandomStroll);
            tick_until_target(&mut level, skel, 1).await;
            for _ in 0..19 {
                level.tick().await;
            }
            assert!(
                !level.has_entity_of_kind(EntityKind::Projectile)
                    && level.entity_health(1).unwrap() == 20.0,
                "{kind:?} diff={diff}: must not shoot before 20 draw ticks"
            );
            level.tick().await;
            assert!(
                level.has_entity_of_kind(EntityKind::Projectile)
                    || level.entity_health(1).unwrap() < 20.0,
                "{kind:?} diff={diff}: must shoot on draw tick 20"
            );
            assert_eq!(
                level.mob_ranged_cooldown(skel),
                Some(expected_iv),
                "{kind:?} diff={diff}: post-shot attackTime mismatch"
            );
            // Let the arrow hit player 1 and verify effect / fire.
            for _ in 0..30 {
                level.tick().await;
                if level.entity_health(1).unwrap() < 20.0 {
                    break;
                }
            }
            assert!(
                level.entity_health(1).unwrap() < 20.0,
                "{kind:?} diff={diff}"
            );
            if let Some((name, dur)) = effect {
                let eff_id = zcraft::core::GameplayTables::global()
                    .mob_effect_id(name)
                    .unwrap();
                level
                    .with_player(1, |p| {
                        let found = p.effects.iter().find(|e| e.effect_id == eff_id);
                        assert!(
                            found.is_some_and(|e| e.amplifier == 0
                                && e.duration <= dur
                                && e.duration >= dur - 40),
                            "{kind:?} expected {name}({dur}), got {:?}",
                            p.effects
                        );
                    })
                    .unwrap();
            }
            if burns {
                let fire = level.with_living_mut(1, |s| s.fire_ticks).unwrap_or(0);
                assert!(fire > 0, "wither skeleton bow arrow must ignite target");
            }
        }
        // 2. Swapping bow <-> melee dynamically reassesses weapon goal.
        let (mut level, _rx) = zombie_scene("Victim").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(6.5, -48., 8.5), None, None, true);
        let skel = level.spawn_mob(kind, Vec3::new(10.5, -48., 8.5)).unwrap();
        level.remove_mob_goal(skel, MobGoal::RandomStroll);
        if kind == wither {
            tick_until_goal(&mut level, skel, MobGoal::MeleeChase).await;
            level.set_mob_main_hand(skel, ItemStack::from_name("minecraft:bow", 1).unwrap());
            tick_until_goal(&mut level, skel, MobGoal::RangedBow).await;
            level.set_mob_main_hand(
                skel,
                ItemStack::from_name("minecraft:stone_sword", 1).unwrap(),
            );
            tick_until_goal(&mut level, skel, MobGoal::MeleeChase).await;
        } else {
            tick_until_goal(&mut level, skel, MobGoal::RangedBow).await;
            level.set_mob_main_hand(skel, ItemStack::empty());
            tick_until_goal(&mut level, skel, MobGoal::MeleeChase).await;
            level.set_mob_main_hand(skel, ItemStack::from_name("minecraft:bow", 1).unwrap());
            tick_until_goal(&mut level, skel, MobGoal::RangedBow).await;
        }
    }
}

#[tokio::test]
async fn a5_skeleton_variants_sunlight_wolves_idle_and_effects() {
    let [bogged, stray, parched, wither] = a5_skeleton_variants();
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();

    for kind in a5_skeleton_variants() {
        // RestrictSun & FleeSun in daylight (with roof shelter nearby).
        let (mut level, _rx) = zombie_scene("Observer").await;
        level.day_time = 6000;
        for x in 2..=6 {
            for z in 6..=10 {
                level.set_world_block(BlockPos::new(x, -44, z), stone).await;
            }
        }
        let skel = level.spawn_mob(kind, Vec3::new(10.5, -48., 8.5)).unwrap();
        level.remove_mob_goal(skel, MobGoal::RandomStroll);
        tick_until_goal(&mut level, skel, MobGoal::RestrictSun).await;
        // Ignite Parched manually (it does not burn from sunlight); WitherSkeleton is
        // fire-immune so Entity.isOnFire() stays false and FleeSunGoal never starts.
        if kind == parched || kind == wither {
            level.with_living_mut(skel, |s| s.fire_ticks = 120).unwrap();
        }
        let mut fled = false;
        for _ in 0..120 {
            level.tick().await;
            if level.mob_is_goal_running(skel, MobGoal::FleeSun) {
                fled = true;
                break;
            }
        }
        assert_eq!(fled, kind != wither, "{kind:?} FleeSun mismatch");

        // AvoidEntity(Wolf).
        let (mut level, _rx) = zombie_scene("Observer").await;
        let skel = level.spawn_mob(kind, Vec3::new(8.5, -48., 8.5)).unwrap();
        level.remove_mob_goal(skel, MobGoal::RandomStroll);
        let wolf = level
            .spawn_mob(MobKind::Wolf, Vec3::new(5.5, -48., 8.5))
            .unwrap();
        level.set_mob_no_ai(wolf, true);
        tick_until_goal(
            &mut level,
            skel,
            MobGoal::AvoidEntity(zcraft::entity::ai::AvoidSpecies::Wolf),
        )
        .await;

        // Idle goals: RandomStroll, LookAtPlayer, RandomLookAround.
        for goal in [
            MobGoal::RandomStroll,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ] {
            let (mut level, _rx) = zombie_scene("Observer").await;
            level.set_entity_transform(1, Vec3::new(10.5, -48., 8.5), None, None, true);
            let id = level.spawn_mob(kind, Vec3::new(8.5, -48., 8.5)).unwrap();
            for other in [
                MobGoal::RandomStroll,
                MobGoal::LookAtPlayer,
                MobGoal::RandomLookAround,
            ] {
                if other != goal {
                    level.remove_mob_goal(id, other);
                }
            }
            for _ in 0..400 {
                level.tick().await;
                if level.mob_is_goal_running(id, goal) {
                    break;
                }
            }
            assert!(level.mob_is_goal_running(id, goal), "{kind:?} {goal:?}");
        }
    }

    // Sunburn parity: bogged, stray, and wither_skeleton all gain Fire ticks in noon
    // sunlight (BURN_IN_DAYLIGHT), while parched does not; fire-immune wither_skeleton takes
    // zero fire damage.
    let (mut level, _rx) = zombie_scene("Observer").await;
    level.day_time = 6000;
    let sun_mobs = [
        (bogged, true, 4.5),
        (stray, true, 7.5),
        (parched, false, 10.5),
        (wither, true, 13.5),
    ];
    let spawned: Vec<_> = sun_mobs
        .iter()
        .map(|&(k, expect, x)| {
            let id = level.spawn_mob(k, Vec3::new(x, -48., 8.5)).unwrap();
            level.set_mob_no_ai(id, true);
            (k, expect, id)
        })
        .collect();
    let mut burned = [false; 4];
    for _ in 0..160 {
        level.tick().await;
        for (i, &(_, _, id)) in spawned.iter().enumerate() {
            if level.with_living_mut(id, |s| s.fire_ticks).unwrap_or(0) > 0 {
                burned[i] = true;
            }
        }
    }
    for (i, &(k, expect, id)) in spawned.iter().enumerate() {
        assert_eq!(burned[i], expect, "{k:?} daylight sunburn mismatch");
        if k == wither {
            assert_eq!(
                level.entity_health(id),
                Some(20.0),
                "fire-immune WitherSkeleton must take zero fire damage"
            );
        }
    }

    // Effect immunities: Parched (weakness), WitherSkeleton (wither config toggle), undead (poison).
    let (mut level, mut rx) = zombie_scene("Observer").await;
    let p_id = level.spawn_mob(parched, Vec3::new(4.5, -48., 8.5)).unwrap();
    let w_id = level.spawn_mob(wither, Vec3::new(8.5, -48., 8.5)).unwrap();
    let b_id = level.spawn_mob(bogged, Vec3::new(12.5, -48., 8.5)).unwrap();
    drain(&mut rx);
    level.apply_effect(p_id, "minecraft:weakness", 100, 0);
    level.apply_effect(w_id, "minecraft:wither", 100, 0);
    level.apply_effect(b_id, "minecraft:poison", 100, 0);
    assert!(
        !drain(&mut rx)
            .iter()
            .any(|p| p.id == ids::PLAY_CB_UPDATE_MOB_EFFECT),
        "Parched weakness, WitherSkeleton wither, and undead poison must be blocked by default"
    );
    level
        .dimensions
        .get_mut(zcraft::world::DIM_OVERWORLD)
        .unwrap()
        .runtime
        .wither_skeleton_immune_to_wither_effect = Some(false);
    level.apply_effect(w_id, "minecraft:wither", 100, 0);
    assert!(
        drain(&mut rx)
            .iter()
            .any(|p| p.id == ids::PLAY_CB_UPDATE_MOB_EFFECT),
        "WitherSkeleton must accept wither when immunity config is disabled"
    );
}

#[tokio::test]
async fn a5_skeleton_variants_targeting_and_bogged_shearing() {
    let [bogged, _stray, _parched, wither] = a5_skeleton_variants();
    let turtle_kind = MobKind::by_name("minecraft:turtle").unwrap();
    let brute_kind = MobKind::by_name("minecraft:piglin_brute").unwrap();

    // 1. All 4 variants target HurtBy, Player, IronGolem, and land BabyTurtle.
    for kind in a5_skeleton_variants() {
        let (mut level, _rx) = zombie_scene("Target").await;
        level.ai_budget.max_path_searches = 0;
        let skel = level.spawn_mob(kind, Vec3::new(8.5, -48., 8.5)).unwrap();
        level.remove_mob_goal(skel, MobGoal::RandomStroll);
        // Land baby turtle (priority 3).
        let baby = level
            .spawn_mob(turtle_kind, Vec3::new(4.5, -48., 8.5))
            .unwrap();
        level.set_mob_baby(baby, true);
        level.set_mob_no_ai(baby, true);
        tick_until_target(&mut level, skel, baby).await;
        level.remove_entity(baby);
        tick_until_no_target(&mut level, skel).await;
        // Iron golem (priority 3).
        let golem = level
            .spawn_mob(MobKind::IronGolem, Vec3::new(4.5, -48., 8.5))
            .unwrap();
        level.set_mob_no_ai(golem, true);
        tick_until_target(&mut level, skel, golem).await;
        // Survival player preempts priority 3 golem (priority 2).
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(12.5, -48., 8.5), None, None, true);
        tick_until_target(&mut level, skel, 1).await;
        // HurtByTargetGoal (priority 1) preempts player.
        let cow = level
            .spawn_mob(MobKind::Cow, Vec3::new(8.5, -48., 4.5))
            .unwrap();
        level.set_mob_no_ai(cow, true);
        assert!(level.hurt(skel, Some(cow), zcraft::api::DamageKind::Generic, 1.0));
        tick_until_target(&mut level, skel, cow).await;
    }

    // 2. WitherSkeleton targets AbstractPiglin (both Piglin and PiglinBrute) ahead of equal-priority IronGolem.
    for piglin_kind in [MobKind::Piglin, brute_kind] {
        let (mut level, _rx) = zombie_scene("Observer").await;
        level.ai_budget.max_path_searches = 0;
        let ws = level.spawn_mob(wither, Vec3::new(8.5, -48., 8.5)).unwrap();
        level.remove_mob_goal(ws, MobGoal::RandomStroll);
        let piglin = level
            .spawn_mob(piglin_kind, Vec3::new(4.5, -48., 8.5))
            .unwrap();
        level.set_mob_no_ai(piglin, true);
        tick_until_target(&mut level, ws, piglin).await;
    }

    // 3. Bogged shearing: drops 2 mushrooms, broadcasts DATA_BOGGED_SHEARED, persists NBT, syncs late joiners.
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Shearer").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.set_entity_transform(1, Vec3::new(7.0, -48., 8.5), None, None, true);
    let shears = ItemStack::from_name("minecraft:shears", 1).unwrap();
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory.set(36, shears);
        })
        .unwrap();
    let b = level.spawn_mob(bogged, Vec3::new(8.5, -48., 8.5)).unwrap();
    level.set_mob_no_ai(b, true);
    assert_eq!(level.entity_to_nbt(b).unwrap().get_byte("sheared"), Some(0));
    drain(&mut rx);
    handle.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: b,
        hand: 0,
    });
    level.tick().await;
    assert_eq!(level.entity_to_nbt(b).unwrap().get_byte("sheared"), Some(1));
    assert!(drain(&mut rx).iter().any(|pkt| {
        use zcraft::protocol::entity_data::{
            DATA_BOGGED_SHEARED, EntityDataValue, decode_set_entity_data,
        };
        pkt.id == ids::PLAY_CB_SET_ENTITY_DATA
            && decode_set_entity_data(&pkt.body).is_ok_and(|(id, entries)| {
                id == b && entries.contains(&(DATA_BOGGED_SHEARED, EntityDataValue::Boolean(true)))
            })
    }));
    let regs = GameRegistries::global();
    let brown = regs.item_id("minecraft:brown_mushroom").unwrap();
    let red = regs.item_id("minecraft:red_mushroom").unwrap();
    let mushroom_count = |l: &ServerLevel| {
        l.count_item_entities(|item| item.stack.item_id == brown || item.stack.item_id == red)
    };
    assert_eq!(
        mushroom_count(&level),
        2,
        "shearing bogged must drop 2 mushrooms"
    );
    // Second shear is a no-op.
    handle.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: b,
        hand: 0,
    });
    level.tick().await;
    assert_eq!(mushroom_count(&level), 2);
    // NBT roundtrip + late observer metadata sync.
    let saved = level.entity_to_nbt(b).unwrap();
    level.remove_entity(b);
    assert!(level.spawn_entity_from_nbt(b, &saved));
    assert_eq!(level.entity_to_nbt(b).unwrap().get_byte("sheared"), Some(1));
    let mut late = join(&mut level, &handle, 2, "Late").await;
    assert!(drain(&mut late).iter().any(|pkt| {
        use zcraft::protocol::entity_data::{
            DATA_BOGGED_SHEARED, EntityDataValue, decode_set_entity_data,
        };
        pkt.id == ids::PLAY_CB_SET_ENTITY_DATA
            && decode_set_entity_data(&pkt.body).is_ok_and(|(id, entries)| {
                id == b && entries.contains(&(DATA_BOGGED_SHEARED, EntityDataValue::Boolean(true)))
            })
    }));
}

#[tokio::test]
async fn a5_skeleton_variants_match_dedicated_paper() {
    let frames = paper_ai_frames(
        include_str!("fixtures/ai/a5_skeletons.json"),
        &["--skeletons"],
    );
    let expected = &frames[0];
    let [bogged, stray, parched, wither] = a5_skeleton_variants();
    let tables = zcraft::core::GameplayTables::global();

    // 1. Arrow effects & immunities + wither skeleton melee wither & bow fire.
    let (mut level, mut rx) = a4_scene().await;
    let sk_b = level.spawn_mob(bogged, Vec3::new(4.5, 80., 4.5)).unwrap();
    let g_b = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(10.5, 80., 4.5))
        .unwrap();
    let sk_s = level.spawn_mob(stray, Vec3::new(4.5, 80., 12.5)).unwrap();
    let g_s = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(10.5, 80., 12.5))
        .unwrap();
    let sk_p = level.spawn_mob(parched, Vec3::new(4.5, 80., 20.5)).unwrap();
    let g_p = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(10.5, 80., 20.5))
        .unwrap();
    let sk_wb = level.spawn_mob(wither, Vec3::new(22.5, 80., 4.5)).unwrap();
    level.set_mob_main_hand(sk_wb, ItemStack::from_name("minecraft:bow", 1).unwrap());
    let g_wb = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(28.5, 80., 4.5))
        .unwrap();
    let sk_ws = level.spawn_mob(wither, Vec3::new(22.5, 80., 12.5)).unwrap();
    let g_ws = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(24.0, 80., 12.5))
        .unwrap();
    for g in [g_b, g_s, g_p, g_wb, g_ws] {
        level.set_mob_no_ai(g, true);
    }
    let _ = (sk_b, sk_s);
    drain(&mut rx);
    level.apply_effect(sk_p, "minecraft:weakness", 200, 0);
    let parched_imm = !drain(&mut rx)
        .iter()
        .any(|p| p.id == ids::PLAY_CB_UPDATE_MOB_EFFECT);
    level.apply_effect(sk_ws, "minecraft:wither", 200, 0);
    let wither_imm = !drain(&mut rx)
        .iter()
        .any(|p| p.id == ids::PLAY_CB_UPDATE_MOB_EFFECT);
    assert_eq!(expected["parched_weakness_immune"], parched_imm);
    assert_eq!(expected["wither_skeleton_wither_immune"], wither_imm);

    let poison_id = tables.mob_effect_id("minecraft:poison").unwrap() as i32;
    let slow_id = tables.mob_effect_id("minecraft:slowness").unwrap() as i32;
    let weak_id = tables.mob_effect_id("minecraft:weakness").unwrap() as i32;
    let wither_id = tables.mob_effect_id("minecraft:wither").unwrap() as i32;
    let mut got = [0_i32; 4];
    let mut wbow_burned = false;
    for _ in 0..100 {
        level.tick().await;
        if level.with_living_mut(g_wb, |s| s.fire_ticks).unwrap_or(0) > 0 {
            wbow_burned = true;
        }
        for pkt in drain(&mut rx) {
            if pkt.id == ids::PLAY_CB_UPDATE_MOB_EFFECT {
                let mut r = zcraft::protocol::codec::PacketReader::new(&pkt.body);
                let eid = r.read_varint().unwrap();
                let eff = r.read_varint().unwrap();
                let _amp = r.read_varint().unwrap();
                let dur = r.read_varint().unwrap();
                if eid == g_b && eff == poison_id {
                    got[0] = dur;
                } else if eid == g_s && eff == slow_id {
                    got[1] = dur;
                } else if eid == g_p && eff == weak_id {
                    got[2] = dur;
                } else if eid == g_ws && eff == wither_id {
                    got[3] = dur;
                }
            }
        }
    }
    assert_eq!(expected["bogged_arrow_poison"], got[0] > 0 && got[0] <= 100);
    assert_eq!(
        expected["stray_arrow_slowness"],
        got[1] > 450 && got[1] <= 600
    );
    assert_eq!(
        expected["parched_arrow_weakness"],
        got[2] > 450 && got[2] <= 600
    );
    assert_eq!(expected["wither_melee_wither"], got[3] > 0 && got[3] <= 200);
    assert_eq!(expected["wither_bow_ignites"], wbow_burned);

    // 2. Daylight sunburn parity.
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 6000;
    let sun_ids: Vec<_> = [
        ("bogged", bogged, -8.5),
        ("stray", stray, -4.5),
        ("parched", parched, -0.5),
        ("wither", wither, 3.5),
    ]
    .into_iter()
    .map(|(name, k, z)| {
        let id = level.spawn_mob(k, Vec3::new(36.5, 80., z)).unwrap();
        level.set_mob_no_ai(id, true);
        (name, id)
    })
    .collect();
    let mut burned = std::collections::HashMap::new();
    for &(name, _) in &sun_ids {
        burned.insert(name, false);
    }
    for _ in 0..160 {
        level.tick().await;
        for &(name, id) in &sun_ids {
            if level.with_living_mut(id, |s| s.fire_ticks).unwrap_or(0) > 0 {
                burned.insert(name, true);
            }
        }
    }
    for &(name, _) in &sun_ids {
        assert_eq!(expected["sunburn"][name], burned[name], "{name}");
    }
}

#[tokio::test]
async fn a5_silverfish_combat_alert_and_jump() {
    let sf_kind = MobKind::by_name("minecraft:silverfish").unwrap();
    let regs = GameRegistries::global();
    let water = regs.block_state_id("minecraft:water").unwrap();
    let snow = regs.block_state_id("minecraft:powder_snow").unwrap();
    let stone = regs.block_state_id("minecraft:stone").unwrap();

    // 1. Player targeting, melee damage (1.0), Creative disengagement, and HurtBy alertOthers.
    let (mut level, _rx) = zombie_scene("Target").await;
    level.level_data.mob_griefing = false;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(7.5, -48., 8.5), None, None, true);
    let sf1 = level.spawn_mob(sf_kind, Vec3::new(8.5, -48., 8.5)).unwrap();
    let sf2 = level
        .spawn_mob(sf_kind, Vec3::new(11.5, -48., 8.5))
        .unwrap();
    level.remove_mob_goal(sf1, MobGoal::SilverfishMergeWithStone);
    level.remove_mob_goal(sf2, MobGoal::SilverfishMergeWithStone);
    tick_until_target(&mut level, sf1, 1).await;
    tick_until_goal(&mut level, sf1, MobGoal::MeleeChase).await;
    for _ in 0..40 {
        level.tick().await;
        if level.entity_health(1).unwrap() < 20.0 {
            break;
        }
    }
    assert!(level.entity_health(1).unwrap() < 20.0);
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    tick_until_no_target(&mut level, sf1).await;
    tick_until_no_target(&mut level, sf2).await;
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(6.5, -48., 8.5))
        .unwrap();
    level.set_mob_no_ai(cow, true);
    assert!(level.hurt(sf1, Some(cow), zcraft::api::DamageKind::Generic, 1.0));
    tick_until_target(&mut level, sf1, cow).await;
    tick_until_target(&mut level, sf2, cow).await;

    // 2. FloatGoal in water and ClimbOnTopOfPowderSnowGoal (air/snow above vs solid roof).
    let (mut level, _rx) = zombie_scene("Observer").await;
    for x in 6..=10 {
        for z in 6..=10 {
            level.set_world_block(BlockPos::new(x, -48, z), water).await;
        }
    }
    let swimmer = level.spawn_mob(sf_kind, Vec3::new(8.5, -48., 8.5)).unwrap();
    tick_until_goal(&mut level, swimmer, MobGoal::Float).await;

    let (mut level, _rx) = zombie_scene("Observer").await;
    level.set_world_block(BlockPos::new(8, -48, 8), snow).await;
    let climber = level.spawn_mob(sf_kind, Vec3::new(8.5, -48., 8.5)).unwrap();
    tick_until_goal(&mut level, climber, MobGoal::ClimbPowderSnow).await;
    level.set_world_block(BlockPos::new(8, -47, 8), stone).await;
    level.set_entity_transform(climber, Vec3::new(8.5, -48., 8.5), None, None, true);
    for _ in 0..10 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(climber, MobGoal::ClimbPowderSnow));
}

#[tokio::test]
async fn a5_silverfish_merges_and_strolls_respecting_mob_griefing() {
    let sf_kind = MobKind::by_name("minecraft:silverfish").unwrap();
    let regs = GameRegistries::global();
    let table = zcraft::core::BlockStateTable::global();
    let deepslate_x = table.with_property(
        regs.block_state_id("minecraft:deepslate").unwrap(),
        "axis",
        "x",
    );
    let infested_deepslate_x = table.with_property(
        regs.block_state_id("minecraft:infested_deepslate").unwrap(),
        "axis",
        "x",
    );

    // 1. mob_griefing = true: merges into adjacent deepslate[axis=x], preserving axis, and despawns.
    let (mut level, _rx) = zombie_scene("Observer").await;
    level.level_data.mob_griefing = true;
    for x in 3..=5 {
        for y in -49..=-47 {
            for z in 3..=5 {
                if (x, y, z) != (4, -48, 4) {
                    level
                        .set_world_block(BlockPos::new(x, y, z), deepslate_x)
                        .await;
                }
            }
        }
    }
    let sf = level.spawn_mob(sf_kind, Vec3::new(4.5, -48., 4.5)).unwrap();
    for _ in 0..160 {
        level.tick().await;
        if !level.has_entity(sf) {
            break;
        }
    }
    assert!(
        !level.has_entity(sf),
        "silverfish must merge into deepslate"
    );
    let neighbors = [
        BlockPos::new(4, -49, 4),
        BlockPos::new(4, -47, 4),
        BlockPos::new(3, -48, 4),
        BlockPos::new(5, -48, 4),
        BlockPos::new(4, -48, 3),
        BlockPos::new(4, -48, 5),
    ];
    assert!(
        neighbors.iter().any(
            |&p| level.get_world_block_sync(zcraft::world::DIM_OVERWORLD, p)
                == infested_deepslate_x
        ),
        "merged block must become infested_deepslate[axis=x]"
    );

    // 2. mob_griefing = false: never merges into stone, instead runs RandomStroll branch.
    let (mut level, _rx) = zombie_scene("Observer").await;
    level.level_data.mob_griefing = false;
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    for x in 2..=14 {
        for z in 2..=14 {
            level.set_world_block(BlockPos::new(x, -49, z), stone).await;
        }
    }
    let sf = level.spawn_mob(sf_kind, Vec3::new(8.5, -48., 8.5)).unwrap();
    let mut strolled = false;
    for _ in 0..120 {
        level.tick().await;
        assert!(
            level.has_entity(sf),
            "must not merge with mob_griefing=false"
        );
        if level.mob_is_goal_running(sf, MobGoal::SilverfishMergeWithStone) {
            strolled = true;
            break;
        }
    }
    assert!(strolled, "silverfish must stroll when mob_griefing=false");
}

#[tokio::test]
async fn a5_silverfish_wakes_infested_friends_with_and_without_griefing() {
    let sf_kind = MobKind::by_name("minecraft:silverfish").unwrap();
    let regs = GameRegistries::global();
    let table = zcraft::core::BlockStateTable::global();
    let infested_stone = regs.block_state_id("minecraft:infested_stone").unwrap();
    let deepslate_x = table.with_property(
        regs.block_state_id("minecraft:deepslate").unwrap(),
        "axis",
        "x",
    );
    let infested_deepslate_x = table.with_property(
        regs.block_state_id("minecraft:infested_deepslate").unwrap(),
        "axis",
        "x",
    );

    // 1. Environmental non-magic damage without attacker does NOT wake friends; Magic damage DOES.
    let (mut level, _rx) = zombie_scene("Observer").await;
    level.level_data.mob_griefing = true;
    let block_pos = BlockPos::new(10, -48, 8);
    level.set_world_block(block_pos, infested_stone).await;
    let sf = level.spawn_mob(sf_kind, Vec3::new(8.5, -48., 8.5)).unwrap();
    level.remove_mob_goal(sf, MobGoal::SilverfishMergeWithStone);
    assert!(level.hurt(sf, None, zcraft::api::DamageKind::Fall, 1.0));
    for _ in 0..30 {
        level.tick().await;
    }
    assert_eq!(
        level.get_world_block_sync(zcraft::world::DIM_OVERWORLD, block_pos),
        infested_stone,
        "fall damage without attacker must not wake infested blocks"
    );
    assert!(level.hurt(sf, None, zcraft::api::DamageKind::Magic, 1.0));
    for _ in 0..30 {
        level.tick().await;
        if level.get_world_block_sync(zcraft::world::DIM_OVERWORLD, block_pos) == 0 {
            break;
        }
    }
    assert_eq!(
        level.get_world_block_sync(zcraft::world::DIM_OVERWORLD, block_pos),
        0,
        "magic damage must wake and break infested_stone when mob_griefing=true"
    );
    assert!(
        level.find_mobs_by_kind(sf_kind).len() >= 2,
        "waking infested_stone with mob_griefing=true must spawn a friend"
    );

    // 2. mob_griefing = false converts infested_deepslate[axis=x] back to deepslate[axis=x] without spawning.
    let (mut level, _rx) = zombie_scene("Observer").await;
    level.level_data.mob_griefing = false;
    let block_pos = BlockPos::new(10, -48, 8);
    level.set_world_block(block_pos, infested_deepslate_x).await;
    let sf = level.spawn_mob(sf_kind, Vec3::new(8.5, -48., 8.5)).unwrap();
    level.remove_mob_goal(sf, MobGoal::SilverfishMergeWithStone);
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(6.5, -48., 8.5))
        .unwrap();
    level.set_mob_no_ai(cow, true);
    assert!(level.hurt(sf, Some(cow), zcraft::api::DamageKind::Generic, 1.0));
    for _ in 0..30 {
        level.tick().await;
        if level.get_world_block_sync(zcraft::world::DIM_OVERWORLD, block_pos) == deepslate_x {
            break;
        }
    }
    assert_eq!(
        level.get_world_block_sync(zcraft::world::DIM_OVERWORLD, block_pos),
        deepslate_x
    );
    assert_eq!(
        level.find_mobs_by_kind(sf_kind).len(),
        1,
        "mob_griefing=false must not spawn an extra silverfish"
    );

    // 3. Silverfish is immune to minecraft:infested (#minecraft:immune_to_infested).
    let (mut level, mut rx) = zombie_scene("Observer").await;
    let sf = level.spawn_mob(sf_kind, Vec3::new(8.5, -48., 8.5)).unwrap();
    drain(&mut rx);
    level.apply_effect(sf, "minecraft:infested", 200, 0);
    assert!(
        !drain(&mut rx)
            .iter()
            .any(|p| p.id == ids::PLAY_CB_UPDATE_MOB_EFFECT),
        "silverfish must be immune to minecraft:infested"
    );

    // 4. Mining an infested block without Silk Touch spawns a silverfish; with Silk Touch does not.
    let (mut level, h) = make_level();
    let _rx = join(&mut level, &h, 1, "Miner").await;
    level.level_data.mob_griefing = false;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48., 8.5), None, None, true);
    let p_plain = BlockPos::new(10, -48, 8);
    let p_silk = BlockPos::new(11, -48, 8);
    level.set_world_block(p_plain, infested_stone).await;
    level.set_world_block(p_silk, infested_stone).await;
    let pick = ItemStack::from_name("minecraft:diamond_pickaxe", 1).unwrap();
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            let slot = p.inventory.selected_slot_index();
            p.inventory.set(slot, pick.clone());
        })
        .unwrap();
    for (seq, pos, silk) in [(1, p_plain, false), (2, p_silk, true)] {
        if silk {
            let mut stack = pick.clone();
            let silk_id = zcraft::core::GameplayTables::global()
                .enchantment_id("minecraft:silk_touch")
                .unwrap() as u16;
            stack.components_mut().enchantments.push((silk_id, 1));
            level
                .with_player_mut(1, |p| {
                    let slot = p.inventory.selected_slot_index();
                    p.inventory.set(slot, stack);
                })
                .unwrap();
        }
        h.send(LevelAction::PlayerBreakBlock {
            entity_id: 1,
            action: zcraft::protocol::packets::ServerboundPlayerAction::START_DESTROY_BLOCK,
            pos,
            sequence: seq * 2 - 1,
        });
        for _ in 0..10 {
            level.tick().await;
        }
        h.send(LevelAction::PlayerBreakBlock {
            entity_id: 1,
            action: zcraft::protocol::packets::ServerboundPlayerAction::STOP_DESTROY_BLOCK,
            pos,
            sequence: seq * 2,
        });
        level.tick().await;
        assert_eq!(
            level.get_world_block_sync(zcraft::world::DIM_OVERWORLD, pos),
            0,
            "infested_stone at {pos:?} must be broken"
        );
    }
    assert_eq!(
        level.find_mobs_by_kind(sf_kind).len(),
        1,
        "only non-silk mining of infested_stone must spawn a silverfish"
    );
}

#[tokio::test]
async fn a5_silverfish_matches_dedicated_paper() {
    let frames = paper_ai_frames(
        include_str!("fixtures/ai/a5_silverfish.json"),
        &["--silverfish"],
    );
    let expected = &frames[0];
    let sf_kind = MobKind::by_name("minecraft:silverfish").unwrap();
    let regs = GameRegistries::global();
    let table = zcraft::core::BlockStateTable::global();
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    let infested_stone = regs.block_state_id("minecraft:infested_stone").unwrap();
    let deepslate_x = table.with_property(
        regs.block_state_id("minecraft:deepslate").unwrap(),
        "axis",
        "x",
    );
    let infested_deepslate_x = table.with_property(
        regs.block_state_id("minecraft:infested_deepslate").unwrap(),
        "axis",
        "x",
    );

    // Part 1: mob_griefing = true. Keep merge and wake pens >16 blocks apart so alertOthers() does not cross-alert.
    let (mut level, _rx) = a4_scene().await;
    level.level_data.mob_griefing = true;
    for x in 3..=5 {
        for y in 79..=81 {
            for z in 3..=5 {
                if (x, y, z) != (4, 80, 4) {
                    level.set_world_block(BlockPos::new(x, y, z), stone).await;
                }
            }
        }
    }
    let sf_merge = level.spawn_mob(sf_kind, Vec3::new(4.5, 80., 4.5)).unwrap();
    level
        .set_world_block(BlockPos::new(26, 80, 4), infested_stone)
        .await;
    let sf_wake = level.spawn_mob(sf_kind, Vec3::new(24.5, 80., 4.5)).unwrap();
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(24.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(cow, true);
    assert!(level.hurt(sf_wake, Some(cow), zcraft::api::DamageKind::Generic, 1.0));
    for _ in 0..160 {
        level.tick().await;
    }
    let neighbors = [
        BlockPos::new(4, 79, 4),
        BlockPos::new(4, 81, 4),
        BlockPos::new(3, 80, 4),
        BlockPos::new(5, 80, 4),
        BlockPos::new(4, 80, 3),
        BlockPos::new(4, 80, 5),
    ];
    let infested_made = neighbors
        .iter()
        .any(|&p| level.get_world_block_sync(zcraft::world::DIM_OVERWORLD, p) == infested_stone);
    assert_eq!(
        expected["grief_on_merged"],
        !level.has_entity(sf_merge) && infested_made
    );
    assert_eq!(
        expected["grief_on_woke_block"],
        level.get_world_block_sync(zcraft::world::DIM_OVERWORLD, BlockPos::new(26, 80, 4)) == 0
    );
    assert_eq!(
        expected["grief_on_spawned_friend"],
        level.find_mobs_by_kind(sf_kind).len() >= 2
    );

    // Part 2: mob_griefing = false.
    let (mut level, _rx) = a4_scene().await;
    level.level_data.mob_griefing = false;
    for x in 3..=5 {
        for y in 79..=81 {
            for z in 11..=13 {
                if (x, y, z) != (4, 80, 12) {
                    level.set_world_block(BlockPos::new(x, y, z), stone).await;
                }
            }
        }
    }
    let sf_keep = level.spawn_mob(sf_kind, Vec3::new(4.5, 80., 12.5)).unwrap();
    level
        .set_world_block(BlockPos::new(30, 80, 4), infested_deepslate_x)
        .await;
    let sf_wake = level.spawn_mob(sf_kind, Vec3::new(28.5, 80., 4.5)).unwrap();
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(28.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(cow, true);
    assert!(level.hurt(sf_wake, Some(cow), zcraft::api::DamageKind::Generic, 1.0));
    for _ in 0..120 {
        level.tick().await;
    }
    assert_eq!(expected["grief_off_no_merge"], level.has_entity(sf_keep));
    assert_eq!(
        expected["grief_off_woke_to_host_axis"],
        level.get_world_block_sync(zcraft::world::DIM_OVERWORLD, BlockPos::new(30, 80, 4))
            == deepslate_x
    );
    assert_eq!(
        expected["grief_off_no_extra_spawn"],
        level.find_mobs_by_kind(sf_kind).len() == 2
    );
}

#[tokio::test]
async fn a5_husk_and_zombie_villager_combat_goals_and_targets() {
    let husk = MobKind::by_name("minecraft:husk").unwrap();
    let turtle = MobKind::by_name("minecraft:turtle").unwrap();
    let regs = GameRegistries::global();
    let egg = regs.block_state_id("minecraft:turtle_egg").unwrap();
    let bed = regs.block_state_id("minecraft:white_bed").unwrap();

    for kind in [husk, MobKind::ZombieVillager] {
        // 1. Target priority: Player, Villager, IronGolem, BabyTurtle, HurtBy + MeleeChase + SpearUse.
        let (mut level, _rx) = zombie_scene("Target").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(8.5, -48., 8.5), None, None, true);
        let z = level.spawn_mob(kind, Vec3::new(10.5, -48., 8.5)).unwrap();
        tick_until_target(&mut level, z, 1).await;
        tick_until_goal(&mut level, z, MobGoal::MeleeChase).await;

        // SpearUse replaces MeleeChase when holding a spear.
        level.set_mob_main_hand(z, ItemStack::from_name("minecraft:iron_spear", 1).unwrap());
        tick_until_goal(&mut level, z, MobGoal::SpearUse).await;
        level.set_mob_main_hand(z, ItemStack::empty());

        // Creative player -> switches to Villager, then IronGolem, then BabyTurtle, then HurtBy.
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        tick_until_no_target(&mut level, z).await;
        let villager = level
            .spawn_mob(MobKind::Villager, Vec3::new(13.5, -48., 8.5))
            .unwrap();
        level.set_mob_no_ai(villager, true);
        tick_until_target(&mut level, z, villager).await;
        level.remove_entity(villager);

        let golem = level
            .spawn_mob(MobKind::IronGolem, Vec3::new(13.5, -48., 8.5))
            .unwrap();
        level.set_mob_no_ai(golem, true);
        tick_until_target(&mut level, z, golem).await;
        level.remove_entity(golem);

        let baby_turtle = level.spawn_mob(turtle, Vec3::new(12.5, -48., 8.5)).unwrap();
        level.set_mob_baby(baby_turtle, true);
        level.set_mob_no_ai(baby_turtle, true);
        tick_until_target(&mut level, z, baby_turtle).await;
        level.remove_entity(baby_turtle);
        tick_until_no_target(&mut level, z).await;

        let cow = level
            .spawn_mob(MobKind::Cow, Vec3::new(6.5, -48., 8.5))
            .unwrap();
        level.set_mob_no_ai(cow, true);
        assert!(level.hurt(z, Some(cow), zcraft::api::DamageKind::Generic, 1.0));
        tick_until_target(&mut level, z, cow).await;

        // 2. AttackTurtleEgg + BreakDoor + MoveThroughVillage + idle LookAtPlayer/RandomLookAround/RandomStroll.
        let (mut level, _rx) = zombie_scene("Observer").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.set_entity_transform(1, Vec3::new(6.5, -48., 8.5), None, None, true);
        level.set_world_block(BlockPos::new(10, -48, 8), egg).await;
        let z_egg = level.spawn_mob(kind, Vec3::new(8.5, -48., 8.5)).unwrap();
        tick_until_goal(&mut level, z_egg, MobGoal::AttackTurtleEgg).await;

        let (mut level, _rx) = zombie_scene("Observer").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.level_data.difficulty = 3;
        level.level_data.mob_griefing = true;
        level.set_entity_transform(1, Vec3::new(2.5, -48., 8.5), None, None, true);
        let stone = regs.block_state_id("minecraft:stone").unwrap();
        for z in 0..16 {
            for y in -48..=-46 {
                level.set_world_block(BlockPos::new(6, y, z), stone).await;
            }
        }
        let door_lower = zcraft::core::BlockStateTable::global()
            .state_id(
                "minecraft:oak_door",
                &[
                    ("facing".into(), "east".into()),
                    ("half".into(), "lower".into()),
                ],
            )
            .unwrap();
        let door_upper = zcraft::core::BlockStateTable::global()
            .state_id(
                "minecraft:oak_door",
                &[
                    ("facing".into(), "east".into()),
                    ("half".into(), "upper".into()),
                ],
            )
            .unwrap();
        level
            .set_world_block(BlockPos::new(6, -48, 8), door_lower)
            .await;
        level
            .set_world_block(BlockPos::new(6, -47, 8), door_upper)
            .await;
        let z_door = level.spawn_mob(kind, Vec3::new(7.5, -48., 8.5)).unwrap();
        let z_door = respawn_zombie(&mut level, z_door, true);
        let bait = level
            .spawn_mob(MobKind::Villager, Vec3::new(4.5, -48., 8.5))
            .unwrap();
        level.set_mob_no_ai(bait, true);
        assert!(level.hurt(z_door, Some(bait), zcraft::api::DamageKind::Generic, 1.0));
        tick_until_goal(&mut level, z_door, MobGoal::BreakDoor).await;

        let (mut level, _rx) = zombie_scene("Observer").await;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        level.day_time = 18_000;
        level.set_entity_transform(1, Vec3::new(2.5, -48., 2.5), None, None, true);
        let bed_pos = BlockPos::new(14, -48, 8);
        level.set_world_block(bed_pos, bed).await;
        let v = level
            .spawn_mob(MobKind::Villager, Vec3::new(54.5, -48., 2.5))
            .unwrap();
        level.set_mob_no_ai(v, true);
        assert!(level.set_mob_brain_memory(
            v,
            MemoryModuleType::Home,
            MemoryValue::GlobalPos(GlobalPos::new("minecraft:overworld", bed_pos)),
        ));
        let z_vil = level.spawn_mob(kind, Vec3::new(6.5, -48., 8.5)).unwrap();
        let mut saw_village = false;
        let mut saw_stroll = false;
        let mut saw_look = false;
        let mut saw_around = false;
        level.set_entity_transform(1, Vec3::new(8.5, -48., 8.5), None, None, true);
        for _ in 0..800 {
            level.tick().await;
            saw_village |= level.mob_is_goal_running(z_vil, MobGoal::MoveThroughVillage);
            saw_stroll |= level.mob_is_goal_running(z_vil, MobGoal::RandomStroll);
            saw_look |= level.mob_is_goal_running(z_vil, MobGoal::LookAtPlayer);
            saw_around |= level.mob_is_goal_running(z_vil, MobGoal::RandomLookAround);
            if saw_village && saw_stroll && saw_look && saw_around {
                break;
            }
        }
        assert!(saw_village, "{kind:?} must run MoveThroughVillage at night");
        assert!(saw_stroll, "{kind:?} must run RandomStroll");
        assert!(saw_look, "{kind:?} must run LookAtPlayer");
        assert!(saw_around, "{kind:?} must run RandomLookAround");
    }
}

#[tokio::test]
async fn a5_husk_sunlight_hunger_and_water_conversion() {
    let husk = MobKind::by_name("minecraft:husk").unwrap();
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();

    // 1. Husk does NOT burn in noon sunlight.
    let (mut level, _rx) = zombie_scene("Observer").await;
    level.day_time = 6_000;
    let h = level.spawn_mob(husk, Vec3::new(8.5, -48., 8.5)).unwrap();
    level.set_mob_no_ai(h, true);
    for _ in 0..120 {
        level.tick().await;
    }
    assert_eq!(
        level.with_living_mut(h, |s| s.fire_ticks).unwrap(),
        0,
        "Husk must never catch fire in daylight"
    );

    // 2. Bare-hand melee applies minecraft:hunger (Normal=140t, Hard=280t); armed melee does not.
    for (difficulty, armed, expect_hunger) in
        [(2u8, false, true), (3u8, false, true), (2u8, true, false)]
    {
        let (mut level, _rx) = zombie_scene("Observer").await;
        level.level_data.difficulty = difficulty;
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
            .unwrap();
        let victim = level
            .spawn_mob(MobKind::Villager, Vec3::new(9.5, -48., 8.5))
            .unwrap();
        level.set_mob_no_ai(victim, true);
        let attacker = level.spawn_mob(husk, Vec3::new(8.5, -48., 8.5)).unwrap();
        if armed {
            level.set_mob_main_hand(
                attacker,
                ItemStack::from_name("minecraft:wooden_sword", 1).unwrap(),
            );
        }
        for _ in 0..30 {
            level.tick().await;
            if level.entity_health(victim).unwrap_or(20.0) < 20.0 {
                break;
            }
        }
        assert!(
            level.entity_health(victim).unwrap_or(20.0) < 20.0,
            "Husk must hit adjacent villager"
        );
        assert_eq!(
            level.has_effect(victim, "minecraft:hunger"),
            expect_hunger,
            "difficulty={difficulty} armed={armed}"
        );
    }

    // 3. Submerged Husk converts to Zombie (not Drowned) and broadcasts SOUND_HUSK_TO_ZOMBIE (1041).
    let (mut level, mut rx) = zombie_scene("Observer").await;
    for x in 7..=9 {
        for y in -48..=-45 {
            for z in 7..=9 {
                level.set_world_block(BlockPos::new(x, y, z), water).await;
            }
        }
    }
    let h = level.spawn_mob(husk, Vec3::new(8.5, -48., 8.5)).unwrap();
    let mut tag = level.entity_to_nbt(h).unwrap();
    level.remove_entity(h);
    tag.insert("DrownedConversionTime", zcraft::nbt::NbtTag::Int(5));
    assert!(level.spawn_entity_from_nbt(h, &tag));
    drain(&mut rx);
    for _ in 0..10 {
        level.tick().await;
    }
    assert!(!level.has_entity(h), "submerged Husk must convert");
    assert_eq!(
        level.find_mobs_by_kind(MobKind::Zombie).len(),
        1,
        "Husk must convert to Zombie"
    );
    assert_eq!(
        level.find_mobs_by_kind(MobKind::Drowned).len(),
        0,
        "Husk must not skip straight to Drowned"
    );
    let saw_husk_sound = drain(&mut rx).iter().any(|p| {
        p.id == ids::PLAY_CB_LEVEL_EVENT
            && p.body.len() >= 4
            && i32::from_be_bytes([p.body[0], p.body[1], p.body[2], p.body[3]]) == 1041
    });
    assert!(
        saw_husk_sound,
        "must emit LevelEvent SOUND_HUSK_TO_ZOMBIE (1041)"
    );
}

#[tokio::test]
async fn a5_zombie_villager_curing_lifecycle_and_water_immunity() {
    use zcraft::nbt::NbtTag;
    let regs = GameRegistries::global();
    let water = regs.block_state_id("minecraft:water").unwrap();

    // 1. ZombieVillager does NOT convert in water even with DrownedConversionTime set.
    let (mut level, _rx) = zombie_scene("Observer").await;
    for x in 7..=9 {
        for y in -48..=-45 {
            for z in 7..=9 {
                level.set_world_block(BlockPos::new(x, y, z), water).await;
            }
        }
    }
    let zv = level
        .spawn_mob(MobKind::ZombieVillager, Vec3::new(8.5, -48., 8.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(zv).unwrap();
    level.remove_entity(zv);
    tag.insert("InWaterTime", NbtTag::Int(600));
    tag.insert("DrownedConversionTime", NbtTag::Int(2));
    assert!(level.spawn_entity_from_nbt(zv, &tag));
    for _ in 0..20 {
        level.tick().await;
    }
    assert!(
        level.has_entity(zv),
        "ZombieVillager must never convert in water"
    );
    assert_eq!(level.find_mobs_by_kind(MobKind::Drowned).len(), 0);

    // 2. Golden Apple requires Weakness; starts curing with Strength + EntityEvent(16),
    // retains target while curing, then converts to Villager preserving VillagerData & clearing aggro.
    let (mut level, h) = make_level();
    let mut rx = join(&mut level, &h, 1, "Healer").await;
    level
        .chunks
        .encode_chunk_cached(ChunkPos::ZERO)
        .await
        .unwrap();
    level.day_time = 18_000;
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            let slot = p.inventory.selected_slot_index();
            p.inventory.set(
                slot,
                ItemStack::from_name("minecraft:golden_apple", 2).unwrap(),
            );
        })
        .unwrap();
    level.set_entity_transform(1, Vec3::new(6.5, -48., 8.5), None, None, true);
    let zv = level
        .spawn_mob(MobKind::ZombieVillager, Vec3::new(8.5, -48., 8.5))
        .unwrap();
    // Set desert librarian level 3, xp 42 via NBT round-trip.
    let mut tag = level.entity_to_nbt(zv).unwrap();
    level.remove_entity(zv);
    let mut vd = zcraft::nbt::NbtCompound::new();
    vd.insert("type", NbtTag::String("minecraft:desert".into()));
    vd.insert("profession", NbtTag::String("minecraft:librarian".into()));
    vd.insert("level", NbtTag::Int(3));
    tag.insert("VillagerData", NbtTag::Compound(vd));
    tag.insert("Xp", NbtTag::Int(42));
    assert!(level.spawn_entity_from_nbt(zv, &tag));

    // Without Weakness, golden apple does nothing and is not consumed.
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: zv,
        hand: 0,
    });
    level.tick().await;
    assert_eq!(
        level.entity_to_nbt(zv).unwrap().get_int("ConversionTime"),
        Some(-1)
    );
    assert_eq!(
        level
            .with_player_mut(1, |p| p.inventory.held_item().count)
            .unwrap(),
        2
    );

    // Apply Weakness -> golden apple consumes 1, removes Weakness, applies Strength, emits event 16.
    level.apply_effect(zv, "minecraft:weakness", 600, 0);
    drain(&mut rx);
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: zv,
        hand: 0,
    });
    level.tick().await;
    let conv_time = level
        .entity_to_nbt(zv)
        .unwrap()
        .get_int("ConversionTime")
        .unwrap();
    assert!((3600..=6000).contains(&conv_time), "conv_time={conv_time}");
    assert_eq!(
        level
            .with_player_mut(1, |p| p.inventory.held_item().count)
            .unwrap(),
        1
    );
    assert!(!level.has_effect(zv, "minecraft:weakness"));
    assert!(level.has_effect(zv, "minecraft:strength"));
    let packets = drain(&mut rx);
    assert!(
        packets
            .iter()
            .any(|p| p.id == ids::PLAY_CB_ENTITY_EVENT && p.body.last() == Some(&16)),
        "must broadcast EntityEvent.ZOMBIE_CONVERTING (16)"
    );

    // Still targets survival player while curing!
    tick_until_target(&mut level, zv, 1).await;

    // Fast-forward ConversionTime via NBT reload (preserving target, verifying ConversionTime persistence).
    let mut tag = level.entity_to_nbt(zv).unwrap();
    assert_eq!(tag.get_int("Xp"), Some(42));
    level.remove_entity(zv);
    tag.insert("ConversionTime", NbtTag::Int(5));
    assert!(level.spawn_entity_from_nbt(zv, &tag));
    drain(&mut rx);
    for _ in 0..10 {
        level.tick().await;
    }
    assert!(!level.has_entity(zv), "ZombieVillager must despawn on cure");
    let villagers = level.find_mobs_by_kind(MobKind::Villager);
    assert_eq!(villagers.len(), 1, "must spawn cured Villager");
    let cured = villagers[0];
    assert_eq!(
        level.mob_target(cured).flatten(),
        None,
        "cured Villager must have no combat target"
    );
    assert_eq!(
        level.mob_villager_info(cured),
        Some((9, 3, 42, vec![])),
        "cured Villager must preserve librarian(9), level 3, xp 42"
    );
    let cured_nbt = level.entity_to_nbt(cured).unwrap();
    let Some(NbtTag::Compound(cvd)) = cured_nbt.get("VillagerData") else {
        panic!("missing VillagerData on cured villager");
    };
    assert_eq!(cvd.get_string("type"), Some("minecraft:desert"));
    assert!(
        level.has_effect(cured, "minecraft:nausea"),
        "cured Villager must receive Nausea"
    );
    let saw_cured_sound = drain(&mut rx).iter().any(|p| {
        p.id == ids::PLAY_CB_LEVEL_EVENT
            && p.body.len() >= 4
            && i32::from_be_bytes([p.body[0], p.body[1], p.body[2], p.body[3]]) == 1027
    });
    assert!(
        saw_cured_sound,
        "must emit LevelEvent SOUND_ZOMBIE_CONVERTED (1027)"
    );
}

#[tokio::test]
async fn a5_husk_and_zombie_villager_match_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a5_zombies.json"), &["--zombies"]);
    let expected = &frames[0];
    let husk = MobKind::by_name("minecraft:husk").unwrap();
    let regs = GameRegistries::global();
    let glass = regs.block_state_id("minecraft:glass").unwrap();
    let water = regs.block_state_id("minecraft:water").unwrap();

    // Part 1: Husk bare-hand vs sword melee hunger.
    let (mut level, _rx) = a4_scene().await;
    for (x0, x1) in [(1, 7), (9, 15)] {
        for x in x0..=x1 {
            for y in 80..=82 {
                for z in 1..=7 {
                    if x == x0 || x == x1 || z == 1 || z == 7 {
                        level.set_world_block(BlockPos::new(x, y, z), glass).await;
                    }
                }
            }
        }
    }
    let v_bare = level
        .spawn_mob(MobKind::Villager, Vec3::new(4.5, 80., 4.5))
        .unwrap();
    level.set_mob_no_ai(v_bare, true);
    let _h_bare = level.spawn_mob(husk, Vec3::new(3.5, 80., 4.5)).unwrap();
    let v_sword = level
        .spawn_mob(MobKind::Villager, Vec3::new(12.5, 80., 4.5))
        .unwrap();
    level.set_mob_no_ai(v_sword, true);
    let h_sword = level.spawn_mob(husk, Vec3::new(11.5, 80., 4.5)).unwrap();
    level.set_mob_main_hand(
        h_sword,
        ItemStack::from_name("minecraft:wooden_sword", 1).unwrap(),
    );
    for _ in 0..30 {
        level.tick().await;
    }
    assert_eq!(
        expected["husk_bare_applies_hunger"],
        level.has_effect(v_bare, "minecraft:hunger")
    );
    assert_eq!(
        expected["husk_sword_no_hunger"],
        !level.has_effect(v_sword, "minecraft:hunger")
    );

    // Part 2: Husk noon sunlight & water conversion vs ZombieVillager water immunity.
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 6_000;
    let h_sun = level.spawn_mob(husk, Vec3::new(20.5, 80., 4.5)).unwrap();
    level.set_mob_no_ai(h_sun, true);
    for (x0, x1) in [(23, 25), (27, 29)] {
        for x in x0..=x1 {
            for y in 80..=83 {
                for z in 3..=5 {
                    level.set_world_block(BlockPos::new(x, y, z), water).await;
                }
            }
        }
    }
    let h_water = level.spawn_mob(husk, Vec3::new(24.5, 80., 4.5)).unwrap();
    let mut tag = level.entity_to_nbt(h_water).unwrap();
    level.remove_entity(h_water);
    tag.insert("DrownedConversionTime", NbtTag::Int(5));
    assert!(level.spawn_entity_from_nbt(h_water, &tag));
    let zv_water = level
        .spawn_mob(MobKind::ZombieVillager, Vec3::new(28.5, 80., 4.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(zv_water).unwrap();
    level.remove_entity(zv_water);
    tag.insert("InWaterTime", NbtTag::Int(600));
    tag.insert("DrownedConversionTime", NbtTag::Int(5));
    assert!(level.spawn_entity_from_nbt(zv_water, &tag));
    for _ in 0..40 {
        level.tick().await;
    }
    assert_eq!(
        expected["husk_no_sunburn"],
        level.with_living_mut(h_sun, |s| s.fire_ticks).unwrap() == 0
    );
    assert_eq!(
        expected["husk_water_converts_to_zombie"],
        level.find_mobs_by_kind(MobKind::Zombie).len() == 1
            && level.find_mobs_by_kind(MobKind::Drowned).is_empty()
    );
    assert_eq!(
        expected["zv_no_water_conversion"],
        level.find_mobs_by_kind(MobKind::ZombieVillager).len() == 1
    );

    // Part 3: ZombieVillager curing with preserved VillagerData, Xp, Strength, and Nausea.
    let (mut level, _rx) = a4_scene().await;
    let zv = level
        .spawn_mob(MobKind::ZombieVillager, Vec3::new(4.5, 80., 12.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(zv).unwrap();
    level.remove_entity(zv);
    tag.insert("NoAI", NbtTag::Byte(1));
    tag.insert("ConversionTime", NbtTag::Int(15));
    tag.insert("Xp", NbtTag::Int(50));
    let mut vd = zcraft::nbt::NbtCompound::new();
    vd.insert("type", NbtTag::String("minecraft:desert".into()));
    vd.insert("profession", NbtTag::String("minecraft:librarian".into()));
    vd.insert("level", NbtTag::Int(3));
    tag.insert("VillagerData", NbtTag::Compound(vd));
    assert!(level.spawn_entity_from_nbt(zv, &tag));
    for _ in 0..5 {
        level.tick().await;
    }
    assert_eq!(
        expected["zv_curing_has_strength"],
        level.has_effect(zv, "minecraft:strength")
    );
    for _ in 0..20 {
        level.tick().await;
    }
    let villagers = level.find_mobs_by_kind(MobKind::Villager);
    assert_eq!(
        expected["zv_cured_to_villager"],
        level.find_mobs_by_kind(MobKind::ZombieVillager).is_empty() && villagers.len() == 1
    );
    let cured = villagers[0];
    let cured_nbt = level.entity_to_nbt(cured).unwrap();
    let preserved_vd = matches!(
        cured_nbt.get("VillagerData"),
        Some(NbtTag::Compound(c))
            if c.get_string("type") == Some("minecraft:desert")
                && c.get_string("profession") == Some("minecraft:librarian")
                && c.get_int("level") == Some(3)
    );
    assert_eq!(expected["zv_preserved_villager_data"], preserved_vd);
    assert_eq!(
        expected["zv_preserved_xp"],
        cured_nbt.get_int("Xp") == Some(50)
    );
    assert_eq!(
        expected["zv_cured_has_nausea"],
        level.has_effect(cured, "minecraft:nausea")
    );
}

fn equip_iron_helmet(level: &mut ServerLevel, id: i32) {
    use zcraft::nbt::NbtTag;
    let mut tag = level.entity_to_nbt(id).unwrap();
    let mut equipment = zcraft::nbt::NbtCompound::new();
    equipment.insert(
        "head",
        NbtTag::Compound(
            ItemStack::from_name("minecraft:iron_helmet", 1)
                .unwrap()
                .to_nbt(),
        ),
    );
    tag.insert("equipment", NbtTag::Compound(equipment));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
}

#[tokio::test]
async fn a5_drowned_trident_melee_ok_target_and_targets() {
    let axolotl = MobKind::by_name("minecraft:axolotl").unwrap();
    let turtle = MobKind::by_name("minecraft:turtle").unwrap();
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();

    // 1. Daylight okTarget on Player: dry player ignored in bright daylight, targeted in water or thunderstorm or night.
    let (mut level, _rx) = zombie_scene("Swimmer").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, -48., 8.5), None, None, true);
    level.day_time = 6_000;
    let d = level
        .spawn_mob(MobKind::Drowned, Vec3::new(4.5, -48., 8.5))
        .unwrap();
    equip_iron_helmet(&mut level, d);
    for _ in 0..30 {
        level.tick().await;
    }
    assert_eq!(
        level.mob_target(d),
        Some(None),
        "Drowned must not target dry player in bright daylight"
    );
    // Thunderstorm lowers skyDarken to 5 -> isBrightOutside() == false -> targets dry player even at noon!
    level.level_data.raining = true;
    level.level_data.thundering = true;
    tick_until_target(&mut level, d, 1).await;
    tick_until_goal(&mut level, d, MobGoal::MeleeChase).await;

    // Clear sky at noon while player stands in a sunken water block -> okTarget == true!
    level.level_data.raining = false;
    level.level_data.thundering = false;
    level.set_world_block(BlockPos::new(8, -49, 8), water).await;
    level.set_entity_transform(1, Vec3::new(8.5, -49., 8.5), None, None, false);
    for _ in 0..10 {
        level.tick().await;
    }
    assert!(
        level.mob_is_goal_running(d, MobGoal::MeleeChase),
        "DrownedAttackGoal must continue when player is in water at noon"
    );

    // Move player onto dry land at noon -> DrownedAttackGoal drops because okTarget becomes false.
    level.set_entity_transform(1, Vec3::new(12.5, -48., 8.5), None, None, true);
    for _ in 0..10 {
        level.tick().await;
    }
    assert!(
        !level.mob_is_goal_running(d, MobGoal::MeleeChase),
        "DrownedAttackGoal must stop on dry target in bright daylight"
    );

    // 2. Trident attack vs Melee swap & actual thrown ProjectileKind::Trident.
    let (mut level, _rx) = zombie_scene("Target").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(11.5, -48., 8.5), None, None, true);
    let d = level
        .spawn_mob(MobKind::Drowned, Vec3::new(4.5, -48., 8.5))
        .unwrap();
    level.set_mob_main_hand(d, ItemStack::from_name("minecraft:trident", 1).unwrap());
    tick_until_target(&mut level, d, 1).await;
    tick_until_goal(&mut level, d, MobGoal::DrownedTridentAttack).await;
    let mut threw_trident = false;
    for _ in 0..50 {
        level.tick().await;
        if level.any_projectile(|p| p.kind == ProjectileKind::Trident)
            || level.entity_health(1).unwrap_or(20.0) < 20.0
        {
            threw_trident = true;
            break;
        }
    }
    assert!(
        threw_trident,
        "trident drowned must throw a Trident projectile"
    );
    // Unequipping trident switches to MeleeChase.
    level.set_mob_main_hand(d, ItemStack::empty());
    tick_until_goal(&mut level, d, MobGoal::MeleeChase).await;

    // 3. Target table: Villager, IronGolem, Axolotl, BabyTurtle, HurtBy (ignoring Drowned!).
    let (mut level, _rx) = zombie_scene("Observer").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    let d = level
        .spawn_mob(MobKind::Drowned, Vec3::new(6.5, -48., 8.5))
        .unwrap();
    let other_d = level
        .spawn_mob(MobKind::Drowned, Vec3::new(4.5, -48., 8.5))
        .unwrap();
    level.set_mob_no_ai(other_d, true);
    assert!(level.hurt(d, Some(other_d), zcraft::api::DamageKind::Generic, 1.0));
    for _ in 0..10 {
        level.tick().await;
    }
    assert_eq!(
        level.mob_target(d),
        Some(None),
        "Drowned HurtByTargetGoal must ignore Drowned attackers"
    );

    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(4.5, -48., 10.5))
        .unwrap();
    level.set_mob_no_ai(cow, true);
    assert!(level.hurt(d, Some(cow), zcraft::api::DamageKind::Generic, 1.0));
    tick_until_target(&mut level, d, cow).await;
    level.remove_entity(cow);
    tick_until_no_target(&mut level, d).await;

    for target_kind in [MobKind::Villager, MobKind::IronGolem, axolotl, turtle] {
        let t = level
            .spawn_mob(target_kind, Vec3::new(9.5, -48., 8.5))
            .unwrap();
        if target_kind == turtle {
            level.set_mob_baby(t, true);
        }
        level.set_mob_no_ai(t, true);
        tick_until_target(&mut level, d, t).await;
        level.remove_entity(t);
        tick_until_no_target(&mut level, d).await;
    }
}

#[tokio::test]
async fn a5_drowned_water_beach_swim_up_and_idle_goals() {
    let regs = GameRegistries::global();
    let water = regs.block_state_id("minecraft:water").unwrap();
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    let egg = regs.block_state_id("minecraft:turtle_egg").unwrap();

    // 1. DrownedGoToWater in daylight when dry and near water.
    let (mut level, _rx) = zombie_scene("Observer").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.day_time = 6_000;
    for x in 10..=14 {
        for z in 6..=10 {
            level.set_world_block(BlockPos::new(x, -49, z), water).await;
        }
    }
    let d = level
        .spawn_mob(MobKind::Drowned, Vec3::new(8.5, -48., 8.5))
        .unwrap();
    equip_iron_helmet(&mut level, d);
    tick_until_goal(&mut level, d, MobGoal::DrownedGoToWater).await;

    // 2. DrownedSwimUp at night when in water below sea_level - 2 (63 - 2 = 61; flat floor is at -48).
    let (mut level, _rx) = zombie_scene("Observer").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.day_time = 18_000;
    for x in 6..=10 {
        for y in -48..=-45 {
            for z in 6..=10 {
                level.set_world_block(BlockPos::new(x, y, z), water).await;
            }
        }
    }
    let d = level
        .spawn_mob(MobKind::Drowned, Vec3::new(8.5, -48., 8.5))
        .unwrap();
    tick_until_goal(&mut level, d, MobGoal::DrownedSwimUp).await;

    // 3. DrownedGoToBeach at night when in water at y >= sea_level - 3 (y = 80 in a4_scene, sea_level = 63).
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 18_000;
    for x in 6..=8 {
        for z in 6..=8 {
            level.set_world_block(BlockPos::new(x, 80, z), water).await;
        }
    }
    let d = level
        .spawn_mob(MobKind::Drowned, Vec3::new(7.5, 80., 7.5))
        .unwrap();
    tick_until_goal(&mut level, d, MobGoal::DrownedGoToBeach).await;

    // 4. Inherited Zombie goals: AttackTurtleEgg, BreakDoor, LookAtPlayer, RandomLookAround, RandomStroll.
    let (mut level, _rx) = zombie_scene("Observer").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(6.5, -48., 8.5), None, None, true);
    level.set_world_block(BlockPos::new(10, -48, 8), egg).await;
    let d_egg = level
        .spawn_mob(MobKind::Drowned, Vec3::new(8.5, -48., 8.5))
        .unwrap();
    tick_until_goal(&mut level, d_egg, MobGoal::AttackTurtleEgg).await;

    let (mut level, _rx) = zombie_scene("Observer").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.level_data.difficulty = 3;
    level.level_data.mob_griefing = true;
    for z in 0..16 {
        for y in -48..=-46 {
            level.set_world_block(BlockPos::new(6, y, z), stone).await;
        }
    }
    let door_lower = zcraft::core::BlockStateTable::global()
        .state_id(
            "minecraft:oak_door",
            &[
                ("facing".into(), "east".into()),
                ("half".into(), "lower".into()),
            ],
        )
        .unwrap();
    let door_upper = zcraft::core::BlockStateTable::global()
        .state_id(
            "minecraft:oak_door",
            &[
                ("facing".into(), "east".into()),
                ("half".into(), "upper".into()),
            ],
        )
        .unwrap();
    level
        .set_world_block(BlockPos::new(6, -48, 8), door_lower)
        .await;
    level
        .set_world_block(BlockPos::new(6, -47, 8), door_upper)
        .await;
    let d_door = level
        .spawn_mob(MobKind::Drowned, Vec3::new(7.5, -48., 8.5))
        .unwrap();
    let d_door = respawn_zombie(&mut level, d_door, true);
    let bait = level
        .spawn_mob(MobKind::Villager, Vec3::new(4.5, -48., 8.5))
        .unwrap();
    level.set_mob_no_ai(bait, true);
    assert!(level.hurt(d_door, Some(bait), zcraft::api::DamageKind::Generic, 1.0));
    tick_until_goal(&mut level, d_door, MobGoal::BreakDoor).await;

    let (mut level, _rx) = zombie_scene("Observer").await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(6.5, -48., 8.5), None, None, true);
    let d_idle = level
        .spawn_mob(MobKind::Drowned, Vec3::new(8.5, -48., 8.5))
        .unwrap();
    let (mut saw_stroll, mut saw_look, mut saw_around) = (false, false, false);
    for _ in 0..800 {
        level.tick().await;
        saw_stroll |= level.mob_is_goal_running(d_idle, MobGoal::RandomStroll);
        saw_look |= level.mob_is_goal_running(d_idle, MobGoal::LookAtPlayer);
        saw_around |= level.mob_is_goal_running(d_idle, MobGoal::RandomLookAround);
        if saw_stroll && saw_look && saw_around {
            break;
        }
    }
    assert!(saw_stroll, "Drowned must run RandomStroll");
    assert!(saw_look, "Drowned must run LookAtPlayer");
    assert!(saw_around, "Drowned must run RandomLookAround");
}

#[tokio::test]
async fn a5_drowned_matches_dedicated_paper() {
    let frames = paper_ai_frames(include_str!("fixtures/ai/a5_drowned.json"), &["--drowned"]);
    let expected = &frames[0];
    let axolotl = MobKind::by_name("minecraft:axolotl").unwrap();
    let regs = GameRegistries::global();
    let water = regs.block_state_id("minecraft:water").unwrap();
    let glass = regs.block_state_id("minecraft:glass").unwrap();

    // Part 1 (midnight): trident attack at range, axolotl targeting, ignoring Drowned HurtBy.
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 18_000;
    let d_tri = level
        .spawn_mob(MobKind::Drowned, Vec3::new(4.5, 80., 4.5))
        .unwrap();
    level.set_mob_main_hand(d_tri, ItemStack::from_name("minecraft:trident", 1).unwrap());
    let g_tri = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(11.5, 80., 4.5))
        .unwrap();
    level.set_mob_no_ai(g_tri, true);
    for x in 17..=21 {
        for y in 80..=82 {
            for z in 3..=6 {
                let wall = x == 17 || x == 21 || z == 3 || z == 6;
                level
                    .set_world_block(BlockPos::new(x, y, z), if wall { glass } else { water })
                    .await;
            }
        }
    }
    let _d_axo = level
        .spawn_mob(MobKind::Drowned, Vec3::new(18.5, 80., 4.5))
        .unwrap();
    let t_axo = level.spawn_mob(axolotl, Vec3::new(19.5, 80., 4.5)).unwrap();
    level.set_mob_no_ai(t_axo, true);
    let d_self1 = level
        .spawn_mob(MobKind::Drowned, Vec3::new(28.5, 80., 4.5))
        .unwrap();
    let d_self2 = level
        .spawn_mob(MobKind::Drowned, Vec3::new(30.5, 80., 4.5))
        .unwrap();
    level.set_mob_no_ai(d_self2, true);
    assert!(level.hurt(
        d_self1,
        Some(d_self2),
        zcraft::api::DamageKind::Generic,
        1.0
    ));
    for _ in 0..200 {
        level.tick().await;
    }
    assert_eq!(
        expected["trident_hits_at_range"],
        level.entity_health(g_tri).unwrap_or(100.0) < 100.0
    );
    assert_eq!(
        expected["targets_and_hits_axolotl"],
        !level.has_entity(t_axo) || level.entity_health(t_axo).unwrap_or(14.0) < 14.0
    );
    assert_eq!(
        expected["ignores_drowned_hurt_by"],
        level.entity_health(d_self2) == Some(20.0)
    );

    // Part 2 (noon): DrownedGoToWater and daylight dry melee blocked.
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 6_000;
    let dirt = regs.block_state_id("minecraft:dirt").unwrap();
    for x in 3..=7 {
        for z in 12..=16 {
            level.set_world_block(BlockPos::new(x, 78, z), dirt).await;
            level.set_world_block(BlockPos::new(x, 79, z), water).await;
        }
    }
    let d_gowater = level
        .spawn_mob(MobKind::Drowned, Vec3::new(2.5, 80., 14.5))
        .unwrap();
    equip_iron_helmet(&mut level, d_gowater);
    let d_day_melee = level
        .spawn_mob(MobKind::Drowned, Vec3::new(24.5, 80., 14.5))
        .unwrap();
    equip_iron_helmet(&mut level, d_day_melee);
    let v_day = level
        .spawn_mob(MobKind::Villager, Vec3::new(25.5, 80., 14.5))
        .unwrap();
    level.set_mob_no_ai(v_day, true);
    for _ in 0..80 {
        level.tick().await;
    }
    let gpos = level.entity_position(d_gowater).unwrap();
    assert_eq!(
        expected["day_goes_to_water"],
        (3.0..=8.0).contains(&gpos.x) && (12.0..=17.0).contains(&gpos.z)
    );
    assert_eq!(
        expected["day_melee_blocked_on_dry_target"],
        level.entity_health(v_day) == Some(20.0)
    );

    // Part 3 (noon, dry): Trident drowned hits dry iron golem in daylight.
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 6_000;
    let d_day_tri = level
        .spawn_mob(MobKind::Drowned, Vec3::new(24.5, 80., 14.5))
        .unwrap();
    equip_iron_helmet(&mut level, d_day_tri);
    level.set_mob_main_hand(
        d_day_tri,
        ItemStack::from_name("minecraft:trident", 1).unwrap(),
    );
    let g_day = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(30.5, 80., 14.5))
        .unwrap();
    level.set_mob_no_ai(g_day, true);
    for _ in 0..200 {
        level.tick().await;
    }
    assert_eq!(
        expected["day_trident_hits_dry_target"],
        level.entity_health(g_day).unwrap_or(100.0) < 100.0
    );
}

#[tokio::test]
async fn a5_enderman_matches_dedicated_paper() {
    let frames = paper_ai_frames(
        include_str!("fixtures/ai/a5_enderman.json"),
        &["--enderman"],
    );
    let expected = &frames[0];
    let regs = GameRegistries::global();
    let dirt = regs.block_state_id("minecraft:dirt").unwrap();
    let water = regs.block_state_id("minecraft:water").unwrap();

    // Part 1 (midnight): water damage/teleport, arrow immunity/teleport, Endermite targeting.
    let (mut level, _rx) = a4_scene().await;
    level.level_data.mob_griefing = true;
    enderman_landing_floor(&mut level, dirt).await;
    for x in 3..=5 {
        for z in 3..=5 {
            level.set_world_block(BlockPos::new(x, 80, z), water).await;
        }
    }
    let em_water = level
        .spawn_mob(MobKind::Enderman, Vec3::new(4.5, 80., 4.5))
        .unwrap();
    let _em_mite = level
        .spawn_mob(MobKind::Enderman, Vec3::new(20.5, 80., 4.5))
        .unwrap();
    let t_mite = level
        .spawn_mob(MobKind::Endermite, Vec3::new(21.5, 80., 4.5))
        .unwrap();
    level.set_mob_no_ai(t_mite, true);
    let em_arrow = level
        .spawn_mob(MobKind::Enderman, Vec3::new(32.5, 80., 4.5))
        .unwrap();
    let arrow = level
        .spawn_projectile_in(
            zcraft::world::DIM_OVERWORLD,
            1,
            ProjectileKind::Arrow,
            Vec3::new(32.5, 82.0, 3.0),
            Vec3::new(0.0, 0.0, 1.5),
        )
        .unwrap();
    for _ in 0..40 {
        level.tick().await;
    }
    assert!(!level.has_entity(arrow));
    let water_hp = level.entity_health(em_water).unwrap_or(40.0);
    let wpos = level.entity_position(em_water).unwrap();
    let arrow_hp = level.entity_health(em_arrow).unwrap_or(40.0);
    let apos = level.entity_position(em_arrow).unwrap();
    assert_eq!(
        expected["water_hurts_and_teleports"],
        water_hp < 40.0 && (wpos.x - 4.5).powi(2) + (wpos.z - 4.5).powi(2) > 2.0
    );
    assert_eq!(
        expected["arrow_no_damage_and_teleports"],
        arrow_hp == 40.0 && (apos.x - 32.5).powi(2) + (apos.z - 4.5).powi(2) > 2.0
    );
    assert_eq!(
        expected["targets_and_hits_endermite"],
        level.entity_health(t_mite).is_none_or(|hp| hp < 8.0)
    );

    // Part 2: EndermanTakeBlock picks up dirt from the hollow dirt shell.
    let (mut level, _rx) = a4_scene().await;
    level.level_data.mob_griefing = true;
    for x in 10..=14 {
        for y in 80..=81 {
            for z in 10..=14 {
                level.set_world_block(BlockPos::new(x, y, z), dirt).await;
            }
        }
    }
    for x in 11..=13 {
        for y in 80..=81 {
            for z in 11..=13 {
                level.set_world_block(BlockPos::new(x, y, z), 0).await;
            }
        }
    }
    let em_take = level
        .spawn_mob(MobKind::Enderman, Vec3::new(12.5, 80., 12.5))
        .unwrap();
    let mut took = false;
    for _ in 0..400 {
        level.tick().await;
        let carried = level.entity_to_nbt(em_take).and_then(|tag| {
            tag.get_compound("carriedBlockState")
                .and_then(|c| c.get_string("Name").map(str::to_owned))
        });
        if carried.as_deref() == Some("minecraft:dirt") {
            took = true;
            break;
        }
    }
    assert_eq!(expected["takes_holdable_block"], took);
}

fn cube_kind(name: &str) -> MobKind {
    MobKind::by_name(name).unwrap()
}

async fn cube_goals_targeting_and_sizes(kind: MobKind, test_name: &str) {
    // Idle cube goals on ground vs Paper.canWander gate.
    let (mut level, _rx) = a4_scene().await;
    let mob = level.spawn_mob(kind, Vec3::new(4.5, 80., 4.5)).unwrap();
    let mut saw_random_direction = false;
    let mut saw_keep_jumping = false;
    for _ in 0..8 {
        level.tick().await;
        saw_random_direction |= level.mob_is_goal_running(mob, MobGoal::CubeMobRandomDirection);
        saw_keep_jumping |= level.mob_is_goal_running(mob, MobGoal::CubeMobKeepOnJumping);
    }
    assert!(saw_keep_jumping, "{test_name}: KeepOnJumping on ground");
    assert!(
        saw_random_direction,
        "{test_name}: RandomDirection on ground without target"
    );
    assert!(!level.mob_is_goal_running(mob, MobGoal::CubeMobAttack));
    assert!(!level.mob_is_goal_running(mob, MobGoal::CubeMobFloat));
    assert!(level.set_mob_cube_wander(mob, false));
    for _ in 0..5 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(mob, MobGoal::CubeMobKeepOnJumping));
    assert!(!level.mob_is_goal_running(mob, MobGoal::CubeMobRandomDirection));
    assert!(level.set_mob_cube_wander(mob, true));

    // CubeMobFloat in liquid claims MOVE|JUMP over KeepOnJumping.
    let (mut level, _rx) = a4_scene().await;
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    for x in 4..=5 {
        for y in 80..=81 {
            for z in 4..=5 {
                level.set_world_block(BlockPos::new(x, y, z), water).await;
            }
        }
    }
    let mob = level.spawn_mob(kind, Vec3::new(4.5, 80., 4.5)).unwrap();
    for _ in 0..5 {
        level.tick().await;
    }
    assert!(
        level.mob_is_goal_running(mob, MobGoal::CubeMobFloat),
        "{test_name}: Float in liquid"
    );
    assert!(
        !level.mob_is_goal_running(mob, MobGoal::CubeMobKeepOnJumping),
        "{test_name}: Float outranks KeepOnJumping"
    );

    // Player targeting with |dy| <= 4 filter.
    for (player_y, expected_target) in [(84.0, true), (85.0, false)] {
        let (mut level, _rx) = a4_scene().await;
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        for y in 80..=(player_y as i32 - 1) {
            level.set_world_block(BlockPos::new(12, y, 4), stone).await;
        }
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        assert!(level.set_entity_transform(1, Vec3::new(12.5, player_y, 4.5), None, None, true));
        let mob = level.spawn_mob(kind, Vec3::new(8.5, 80., 4.5)).unwrap();
        for _ in 0..120 {
            if level.mob_target(mob) == Some(Some(1)) {
                break;
            }
            level.tick().await;
        }
        assert_eq!(
            level.mob_target(mob).flatten() == Some(1),
            expected_target,
            "{test_name}: player Y filter at player y={player_y}"
        );
        if expected_target {
            assert!(level.mob_is_goal_running(mob, MobGoal::CubeMobAttack));
        }
    }

    // Iron Golem targeting.
    let (mut level, _rx) = a4_scene().await;
    let mob = level.spawn_mob(kind, Vec3::new(8.5, 80., 4.5)).unwrap();
    let golem = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(12.5, 80., 4.5))
        .unwrap();
    level.set_mob_no_ai(golem, true);
    tick_until_target(&mut level, mob, golem).await;
    assert!(
        level.mob_is_goal_running(mob, MobGoal::CubeMobAttack),
        "{test_name}: CubeMobAttack after golem target"
    );

    // Peaceful difficulty blocks player targeting.
    let (mut level, _rx) = a4_scene().await;
    level.level_data.difficulty = 0;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    assert!(level.set_entity_transform(1, Vec3::new(12.5, 80., 4.5), None, None, true));
    let mob = level.spawn_mob(kind, Vec3::new(8.5, 80., 4.5)).unwrap();
    for _ in 0..120 {
        level.tick().await;
    }
    assert!(level.mob_target(mob).flatten().is_none());

    // Size scaling health/damage/armor/collider, tiny damage rules, squish, turning and jump.
    let (mut level, _rx) = a4_scene().await;
    assert!(level.set_entity_transform(1, Vec3::new(40.5, 80., 28.5), None, None, true));
    let mob = level.spawn_mob(kind, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert_eq!(level.mob_cube_size(mob), Some(1));
    assert_eq!(level.entity_health(mob), Some(1.0));
    assert!(level.set_mob_cube_size(mob, 3, true));
    assert_eq!(level.mob_cube_size(mob), Some(3));
    assert_eq!(level.entity_health(mob), Some(9.0));
    let nbt = level.entity_to_nbt(mob).unwrap();
    assert_eq!(nbt.get_int("Size"), Some(2));
    let base = kind.collider_dimensions(false);
    let col = level.entities.collider(mob).unwrap();
    assert!((col.half_width - base.0 * 3.0).abs() < 1e-6);
    assert!((col.height - base.1 * 3.0).abs() < 1e-6);

    let golem = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(4.7, 80., 4.5))
        .unwrap();
    level.set_mob_no_ai(golem, true);
    let before = level.entity_health(golem).unwrap();
    level.tick().await;
    let after = level.entity_health(golem).unwrap();
    let expected_damage = if kind.entity_type_name() == "minecraft:magma_cube" {
        5.0
    } else {
        3.0
    };
    assert!(
        (before - after - expected_damage).abs() < 0.001,
        "{test_name}: size-3 damage {before}->{after}"
    );

    let tiny = level.spawn_mob(kind, Vec3::new(12.5, 80., 12.5)).unwrap();
    let g2 = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(12.7, 80., 12.5))
        .unwrap();
    level.set_mob_no_ai(g2, true);
    let hp_before = level.entity_health(g2).unwrap();
    level.tick().await;
    let hp_after = level.entity_health(g2).unwrap();
    let tiny_expected = if kind.entity_type_name() == "minecraft:magma_cube" {
        3.0
    } else {
        0.0
    };
    assert!(
        (hp_before - hp_after - tiny_expected).abs() < 0.001,
        "{test_name}: tiny damage {hp_before}->{hp_after} (tiny={})",
        level.mob_cube_size(tiny) == Some(1)
    );

    // Squish: grounded idle produces negative target; jumping off ground produces positive.
    let (mut level, _rx) = a4_scene().await;
    let mob = level.spawn_mob(kind, Vec3::new(4.5, 80., 4.5)).unwrap();
    level.set_mob_cube_wander(mob, false);
    for _ in 0..4 {
        level.tick().await;
    }
    let (_, squish, _) = level.mob_cube_squish(mob).unwrap();
    assert!(squish < 0.0, "{test_name}: grounded squish {squish}");
    level.set_mob_cube_wander(mob, true);
    let mut jumped_positive = false;
    let mut max_y = 80.0_f64;
    for _ in 0..80 {
        level.tick().await;
        let (_, s, target) = level.mob_cube_squish(mob).unwrap();
        if s > 0.0 || target > 0.0 {
            jumped_positive = true;
        }
        max_y = max_y.max(level.entity_position(mob).unwrap().y);
    }
    assert!(jumped_positive, "{test_name}: airborne squish positive");
    assert!(max_y > 80.2, "{test_name}: cube jumps vertically {max_y}");

    // Turning/yaw toward player target and horizontal jump movement.
    let (mut level, _rx) = a4_scene().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    assert!(level.set_entity_transform(1, Vec3::new(4.5, 80., 12.5), None, None, true));
    let mob = level.spawn_mob(kind, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_entity_transform(mob, Vec3::new(4.5, 80., 4.5), Some(180.0), None, true));
    tick_until_target(&mut level, mob, 1).await;
    let mut moved_z = false;
    for _ in 0..160 {
        level.tick().await;
        if level.entity_position(mob).unwrap().z > 4.5001 {
            moved_z = true;
        }
    }
    let yaw = level.entity_transform(mob).unwrap().yaw;
    let yaw_error = zcraft::entity::ai::wrap_degrees(yaw);
    assert!(
        yaw_error.abs() < 25.0,
        "{test_name}: yaw should turn toward +Z target, got {yaw}"
    );
    assert!(moved_z, "{test_name}: cube jumps toward target");
}

#[tokio::test]
async fn a5_slime_cube_goals_targeting_and_sizes() {
    cube_goals_targeting_and_sizes(cube_kind("minecraft:slime"), "slime").await;
}

#[tokio::test]
async fn a5_magma_cube_goals_targeting_and_sizes() {
    cube_goals_targeting_and_sizes(cube_kind("minecraft:magma_cube"), "magma_cube").await;
}

#[tokio::test]
async fn a5_cube_split_nbt_persistence_spawn_and_magma_rules() {
    let slime = cube_kind("minecraft:slime");
    let magma = cube_kind("minecraft:magma_cube");
    let regs = GameRegistries::global();
    let lava = regs.block_state_id("minecraft:lava").unwrap();
    let fire = regs.block_state_id("minecraft:fire").unwrap();

    // Split-on-death: child count 2..4, half size, direction offsets, y+0.5.
    let (mut level, _rx) = a4_scene().await;
    let parent = level.spawn_mob(slime, Vec3::new(20.5, 80., 14.5)).unwrap();
    level.set_mob_cube_size(parent, 3, true);
    level.set_mob_no_ai(parent, true);
    let parent_pos = level.entity_position(parent).unwrap();
    assert!(level.hurt(parent, None, DamageKind::Generic, 100.0));
    assert!(!level.has_entity(parent));
    let children = level.find_mobs_by_kind(slime);
    assert!(
        (2..=4).contains(&children.len()),
        "children {}",
        children.len()
    );
    let offset = 0.26 * 3.0;
    for &child in &children {
        assert_eq!(level.mob_cube_size(child), Some(1));
        assert_eq!(level.entity_health(child), Some(1.0));
        let tag = level.entity_to_nbt(child).unwrap();
        assert_eq!(tag.get_int("Size"), Some(0));
        let pos = level.entity_position(child).unwrap();
        assert!((pos.y - (parent_pos.y + 0.5)).abs() < 1e-6);
        assert!((pos.x - parent_pos.x).abs() <= offset * 0.5 + 1e-6);
        assert!((pos.z - parent_pos.z).abs() <= offset * 0.5 + 1e-6);
    }
    // Size-2 parent splits to size-1 children as well; size-1 never splits.
    let (mut level, _rx) = a4_scene().await;
    let parent = level.spawn_mob(slime, Vec3::new(4.5, 80., 4.5)).unwrap();
    level.set_mob_cube_size(parent, 2, true);
    assert!(level.hurt(parent, None, DamageKind::Generic, 100.0));
    assert!((2..=4).contains(&level.find_mobs_by_kind(slime).len()));
    let (mut level, _rx) = a4_scene().await;
    let tiny = level.spawn_mob(slime, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.hurt(tiny, None, DamageKind::Generic, 100.0));
    assert!(!level.has_entity(tiny));
    assert!(level.find_mobs_by_kind(slime).is_empty());

    // NBT Size/wasOnGround/Paper.canWander/PersistenceRequired round-trip.
    let (mut level, _rx) = a4_scene().await;
    let cube = level.spawn_mob(slime, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(cube, 3, true));
    assert!(level.set_mob_cube_wander(cube, false));
    for _ in 0..3 {
        level.tick().await;
    }
    let tag = level.entity_to_nbt(cube).unwrap();
    assert_eq!(tag.get_int("Size"), Some(2));
    assert_eq!(tag.get_byte("wasOnGround"), Some(1));
    assert_eq!(tag.get_byte("Paper.canWander"), Some(0));
    let mut persisted_tag = tag.clone();
    persisted_tag.insert("PersistenceRequired", zcraft::nbt::NbtTag::Byte(1));
    assert!(level.spawn_entity_from_nbt(900, &persisted_tag));
    assert_eq!(level.mob_cube_size(900), Some(3));
    assert_eq!(level.entity_health(900), Some(9.0));
    let col = level.entities.collider(900).unwrap();
    let base = slime.collider_dimensions(false);
    assert!((col.half_width - base.0 * 3.0).abs() < 1e-6);
    assert!((col.height - base.1 * 3.0).abs() < 1e-6);
    for _ in 0..5 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(900, MobGoal::CubeMobKeepOnJumping));
    assert!(!level.mob_is_goal_running(900, MobGoal::CubeMobRandomDirection));
    assert!(level.set_mob_cube_wander(900, true));
    for _ in 0..3 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(900, MobGoal::CubeMobKeepOnJumping));
    let out = level.entity_to_nbt(900).unwrap();
    assert_eq!(out.get_int("Size"), Some(2));
    assert_eq!(out.get_byte("PersistenceRequired"), Some(1));

    // finalizeSpawn cube sizes are 1/2/4 with square health and scaled collider.
    let (mut level, _rx) = a4_scene().await;
    let mut base_dims = None;
    for i in 0..24 {
        let id = level
            .spawn_mob_finalized_in(
                zcraft::world::DIM_OVERWORLD,
                slime,
                Vec3::new(
                    2.5 + (i % 8) as f64 * 4.0,
                    80.,
                    -10.5 + (i / 8) as f64 * 8.0,
                ),
            )
            .unwrap();
        let size = level.mob_cube_size(id).unwrap();
        assert!(matches!(size, 1 | 2 | 4), "spawn size {size}");
        assert_eq!(level.entity_health(id), Some((size as f32) * (size as f32)));
        let base = slime.collider_dimensions(false);
        base_dims.get_or_insert(base);
        let col = level.entities.collider(id).unwrap();
        assert!((col.height - base.1 * f64::from(size)).abs() < 1e-6);
    }
    base_dims.unwrap();

    // Magma jump boost, lava jump velocity/buoyancy, fire/fall immunity.
    let (mut level, _rx) = a4_scene().await;
    let magma_id = level.spawn_mob(magma, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(magma_id, 3, true));
    let mut max_vy: f64 = 0.0;
    for _ in 0..20 {
        level.tick().await;
        max_vy = max_vy.max(level.entity_velocity(magma_id).unwrap().y);
    }
    assert!(max_vy > 0.5, "magma size-3 jump boost velocity {max_vy}");

    let (mut level, _rx) = a4_scene().await;
    for x in 20..=24 {
        for y in 80..=82 {
            for z in 24..=28 {
                level.set_world_block(BlockPos::new(x, y, z), lava).await;
            }
        }
    }
    let magma_id = level.spawn_mob(magma, Vec3::new(22.5, 80., 26.5)).unwrap();
    assert!(level.set_mob_cube_size(magma_id, 3, true));
    let mut max_y = 80.0_f64;
    for _ in 0..60 {
        level.tick().await;
        max_y = max_y.max(level.entity_position(magma_id).unwrap().y);
    }
    assert!(max_y > 80.25, "magma lava buoyancy max_y {max_y}");
    assert_eq!(level.entity_health(magma_id), Some(9.0));

    // Fire block: magma ignores fire, slime burns.
    let (mut level, _rx) = a4_scene().await;
    level.set_world_block(BlockPos::new(4, 80, 4), fire).await;
    level.set_world_block(BlockPos::new(8, 80, 4), fire).await;
    let magma_id = level.spawn_mob(magma, Vec3::new(4.5, 80., 4.5)).unwrap();
    let slime_id = level.spawn_mob(slime, Vec3::new(8.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(slime_id, 3, true));
    for _ in 0..15 {
        level.tick().await;
    }
    assert_eq!(level.entity_health(magma_id), Some(1.0));
    assert_eq!(level.entity_living(magma_id).unwrap().fire_ticks, 0);
    assert!(level.entity_health(slime_id).unwrap() < 9.0);
    assert!(level.entity_living(slime_id).unwrap().fire_ticks > 0);
}

#[tokio::test]
async fn a5_cubes_match_dedicated_paper() {
    let frames = paper_ai_frames(include_str!("fixtures/ai/a5_cubes.json"), &["--cubes"]);
    let expected = &frames[0];
    let slime = cube_kind("minecraft:slime");
    let magma = cube_kind("minecraft:magma_cube");
    let regs = GameRegistries::global();
    let lava = regs.block_state_id("minecraft:lava").unwrap();

    // Part 1: size health + Size NBT.
    let (mut level, _rx) = a4_scene().await;
    let s3 = level.spawn_mob(slime, Vec3::new(4.5, 80., 4.5)).unwrap();
    level.set_mob_no_ai(s3, true);
    level.set_mob_cube_size(s3, 3, true);
    let s1 = level.spawn_mob(slime, Vec3::new(8.5, 80., 4.5)).unwrap();
    level.set_mob_no_ai(s1, true);
    let m3 = level.spawn_mob(magma, Vec3::new(12.5, 80., 4.5)).unwrap();
    level.set_mob_no_ai(m3, true);
    level.set_mob_cube_size(m3, 3, true);
    level.tick().await;
    assert_eq!(
        expected["size_health"],
        level.entity_health(s3) == Some(9.0)
            && level.entity_health(s1) == Some(1.0)
            && level.entity_health(m3) == Some(9.0)
    );
    assert_eq!(
        expected["nbt_sizes"],
        level.entity_to_nbt(s3).unwrap().get_int("Size") == Some(2)
            && level.entity_to_nbt(s1).unwrap().get_int("Size") == Some(0)
            && level.entity_to_nbt(m3).unwrap().get_int("Size") == Some(2)
    );

    // Part 2: Iron Golem targeting/contact damage; tiny slime spares, tiny magma hits.
    let (mut level, _rx) = a4_scene().await;
    let _s_hit = level.spawn_mob(slime, Vec3::new(4.5, 80., 4.5)).unwrap();
    level.set_mob_cube_size(_s_hit, 3, true);
    let g_s = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(5.0, 80., 4.5))
        .unwrap();
    level.set_mob_no_ai(g_s, true);
    let _s_tiny = level.spawn_mob(slime, Vec3::new(4.5, 80., 9.5)).unwrap();
    let g_tiny = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(5.0, 80., 9.5))
        .unwrap();
    level.set_mob_no_ai(g_tiny, true);
    let _m_tiny = level.spawn_mob(magma, Vec3::new(4.5, 80., 14.5)).unwrap();
    let g_m = level
        .spawn_mob(MobKind::IronGolem, Vec3::new(5.0, 80., 14.5))
        .unwrap();
    level.set_mob_no_ai(g_m, true);
    for _ in 0..40 {
        level.tick().await;
    }
    assert_eq!(
        expected["slime_hits_golem"],
        level.entity_health(g_s) < Some(100.0)
    );
    assert_eq!(
        expected["tiny_slime_spares_golem"],
        level.entity_health(g_tiny) == Some(100.0)
    );
    assert_eq!(
        expected["magma_hits_golem"],
        level.entity_health(g_m) < Some(100.0)
    );

    // Part 3: split on death.
    let (mut level, _rx) = a4_scene().await;
    let parent = level.spawn_mob(slime, Vec3::new(20.5, 80., 14.5)).unwrap();
    level.set_mob_no_ai(parent, true);
    level.set_mob_cube_size(parent, 3, true);
    level.tick().await;
    level.hurt(parent, None, DamageKind::Generic, 100.0);
    for _ in 0..25 {
        level.tick().await;
    }
    let children = level.find_mobs_by_kind(slime);
    let size0 = children
        .iter()
        .filter(|&&id| level.entity_to_nbt(id).unwrap().get_int("Size") == Some(0))
        .count();
    let size2 = children
        .iter()
        .filter(|&&id| level.entity_to_nbt(id).unwrap().get_int("Size") == Some(2))
        .count();
    assert_eq!(
        expected["split_ok"],
        (2..=4).contains(&children.len()) && size0 == children.len() && size2 == 0
    );

    // Part 4a: fall immunity.
    let (mut level, _rx) = a4_scene().await;
    let m_fall = level.spawn_mob(magma, Vec3::new(4.5, 90., 20.5)).unwrap();
    let s_fall = level.spawn_mob(slime, Vec3::new(10.5, 90., 20.5)).unwrap();
    for _ in 0..80 {
        level.tick().await;
    }
    assert_eq!(
        expected["magma_fall_immune"],
        level.entity_health(m_fall) == Some(1.0)
    );
    assert_eq!(
        expected["slime_fall_hurt"],
        level.entity_health(s_fall).is_none_or(|hp| hp < 1.0)
    );

    // Part 4b: lava immunity / burn.
    let (mut level, _rx) = a4_scene().await;
    for x in 14..=18 {
        for y in 80..=83 {
            for z in 24..=28 {
                level.set_world_block(BlockPos::new(x, y, z), lava).await;
            }
        }
    }
    for x in 30..=33 {
        for y in 80..=82 {
            for z in 24..=29 {
                level.set_world_block(BlockPos::new(x, y, z), lava).await;
            }
        }
    }
    let m_lava = level.spawn_mob(magma, Vec3::new(16.5, 80., 26.5)).unwrap();
    let s_lava = level.spawn_mob(slime, Vec3::new(31.5, 80., 26.5)).unwrap();
    level.set_mob_no_ai(m_lava, true);
    level.set_mob_no_ai(s_lava, true);
    level.set_mob_cube_size(m_lava, 3, true);
    level.set_mob_cube_size(s_lava, 3, true);
    for _ in 0..40 {
        level.tick().await;
    }
    assert_eq!(
        expected["magma_lava_immune"],
        level.entity_health(m_lava) == Some(9.0)
    );
    assert_eq!(
        expected["slime_lava_hurt"],
        level.entity_health(s_lava).is_none_or(|hp| hp < 9.0)
    );

    // Part 4c: magma lava buoyancy.
    let (mut level, _rx) = a4_scene().await;
    for x in 20..=24 {
        for y in 80..=82 {
            for z in 24..=28 {
                level.set_world_block(BlockPos::new(x, y, z), lava).await;
            }
        }
    }
    let m_float = level.spawn_mob(magma, Vec3::new(22.5, 80., 26.5)).unwrap();
    let mut max_y = 80.0_f64;
    for _ in 0..80 {
        level.tick().await;
        max_y = max_y.max(level.entity_position(m_float).unwrap().y);
    }
    assert_eq!(expected["magma_lava_buoyant"], max_y > 80.25);
    assert_eq!(
        expected["magma_lava_buoyant_hp"],
        level.entity_health(m_float) == Some(1.0)
    );
}

fn sulfur_kind() -> MobKind {
    cube_kind("minecraft:sulfur_cube")
}

#[tokio::test]
async fn a5_sulfur_cube_goals_and_mechanics() {
    let sulfur = sulfur_kind();
    assert!(sulfur.is_sulfur_cube());
    assert!(sulfur.is_cube_mob());

    // Size/health, goals, and item search/pickup/body-equipment interruption.
    let (mut level, _rx) = a4_scene().await;
    let id = level.spawn_mob(sulfur, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(id, 2, true));
    assert_eq!(level.mob_cube_size(id), Some(2));
    assert_eq!(level.entity_health(id), Some(8.0));
    let mut saw_keep_jumping = false;
    let mut saw_random_direction = false;
    for _ in 0..12 {
        level.tick().await;
        saw_keep_jumping |= level.mob_is_goal_running(id, MobGoal::CubeMobKeepOnJumping);
        saw_random_direction |= level.mob_is_goal_running(id, MobGoal::CubeMobRandomDirection);
    }
    assert!(saw_keep_jumping, "keep-on-jumping should run");
    assert!(saw_random_direction, "random direction should run");

    // Adult tempt sees swallowable dirt; baby tempt sees sulfur_cube_food.
    level.set_entity_transform(1, Vec3::new(8.5, 80., 4.5), None, None, true);
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:dirt", 1).unwrap())
        })
        .unwrap();
    for _ in 0..6 {
        if level.mob_is_goal_running(id, MobGoal::SulfurCubeTempt) {
            break;
        }
        level.tick().await;
    }
    assert!(
        level.mob_is_goal_running(id, MobGoal::SulfurCubeTempt),
        "adult sulfur cube tempt goal"
    );
    let baby = level.spawn_mob(sulfur, Vec3::new(2.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(baby, 1, true));
    assert_eq!(level.mob_is_baby(baby), Some(true));
    assert_eq!(level.entity_health(baby), Some(4.0));
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:slime_ball", 1).unwrap())
        })
        .unwrap();
    for _ in 0..6 {
        if level.mob_is_goal_running(baby, MobGoal::SulfurCubeTempt) {
            break;
        }
        level.tick().await;
    }
    assert!(
        level.mob_is_goal_running(baby, MobGoal::SulfurCubeTempt),
        "baby sulfur cube tempt goal"
    );
    level.remove_entity(baby);
    level
        .with_player_mut(1, |p| {
            p.inventory.set(
                36,
                ItemStack::from_name("minecraft:air", 0).unwrap_or_default(),
            )
        })
        .unwrap();
    level.set_entity_transform(1, Vec3::new(14., 80., 10.), None, None, true);

    // SearchForItems finds dropped swallowable items within 8 blocks and pickup equips BODY.
    level.level_data.mob_griefing = true;
    let dirt = GameRegistries::global().item_id("minecraft:dirt").unwrap();
    let item = level
        .spawn_item_entity_in(
            zcraft::world::DIM_OVERWORLD,
            ItemStack::from_name("minecraft:dirt", 2).unwrap(),
            Vec3::new(7.5, 80., 4.5),
            0,
        )
        .unwrap();
    for _ in 0..6 {
        if level.mob_is_goal_running(id, MobGoal::SulfurCubeSearchForItems) {
            break;
        }
        level.tick().await;
    }
    assert!(
        level.mob_is_goal_running(id, MobGoal::SulfurCubeSearchForItems),
        "search-for-items goal"
    );
    assert!(level.mob_sulfur_body_item(id).unwrap().is_empty());
    level.set_entity_transform(item, Vec3::new(4.8, 80., 4.5), None, None, true);
    for _ in 0..3 {
        level.tick().await;
    }
    let body = level.mob_sulfur_body_item(id).unwrap();
    assert_eq!(body.item_id, dirt);
    assert_eq!(body.count, 1);
    assert_eq!(
        level.count_item_entities(|i| i.stack.item_id == dirt && i.stack.count == 1),
        1
    );
    let tag = level.entity_to_nbt(id).unwrap();
    assert_eq!(
        tag.get_compound("equipment")
            .and_then(|e| e.get_compound("body"))
            .and_then(|b| b.get_string("id")),
        Some("minecraft:dirt")
    );
    for _ in 0..4 {
        level.tick().await;
    }
    assert!(
        !level.mob_is_goal_running(id, MobGoal::CubeMobKeepOnJumping),
        "body item removes all goals"
    );
    assert!(
        !level.mob_is_goal_running(id, MobGoal::SulfurCubeSearchForItems),
        "body item removes search goal"
    );

    // Split on death: exactly 2 baby size-1 children with 4 health.
    let (mut level, _rx) = a4_scene().await;
    let parent = level.spawn_mob(sulfur, Vec3::new(20.5, 80., 14.5)).unwrap();
    assert!(level.set_mob_cube_size(parent, 2, true));
    assert!(level.hurt(parent, None, DamageKind::Generic, 100.0));
    assert!(!level.has_entity(parent));
    let children = level.find_mobs_by_kind(sulfur);
    assert_eq!(children.len(), 2, "sulfur splits into exactly 2");
    for child in children {
        assert_eq!(level.mob_cube_size(child), Some(1));
        assert_eq!(level.entity_health(child), Some(4.0));
        assert_eq!(level.mob_is_baby(child), Some(true));
        let tag = level.entity_to_nbt(child).unwrap();
        assert_eq!(tag.get_int("Size"), Some(0));
        assert_eq!(tag.get_int("Age"), Some(-24000));
    }

    // NBT round-trip preserves size, health, fuse, timers, bucket flag and body equipment.
    let (mut level, _rx) = a4_scene().await;
    let tnt = ItemStack::from_name("minecraft:tnt", 1).unwrap();
    let cube = level.spawn_mob(sulfur, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(cube, 2, true));
    assert!(level.set_mob_sulfur_body_item(cube, tnt));
    assert!(level.set_mob_sulfur_fuse(cube, 47));
    if let Some(mut sulfur_state) = level
        .entities
        .get_comp_mut::<zcraft::entity::components::SulfurCubeState>(cube)
    {
        sulfur_state.pickup_timer = 13;
        sulfur_state.from_bucket = true;
    }
    let saved = level.entity_to_nbt(cube).unwrap();
    assert_eq!(saved.get_int("fuse"), Some(47));
    assert_eq!(saved.get_int("Size"), Some(1));
    assert!(level.spawn_entity_from_nbt(900, &saved));
    assert_eq!(level.mob_cube_size(900), Some(2));
    assert_eq!(level.entity_health(900), Some(8.0));
    let restored = level.mob_sulfur_state(900).unwrap();
    assert_eq!(
        restored.0.item_id,
        ItemStack::from_name("minecraft:tnt", 1).unwrap().item_id
    );
    assert_eq!(restored.1, 47);
    assert_eq!(restored.2, 13);
    assert!(restored.3);
    let restored_state = level.entity_to_nbt(900).unwrap();
    assert_eq!(restored_state.get_int("fuse"), Some(47));
    assert_eq!(restored_state.get_int("Size"), Some(1));
}

async fn a4_scene_handle() -> (
    ServerLevel,
    zcraft::server::level::LevelHandle,
    OutboundReceiver,
) {
    let (mut level, h) = make_level();
    let rx = join(&mut level, &h, 1, "Observer").await;
    level.level_data.mob_griefing = false;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(14., 80., 10.), None, None, true);
    let regs = GameRegistries::global();
    let dirt = regs.block_state_id("minecraft:dirt").unwrap();
    for cx in 0..=2 {
        for cz in -1..=1 {
            let chunk = level
                .chunks
                .get_or_load_chunk(ChunkPos::new(cx, cz))
                .await
                .unwrap();
            let mut floor = chunk.write().unwrap();
            for x in 0..16 {
                for z in 0..16 {
                    floor.set_block(x, 79, z, dirt);
                }
            }
        }
    }
    (level, h, rx)
}

#[tokio::test]
async fn a5_sulfur_cube_interactions_fuse_bucket_and_fluid() {
    let sulfur = sulfur_kind();
    let regs = GameRegistries::global();
    let dirt_block = regs.block_state_id("minecraft:dirt").unwrap();
    let water = regs.block_state_id("minecraft:water").unwrap();
    let air = 0u32;

    // Nearest-player targeting (zcust custom row) for hostile sulfur cube.
    let (mut level, _handle, _rx) = a4_scene_handle().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(8.5, 80., 4.5), None, None, true);
    let mob = level.spawn_mob(sulfur, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(mob, 2, true));
    tick_until_target(&mut level, mob, 1).await;

    // Body item immunity to melee and hot archetype contact damage.
    let (mut level, _handle, _rx) = a4_scene_handle().await;
    let tnt_id = regs.item_id("minecraft:tnt").unwrap();
    let magma_id = regs.item_id("minecraft:magma_block").unwrap();
    let dirt_id = regs.item_id("minecraft:dirt").unwrap();
    let stone_id = regs.item_id("minecraft:cobblestone").unwrap_or(dirt_id);
    let cube = level.spawn_mob(sulfur, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(cube, 2, true));
    assert!(level.set_mob_sulfur_body_item(cube, ItemStack::new(dirt_id, 1)));
    assert!(!level.hurt(cube, Some(1), DamageKind::Melee, 5.0));
    assert_eq!(level.entity_health(cube), Some(8.0));
    assert!(level.hurt(cube, Some(1), DamageKind::Generic, 8.0));
    assert!(!level.has_entity(cube));
    assert_eq!(
        level.count_item_entities(|i| i.stack.item_id == dirt_id),
        1,
        "death drops guaranteed body item"
    );

    let (mut level, _handle, _rx) = a4_scene_handle().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(4.5, 80., 4.5), None, None, true);
    let hot = level.spawn_mob(sulfur, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(hot, 2, true));
    assert!(level.set_mob_sulfur_body_item(hot, ItemStack::new(magma_id, 1)));
    for _ in 0..4 {
        level.tick().await;
    }
    assert!(
        level.entity_health(1).unwrap() < 20.0,
        "hot sulfur cube contact damages player"
    );
    assert_eq!(level.entity_health(hot), Some(8.0));

    // Primed fuse: flint and steel interaction, inert tnt_explodes=false, redstone priming.
    let (mut level, handle, _rx) = a4_scene_handle().await;
    level.level_data.mob_griefing = true;
    level
        .set_world_block(BlockPos::new(5, 80, 4), dirt_block)
        .await;
    level.set_entity_transform(1, Vec3::new(5.5, 80., 4.5), None, None, true);
    level
        .with_player_mut(1, |p| {
            p.inventory.set(
                36,
                ItemStack::from_name("minecraft:flint_and_steel", 1).unwrap(),
            )
        })
        .unwrap();
    let tnt_cube = level.spawn_mob(sulfur, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(tnt_cube, 2, true));
    assert!(level.set_mob_sulfur_body_item(tnt_cube, ItemStack::new(tnt_id, 1)));
    handle.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: tnt_cube,
        hand: 0,
    });
    level.tick().await;
    let fuse = level.mob_sulfur_fuse(tnt_cube).unwrap();
    assert!(
        (118..=120).contains(&fuse),
        "flint primes 120-tick fuse: {fuse}"
    );
    assert_eq!(level.entity_health(tnt_cube), Some(8.0));
    assert!(!level.hurt(tnt_cube, Some(1), DamageKind::Melee, 5.0));
    // Move player away from blast then wait out fuse.
    level.set_entity_transform(1, Vec3::new(14., 80., 10.), None, None, true);
    let mut exploded = false;
    for _ in 0..140 {
        level.tick().await;
        if !level.has_entity(tnt_cube) {
            exploded = true;
            break;
        }
    }
    assert!(exploded, "sulfur cube explodes when fuse reaches 0");
    assert_eq!(
        level.get_world_block(BlockPos::new(5, 80, 4)).await,
        air,
        "TNT explosion breaks nearby block with mob_griefing"
    );

    let (mut level, handle, _rx) = a4_scene_handle().await;
    level.level_data.tnt_explodes = false;
    level.set_entity_transform(1, Vec3::new(5.5, 80., 4.5), None, None, true);
    level
        .with_player_mut(1, |p| {
            p.inventory.set(
                36,
                ItemStack::from_name("minecraft:flint_and_steel", 1).unwrap(),
            )
        })
        .unwrap();
    let inert = level.spawn_mob(sulfur, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(inert, 2, true));
    assert!(level.set_mob_sulfur_body_item(inert, ItemStack::new(tnt_id, 1)));
    handle.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: inert,
        hand: 0,
    });
    level.tick().await;
    assert_eq!(level.mob_sulfur_fuse(inert), Some(-1));
    assert!(level.has_entity(inert));

    let (mut level, _rx) = a4_scene().await;
    let redstone = regs.block_state_id("minecraft:redstone_block").unwrap();
    level
        .set_world_block(BlockPos::new(4, 80, 4), redstone)
        .await;
    let powered = level.spawn_mob(sulfur, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(powered, 2, true));
    assert!(level.set_mob_sulfur_body_item(powered, ItemStack::new(tnt_id, 1)));
    level.tick().await;
    assert!(
        level.mob_sulfur_primed(powered) == Some(true),
        "powered position primes sulfur cube"
    );

    // Swallow, shear, 100-tick pickup timer, and bucket capture/release preservation.
    let (mut level, handle, _rx) = a4_scene_handle().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(5.5, 80., 4.5), None, None, true);
    let cube = level.spawn_mob(sulfur, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(cube, 2, true));
    assert!(level.set_mob_sulfur_body_item(cube, ItemStack::new(dirt_id, 1)));
    level
        .with_player_mut(1, |p| p.inventory.set(36, ItemStack::new(stone_id, 1)))
        .unwrap();
    handle.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: cube,
        hand: 0,
    });
    level.tick().await;
    assert_eq!(level.mob_sulfur_body_item(cube).unwrap().item_id, stone_id);
    assert_eq!(
        level.count_item_entities(|i| i.stack.item_id == dirt_id),
        1,
        "swallow ejects old body item"
    );
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:shears", 1).unwrap())
        })
        .unwrap();
    handle.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: cube,
        hand: 0,
    });
    level.tick().await;
    let state = level.mob_sulfur_state(cube).unwrap();
    assert!(state.0.is_empty(), "shears eject body item");
    assert!(
        (99..=100).contains(&state.2),
        "shear sets pickup timer: {}",
        state.2
    );
    assert_eq!(
        level.count_item_entities(|i| i.stack.item_id == stone_id),
        1,
        "shear drops body item"
    );
    level.set_mob_no_ai(cube, true);
    level.level_data.mob_griefing = true;
    assert!(level.set_entity_transform(cube, Vec3::new(4.5, 80., 4.5), None, None, true));
    assert!(level.set_entity_velocity(cube, Vec3::ZERO));
    level.set_entity_transform(1, Vec3::new(14., 80., 10.), None, None, true);
    for stale in level.find_entities_by_kind(EntityKind::Item) {
        level.remove_entity(stale);
    }
    let dropped = level
        .spawn_item_entity_in(
            zcraft::world::DIM_OVERWORLD,
            ItemStack::new(stone_id, 1),
            Vec3::new(4.5, 80., 4.5),
            0,
        )
        .unwrap();
    for _ in 0..90 {
        level.tick().await;
    }
    assert!(
        level.mob_sulfur_body_item(cube).unwrap().is_empty(),
        "pickup timer blocks looting before 100 ticks"
    );
    for _ in 0..15 {
        level.tick().await;
    }
    assert_eq!(level.mob_sulfur_body_item(cube).unwrap().item_id, stone_id);
    assert!(!level.has_entity(dropped));

    let (mut level, handle, _rx) = a4_scene_handle().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(5.5, 80., 4.5), None, None, true);
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:bucket", 1).unwrap())
        })
        .unwrap();
    let bucket_cube = level.spawn_mob(sulfur, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(bucket_cube, 2, true));
    assert!(level.set_mob_sulfur_body_item(bucket_cube, ItemStack::new(tnt_id, 1)));
    if let Some(mut st) = level
        .entities
        .get_comp_mut::<zcraft::entity::components::SulfurCubeState>(bucket_cube)
    {
        st.pickup_timer = 5;
    }
    handle.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: bucket_cube,
        hand: 0,
    });
    level.tick().await;
    assert!(!level.has_entity(bucket_cube));
    let bucket_stack = level
        .with_player(1, |p| p.inventory.held_item().clone())
        .unwrap();
    let regs = GameRegistries::global();
    assert_eq!(
        regs.items
            .get_key_by_id(bucket_stack.item_id)
            .map(|k| k.to_string()),
        Some("minecraft:sulfur_cube_bucket".to_owned())
    );
    let data = bucket_stack
        .components()
        .bucket_entity_data
        .as_deref()
        .expect("bucket entity data");
    assert_eq!(data.get_int("fuse"), Some(-1));
    assert_eq!(data.get_int("Size"), Some(1));
    assert_eq!(data.get_int("pickup_timer"), Some(5));
    assert_eq!(
        bucket_stack
            .components()
            .sulfur_cube_content
            .as_deref()
            .map(|s| s.item_id),
        Some(tnt_id)
    );
    // Release bucket down onto the floor and verify preserved state.
    level.set_entity_transform(1, Vec3::new(8.5, 81., 4.5), None, None, true);
    handle.send(LevelAction::PlayerUseItem {
        entity_id: 1,
        hand: 0,
        sequence: 1,
        y_rot: 0.0,
        x_rot: 90.0,
    });
    level.tick().await;
    let released = level.find_mobs_by_kind(sulfur);
    assert_eq!(released.len(), 1, "bucket releases sulfur cube");
    let rid = released[0];
    let restored = level.mob_sulfur_state(rid).unwrap();
    assert_eq!(restored.0.item_id, tnt_id);
    assert_eq!(restored.1, -1);
    assert!((4..=5).contains(&restored.2), "pickup timer {}", restored.2);
    assert!(restored.3, "released cube is fromBucket");
    assert_eq!(level.mob_cube_size(rid), Some(2));
    assert_eq!(
        level
            .with_player(1, |p| p.inventory.held_item().clone())
            .and_then(|s| regs.items.get_key_by_id(s.item_id).map(|k| k.to_string())),
        Some("minecraft:bucket".to_owned())
    );
    // A crafted bucket carrying fuse/size NBT releases with those values preserved.
    level.remove_entity(rid);
    let mut crafted = ItemStack::from_name("minecraft:sulfur_cube_bucket", 1).unwrap();
    let mut crafted_data = zcraft::nbt::NbtCompound::new();
    crafted_data.insert("Health", zcraft::nbt::NbtTag::Float(6.0));
    crafted_data.insert("age", zcraft::nbt::NbtTag::Int(0));
    crafted_data.insert("age_locked", zcraft::nbt::NbtTag::Byte(0));
    crafted_data.insert("fuse", zcraft::nbt::NbtTag::Int(47));
    crafted_data.insert("pickup_timer", zcraft::nbt::NbtTag::Int(0));
    crafted_data.insert("Size", zcraft::nbt::NbtTag::Int(1));
    crafted.components_mut().bucket_entity_data = Some(Box::new(crafted_data));
    crafted.components_mut().sulfur_cube_content = Some(Box::new(ItemStack::new(tnt_id, 1)));
    level
        .with_player_mut(1, |p| p.inventory.set(36, crafted))
        .unwrap();
    handle.send(LevelAction::PlayerUseItem {
        entity_id: 1,
        hand: 0,
        sequence: 2,
        y_rot: 0.0,
        x_rot: 90.0,
    });
    level.tick().await;
    let released = level.find_mobs_by_kind(sulfur);
    assert_eq!(released.len(), 1);
    let restored = level.mob_sulfur_state(released[0]).unwrap();
    assert!(
        (46..=47).contains(&restored.1),
        "released fuse {}",
        restored.1
    );
    assert_eq!(level.entity_health(released[0]), Some(6.0));
    level.remove_entity(released[0]);

    // Baby feeding advances age by 10% of remaining growth; age boundary sets adult size 2.
    let (mut level, handle, _rx) = a4_scene_handle().await;
    level.set_entity_transform(1, Vec3::new(5.5, 80., 4.5), None, None, true);
    let baby = level.spawn_mob(sulfur, Vec3::new(4.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(baby, 1, true));
    assert_eq!(level.mob_is_baby(baby), Some(true));
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:slime_ball", 1).unwrap())
        })
        .unwrap();
    handle.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: baby,
        hand: 0,
    });
    level.tick().await;
    let age = level
        .entity_to_nbt(baby)
        .unwrap()
        .get_int("Age")
        .unwrap_or(0);
    assert!(
        (-21600..=-21599).contains(&age),
        "feeding advances 2400 ticks: {age}"
    );
    assert!(level.mob_is_baby(baby) == Some(true));
    if let Some(mut ageable) = level.entities.get_comp_mut::<zcraft::entity::Ageable>(baby) {
        ageable.age_ticks = -1;
    }
    level.tick().await;
    assert_eq!(level.mob_is_baby(baby), Some(false));
    assert_eq!(level.mob_cube_size(baby), Some(2));
    assert_eq!(level.entity_health(baby), Some(8.0));

    // Buoyant body item rises in liquid; non-buoyant item stays below.
    let (mut level, _rx) = a4_scene().await;
    for x in 20..=24 {
        for y in 80..=84 {
            for z in 24..=28 {
                level.set_world_block(BlockPos::new(x, y, z), water).await;
            }
        }
    }
    let buoyant = level.spawn_mob(sulfur, Vec3::new(22.5, 80., 26.5)).unwrap();
    assert!(level.set_mob_cube_size(buoyant, 2, true));
    assert!(level.set_mob_sulfur_body_item(buoyant, ItemStack::new(dirt_id, 1)));
    let sinker = level.spawn_mob(sulfur, Vec3::new(25.5, 80., 26.5)).unwrap();
    assert!(level.set_mob_cube_size(sinker, 2, true));
    assert!(
        level.set_mob_sulfur_body_item(sinker, ItemStack::from_name("minecraft:stone", 1).unwrap())
    );
    let mut max_buoyant = 80.0_f64;
    let mut max_sinker = 80.0_f64;
    for _ in 0..80 {
        level.tick().await;
        max_buoyant = max_buoyant.max(level.entity_position(buoyant).unwrap().y);
        max_sinker = max_sinker.max(level.entity_position(sinker).unwrap().y);
    }
    assert!(
        max_buoyant > 80.05,
        "buoyant sulfur cube rises: {max_buoyant}"
    );
    assert!(
        max_buoyant > max_sinker + 0.02,
        "buoyant {max_buoyant} vs non-buoyant {max_sinker}"
    );
    assert_eq!(level.entity_health(buoyant), Some(8.0));
}

#[tokio::test]
async fn a5_sulfur_cubes_match_dedicated_paper() {
    let frames = paper_ai_frames(
        include_str!("fixtures/ai/a5_sulfur_cubes.json"),
        &["--sulfur"],
    );
    let expected = &frames[0];
    let sulfur = sulfur_kind();
    let regs = GameRegistries::global();
    let dirt = regs.block_state_id("minecraft:dirt").unwrap();
    let redstone = regs.block_state_id("minecraft:redstone_block").unwrap();
    let water = regs.block_state_id("minecraft:water").unwrap();
    let dirt_item = ItemStack::from_name("minecraft:dirt", 1).unwrap();
    let tnt = ItemStack::from_name("minecraft:tnt", 1).unwrap();

    // Part 1: size/health and baby state.
    let (mut level, _rx) = a4_scene().await;
    let su2 = level.spawn_mob(sulfur, Vec3::new(4.5, 80., 4.5)).unwrap();
    level.set_mob_no_ai(su2, true);
    assert!(level.set_mob_cube_size(su2, 2, false));
    let su1 = level.spawn_mob(sulfur, Vec3::new(8.5, 80., 4.5)).unwrap();
    level.set_mob_no_ai(su1, true);
    assert!(level.set_mob_cube_size(su1, 1, true));
    level.tick().await;
    assert_eq!(
        expected["size_health"],
        level.entity_health(su2) == Some(8.0) && level.entity_health(su1) == Some(4.0)
    );
    assert_eq!(
        expected["nbt_sizes"],
        level.entity_to_nbt(su2).unwrap().get_int("Size") == Some(1)
            && level.entity_to_nbt(su1).unwrap().get_int("Size") == Some(0)
    );

    // Part 2: dropped item search/looting sets BODY equipment and removes the stack.
    let (mut level, _rx) = a4_scene().await;
    level.level_data.mob_griefing = true;
    let eater = level.spawn_mob(sulfur, Vec3::new(12.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(eater, 2, true));
    let item = level
        .spawn_item_entity_in(
            zcraft::world::DIM_OVERWORLD,
            dirt_item.clone(),
            Vec3::new(12.5, 80., 4.9),
            0,
        )
        .unwrap();
    for _ in 0..10 {
        level.tick().await;
    }
    let equipment = level
        .entity_to_nbt(eater)
        .unwrap()
        .get_compound("equipment")
        .cloned();
    let ate = equipment
        .as_ref()
        .and_then(|e| e.get_compound("body"))
        .and_then(|b| b.get_string("id"))
        == Some("minecraft:dirt");
    assert_eq!(expected["ate_item"], ate && !level.has_entity(item));

    // Part 3: redstone primes explosive TNT body, then explodes and breaks blocks.
    let (mut level, _rx) = a4_scene().await;
    level.level_data.mob_griefing = true;
    level
        .set_world_block(BlockPos::new(19, 80, 4), redstone)
        .await;
    level.set_world_block(BlockPos::new(21, 80, 4), dirt).await;
    let tnt_cube = level.spawn_mob(sulfur, Vec3::new(20.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(tnt_cube, 2, true));
    assert!(level.set_mob_sulfur_body_item(tnt_cube, tnt.clone()));
    for _ in 0..20 {
        level.tick().await;
    }
    let fuse = level.mob_sulfur_fuse(tnt_cube);
    let primed =
        fuse.is_some_and(|f| (1..=120).contains(&f)) && level.entity_health(tnt_cube) == Some(8.0);
    assert_eq!(expected["primed"], primed);
    for _ in 0..130 {
        level.tick().await;
    }
    let gone = !level.has_entity(tnt_cube);
    let broken = level.get_world_block(BlockPos::new(21, 80, 4)).await == 0;
    assert_eq!(expected["exploded_ok"], gone && broken);

    // Part 4: tnt_explodes=false blocks priming.
    let (mut level, _rx) = a4_scene().await;
    level.level_data.tnt_explodes = false;
    level
        .set_world_block(BlockPos::new(28, 80, 4), redstone)
        .await;
    let inert = level.spawn_mob(sulfur, Vec3::new(28.5, 80., 4.5)).unwrap();
    assert!(level.set_mob_cube_size(inert, 2, true));
    assert!(level.set_mob_sulfur_body_item(inert, tnt.clone()));
    for _ in 0..10 {
        level.tick().await;
    }
    assert_eq!(
        expected["inert_unprimed"],
        level.mob_sulfur_fuse(inert) == Some(-1)
    );

    // Part 5: death splits into exactly two baby size-1 cubes with 4 health.
    let (mut level, _rx) = a4_scene().await;
    let parent = level.spawn_mob(sulfur, Vec3::new(34.5, 80., 12.5)).unwrap();
    assert!(level.set_mob_cube_size(parent, 2, true));
    level.set_mob_no_ai(parent, true);
    assert!(level.hurt(parent, None, DamageKind::Generic, 100.0));
    for _ in 0..10 {
        level.tick().await;
    }
    let children = level.find_mobs_by_kind(sulfur);
    let child = children.first().copied();
    let child_size = child.and_then(|id| level.mob_cube_size(id));
    let child_age = child.and_then(|id| level.entity_to_nbt(id).unwrap().get_int("Age"));
    let child_hp = child.and_then(|id| level.entity_health(id));
    assert_eq!(
        expected["split_ok"],
        children.len() == 2
            && child_size == Some(1)
            && child_age.is_some_and(|a| a < 0)
            && child_hp == Some(4.0)
            && child.and_then(|id| level.entity_to_nbt(id).unwrap().get_int("Size")) == Some(0)
    );

    // Part 6: buoyant regular body item floats in water without damage.
    let (mut level, _rx) = a4_scene().await;
    for x in 40..=44 {
        for y in 80..=83 {
            for z in 20..=24 {
                level.set_world_block(BlockPos::new(x, y, z), water).await;
            }
        }
    }
    let buoy = level.spawn_mob(sulfur, Vec3::new(42.5, 80., 22.5)).unwrap();
    assert!(level.set_mob_cube_size(buoy, 2, true));
    assert!(level.set_mob_sulfur_body_item(buoy, dirt_item));
    let mut max_y = 80.0_f64;
    for _ in 0..6 {
        for _ in 0..10 {
            level.tick().await;
        }
        max_y = max_y.max(level.entity_position(buoy).unwrap().y);
    }
    assert_eq!(expected["buoyant"], max_y > 80.15);
    assert_eq!(
        expected["buoyant_hp"],
        level.entity_health(buoy) == Some(8.0)
    );
}

#[tokio::test]
async fn a5_witch_fire_resistance_blocks_damage_until_removed() {
    let (mut level, _rx) = a5_witch_scene().await;
    let witch = level
        .spawn_mob(MobKind::Witch, Vec3::new(8.5, -48., 8.5))
        .unwrap();
    level.with_living_mut(witch, |l| l.fire_ticks = 300);
    for _ in 0..160 {
        level.tick().await;
        if level.has_effect(witch, "minecraft:fire_resistance") {
            break;
        }
    }
    assert!(level.has_effect(witch, "minecraft:fire_resistance"));
    level.with_living_mut(witch, |l| l.invulnerable_ticks = 0);
    let health = level.entity_health(witch);
    for damage in [
        DamageKind::Lava,
        DamageKind::OnFire,
        DamageKind::HotFloor,
        DamageKind::InFire,
    ] {
        assert!(!level.hurt(witch, None, damage, 1.));
    }
    assert_eq!(level.entity_health(witch), health);
    level.remove_effect(witch, "minecraft:fire_resistance");
    assert!(level.hurt(witch, None, DamageKind::InFire, 1.));
}

fn bat_flags(level: &ServerLevel, id: i32) -> i8 {
    level
        .entity_to_nbt(id)
        .unwrap()
        .get_byte("BatFlags")
        .unwrap()
}

#[tokio::test]
async fn a6_bat_matches_dedicated_paper() {
    let frames = paper_ai_frames(include_str!("fixtures/ai/a6_bat.json"), &["--bat"]);
    let expected = &frames[0];
    let (mut level, _rx) = a4_scene().await;
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for x in 3..=13 {
        for z in 3..=5 {
            level.set_world_block(BlockPos::new(x, 83, z), stone).await;
        }
    }
    for (x, block) in [(16, "minecraft:slime_block"), (20, "minecraft:glowstone")] {
        let state = GameRegistries::global().block_state_id(block).unwrap();
        level.set_world_block(BlockPos::new(x, 83, 4), state).await;
    }
    let [slime, glow, hanger, injured, frozen] = [16.5, 20.5, 4.5, 8.5, 12.5].map(|x| {
        level
            .spawn_mob(MobKind::Bat, Vec3::new(x, 82.5, 4.5))
            .unwrap()
    });
    level.set_mob_no_ai(frozen, true);
    level.tick().await;
    assert!(zcraft::entity::ai::goals_for_mob(MobKind::Bat).is_empty());
    assert_eq!(expected["slime_roof"], bat_flags(&level, slime));
    assert_eq!(expected["glow_roof"], bat_flags(&level, glow));
    assert_eq!(expected["rest"], bat_flags(&level, hanger));
    assert!(
        (level.entity_position(hanger).unwrap().y - expected["y"].as_f64().unwrap()).abs() < 1e-5
    );
    assert_eq!(level.entity_velocity(hanger), Some(Vec3::ZERO));
    assert!(level.hurt(injured, None, DamageKind::Generic, 1.));
    assert_eq!(expected["damage"], bat_flags(&level, injured));
    for x in 3..=13 {
        for z in 3..=5 {
            level.set_world_block(BlockPos::new(x, 83, z), 0).await;
        }
    }
    level.tick().await;
    assert_eq!(expected["uncovered"], bat_flags(&level, hanger));
    assert_eq!(expected["no_ai"], bat_flags(&level, frozen));
    for _ in 0..20 {
        level.tick().await;
    }
    let pos = level.entity_position(hanger).unwrap();
    assert_eq!(expected["flew"], (pos.x, pos.z) != (4.5, 4.5));
}

#[tokio::test]
async fn a6_bat_checks_sight_and_preserves_flags_on_reload() {
    use zcraft::protocol::entity_data::{DATA_BAT_FLAGS, EntityDataValue, decode_set_entity_data};
    let (mut level, mut rx) = a4_scene().await;
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    let pos = Vec3::new(8.5, 80.1, 8.5);
    level.set_world_block(BlockPos::new(8, 81, 8), stone).await;
    let bat = level.spawn_mob(MobKind::Bat, pos).unwrap();
    let mut tag = level.entity_to_nbt(bat).unwrap();
    tag.insert("BatFlags", zcraft::nbt::NbtTag::Byte(5));
    level.remove_entity(bat);
    assert!(level.spawn_entity_from_nbt(bat, &tag));
    level.set_entity_transform(1, Vec3::new(12.6, 80.1, 8.5), None, None, true);
    level.tick().await;
    assert_eq!(bat_flags(&level, bat), 5);
    for y in 80..=82 {
        level.set_world_block(BlockPos::new(10, y, 8), stone).await;
    }
    level.set_entity_transform(1, Vec3::new(11.5, 80.1, 8.5), None, None, true);
    level.tick().await;
    assert_eq!(bat_flags(&level, bat), 5);
    for y in 80..=82 {
        level.set_world_block(BlockPos::new(10, y, 8), 0).await;
    }
    drain(&mut rx);
    level.tick().await;
    assert_eq!(bat_flags(&level, bat), 4);
    let packets = drain(&mut rx);
    assert!(packets.iter().any(|p| {
        p.id == ids::PLAY_CB_SET_ENTITY_DATA
            && decode_set_entity_data(&p.body).is_ok_and(|(id, data)| {
                id == bat && data.contains(&(DATA_BAT_FLAGS, EntityDataValue::Byte(4)))
            })
    }));
    assert!(packets.iter().any(|p| p.id == ids::PLAY_CB_LEVEL_EVENT
        && p.body
            == zcraft::protocol::packets::encode_level_event(1025, pos.block_pos(), 0, false)));
}

#[tokio::test]
async fn a6_bat_flight_collides_with_walls_and_ignores_plates() {
    let (mut level, mut rx) = a4_scene().await;
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    let plate = BlockStateTable::global()
        .state_id_from_str_pairs("minecraft:oak_pressure_plate", &[("powered", "false")])
        .unwrap();
    let feet = BlockPos::new(5, 80, 5);
    level.set_world_block(feet, plate).await;
    for y in 80..=82 {
        level.set_world_block(BlockPos::new(6, y, 5), stone).await;
    }
    let bat = level
        .spawn_mob(MobKind::Bat, Vec3::new(5.5, 80.1, 5.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(bat).unwrap();
    tag.insert("Silent", zcraft::nbt::NbtTag::Byte(1));
    level.remove_entity(bat);
    assert!(level.spawn_entity_from_nbt(bat, &tag));
    drain(&mut rx);
    level.tick().await;
    assert_eq!(level.get_world_block(feet).await, plate);
    assert_eq!(bat_flags(&level, bat), 0);
    assert!(
        !drain(&mut rx)
            .iter()
            .any(|p| p.id == ids::PLAY_CB_LEVEL_EVENT
                && p.body == zcraft::protocol::packets::encode_level_event(1025, feet, 0, false))
    );
    level.set_entity_transform(bat, Vec3::new(5.5, 81.1, 5.5), None, None, false);
    level.set_entity_velocity(bat, Vec3::new(0.9, 0., 0.));
    level.tick().await;
    assert!((level.entity_position(bat).unwrap().x - 5.75).abs() < 1e-5);
    assert_eq!(level.entity_velocity(bat).unwrap().x, 0.);
}

#[tokio::test]
async fn a6_bat_returns_to_roost_and_syncs_late_observers() {
    use zcraft::protocol::entity_data::{DATA_BAT_FLAGS, EntityDataValue, decode_set_entity_data};
    let (mut level, handle) = make_level();
    level.level_data.seed = 0;
    let _rx = join(&mut level, &handle, 1, "Observer").await;
    level.set_entity_transform(1, Vec3::new(14.5, -48., 14.5), None, None, true);
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    // Keep the bat under one ceiling while the flight AI rerolls its target.
    for x in 7..=9 {
        for z in 7..=9 {
            if x != 8 || z != 8 {
                level.set_world_block(BlockPos::new(x, -48, z), stone).await;
            }
        }
    }
    level.set_world_block(BlockPos::new(8, -47, 8), stone).await;
    let bat = level
        .spawn_mob(MobKind::Bat, Vec3::new(8.5, -48., 8.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(bat).unwrap();
    tag.remove("BatFlags");
    level.remove_entity(bat);
    assert!(level.spawn_entity_from_nbt(bat, &tag));
    assert_eq!(bat_flags(&level, bat), 0);
    for _ in 0..1200 {
        level.tick().await;
        if bat_flags(&level, bat) == 1 {
            break;
        }
    }
    assert_eq!(bat_flags(&level, bat), 1);
    assert_eq!(level.entity_velocity(bat), Some(Vec3::ZERO));
    let mut late = join(&mut level, &handle, 2, "Late").await;
    assert!(drain(&mut late).iter().any(|p| {
        p.id == ids::PLAY_CB_SET_ENTITY_DATA
            && decode_set_entity_data(&p.body).is_ok_and(|(id, data)| {
                id == bat && data.contains(&(DATA_BAT_FLAGS, EntityDataValue::Byte(1)))
            })
    }));
}

fn ocelot() -> MobKind {
    MobKind::by_name("minecraft:ocelot").unwrap()
}

#[tokio::test]
async fn a6_ocelot_matches_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a6_ocelot.json"), &["--ocelot"]);
    let expected = &frames[0];
    let (mut level, _rx) = a4_scene().await;
    let [hunter, wild, mother, father] = [(4.5, 4.5), (28.5, 4.5), (8.5, 26.5), (9.5, 26.5)]
        .map(|(x, z)| level.spawn_mob(ocelot(), Vec3::new(x, 80., z)).unwrap());
    for id in [hunter, mother, father] {
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert("Trusting", NbtTag::Byte(1));
        if id != hunter {
            tag.insert("InLove", NbtTag::Int(600));
        }
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
    }
    let chick = level
        .spawn_mob(MobKind::Chicken, Vec3::new(5.5, 80., 4.5))
        .unwrap();
    let turtle = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            MobKind::by_name("minecraft:turtle").unwrap(),
            Vec3::new(29.5, 80., 4.5),
        )
        .unwrap();
    level.set_mob_no_ai(chick, true);
    level.set_mob_no_ai(turtle, true);
    for (id, key) in [(hunter, "trusted"), (wild, "wild")] {
        assert_eq!(
            expected[key],
            level
                .entity_to_nbt(id)
                .unwrap()
                .get_byte("Trusting")
                .unwrap()
        );
    }
    for _ in 0..100 {
        level.tick().await;
    }
    for (id, key, hp) in [(chick, "chicken", 4.), (turtle, "turtle", 30.)] {
        assert_eq!(
            expected[key],
            level.entity_health(id).is_none_or(|h| h < hp),
            "{key}"
        );
    }
    assert_eq!(
        expected["bred"],
        [mother, father].iter().all(|&id| level
            .entity_to_nbt(id)
            .unwrap()
            .get_int("Age")
            .is_some_and(|v| v > 0))
    );
    let children: Vec<_> = level
        .find_mobs_by_kind(ocelot())
        .into_iter()
        .filter(|&id| level.mob_is_baby(id) == Some(true))
        .collect();
    assert_eq!(children.len(), 1);
    assert_eq!(
        level
            .entity_to_nbt(children[0])
            .unwrap()
            .get_byte("Trusting"),
        Some(0)
    );
}

#[tokio::test]
async fn a6_ocelot_trust() {
    use zcraft::entity::ai::AvoidSpecies;
    use zcraft::protocol::entity_data::{
        DATA_OCELOT_TRUSTING, EntityDataValue, decode_set_entity_data,
    };
    let (mut level, h, mut rx) = a4_scene_handle().await;
    let player = Vec3::new(6.5, 80., 8.5);
    level.set_entity_transform(1, player, Some(0.), Some(0.), true);
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory
                .set(36, ItemStack::from_name("minecraft:cod", 64).unwrap());
        })
        .unwrap();
    let cat = level.spawn_mob(ocelot(), Vec3::new(8.5, 80., 8.5)).unwrap();
    tick_until_goal(&mut level, cat, MobGoal::TemptFood).await;
    let avoid = MobGoal::AvoidEntity(AvoidSpecies::Player);
    assert!(!level.mob_is_goal_running(cat, avoid));
    level.set_entity_transform(1, player, Some(6.), None, true);
    tick_until_goal(&mut level, cat, avoid).await;
    assert!(!level.mob_is_goal_running(cat, MobGoal::TemptFood));
    level.remove_entity(cat);
    let cat = level.spawn_mob(ocelot(), Vec3::new(8.5, 80., 8.5)).unwrap();
    tick_until_goal(&mut level, cat, MobGoal::TemptFood).await;
    drain(&mut rx);
    for _ in 0..40 {
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: cat,
            hand: 0,
        });
        level.tick().await;
        if level.entity_to_nbt(cat).unwrap().get_byte("Trusting") == Some(1) {
            break;
        }
    }
    let tag = level.entity_to_nbt(cat).unwrap();
    assert_eq!(tag.get_byte("Trusting"), Some(1));
    assert_eq!(tag.get_int("InLove"), None);
    assert!(level.with_player(1, |p| p.inventory.get(36).count).unwrap() < 64);
    let packets = drain(&mut rx);
    assert!(packets.iter().any(|p| p.id == ids::PLAY_CB_SET_ENTITY_DATA
        && decode_set_entity_data(&p.body).is_ok_and(|(id, data)| id == cat
            && data.contains(&(DATA_OCELOT_TRUSTING, EntityDataValue::Boolean(true))))));
    assert!(packets.iter().any(|p| p.id == ids::PLAY_CB_ENTITY_EVENT
        && p.body == zcraft::protocol::packets::encode_entity_event(cat, 41)));
    level.remove_entity(cat);
    assert!(level.spawn_entity_from_nbt(cat, &tag));
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:salmon", 2).unwrap())
        })
        .unwrap();
    tick_until_goal(&mut level, cat, MobGoal::TemptFood).await;
    level.set_entity_transform(1, Vec3::new(6., 80., 8.5), Some(90.), None, true);
    for _ in 0..6 {
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(cat, MobGoal::TemptFood));
    level
        .with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()))
        .unwrap();
    for _ in 0..60 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(cat, avoid));
    }
}

#[tokio::test]
async fn a6_ocelot_prey() {
    let (mut level, _rx) = a4_scene().await;
    let cat = level.spawn_mob(ocelot(), Vec3::new(8.5, 80., 8.5)).unwrap();
    let turtle = MobKind::by_name("turtle").unwrap();
    for (kind, x) in [(MobKind::Cow, 7.5), (turtle, 9.5)] {
        let prey = level.spawn_mob(kind, Vec3::new(x, 80., 8.5)).unwrap();
        level.set_mob_no_ai(prey, true);
    }
    level.remove_mob_goal(cat, MobGoal::RandomStroll);
    for _ in 0..80 {
        level.tick().await;
        assert_eq!(level.mob_target(cat), Some(None));
    }
    let chicken = level
        .spawn_mob(MobKind::Chicken, Vec3::new(11.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(chicken, true);
    level.remove_mob_goal(cat, MobGoal::MeleeChase);
    tick_until_target(&mut level, cat, chicken).await;
    for _ in 0..100 {
        if level.mob_is_goal_running(cat, MobGoal::LeapAtTarget) {
            break;
        }
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(cat, MobGoal::LeapAtTarget));
    assert!((level.entity_position(cat).unwrap().y - 80.3).abs() < 1e-5);
}

#[tokio::test]
async fn a6_ocelot_idle() {
    let (mut level, _rx) = a4_scene().await;
    let cat = level.spawn_mob(ocelot(), Vec3::new(8.5, 80., 8.5)).unwrap();
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    let pos = BlockPos::new(8, 80, 8);
    level.set_world_block(pos, water).await;
    tick_until_goal(&mut level, cat, MobGoal::Float).await;
    level.set_world_block(pos, 0).await;
    for goal in [MobGoal::LookAtPlayer, MobGoal::RandomStroll] {
        for _ in 0..1000 {
            let mut near = level.entity_position(cat).unwrap();
            near.x += 8.;
            level.set_entity_transform(1, near, None, None, true);
            level.tick().await;
            if level.mob_is_goal_running(cat, goal) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(cat, goal), "{goal:?}");
    }
}

#[tokio::test]
async fn a6_ocelot_hunts_on_land_and_changes_gait() {
    use zcraft::protocol::entity_data::{
        DATA_POSE, DATA_SHARED_FLAGS, EntityDataValue, FLAG_SPRINTING, POSE_CROUCHING,
        decode_set_entity_data,
    };
    let (mut level, mut rx) = a4_scene().await;
    let cat = level.spawn_mob(ocelot(), Vec3::new(8.5, 80., 8.5)).unwrap();
    level.remove_mob_goal(cat, MobGoal::RandomStroll);
    level.remove_mob_goal(cat, MobGoal::LeapAtTarget);
    let turtle = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            MobKind::by_name("turtle").unwrap(),
            Vec3::new(14.5, 80., 8.5),
        )
        .unwrap();
    level.set_mob_no_ai(turtle, true);
    let pool = BlockPos::new(14, 80, 8);
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    level.set_world_block(pool, water).await;
    for _ in 0..80 {
        level.tick().await;
        assert_eq!(level.mob_target(cat), Some(None));
    }
    level.set_entity_transform(turtle, Vec3::new(8.5, 80., 1.5), None, None, true);
    drain(&mut rx);
    tick_until_target(&mut level, cat, turtle).await;
    for _ in 0..120 {
        level.tick().await;
        if level.entity_health(turtle).unwrap() < 30. {
            break;
        }
    }
    assert_eq!(level.entity_health(turtle), Some(27.));
    let mut crouched = false;
    let mut sprinted = false;
    for packet in drain(&mut rx) {
        if packet.id == ids::PLAY_CB_SET_ENTITY_DATA
            && let Ok((id, data)) = decode_set_entity_data(&packet.body)
            && id == cat
        {
            crouched |= data.contains(&(DATA_POSE, EntityDataValue::Pose(POSE_CROUCHING)));
            sprinted |= data.contains(&(DATA_SHARED_FLAGS, EntityDataValue::Byte(FLAG_SPRINTING)));
        }
    }
    assert!(
        crouched && sprinted,
        "crouched={crouched} sprinted={sprinted}"
    );
}

#[tokio::test]
async fn a6_ocelot_despawn_respects_trust_and_age() {
    let (mut level, _rx) = zombie_scene("Observer").await;
    let [wild, trusting, named] =
        [200., 201., 202.].map(|x| level.spawn_mob(ocelot(), Vec3::new(x, -48., 4.5)).unwrap());
    for (id, key, value) in [
        (trusting, "Trusting", zcraft::nbt::NbtTag::Byte(1)),
        (
            named,
            "CustomName",
            zcraft::nbt::NbtTag::String("Forest".into()),
        ),
    ] {
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert(key, value);
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
    }
    for _ in 0..2400 {
        level.tick_despawn_sphere();
    }
    assert!(level.has_entity(wild));
    level.tick_despawn_sphere();
    assert!(!level.has_entity(wild));
    assert!(level.has_entity(trusting));
    assert!(level.has_entity(named));
}

#[tokio::test]
async fn a6_cat_matches_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a6_cat.json"), &["--cat"]);
    let expected = &frames[0];
    let (mut level, _rx) = a4_scene().await;
    let [_wild, pet, _hunter] = [(4.5, 4.5), (28.5, 4.5), (4.5, 26.5)]
        .map(|(x, z)| level.spawn_mob(MobKind::Cat, Vec3::new(x, 80., z)).unwrap());
    let mut tag = level.entity_to_nbt(pet).unwrap();
    tag.insert("Owner", NbtTag::IntArray(vec![1, 2, 3, 4]));
    tag.insert("Sitting", NbtTag::Byte(1));
    level.remove_entity(pet);
    assert!(level.spawn_entity_from_nbt(pet, &tag));
    let [rabbit, near_pet] = [5.5, 29.5].map(|x| {
        level
            .spawn_mob(MobKind::by_name("rabbit").unwrap(), Vec3::new(x, 80., 4.5))
            .unwrap()
    });
    let turtle = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            MobKind::by_name("turtle").unwrap(),
            Vec3::new(5.5, 80., 26.5),
        )
        .unwrap();
    let prey = [
        (rabbit, "rabbit_hurt"),
        (near_pet, "pet_rabbit_hurt"),
        (turtle, "turtle_hurt"),
    ]
    .map(|(id, key)| {
        level.set_mob_no_ai(id, true);
        (id, key, level.entity_health(id).unwrap())
    });
    for _ in 0..100 {
        level.tick().await;
    }
    for (id, key, hp) in prey {
        assert_eq!(
            expected[key],
            level.entity_health(id).is_none_or(|h| h < hp),
            "{key}"
        );
    }
    assert_eq!(
        expected["owner"],
        level.mob_owner_uuid(pet).flatten().is_some()
    );
    assert_eq!(expected["sitting"], level.mob_is_sitting(pet).unwrap());
    assert!(level.mob_is_goal_running(pet, MobGoal::SitWhenOrdered));
    let pos = level.entity_position(pet).unwrap();
    assert_eq!(
        expected["position"],
        serde_json::json!([pos.x, pos.y, pos.z])
    );
}
#[tokio::test]
async fn a6_cat_taming() {
    use zcraft::entity::ai::AvoidSpecies;

    let (mut level, h, mut rx) = a4_scene_handle().await;
    let player = Vec3::new(6.5, 80., 8.5);
    level.set_entity_transform(1, player, Some(0.), Some(0.), true);
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory
                .set(36, ItemStack::from_name("minecraft:cod", 64).unwrap());
        })
        .unwrap();
    let cat = level
        .spawn_mob(MobKind::Cat, Vec3::new(8.5, 80., 8.5))
        .unwrap();
    tick_until_goal(&mut level, cat, MobGoal::TemptFood).await;
    let avoid = MobGoal::AvoidEntity(AvoidSpecies::Player);
    assert!(!level.mob_is_goal_running(cat, avoid));
    level.set_entity_transform(1, player, Some(6.), None, true);
    tick_until_goal(&mut level, cat, avoid).await;
    assert!(!level.mob_is_goal_running(cat, MobGoal::TemptFood));
    level.remove_entity(cat);
    let cat = level
        .spawn_mob(MobKind::Cat, Vec3::new(8.5, 80., 8.5))
        .unwrap();
    tick_until_goal(&mut level, cat, MobGoal::TemptFood).await;
    drain(&mut rx);
    for _ in 0..40 {
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: cat,
            hand: 0,
        });
        level.tick().await;

        if level.mob_owner_uuid(cat).flatten().is_some() {
            break;
        }
    }
    assert_eq!(level.mob_owner_uuid(cat).unwrap(), level.entity_uuid(1));
    assert_eq!(level.mob_is_sitting(cat), Some(true));
    let events = drain(&mut rx);
    let attempts = 64 - level.with_player(1, |p| p.inventory.get(36).count).unwrap();
    let event_count = |event| {
        events
            .iter()
            .filter(|p| {
                p.id == ids::PLAY_CB_ENTITY_EVENT
                    && p.body == zcraft::protocol::packets::encode_entity_event(cat, event)
            })
            .count()
    };
    assert_eq!(event_count(7), 1);
    assert_eq!(event_count(6) + 1, attempts as usize);
    assert!(
        level
            .entity_to_nbt(cat)
            .unwrap()
            .get_byte("Trusting")
            .is_none()
    );
    level.with_living_mut(cat, |l| l.health = 5.);
    let interact = || {
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: cat,
            hand: 0,
        })
    };
    interact();
    level.tick().await;
    assert_eq!(level.entity_health(cat), Some(7.));
    assert_eq!(level.mob_is_sitting(cat), Some(true));
    level.with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()));
    interact();
    level.tick().await;
    assert_eq!(level.mob_is_sitting(cat), Some(false));
    let far = Vec3::new(24.5, 80., 8.5);
    level.set_entity_transform(1, far, None, None, true);
    tick_until_goal(&mut level, cat, MobGoal::FollowOwner).await;
    for _ in 0..12 {
        level.tick().await;
    }
    assert!(level.entity_position(cat).unwrap().distance_squared(far) < 21.);
    assert!(!level.mob_is_goal_running(cat, avoid));
}

#[tokio::test]
async fn a6_cat_breed() {
    let (mut level, h, _rx) = a4_scene_handle().await;
    level.with_player_mut(1, |p| {
        p.inventory
            .set(36, ItemStack::from_name("minecraft:salmon", 4).unwrap())
    });
    let owner = level.entity_uuid(1);
    for x in [13.5, 14.5] {
        let id = level
            .spawn_mob(MobKind::Cat, Vec3::new(x, 80., 11.5))
            .unwrap();
        level.set_mob_owner_uuid(id, owner);
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
    }
    level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
    level.tick().await;
    level.with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()));
    for _ in 0..100 {
        level.tick().await;
    }
    let cats = level.find_mobs_by_kind(MobKind::Cat);
    assert_eq!(cats.len(), 3);
    let baby = cats
        .into_iter()
        .find(|&id| level.mob_is_baby(id) == Some(true))
        .unwrap();
    assert_eq!(level.mob_owner_uuid(baby), Some(owner));
}

#[tokio::test]
async fn a6_cat_prey() {
    let (mut level, _rx) = a4_scene().await;
    let cat = level
        .spawn_mob(MobKind::Cat, Vec3::new(8.5, 80., 8.5))
        .unwrap();
    let turtle = MobKind::by_name("turtle").unwrap();
    for (kind, x) in [(MobKind::Cow, 7.5), (turtle, 9.5)] {
        let prey = level.spawn_mob(kind, Vec3::new(x, 80., 8.5)).unwrap();
        level.set_mob_no_ai(prey, true);
    }
    level.remove_mob_goal(cat, MobGoal::RandomStroll);
    for _ in 0..80 {
        level.tick().await;
        assert_eq!(level.mob_target(cat), Some(None));
    }
    let rabbit = level
        .spawn_mob(
            MobKind::by_name("rabbit").unwrap(),
            Vec3::new(11.5, 80., 8.5),
        )
        .unwrap();
    level.set_mob_no_ai(rabbit, true);
    level.remove_mob_goal(cat, MobGoal::MeleeChase);
    tick_until_target(&mut level, cat, rabbit).await;
    for _ in 0..100 {
        if level.mob_is_goal_running(cat, MobGoal::LeapAtTarget) {
            break;
        }
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(cat, MobGoal::LeapAtTarget));
    assert!((level.entity_position(cat).unwrap().y - 80.3).abs() < 1e-5);
    level.set_mob_owner_uuid(cat, level.entity_uuid(1));
    assert_eq!(level.mob_target(cat), Some(None));
}

#[tokio::test]
async fn a6_cat_idle() {
    let (mut level, _rx) = a4_scene().await;
    let cat = level
        .spawn_mob(MobKind::Cat, Vec3::new(8.5, 80., 8.5))
        .unwrap();
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    let pos = BlockPos::new(8, 80, 8);
    level.set_world_block(pos, water).await;
    tick_until_goal(&mut level, cat, MobGoal::Float).await;
    level.set_world_block(pos, 0).await;
    for goal in [MobGoal::LookAtPlayer, MobGoal::RandomStroll] {
        for _ in 0..1000 {
            let mut near = level.entity_position(cat).unwrap();
            near.x += 8.;
            level.set_entity_transform(1, near, None, None, true);
            level.tick().await;
            if level.mob_is_goal_running(cat, goal) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(cat, goal), "{goal:?}");
    }
    assert!(level.hurt(cat, Some(1), DamageKind::Melee, 1.));
    tick_until_goal(&mut level, cat, MobGoal::Panic).await;
}

#[tokio::test]
async fn a6_cat_rest() {
    use zcraft::protocol::entity_data::{EntityDataValue, decode_set_entity_data};
    for (goal, name, height) in [
        (MobGoal::CatSitOnBlock, "minecraft:chest", 81.),
        (MobGoal::CatLieOnBlock, "minecraft:red_bed", 83.),
        (MobGoal::CatRelaxOnOwner, "minecraft:red_bed", 81.),
    ] {
        let (mut level, mut rx) = a4_scene().await;
        let block = BlockPos::new(8, 80, 8);
        let state = GameRegistries::global().block_state_id(name).unwrap();
        let chunk = level
            .chunks
            .get_or_load_chunk(ChunkPos::new(0, 0))
            .await
            .unwrap();
        chunk.write().unwrap().set_block(8, 80, 8, state);
        if goal == MobGoal::CatRelaxOnOwner {
            let table = zcraft::core::BlockStateTable::global();
            let bed = table.with_property(state, "facing", "north");
            chunk
                .write()
                .unwrap()
                .set_block(8, 80, 8, table.with_property(bed, "part", "head"));
            chunk
                .write()
                .unwrap()
                .set_block(8, 80, 9, table.with_property(bed, "part", "foot"));
            level.set_entity_transform(1, Vec3::new(8.5, 80.5625, 8.5), None, None, true);
            level.with_player_mut(1, |p| p.sleeping_pos = Some(block));
        }
        let cat = level
            .spawn_mob(MobKind::Cat, Vec3::new(8.5, height, 8.5))
            .unwrap();
        level.set_mob_owner_uuid(cat, level.entity_uuid(1));
        tick_until_goal(&mut level, cat, goal).await;
        for _ in 0..24 {
            level.tick().await;
        }
        let packets = drain(&mut rx);
        let saw = |entry| {
            packets.iter().any(|p| {
                p.id == ids::PLAY_CB_SET_ENTITY_DATA
                    && decode_set_entity_data(&p.body)
                        .is_ok_and(|(id, data)| id == cat && data.contains(&entry))
            })
        };
        if goal == MobGoal::CatSitOnBlock {
            assert!(saw((18, EntityDataValue::Byte(5))));
            assert_eq!(level.mob_is_sitting(cat), Some(false));
        } else {
            if goal == MobGoal::CatRelaxOnOwner {
                assert!(saw((22, EntityDataValue::Boolean(true))));
            }
            assert!(
                saw((21, EntityDataValue::Boolean(true))),
                "{goal:?} {:?} {:?}",
                level.entity_position(cat),
                level.entity_position(1)
            );
        }
        if goal == MobGoal::CatRelaxOnOwner {
            let gifts = [
                "rabbit_hide",
                "rabbit_foot",
                "chicken",
                "feather",
                "rotten_flesh",
                "string",
                "phantom_membrane",
            ]
            .map(|name| {
                GameRegistries::global()
                    .item_id(&format!("minecraft:{name}"))
                    .unwrap()
            });
            assert!(!level.any_item_entity(|i| gifts.contains(&i.stack.item_id)));
            for _ in 0..16 {
                level.with_player_mut(1, |p| {
                    p.sleeping_pos = Some(block);
                    p.sleep_ticks = 99;
                });
                level.tick().await;
                assert_eq!(level.with_player(1, |p| p.sleeping_pos), Some(None));
                if level.any_item_entity(|i| gifts.contains(&i.stack.item_id)) {
                    break;
                }
                level.with_player_mut(1, |p| p.sleeping_pos = Some(block));
                tick_until_goal(&mut level, cat, goal).await;
            }
            assert_eq!(
                level.count_item_entities(|i| gifts.contains(&i.stack.item_id)),
                1
            );
        }
        level.with_player_mut(1, |p| p.sleeping_pos = None);
        chunk.write().unwrap().set_block(8, 80, 8, 0);
        for _ in 0..6 {
            level.tick().await;
        }
        assert!(!level.mob_is_goal_running(cat, goal));
    }
}

#[tokio::test]
async fn a6_wolf_matches_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a6_wolf.json"), &["--wolf"]);
    let expected = &frames[0];
    let (mut level, _rx) = a4_scene().await;
    let mut prey = Vec::new();
    let mut pet = None;
    for (x, z, kind, key) in [
        (4.5, 4.5, MobKind::Sheep, "sheep_hurt"),
        (28.5, 4.5, MobKind::Sheep, "pet_sheep_hurt"),
        (4.5, 26.5, MobKind::Skeleton, "skeleton_hurt"),
        (
            28.5,
            26.5,
            MobKind::by_name("turtle").unwrap(),
            "turtle_hurt",
        ),
    ] {
        let wolf = level
            .spawn_mob(MobKind::Wolf, Vec3::new(x, 80., z))
            .unwrap();
        if key == "pet_sheep_hurt" {
            let mut tag = level.entity_to_nbt(wolf).unwrap();
            tag.insert("Owner", NbtTag::IntArray(vec![1, 2, 3, 4]));
            tag.insert("Sitting", NbtTag::Byte(1));
            level.remove_entity(wolf);
            assert!(level.spawn_entity_from_nbt(wolf, &tag));
            pet = Some(wolf);
        }
        let pos = Vec3::new(x + 1., 80., z);
        let id = if key == "turtle_hurt" {
            level.spawn_baby_mob(zcraft::world::DIM_OVERWORLD, kind, pos)
        } else {
            level.spawn_mob(kind, pos)
        }
        .unwrap();
        level.set_mob_no_ai(id, true);
        prey.push((id, key, level.entity_health(id).unwrap()));
    }
    for _ in 0..100 {
        level.tick().await;
    }
    for (id, key, hp) in prey {
        assert_eq!(
            expected[key],
            level.entity_health(id).is_none_or(|h| h < hp),
            "{key}"
        );
    }
    let pos = level.entity_position(pet.unwrap()).unwrap();
    assert_eq!(
        expected["position"],
        serde_json::json!([pos.x, pos.y, pos.z])
    );
}

#[tokio::test]
async fn a6_wolf_taming() {
    use zcraft::protocol::entity_data::{EntityDataValue, decode_set_entity_data};
    let (mut level, h, mut rx) = a4_scene_handle().await;
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory
            .set(36, ItemStack::from_name("minecraft:bone", 64).unwrap());
    });
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(14.5, 80., 12.5))
        .unwrap();
    tick_until_goal(&mut level, wolf, MobGoal::Beg).await;
    assert!(
        drain(&mut rx)
            .iter()
            .any(|p| p.id == ids::PLAY_CB_SET_ENTITY_DATA
                && decode_set_entity_data(&p.body)
                    .is_ok_and(|(id, data)| id == wolf
                        && data.contains(&(20, EntityDataValue::Boolean(true)))))
    );
    let interact = || {
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: wolf,
            hand: 0,
        })
    };
    for _ in 0..40 {
        interact();
        level.tick().await;
        if level.mob_owner_uuid(wolf).flatten().is_some() {
            break;
        }
    }
    assert_eq!(level.mob_owner_uuid(wolf).unwrap(), level.entity_uuid(1));
    assert_eq!(level.entity_health(wolf), Some(40.));
    tick_until_goal(&mut level, wolf, MobGoal::SitWhenOrdered).await;
    level.with_living_mut(wolf, |l| l.health = 23.);
    level.with_player_mut(1, |p| {
        p.inventory.set(
            36,
            ItemStack::from_name("minecraft:cooked_beef", 1).unwrap(),
        )
    });
    interact();
    level.tick().await;
    assert_eq!(level.entity_health(wolf), Some(39.));
    assert_eq!(level.mob_is_sitting(wolf), Some(true));
    let tag = level.entity_to_nbt(wolf).unwrap();
    level.remove_entity(wolf);
    assert!(level.spawn_entity_from_nbt(wolf, &tag));
    assert_eq!(level.entity_health(wolf), Some(39.));
    interact();
    level.tick().await;
    assert_eq!(level.mob_is_sitting(wolf), Some(false));
    let far = Vec3::new(34.5, 80., 12.5);
    level.set_entity_transform(1, far, None, None, true);
    tick_until_goal(&mut level, wolf, MobGoal::FollowOwner).await;
    for _ in 0..20 {
        level.tick().await;
    }
    assert!(level.entity_position(wolf).unwrap().distance_squared(far) < 21.);
    assert!(!level.mob_is_goal_running(wolf, MobGoal::Beg));
}

#[tokio::test]
async fn a6_wolf_llama() {
    use zcraft::entity::ai::AvoidSpecies;
    use zcraft::nbt::NbtTag;
    let (mut level, _rx) = a4_scene().await;
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(9.5, 80., 8.5))
        .unwrap();
    let llama = level
        .spawn_mob(MobKind::by_name("llama").unwrap(), Vec3::new(7.5, 80., 8.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(llama).unwrap();
    tag.insert("Strength", NbtTag::Int(5));
    level.remove_entity(llama);
    assert!(level.spawn_entity_from_nbt(llama, &tag));
    level.set_mob_no_ai(llama, true);
    let avoid = MobGoal::AvoidEntity(AvoidSpecies::Llama);
    tick_until_goal(&mut level, wolf, avoid).await;
    let pet = level
        .spawn_mob(MobKind::Wolf, Vec3::new(7.5, 80., 10.5))
        .unwrap();
    level.set_mob_owner_uuid(pet, level.entity_uuid(1));
    for _ in 0..20 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(pet, avoid));
        assert_eq!(level.mob_target(wolf), Some(None));
    }
    assert!(
        level
            .entity_position(wolf)
            .unwrap()
            .distance_squared(level.entity_position(llama).unwrap())
            > 4.
    );
}

#[tokio::test]
async fn a6_wolf_breed() {
    let (mut level, h, _rx) = a4_scene_handle().await;
    level.with_player_mut(1, |p| {
        p.inventory
            .set(36, ItemStack::from_name("minecraft:salmon", 4).unwrap())
    });
    let owner = level.entity_uuid(1);
    for x in [13.5, 14.5] {
        let id = level
            .spawn_mob(MobKind::Wolf, Vec3::new(x, 80., 11.5))
            .unwrap();
        level.set_mob_owner_uuid(id, owner);
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
    }
    level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
    level.tick().await;
    level.with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()));
    for _ in 0..100 {
        level.tick().await;
    }
    let wolves = level.find_mobs_by_kind(MobKind::Wolf);
    assert_eq!(wolves.len(), 3);
    let baby = wolves
        .into_iter()
        .find(|&id| level.mob_is_baby(id) == Some(true))
        .unwrap();
    assert_eq!(level.mob_owner_uuid(baby), Some(owner));
}

#[tokio::test]
async fn a6_wolf_prey() {
    let (mut level, _rx) = a4_scene().await;
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(8.5, 80., 8.5))
        .unwrap();
    let turtle = MobKind::by_name("turtle").unwrap();
    for (kind, x) in [(MobKind::Cow, 7.5), (turtle, 9.5)] {
        let prey = level.spawn_mob(kind, Vec3::new(x, 80., 8.5)).unwrap();
        level.set_mob_no_ai(prey, true);
    }
    level.remove_mob_goal(wolf, MobGoal::RandomStroll);
    for _ in 0..80 {
        level.tick().await;
        assert_eq!(level.mob_target(wolf), Some(None));
    }
    let rabbit = level
        .spawn_mob(
            MobKind::by_name("rabbit").unwrap(),
            Vec3::new(11.5, 80., 8.5),
        )
        .unwrap();
    level.set_mob_no_ai(rabbit, true);
    level.remove_mob_goal(wolf, MobGoal::MeleeChase);
    tick_until_target(&mut level, wolf, rabbit).await;
    for _ in 0..100 {
        if level.mob_is_goal_running(wolf, MobGoal::LeapAtTarget) {
            break;
        }
        level.tick().await;
    }
    assert!(level.mob_is_goal_running(wolf, MobGoal::LeapAtTarget));
    assert!((level.entity_position(wolf).unwrap().y - 80.4).abs() < 1e-5);
    level.set_mob_owner_uuid(wolf, level.entity_uuid(1));
    assert_eq!(level.mob_target(wolf), Some(None));
}

#[tokio::test]
async fn a6_wolf_idle() {
    let (mut level, _rx) = a4_scene().await;
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(8.5, 80., 8.5))
        .unwrap();
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    let pos = BlockPos::new(8, 80, 8);
    level.set_world_block(pos, water).await;
    tick_until_goal(&mut level, wolf, MobGoal::Float).await;
    level.set_world_block(pos, 0).await;
    for goal in [
        MobGoal::LookAtPlayer,
        MobGoal::RandomLookAround,
        MobGoal::RandomStroll,
    ] {
        for _ in 0..1000 {
            let mut near = level.entity_position(wolf).unwrap();
            near.x += 8.;
            level.set_entity_transform(1, near, None, None, true);
            level.tick().await;
            if level.mob_is_goal_running(wolf, goal) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(wolf, goal), "{goal:?}");
    }
    assert!(level.hurt(wolf, Some(1), DamageKind::Lava, 1.));
    tick_until_goal(&mut level, wolf, MobGoal::Panic).await;
}

#[tokio::test]
async fn a6_wolf_anger_blocks_taming() {
    let (mut level, h, _rx) = a4_scene_handle().await;
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory
            .set(36, ItemStack::from_name("minecraft:bone", 4).unwrap());
    });
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(14.5, 80., 12.5))
        .unwrap();
    assert!(level.hurt(wolf, Some(1), DamageKind::Melee, 1.));
    tick_until_target(&mut level, wolf, 1).await;
    assert!(!level.mob_is_goal_running(wolf, MobGoal::Panic));
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: wolf,
        hand: 0,
    });
    level.tick().await;
    assert_eq!(level.with_player(1, |p| p.inventory.get(36).count), Some(4));
    assert_eq!(level.mob_owner_uuid(wolf), Some(None));
}

#[tokio::test]
async fn a6_wolf_tamed_prey_filter() {
    let (mut level, _rx) = a4_scene().await;
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(12.5, 80., 9.5))
        .unwrap();
    let fox = level
        .spawn_mob(MobKind::by_name("fox").unwrap(), Vec3::new(15.5, 80., 9.5))
        .unwrap();
    level.set_mob_no_ai(fox, true);
    tick_until_target(&mut level, wolf, fox).await;
    level.set_mob_owner_uuid(wolf, level.entity_uuid(1));
    let baby = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            MobKind::by_name("turtle").unwrap(),
            Vec3::new(14.5, 80., 9.5),
        )
        .unwrap();
    level.set_mob_no_ai(baby, true);
    for _ in 0..64 {
        level.tick().await;
        assert_eq!(level.mob_target(wolf), Some(None));
    }
    let stray = level
        .spawn_mob(
            MobKind::by_name("stray").unwrap(),
            Vec3::new(15.5, 80., 13.5),
        )
        .unwrap();
    level.set_mob_no_ai(stray, true);
    tick_until_target(&mut level, wolf, stray).await;
    level.set_entity_transform(1, Vec3::new(200.5, 80., 8.5), None, None, true);
    level.tick_despawn_sphere();
    assert!(level.has_entity(wolf));
}

fn parrot() -> MobKind {
    MobKind::by_name("parrot").unwrap()
}

#[tokio::test]
async fn a6_parrot_shoulders() {
    use zcraft::protocol::entity_data::{EntityDataValue, decode_set_entity_data};
    let (mut level, mut rx) = a4_scene().await;
    let pos = Vec3::new(8.5, 80., 8.5);
    let owner = level.entity_uuid(1);
    level.set_entity_transform(1, pos, None, None, true);
    let mut ids_and_tags = Vec::new();
    for _ in 0..3 {
        let id = level.spawn_mob(parrot(), pos).unwrap();
        level.set_mob_owner_uuid(id, owner);
        level.with_living_mut(id, |l| l.health = 4.);
        level.remove_mob_goal(id, MobGoal::RandomStroll);
        ids_and_tags.push((
            id,
            level.entity_uuid(id),
            level.entity_to_nbt(id).unwrap().get_int("Variant"),
        ));
    }
    for tick in 0..110 {
        for &(id, _, _) in &ids_and_tags {
            if level.has_entity(id) {
                level.set_entity_transform(id, pos, None, None, true);
            }
        }
        level.tick().await;
        if tick < 100 {
            assert_eq!(level.find_mobs_by_kind(parrot()).len(), 3);
        }
    }
    assert_eq!(level.find_mobs_by_kind(parrot()).len(), 1);
    let slots = level.with_player(1, |p| p.shoulders.clone()).unwrap();
    let packets = drain(&mut rx);
    for (side, slot) in slots.iter().enumerate() {
        let variant = slot.as_ref().unwrap().get_int("Variant").unwrap();
        assert!(packets.iter().any(|p| p.id == ids::PLAY_CB_SET_ENTITY_DATA
            && decode_set_entity_data(&p.body).is_ok_and(|(id, data)| id == 1
                && data.contains(&(
                    19 + side as u8,
                    EntityDataValue::OptionalUnsignedInt(Some(variant))
                )))));
    }
    level.with_player_mut(1, |p| p.flying = true);
    level.tick().await;
    assert_eq!(level.find_mobs_by_kind(parrot()).len(), 1);
    for _ in 0..15 {
        level.tick().await;
    }
    assert!(
        level
            .with_player(1, |p| p.shoulders.iter().all(Option::is_none))
            .unwrap()
    );
    let birds = level.find_mobs_by_kind(parrot());
    assert_eq!(birds.len(), 3);
    for (_, uuid, variant) in ids_and_tags {
        let id = *birds
            .iter()
            .find(|&&b| level.entity_uuid(b) == uuid)
            .unwrap();
        assert_eq!(level.mob_owner_uuid(id), Some(owner));
        assert_eq!(level.entity_health(id), Some(4.));
        assert_eq!(level.entity_to_nbt(id).unwrap().get_int("Variant"), variant);
    }
}

#[tokio::test]
async fn a6_parrot_taming() {
    let (mut level, h, _rx) = a4_scene_handle().await;
    let pos = Vec3::new(14.5, 80., 12.);
    let bird = level.spawn_mob(parrot(), pos).unwrap();
    level.remove_mob_goal(bird, MobGoal::RandomStroll);
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory.set(
            36,
            ItemStack::from_name("minecraft:wheat_seeds", 64).unwrap(),
        );
    });
    let click = || {
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: bird,
            hand: 0,
        })
    };
    for _ in 0..64 {
        click();
        level.tick().await;
        if level.mob_owner_uuid(bird).flatten().is_some() {
            break;
        }
    }
    assert_eq!(level.mob_owner_uuid(bird).unwrap(), level.entity_uuid(1));
    assert_eq!(level.mob_is_sitting(bird), Some(false));
    level.with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()));
    level.set_entity_transform(bird, pos, None, None, true);
    click();
    level.tick().await;
    tick_until_goal(&mut level, bird, MobGoal::SitWhenOrdered).await;
    click();
    level.tick().await;
    assert_eq!(level.mob_is_sitting(bird), Some(false));
    let owner = Vec3::new(21.5, 80., 12.);
    level.set_entity_transform(1, owner, None, None, true);
    tick_until_goal(&mut level, bird, MobGoal::FollowOwner).await;
    for _ in 0..28 {
        level.tick().await;
    }
    assert!(level.entity_position(bird).unwrap().distance_squared(owner) < 36.);
    level.set_entity_transform(1, pos, None, None, true);
    level.set_entity_transform(bird, Vec3::new(15.5, 80., 12.), None, None, true);
    level.with_player_mut(1, |p| {
        p.inventory
            .set(36, ItemStack::from_name("minecraft:cookie", 1).unwrap())
    });
    click();
    level.tick().await;
    assert!(level.entity_health(bird).is_none_or(|hp| hp <= 0.));
}

#[tokio::test]
async fn a6_parrot_follows_other_species() {
    let (mut level, _rx) = a4_scene().await;
    let bird = level.spawn_mob(parrot(), Vec3::new(8.5, 80., 8.5)).unwrap();
    level.remove_mob_goal(bird, MobGoal::RandomStroll);
    let other = level.spawn_mob(parrot(), Vec3::new(6.5, 80., 8.5)).unwrap();
    level.set_mob_no_ai(other, true);
    for _ in 0..10 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(bird, MobGoal::FollowMob));
    }
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(14.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(cow, true);
    tick_until_goal(&mut level, bird, MobGoal::FollowMob).await;
    for _ in 0..30 {
        level.tick().await;
    }
    assert!(level.entity_position(bird).unwrap().x > 9.5);
}

#[tokio::test]
async fn a6_parrot_idle() {
    let (mut level, _rx) = a4_scene().await;
    let bird = level.spawn_mob(parrot(), Vec3::new(8.5, 80., 8.5)).unwrap();
    let block = BlockPos::new(8, 80, 8);
    level
        .set_world_block(
            block,
            GameRegistries::global()
                .block_state_id("minecraft:water")
                .unwrap(),
        )
        .await;
    tick_until_goal(&mut level, bird, MobGoal::Float).await;
    level.set_world_block(block, 0).await;
    level
        .set_world_block(
            block.offset(2, 0, 0),
            GameRegistries::global()
                .block_state_id("minecraft:oak_log")
                .unwrap(),
        )
        .await;
    for goal in [MobGoal::LookAtPlayer, MobGoal::RandomStroll] {
        for _ in 0..900 {
            let mut near = level.entity_position(bird).unwrap();
            near.z += 4.;
            level.set_entity_transform(1, near, None, None, true);
            level.tick().await;
            if level.mob_is_goal_running(bird, goal) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(bird, goal), "{goal:?}");
    }
    assert!(level.hurt(bird, Some(1), DamageKind::Melee, 1.));
    tick_until_goal(&mut level, bird, MobGoal::Panic).await;
}
#[tokio::test]
async fn a6_parrot_matches_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a6_parrot.json"), &["--parrot"]);
    let (mut level, _rx) = a4_scene().await;
    let [pet, bird] = [(4.5, 80., 3), (28.5, 90., 4)].map(|(x, y, variant)| {
        let id = level.spawn_mob(parrot(), Vec3::new(x, y, 4.5)).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert("Owner", NbtTag::IntArray(vec![1, 2, 3, 4]));
        tag.insert("Sitting", NbtTag::Byte(1));
        tag.insert("Variant", NbtTag::Int(variant));
        tag.insert("OnGround", NbtTag::Byte(0));
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        id
    });
    for frame in &frames[..10] {
        for _ in 0..frame["ticks"].as_u64().unwrap() {
            level.tick().await;
        }
        let y = level.entity_position(bird).unwrap().y;
        assert!(
            (y - frame["height"].as_f64().unwrap()).abs() < 1e-5,
            "{y} {frame}"
        );
    }
    for _ in 0..90 {
        level.tick().await;
    }
    let expected = &frames[10];
    let pos = level.entity_position(pet).unwrap();
    assert_eq!(
        expected["position"],
        serde_json::json!([pos.x, pos.y, pos.z])
    );
    assert_eq!(
        expected["variant"],
        level
            .entity_to_nbt(pet)
            .unwrap()
            .get_int("Variant")
            .unwrap()
    );
    assert_eq!(expected["sitting"], level.mob_is_sitting(pet).unwrap());
    assert_eq!(
        expected["owner"],
        level.mob_owner_uuid(pet).flatten().is_some()
    );
}

#[tokio::test]
async fn a6_parrot_imitates_nearby_zombie() {
    use zcraft::protocol::PacketReader;
    let (mut level, mut rx) = a4_scene().await;
    let bird = level
        .spawn_mob(parrot(), Vec3::new(10.5, 80., 9.5))
        .unwrap();
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(12.5, 80., 9.5))
        .unwrap();
    level.set_mob_no_ai(bird, true);
    level.set_mob_no_ai(zombie, true);
    level.day_time = 18000;
    let event = zcraft::core::GameplayTables::global()
        .sound_event_id("minecraft:entity.parrot.imitate.zombie")
        .unwrap();
    for _ in 0..5000 {
        level.tick().await;
        if drain(&mut rx).iter().any(|p| {
            p.id == ids::PLAY_CB_SOUND
                && PacketReader::new(&p.body).read_varint().ok() == Some(event as i32 + 1)
        }) {
            return;
        }
    }
    panic!("no imitation sound");
}

fn rabbit() -> MobKind {
    MobKind::by_name("minecraft:rabbit").unwrap()
}

fn polar_bear() -> MobKind {
    MobKind::by_name("minecraft:polar_bear").unwrap()
}

#[tokio::test]
async fn a6_rabbit_goals() {
    use zcraft::nbt::NbtTag;
    let (mut level, _rx) = a4_scene().await;
    let pos = Vec3::new(8.5, 80., 8.5);
    let id = level.spawn_mob(rabbit(), pos).unwrap();
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    let snow = GameRegistries::global()
        .block_state_id("minecraft:powder_snow")
        .unwrap();
    level.set_world_block(BlockPos::new(8, 80, 8), water).await;
    tick_until_goal(&mut level, id, MobGoal::Float).await;
    level.set_world_block(BlockPos::new(8, 80, 8), snow).await;
    level.set_entity_transform(id, pos, None, None, true);
    tick_until_goal(&mut level, id, MobGoal::ClimbPowderSnow).await;
    level.set_world_block(BlockPos::new(8, 80, 8), 0).await;
    level.set_entity_transform(id, pos, None, None, true);
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:carrot", 8).unwrap())
        })
        .unwrap();
    level.set_entity_transform(1, Vec3::new(10.5, 80., 8.5), None, None, true);
    tick_until_goal(&mut level, id, MobGoal::TemptFood).await;
    level
        .with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()))
        .unwrap();
    level.set_entity_transform(1, Vec3::new(20.5, 80., 8.5), None, None, true);
    // LookAtPlayer reaches 10 blocks; AvoidEntity(Player) starts at 8.
    level.set_entity_transform(1, Vec3::new(17.5, 80., 8.5), None, None, true);
    for _ in 0..600 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::LookAtPlayer) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(id, MobGoal::LookAtPlayer));
    level.set_entity_transform(1, Vec3::new(40., 80., 8.5), None, None, true);
    for _ in 0..1000 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::RandomStroll) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(id, MobGoal::RandomStroll));
    let mate_pos = Vec3::new(11.5, 80., 12.5);
    let mate = level.spawn_mob(rabbit(), mate_pos).unwrap();
    for other in [id, mate] {
        let mut tag = level.entity_to_nbt(other).unwrap();
        tag.insert("InLove", NbtTag::Int(600));
        level.remove_entity(other);
        assert!(level.spawn_entity_from_nbt(other, &tag));
    }
    tick_until_goal(&mut level, id, MobGoal::Breed).await;
    for _ in 0..100 {
        level.tick().await;
    }
    assert!(
        level
            .find_mobs_by_kind(rabbit())
            .into_iter()
            .any(|r| level.mob_is_baby(r) == Some(true))
    );
    // Panic on damage.
    let (mut level, _rx) = a4_scene().await;
    let id = level.spawn_mob(rabbit(), Vec3::new(8.5, 80., 8.5)).unwrap();
    assert!(level.hurt(id, Some(1), DamageKind::Lava, 1.));
    tick_until_goal(&mut level, id, MobGoal::Panic).await;
}

#[tokio::test]
async fn a6_rabbit_avoids_threats_and_raids_gardens() {
    use zcraft::entity::ai::AvoidSpecies;
    // Avoid player.
    let (mut level, _rx) = a4_scene().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(10.5, 80., 8.5), None, None, true);
    let id = level.spawn_mob(rabbit(), Vec3::new(8.5, 80., 8.5)).unwrap();
    for _ in 0..300 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::AvoidEntity(AvoidSpecies::Player)) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(id, MobGoal::AvoidEntity(AvoidSpecies::Player)));
    // Avoid wolf.
    let (mut level, _rx) = a4_scene().await;
    let id = level.spawn_mob(rabbit(), Vec3::new(8.5, 80., 8.5)).unwrap();
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(10.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(wolf, true);
    for _ in 0..300 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::AvoidEntity(AvoidSpecies::Wolf)) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(id, MobGoal::AvoidEntity(AvoidSpecies::Wolf)));
    // Avoid monster.
    let (mut level, _rx) = a4_scene().await;
    let id = level.spawn_mob(rabbit(), Vec3::new(8.5, 80., 8.5)).unwrap();
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(10.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(zombie, true);
    for _ in 0..300 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::AvoidEntity(AvoidSpecies::Monster)) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(id, MobGoal::AvoidEntity(AvoidSpecies::Monster)));
    // RaidGarden: ripe carrots over farmland, blocked by mobGriefing.
    let (mut level, _rx) = a4_scene().await;
    let regs = GameRegistries::global();
    let table = zcraft::core::BlockStateTable::global();
    let farmland = regs.block_state_id("minecraft:farmland").unwrap();
    let carrots = table.with_property(
        regs.block_state_id("minecraft:carrots").unwrap(),
        "age",
        "7",
    );
    level
        .set_world_block(BlockPos::new(12, 79, 8), farmland)
        .await;
    level
        .set_world_block(BlockPos::new(12, 80, 8), carrots)
        .await;
    let id = level
        .spawn_mob(rabbit(), Vec3::new(10.5, 80., 8.5))
        .unwrap();
    level.remove_mob_goal(id, MobGoal::RandomStroll);
    level.remove_mob_goal(id, MobGoal::LookAtPlayer);
    level.level_data.mob_griefing = false;
    for _ in 0..100 {
        level.tick().await;
    }
    assert_eq!(
        level.get_world_block(BlockPos::new(12, 80, 8)).await,
        carrots
    );
    level.level_data.mob_griefing = true;
    let mut raided = false;
    for _ in 0..600 {
        level.tick().await;
        if level.get_world_block(BlockPos::new(12, 80, 8)).await != carrots {
            raided = true;
            break;
        }
    }
    assert!(raided);
    let state = level.get_world_block(BlockPos::new(12, 80, 8)).await;
    assert_eq!(
        table
            .get_property(state, "age")
            .and_then(|a| a.parse::<u32>().ok()),
        Some(6)
    );
    assert!(
        level
            .entity_to_nbt(id)
            .unwrap()
            .get_int("MoreCarrotTicks")
            .is_some_and(|t| t > 0)
    );
}

#[tokio::test]
async fn a6_rabbit_evil_variant_targets_and_attacks() {
    use zcraft::nbt::NbtTag;
    let (mut level, _rx) = a4_scene().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(12.5, 80., 8.5), None, None, true);
    let id = level.spawn_mob(rabbit(), Vec3::new(9.5, 80., 8.5)).unwrap();
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert("RabbitType", NbtTag::Int(99));
    tag.insert("MoreCarrotTicks", NbtTag::Int(7));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    let saved = level.entity_to_nbt(id).unwrap();
    assert_eq!(saved.get_int("RabbitType"), Some(99));
    assert_eq!(saved.get_int("MoreCarrotTicks"), Some(7));
    tick_until_target(&mut level, id, 1).await;
    tick_until_goal(&mut level, id, MobGoal::MeleeChase).await;
    // HurtByTargetGoal also makes the killer bunny retaliate.
    level.set_entity_transform(1, Vec3::new(10.5, 80., 8.5), None, None, true);
    assert!(level.hurt(id, Some(1), DamageKind::Melee, 1.));
    tick_until_target(&mut level, id, 1).await;
    // Wolf target registration.
    let (mut level, _rx) = a4_scene().await;
    let id = level.spawn_mob(rabbit(), Vec3::new(8.5, 80., 8.5)).unwrap();
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert("RabbitType", NbtTag::Int(99));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    level.set_entity_transform(1, Vec3::new(40., 80., 8.5), None, None, true);
    let wolf = level
        .spawn_mob(MobKind::Wolf, Vec3::new(11.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(wolf, true);
    tick_until_target(&mut level, id, wolf).await;
}

#[tokio::test]
async fn a6_polar_bear_goals() {
    let (mut level, _rx) = a4_scene().await;
    let pos = Vec3::new(8.5, 80., 8.5);
    let id = level.spawn_mob(polar_bear(), pos).unwrap();
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    level.set_world_block(BlockPos::new(8, 80, 8), water).await;
    tick_until_goal(&mut level, id, MobGoal::Float).await;
    level.set_world_block(BlockPos::new(8, 80, 8), 0).await;
    level.set_entity_transform(id, pos, None, None, true);
    level.set_entity_transform(1, Vec3::new(13., 80., 8.5), None, None, true);
    for goal in [
        MobGoal::LookAtPlayer,
        MobGoal::RandomLookAround,
        MobGoal::RandomStroll,
    ] {
        for _ in 0..1000 {
            level.tick().await;
            if level.mob_is_goal_running(id, goal) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(id, goal), "{goal:?}");
    }
    assert!(level.hurt(id, Some(1), DamageKind::Lava, 1.));
    tick_until_goal(&mut level, id, MobGoal::Panic).await;
    // FollowParent.
    let (mut level, _rx) = a4_scene().await;
    let baby = level
        .spawn_baby_mob(zcraft::world::DIM_OVERWORLD, polar_bear(), pos)
        .unwrap();
    let parent = level
        .spawn_mob(polar_bear(), Vec3::new(12.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(parent, true);
    tick_until_goal(&mut level, baby, MobGoal::FollowParent).await;
}

#[tokio::test]
async fn a6_polar_bear_targets_and_melee() {
    // Nearest fox target and melee attack.
    let (mut level, _rx) = a4_scene().await;
    level.set_entity_transform(1, Vec3::new(40., 80., 8.5), None, None, true);
    let bear = level
        .spawn_mob(polar_bear(), Vec3::new(8.5, 80., 8.5))
        .unwrap();
    let fox = level
        .spawn_mob(
            MobKind::by_name("minecraft:fox").unwrap(),
            Vec3::new(12.5, 80., 8.5),
        )
        .unwrap();
    level.set_mob_no_ai(fox, true);
    tick_until_target(&mut level, bear, fox).await;
    tick_until_goal(&mut level, bear, MobGoal::MeleeChase).await;
    for _ in 0..160 {
        level.tick().await;
        if level.entity_health(fox).is_some_and(|h| h < 10.) {
            break;
        }
    }
    assert!(level.entity_health(fox).is_some_and(|h| h < 10.));
    // Baby bear does not target foxes.
    let (mut level, _rx) = a4_scene().await;
    level.set_entity_transform(1, Vec3::new(40., 80., 8.5), None, None, true);
    let baby = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            polar_bear(),
            Vec3::new(8.5, 80., 8.5),
        )
        .unwrap();
    let fox = level
        .spawn_mob(
            MobKind::by_name("minecraft:fox").unwrap(),
            Vec3::new(12.5, 80., 8.5),
        )
        .unwrap();
    level.set_mob_no_ai(fox, true);
    for _ in 0..60 {
        level.tick().await;
        assert_eq!(level.mob_target(baby), Some(None));
    }
    // Adult near a baby targets a player (PolarBearAttackPlayersGoal).
    let (mut level, _rx) = a4_scene().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(14.5, 80., 8.5), None, None, true);
    let adult = level
        .spawn_mob(polar_bear(), Vec3::new(9.5, 80., 8.5))
        .unwrap();
    let baby = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            polar_bear(),
            Vec3::new(10.5, 80., 8.5),
        )
        .unwrap();
    level.set_mob_no_ai(baby, true);
    tick_until_target(&mut level, adult, 1).await;
    // HurtBy retaliation also targets the attacker.
    assert!(level.hurt(adult, Some(1), DamageKind::Melee, 1.));
    tick_until_target(&mut level, adult, 1).await;
    // Baby bear does not acquire a target when hurt.
    assert!(level.hurt(baby, Some(1), DamageKind::Melee, 1.));
    for _ in 0..40 {
        level.tick().await;
        assert_eq!(level.mob_target(baby), Some(None));
    }
}

fn panda() -> MobKind {
    MobKind::by_name("minecraft:panda").unwrap()
}

fn set_panda_genes(level: &mut ServerLevel, id: i32, main: &str, hidden: &str) {
    use zcraft::nbt::NbtTag;
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert("MainGene", NbtTag::String(main.to_owned()));
    tag.insert("HiddenGene", NbtTag::String(hidden.to_owned()));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
}

#[tokio::test]
async fn a6_panda_actions() {
    use zcraft::entity::ai::AvoidSpecies;
    use zcraft::nbt::NbtTag;
    // Idle goals and tempt.
    let (mut level, _rx) = a4_scene().await;
    let pos = Vec3::new(8.5, 80., 8.5);
    let id = level.spawn_mob(panda(), pos).unwrap();
    set_panda_genes(&mut level, id, "normal", "normal");
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    level.set_world_block(BlockPos::new(8, 80, 8), water).await;
    tick_until_goal(&mut level, id, MobGoal::Float).await;
    level.set_world_block(BlockPos::new(8, 80, 8), 0).await;
    level.set_entity_transform(id, pos, None, None, true);
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:bamboo", 16).unwrap())
        })
        .unwrap();
    level.set_entity_transform(1, Vec3::new(13., 80., 8.5), None, None, true);
    tick_until_goal(&mut level, id, MobGoal::TemptFood).await;
    level
        .with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()))
        .unwrap();
    for goal in [
        MobGoal::LookAtPlayer,
        MobGoal::RandomLookAround,
        MobGoal::RandomStroll,
    ] {
        for _ in 0..1000 {
            level.tick().await;
            if level.mob_is_goal_running(id, goal) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(id, goal), "{goal:?}");
    }
    assert!(level.hurt(id, Some(1), DamageKind::Lava, 1.));
    tick_until_goal(&mut level, id, MobGoal::Panic).await;

    // Breed goal with bamboo nearby.
    let (mut level, _rx) = a4_scene().await;
    level.set_entity_transform(1, Vec3::new(40., 80., 8.5), None, None, true);
    let bamboo = GameRegistries::global()
        .block_state_id("minecraft:bamboo")
        .unwrap();
    level
        .set_world_block(BlockPos::new(10, 80, 8), bamboo)
        .await;
    let a = level.spawn_mob(panda(), Vec3::new(8.5, 80., 8.5)).unwrap();
    let b = level.spawn_mob(panda(), Vec3::new(10.5, 80., 8.5)).unwrap();
    set_panda_genes(&mut level, b, "normal", "normal");
    for other in [a, b] {
        let mut tag = level.entity_to_nbt(other).unwrap();
        tag.insert("InLove", NbtTag::Int(600));
        level.remove_entity(other);
        assert!(level.spawn_entity_from_nbt(other, &tag));
    }
    tick_until_goal(&mut level, a, MobGoal::Breed).await;
    for _ in 0..100 {
        level.tick().await;
    }
    assert!(
        level
            .find_mobs_by_kind(panda())
            .into_iter()
            .any(|p| level.mob_is_baby(p) == Some(true))
    );

    // Worried pandas avoid players and monsters.
    let (mut level, _rx) = a4_scene().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(10.5, 80., 8.5), None, None, true);
    let id = level.spawn_mob(panda(), pos).unwrap();
    set_panda_genes(&mut level, id, "worried", "normal");
    for _ in 0..300 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::AvoidEntity(AvoidSpecies::Player)) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(id, MobGoal::AvoidEntity(AvoidSpecies::Player)));
    let (mut level, _rx) = a4_scene().await;
    let id = level.spawn_mob(panda(), pos).unwrap();
    set_panda_genes(&mut level, id, "worried", "normal");
    let zombie = level
        .spawn_mob(MobKind::Zombie, Vec3::new(10.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(zombie, true);
    for _ in 0..300 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::AvoidEntity(AvoidSpecies::Monster)) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(id, MobGoal::AvoidEntity(AvoidSpecies::Monster)));

    // Aggressive panda melee + HurtByTargetGoal.
    let (mut level, _rx) = a4_scene().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(11.5, 80., 8.5), None, None, true);
    let id = level.spawn_mob(panda(), pos).unwrap();
    set_panda_genes(&mut level, id, "aggressive", "normal");
    assert_eq!(level.mob_panda_state(id).unwrap().0, 6);
    assert!(level.hurt(id, Some(1), DamageKind::Melee, 1.));
    tick_until_target(&mut level, id, 1).await;
    tick_until_goal(&mut level, id, MobGoal::MeleeChase).await;
}

#[tokio::test]
async fn a6_panda_personality_actions() {
    use zcraft::nbt::NbtTag;
    // Lazy panda sits with bamboo and eventually finishes eating.
    let (mut level, _rx) = a4_scene_with_seed(0).await;
    level.set_entity_transform(1, Vec3::new(40., 80., 8.5), None, None, true);
    let id = level.spawn_mob(panda(), Vec3::new(8.5, 80., 8.5)).unwrap();
    set_panda_genes(&mut level, id, "lazy", "normal");
    assert!(level.set_mob_main_hand(id, ItemStack::from_name("minecraft:bamboo", 1).unwrap()));
    tick_until_goal(&mut level, id, MobGoal::PandaSit).await;
    assert_ne!(level.mob_panda_state(id).unwrap().2 & 8, 0);
    for _ in 0..3000 {
        level.tick().await;
        if level.mob_panda_state(id).unwrap().2 & 8 == 0 {
            break;
        }
    }
    assert_eq!(level.mob_panda_state(id).unwrap().2 & 8, 0);
    // Interacting with bamboo feeds or seats the panda.
    let (mut level, h, _rx) = a4_scene_handle().await;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    level.set_entity_transform(1, Vec3::new(10.5, 80., 8.5), None, None, true);
    level.set_entity_transform(1, Vec3::new(10.5, 80., 8.5), None, None, true);
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:bamboo", 4).unwrap())
        })
        .unwrap();
    let id = level.spawn_mob(panda(), Vec3::new(8.5, 80., 8.5)).unwrap();
    set_panda_genes(&mut level, id, "lazy", "normal");
    for _ in 0..2 {
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
        level.tick().await;
    }
    assert_ne!(level.mob_panda_state(id).unwrap().2 & 8, 0);
    assert_eq!(
        level.with_player(1, |p| p.inventory.get(36).count).unwrap(),
        2
    );
    // Lazy panda lies on back.
    let (mut level, _rx) = a4_scene().await;
    let id = level.spawn_mob(panda(), Vec3::new(8.5, 80., 8.5)).unwrap();
    set_panda_genes(&mut level, id, "lazy", "normal");
    for _ in 0..5000 {
        level.tick().await;
        if level.mob_panda_state(id).unwrap().2 & 16 != 0 {
            break;
        }
    }
    assert_ne!(level.mob_panda_state(id).unwrap().2 & 16, 0);
    // Weak baby sneezes and clears the flag after 20 ticks.
    let (mut level, _rx) = a4_scene().await;
    let id = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            panda(),
            Vec3::new(8.5, 80., 8.5),
        )
        .unwrap();
    set_panda_genes(&mut level, id, "weak", "weak");
    for _ in 0..5000 {
        level.tick().await;
        if level.mob_panda_state(id).unwrap().2 & 2 != 0 {
            break;
        }
    }
    assert_ne!(level.mob_panda_state(id).unwrap().2 & 2, 0);
    for _ in 0..25 {
        level.tick().await;
    }
    assert_eq!(level.mob_panda_state(id).unwrap().2 & 2, 0);
    // Playful panda rolls and finishes after 32 steps.
    let (mut level, _rx) = a4_scene().await;
    let id = level.spawn_mob(panda(), Vec3::new(8.5, 80., 8.5)).unwrap();
    set_panda_genes(&mut level, id, "playful", "normal");
    for _ in 0..1000 {
        level.tick().await;
        if level.mob_panda_state(id).unwrap().2 & 4 != 0 {
            break;
        }
    }
    assert_ne!(level.mob_panda_state(id).unwrap().2 & 4, 0);
    for _ in 0..40 {
        level.tick().await;
    }
    assert_eq!(level.mob_panda_state(id).unwrap().2 & 4, 0);
    // FollowParent.
    let (mut level, _rx) = a4_scene().await;
    let baby = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            panda(),
            Vec3::new(8.5, 80., 8.5),
        )
        .unwrap();
    let parent = level.spawn_mob(panda(), Vec3::new(12.5, 80., 8.5)).unwrap();
    level.set_mob_no_ai(parent, true);
    tick_until_goal(&mut level, baby, MobGoal::FollowParent).await;
    // Gene roundtrip.
    set_panda_genes(&mut level, baby, "lazy", "weak");
    let tag = level.entity_to_nbt(baby).unwrap();
    assert_eq!(tag.get_string("MainGene"), Some("lazy"));
    assert_eq!(tag.get_string("HiddenGene"), Some("weak"));
    let _ = NbtTag::Int(0);
}

#[tokio::test]
async fn a6_panda_uncovered_behaviors() {
    use zcraft::nbt::NbtTag;
    use zcraft::protocol::PacketReader;
    use zcraft::world::noise::LegacyRandomSource;
    // Breeding without bamboo sets the unhappy counter and plays cant_breed at 29.
    let (mut level, mut rx) = a4_scene().await;
    level.set_entity_transform(1, Vec3::new(20.5, 80., 8.5), None, None, true);
    let a = level.spawn_mob(panda(), Vec3::new(8.5, 80., 8.5)).unwrap();
    let b = level.spawn_mob(panda(), Vec3::new(10.5, 80., 8.5)).unwrap();
    for other in [a, b] {
        let mut tag = level.entity_to_nbt(other).unwrap();
        tag.insert("InLove", NbtTag::Int(600));
        level.remove_entity(other);
        assert!(level.spawn_entity_from_nbt(other, &tag));
    }
    for _ in 0..300 {
        level.tick().await;
        if level.mob_panda_counters(a).unwrap().0 > 0 {
            break;
        }
    }
    assert!(level.mob_panda_counters(a).unwrap().0 > 0);
    assert!(!level.mob_is_goal_running(a, MobGoal::Breed));
    let event = zcraft::core::GameplayTables::global()
        .sound_event_id("minecraft:entity.panda.cant_breed")
        .unwrap();
    let mut heard = false;
    for _ in 0..40 {
        level.tick().await;
        if drain(&mut rx).iter().any(|p| {
            p.id == ids::PLAY_CB_SOUND
                && PacketReader::new(&p.body).read_varint().ok() == Some(event as i32 + 1)
        }) {
            heard = true;
            break;
        }
    }
    assert!(heard);
    // Adult panda picks up bamboo from the ground into its main hand.
    let (mut level, _rx) = a4_scene().await;
    level.set_entity_transform(1, Vec3::new(20.5, 80., 8.5), None, None, true);
    let id = level.spawn_mob(panda(), Vec3::new(8.5, 80., 8.5)).unwrap();
    set_panda_genes(&mut level, id, "normal", "normal");
    let bamboo = ItemStack::from_name("minecraft:bamboo", 2).unwrap();
    level
        .spawn_item_entity_in(
            zcraft::world::DIM_OVERWORLD,
            bamboo.clone(),
            Vec3::new(8.5, 80., 8.5),
            0,
        )
        .unwrap();
    for _ in 0..50 {
        level.tick().await;
        if level
            .mob_panda_hand(id)
            .is_some_and(|h| h.item_id == bamboo.item_id)
        {
            break;
        }
    }
    assert!(
        level
            .mob_panda_hand(id)
            .is_some_and(|h| h.item_id == bamboo.item_id && h.count == 1)
    );
    assert_eq!(
        level.count_item_entities(|item| item.stack.item_id == bamboo.item_id),
        1
    );
    // Worried pandas play the worried ambient cue.
    let (mut level, mut rx) = a4_scene().await;
    level.set_entity_transform(1, Vec3::new(20.5, 80., 8.5), None, None, true);
    let id = level.spawn_mob(panda(), Vec3::new(8.5, 80., 8.5)).unwrap();
    set_panda_genes(&mut level, id, "worried", "normal");
    let worried = zcraft::core::GameplayTables::global()
        .sound_event_id("minecraft:entity.panda.worried_ambient")
        .unwrap();
    let mut heard = false;
    for _ in 0..300 {
        level.tick().await;
        if drain(&mut rx).iter().any(|p| {
            p.id == ids::PLAY_CB_SOUND
                && PacketReader::new(&p.body).read_varint().ok() == Some(worried as i32 + 1)
        }) {
            heard = true;
            break;
        }
    }
    assert!(heard);
    // Sneeze completion drops the 1/700 slime ball and makes nearby adults jump.
    let (mut level, _rx) = a4_scene().await;
    level.set_entity_transform(1, Vec3::new(20.5, 80., 8.5), None, None, true);
    let adult = level.spawn_mob(panda(), Vec3::new(9.5, 80., 8.5)).unwrap();
    let baby = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            panda(),
            Vec3::new(8.5, 80., 8.5),
        )
        .unwrap();
    set_panda_genes(&mut level, adult, "normal", "normal");
    set_panda_genes(&mut level, baby, "weak", "weak");
    level.set_mob_no_ai(baby, true);
    assert!(level.trigger_panda_sneeze(baby));
    for _ in 0..20 {
        level.tick().await;
    }
    assert_eq!(level.mob_panda_counters(baby).unwrap().1, 20);
    let before = level.entity_position(adult).unwrap().y;
    level.tick().await;
    for _ in 0..6 {
        level.tick().await;
    }
    assert!(level.entity_position(adult).unwrap().y > before + 0.05);
    let gift_seed = (0..100_000)
        .find(|seed| LegacyRandomSource::new(*seed).next_u32_bounded(700) == 0)
        .unwrap();
    let no_gift_seed = (0..100_000)
        .find(|seed| LegacyRandomSource::new(*seed).next_u32_bounded(700) != 0)
        .unwrap();
    level.set_ai_random_seed(no_gift_seed);
    assert!(
        level
            .panda_sneeze_gift(zcraft::world::DIM_OVERWORLD, Vec3::new(14.5, 80., 14.5))
            .is_none()
    );
    level.set_ai_random_seed(gift_seed);
    assert!(
        level
            .panda_sneeze_gift(zcraft::world::DIM_OVERWORLD, Vec3::new(14.5, 80., 14.5))
            .is_some()
    );
    assert_eq!(
        level.count_item_entities(|item| {
            zcraft::core::GameRegistries::global()
                .items
                .get_key_by_id(item.stack.item_id)
                .is_some_and(|k| k.to_string() == "minecraft:slime_ball")
        }),
        1
    );
    // Lazy pandas move noticeably slower than normal ones toward tempting bamboo.
    let (mut level, _rx) = a4_scene().await;
    level.set_entity_transform(1, Vec3::new(16.5, 80., 10.5), None, None, true);
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:bamboo", 16).unwrap())
        })
        .unwrap();
    let normal = level.spawn_mob(panda(), Vec3::new(9.5, 80., 8.5)).unwrap();
    let lazy = level.spawn_mob(panda(), Vec3::new(9.5, 80., 12.5)).unwrap();
    set_panda_genes(&mut level, normal, "normal", "normal");
    set_panda_genes(&mut level, lazy, "lazy", "normal");
    tick_until_goal(&mut level, normal, MobGoal::TemptFood).await;
    tick_until_goal(&mut level, lazy, MobGoal::TemptFood).await;
    let (n0, l0) = (
        level.entity_position(normal).unwrap(),
        level.entity_position(lazy).unwrap(),
    );
    for _ in 0..30 {
        level.tick().await;
    }
    let nd = level
        .entity_position(normal)
        .unwrap()
        .distance_squared(n0)
        .sqrt();
    let ld = level
        .entity_position(lazy)
        .unwrap()
        .distance_squared(l0)
        .sqrt();
    assert!(nd > ld * 1.4, "normal {nd} lazy {ld}");
}

#[tokio::test]
async fn a6_panda_matches_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a6_panda.json"), &["--panda"]);
    let (mut level, _rx) = a4_scene().await;
    level.set_entity_transform(1, Vec3::new(40., 80., 8.5), None, None, true);
    let mut ids = Vec::new();
    for frame in &frames {
        let x = frame["position"][0].as_f64().unwrap();
        let id = level.spawn_mob(panda(), Vec3::new(x, 80., 4.5)).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert(
            "MainGene",
            NbtTag::String(frame["main"].as_str().unwrap().to_owned()),
        );
        tag.insert(
            "HiddenGene",
            NbtTag::String(frame["hidden"].as_str().unwrap().to_owned()),
        );
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        level.set_mob_no_ai(id, true);
        ids.push(id);
    }
    for _ in 0..100 {
        level.tick().await;
    }
    for (id, frame) in ids.into_iter().zip(&frames) {
        let pos = level.entity_position(id).unwrap();
        assert_eq!(frame["position"], serde_json::json!([pos.x, pos.y, pos.z]));
        let tag = level.entity_to_nbt(id).unwrap();
        assert_eq!(frame["main"].as_str(), tag.get_string("MainGene"));
        assert_eq!(frame["hidden"].as_str(), tag.get_string("HiddenGene"));
    }
}

fn strider() -> MobKind {
    MobKind::by_name("minecraft:strider").unwrap()
}

async fn strider_pool(level: &mut ServerLevel) {
    let regs = GameRegistries::global();
    let lava = regs.block_state_id("minecraft:lava").unwrap();
    let dirt = regs.block_state_id("minecraft:dirt").unwrap();
    let chunk = level
        .chunks
        .get_or_load_chunk(ChunkPos::new(0, 0))
        .await
        .unwrap();
    let mut floor = chunk.write().unwrap();
    for x in 3..=11 {
        for z in 3..=11 {
            floor.set_block(x, 78, z, dirt);
            if (4..=10).contains(&x) && (4..=10).contains(&z) {
                floor.set_block(x, 79, z, lava);
            }
        }
    }
}

#[tokio::test]
async fn a6_strider_matches_dedicated_paper() {
    let frames = paper_ai_frames(include_str!("fixtures/ai/a6_strider.json"), &["--strider"]);
    let (mut level, _rx) = a4_scene().await;
    strider_pool(&mut level).await;
    let hot = level
        .spawn_mob(strider(), Vec3::new(7.5, 80., 7.5))
        .unwrap();
    let cold = level
        .spawn_mob(strider(), Vec3::new(28.5, 80., 4.5))
        .unwrap();
    for _ in 0..12 {
        level.tick().await;
    }
    for (id, key) in [(hot, "hot_speed"), (cold, "cold_speed")] {
        assert!(
            (level.strider_movement_speed(id).unwrap() - frames[0][key].as_f64().unwrap()).abs()
                < 1e-6,
            "{key}"
        );
    }
    assert_eq!(
        level.entity_position(hot).unwrap().y,
        frames[0]["surface"].as_f64().unwrap()
    );
    assert!(!level.mob_is_goal_running(hot, MobGoal::GoToLava));
    let shore = level
        .spawn_mob(strider(), Vec3::new(14.5, 80., 7.5))
        .unwrap();
    for _ in 0..40 {
        level.tick().await;
    }
    let start = level.entity_position(shore).unwrap().x;
    for _ in 0..40 {
        level.tick().await;
    }
    let distance = start - level.entity_position(shore).unwrap().x;
    assert!(
        (distance - frames[0]["walk_distance_40_80"].as_f64().unwrap()).abs() < 0.001,
        "walked {distance}"
    );
    for _ in 0..160 {
        level.tick().await;
    }
    let returned = level.entity_position(shore).unwrap().y
        == frames[0]["surface"].as_f64().unwrap()
        && level.strider_movement_speed(shore) == level.strider_movement_speed(hot);
    assert_eq!(Some(returned), frames[0]["returned_to_lava"].as_bool());
}

#[tokio::test]
async fn a6_strider_lava() {
    let (mut level, _rx) = a4_scene().await;
    strider_pool(&mut level).await;
    let id = level
        .spawn_mob(strider(), Vec3::new(14.5, 80., 7.5))
        .unwrap();
    tick_until_goal(&mut level, id, MobGoal::GoToLava).await;
    for _ in 0..240 {
        level.tick().await;
        if level.strider_movement_speed(id) == Some(0.175)
            && !level.mob_is_goal_running(id, MobGoal::GoToLava)
        {
            break;
        }
    }
    assert_eq!(
        level.strider_movement_speed(id),
        Some(0.175),
        "{:?}",
        level.entity_position(id)
    );
    assert!(!level.mob_is_goal_running(id, MobGoal::GoToLava));
    // Water is harmful even though lava is safe.
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    level.set_world_block(BlockPos::new(14, 80, 7), water).await;
    level.set_entity_transform(id, Vec3::new(14.5, 80., 7.5), None, None, true);
    let hp = level.entity_health(id).unwrap();
    level.tick().await;
    assert_eq!(level.entity_health(id), Some(hp - 1.));
}
#[tokio::test]
async fn a6_strider_goals() {
    let pos = Vec3::new(8.5, 80., 8.5);
    let (mut level, _rx) = a4_scene().await;
    let id = level.spawn_mob(strider(), pos).unwrap();
    level
        .with_player_mut(1, |p| {
            p.inventory.set(
                36,
                ItemStack::from_name("minecraft:warped_fungus_on_a_stick", 1).unwrap(),
            )
        })
        .unwrap();
    tick_until_goal(&mut level, id, MobGoal::TemptFood).await;
    level
        .with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()))
        .unwrap();
    assert!(level.hurt(id, Some(1), DamageKind::Melee, 1.));
    tick_until_goal(&mut level, id, MobGoal::Panic).await;
    let (mut level, _rx) = a4_scene().await;
    let baby = level
        .spawn_baby_mob(zcraft::world::DIM_OVERWORLD, strider(), pos)
        .unwrap();
    let parent = level
        .spawn_mob(strider(), Vec3::new(13., 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(parent, true);
    tick_until_goal(&mut level, baby, MobGoal::FollowParent).await;

    for goal in [
        MobGoal::LookAtPlayer,
        MobGoal::LookAtStrider,
        MobGoal::RandomLookAround,
        MobGoal::RandomStroll,
    ] {
        let (mut level, _rx) = a4_scene().await;
        let id = level.spawn_mob(strider(), pos).unwrap();
        if goal != MobGoal::RandomStroll {
            level.remove_mob_goal(id, MobGoal::RandomStroll);
        }
        if goal == MobGoal::LookAtStrider {
            level.set_entity_transform(1, Vec3::new(21., 80., 8.), None, None, true);
            let other = level
                .spawn_mob(strider(), Vec3::new(11., 80., 8.5))
                .unwrap();
            level.set_mob_no_ai(other, true);
        }
        for _ in 0..1200 {
            level.tick().await;
            if level.mob_is_goal_running(id, goal) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(id, goal), "{goal:?}");
    }
    let (mut level, h, _rx) = a4_scene_handle().await;
    level
        .with_player_mut(1, |p| {
            p.inventory.set(
                36,
                ItemStack::from_name("minecraft:warped_fungus", 2).unwrap(),
            )
        })
        .unwrap();
    let a = level.spawn_mob(strider(), Vec3::new(13., 80., 9.)).unwrap();
    let b = level.spawn_mob(strider(), Vec3::new(15., 80., 9.)).unwrap();
    for target_id in [a, b] {
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id,
            hand: 0,
        });
    }
    tick_until_goal(&mut level, a, MobGoal::Breed).await;
    for _ in 0..100 {
        level.tick().await;
    }
    assert!(
        level
            .find_mobs_by_kind(strider())
            .into_iter()
            .any(|r| level.mob_is_baby(r) == Some(true))
    );
}

#[tokio::test]
async fn a6_strider_saddle_steering_and_boost() {
    let (mut level, h, _rx) = a4_scene_handle().await;
    let baby = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            strider(),
            Vec3::new(13., 80., 9.),
        )
        .unwrap();
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:saddle", 1).unwrap())
        })
        .unwrap();
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: baby,
        hand: 0,
    });
    level.tick().await;
    assert!(
        level
            .entity_to_nbt(baby)
            .unwrap()
            .get_compound("equipment")
            .and_then(|e| e.get_compound("saddle"))
            .is_none()
    );
    level.remove_entity(baby);
    let id = level.spawn_mob(strider(), Vec3::new(13., 80., 9.)).unwrap();
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory
                .set(36, ItemStack::from_name("minecraft:saddle", 1).unwrap());
        })
        .unwrap();
    let interact = || {
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        })
    };
    interact();
    level.tick().await;
    assert!(
        level
            .with_player(1, |p| p.inventory.get(36).is_empty())
            .unwrap()
    );
    let tag = level.entity_to_nbt(id).unwrap();
    assert_eq!(
        tag.get_compound("equipment")
            .unwrap()
            .get_compound("saddle")
            .unwrap()
            .get_string("id"),
        Some("minecraft:saddle")
    );
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    interact();
    level.tick().await;
    assert_eq!(
        level.with_player(1, |p| p.riding_vehicle_id),
        Some(Some(id))
    );
    level
        .with_player_mut(1, |p| {
            p.inventory.set(
                36,
                ItemStack::from_name("minecraft:warped_fungus_on_a_stick", 1).unwrap(),
            )
        })
        .unwrap();
    let start = level.entity_position(id).unwrap();
    for sequence in 1..=2 {
        h.send(LevelAction::PlayerUseItem {
            entity_id: 1,
            hand: 0,
            sequence,
            y_rot: 0.,
            x_rot: 0.,
        });
        level.tick().await;
    }
    assert_eq!(
        level.with_player(1, |p| p.inventory.get(36).components().damage),
        Some(Some(1))
    );
    for _ in 0..10 {
        level.tick().await;
    }
    assert!(level.entity_position(id).unwrap().distance_squared(start) > 0.01);
    assert!(!level.mob_is_goal_running(id, MobGoal::TemptFood));
}

fn fox() -> MobKind {
    MobKind::by_name("minecraft:fox").unwrap()
}

#[tokio::test]
async fn a6_fox_matches_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a6_fox.json"), &["--fox"]);
    let (mut level, _rx) = a4_scene().await;
    let mut ids = Vec::new();
    for x in [4.5, 25.5, 27.5] {
        let id = level.spawn_mob(fox(), Vec3::new(x, 80., 4.5)).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert("Type", NbtTag::String("snow".into()));
        if ids.is_empty() {
            tag.insert("Sleeping", NbtTag::Byte(1));
            tag.insert(
                "Trusted",
                NbtTag::List(
                    (0..3)
                        .map(|i| NbtTag::IntArray((1..=4).map(|n| n + i * 4).collect()))
                        .collect(),
                ),
            );
        } else {
            tag.insert("InLove", NbtTag::Int(600));
        }
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        if ids.is_empty() {
            level.set_mob_no_ai(id, true);
        }
        ids.push(id);
    }
    for _ in 0..100 {
        level.tick().await;
    }
    let saved = level.entity_to_nbt(ids[0]).unwrap();
    let child = level
        .find_mobs_by_kind(fox())
        .into_iter()
        .find(|id| level.mob_is_baby(*id) == Some(true))
        .unwrap();
    let trusted: Vec<_> = saved
        .get_list("Trusted")
        .unwrap()
        .iter()
        .map(|v| match v {
            NbtTag::IntArray(n) => n,
            _ => panic!(),
        })
        .collect();
    level.day_time = 6000;
    let dirt = GameRegistries::global()
        .block_state_id("minecraft:dirt")
        .unwrap();
    for x in 7..=9 {
        for y in 80..=82 {
            for z in 7..=9 {
                if (x, y, z) != (8, 81, 8) {
                    level.set_world_block(BlockPos::new(x, y, z), dirt).await;
                }
            }
        }
    }
    let sheltered = level.spawn_mob(fox(), Vec3::new(8.5, 81., 8.5)).unwrap();
    for _ in 0..200 {
        level.tick().await;
    }
    let dark = level.entity_to_nbt(sheltered).unwrap().get_byte("Sleeping") == Some(1);
    level
        .set_world_block(
            BlockPos::new(8, 82, 8),
            GameRegistries::global()
                .block_state_id("minecraft:glowstone")
                .unwrap(),
        )
        .await;
    for _ in 0..200 {
        level.tick().await;
    }
    let asleep = level.entity_to_nbt(sheltered).unwrap().get_byte("Sleeping") == Some(1);
    let chicken = level
        .spawn_mob(MobKind::Chicken, Vec3::new(11.5, 81., 8.5))
        .unwrap();
    level.set_mob_no_ai(chicken, true);
    for _ in 0..10 {
        level.tick().await;
    }
    assert_eq!(
        frames[0],
        serde_json::json!({
            "sleeps_in_dark_dirt_cell":dark,"sleeps_under_cover":asleep,
            "wakes_near_chicken":level.entity_to_nbt(sheltered).unwrap().get_byte("Sleeping")==Some(0),
            "variant":saved.get_string("Type"),
            "sleeping":saved.get_byte("Sleeping")==Some(1),
            "trusted":trusted,
            "child_variant":level.entity_to_nbt(child).unwrap().get_string("Type"),
            "parent_on_cooldown":level.entity_to_nbt(ids[1]).unwrap().get_int("Age").unwrap()>0
        })
    );
}

#[tokio::test]
async fn a6_fox_breeding_and_trust() {
    use zcraft::entity::ai::AvoidSpecies;
    use zcraft::nbt::NbtTag;
    use zcraft::protocol::entity_data::{EntityDataValue, decode_set_entity_data};
    for second in [1, 2] {
        let (mut level, h, mut rx) = a4_scene_handle().await;
        let _other = join(&mut level, &h, 2, "Feeder").await;
        level.set_entity_transform(2, Vec3::new(14., 80., 10.), None, None, true);
        let a = level.spawn_mob(fox(), Vec3::new(13., 80., 9.)).unwrap();
        let b = level.spawn_mob(fox(), Vec3::new(15., 80., 9.)).unwrap();
        let mut causes = Vec::new();
        for (player, target_id, item) in [
            (1, a, "minecraft:sweet_berries"),
            (second, b, "minecraft:glow_berries"),
        ] {
            level
                .with_player_mut(player, |p| {
                    p.game_mode = GameMode::Creative;
                    p.inventory.set(36, ItemStack::from_name(item, 1).unwrap());
                })
                .unwrap();
            h.send(LevelAction::PlayerInteract {
                entity_id: player,
                target_id,
                hand: 0,
            });
            level.tick().await;
            let tag = level.entity_to_nbt(target_id).unwrap();
            let cause = tag.get("LoveCause").unwrap().clone();
            if !causes.contains(&cause) {
                causes.push(cause);
            }
            assert_eq!(tag.get_list("Trusted"), Some([].as_slice()));
            level.remove_entity(target_id);
            assert!(level.spawn_entity_from_nbt(target_id, &tag));
        }
        tick_until_goal(&mut level, a, MobGoal::Breed).await;
        for _ in 0..80 {
            level.tick().await;
        }
        let child = level
            .find_mobs_by_kind(fox())
            .into_iter()
            .find(|id| level.mob_is_baby(*id) == Some(true))
            .unwrap();
        let tag = level.entity_to_nbt(child).unwrap();
        let trusted = tag.get_list("Trusted").unwrap();
        let entries = drain(&mut rx)
            .into_iter()
            .filter(|p| p.id == ids::PLAY_CB_SET_ENTITY_DATA)
            .filter_map(|p| decode_set_entity_data(&p.body).ok())
            .find(|(id, fields)| {
                *id == child
                    && fields.iter().any(|(slot, v)| {
                        *slot == 20 && matches!(v, EntityDataValue::OptionalLivingEntity(Some(_)))
                    })
            })
            .unwrap()
            .1;
        for player in 1..=second {
            assert!(entries.iter().any(|(slot, v)| matches!(slot, 20 | 21)
                && *v == EntityDataValue::OptionalLivingEntity(level.entity_uuid(player))));
        }
        if second == 1 {
            assert!(entries.contains(&(21, EntityDataValue::OptionalLivingEntity(None))));
        }

        assert_eq!(trusted.len(), second as usize);
        assert!(
            causes
                .iter()
                .all(|uuid| matches!(uuid, NbtTag::IntArray(_)) && trusted.contains(uuid))
        );
        level.remove_entity(child);
        assert!(level.spawn_entity_from_nbt(child, &tag));
        for (id, x) in [(a, 9.), (b, 10.)] {
            level.set_mob_no_ai(id, true);
            level.set_entity_transform(id, Vec3::new(x, 80., 9.), None, None, true);
        }
        level.set_entity_transform(child, Vec3::new(14., 80., 9.), None, None, true);
        level
            .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
            .unwrap();
        tick_until_goal(&mut level, child, MobGoal::FollowParent).await;
        for _ in 0..40 {
            level.tick().await;
            assert!(!level.mob_is_goal_running(child, MobGoal::AvoidEntity(AvoidSpecies::Player)));
        }
    }
}

#[tokio::test]
async fn a6_fox_avoidance() {
    use zcraft::entity::ai::AvoidSpecies;
    for species in [
        AvoidSpecies::Player,
        AvoidSpecies::Wolf,
        AvoidSpecies::PolarBear,
    ] {
        let (mut level, _rx) = a4_scene().await;
        let id = level.spawn_mob(fox(), Vec3::new(8.5, 80., 8.5)).unwrap();
        level.remove_mob_goal(id, MobGoal::RandomStroll);
        let pos = Vec3::new(11., 80., 8.5);
        let threat = if species == AvoidSpecies::Player {
            level.set_entity_transform(1, pos, None, None, true);
            level
                .with_player_mut(1, |p| {
                    p.game_mode = GameMode::Survival;
                    p.sneaking = true;
                })
                .unwrap();
            1
        } else {
            let other = level
                .spawn_mob(
                    if species == AvoidSpecies::Wolf {
                        MobKind::Wolf
                    } else {
                        polar_bear()
                    },
                    pos,
                )
                .unwrap();
            level.set_mob_no_ai(other, true);
            if species == AvoidSpecies::Wolf {
                level.set_mob_owner_uuid(other, level.entity_uuid(1));
            }
            other
        };
        let goal = MobGoal::AvoidEntity(species);
        if species != AvoidSpecies::PolarBear {
            for _ in 0..40 {
                level.tick().await;
                assert!(!level.mob_is_goal_running(id, goal));
            }
            if species == AvoidSpecies::Wolf {
                level.set_mob_owner_uuid(threat, None);
            } else {
                level.with_player_mut(1, |p| p.sneaking = false).unwrap();
            }
        }
        for _ in 0..300 {
            level.tick().await;
            if level.mob_is_goal_running(id, goal) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(id, goal), "{species:?}");
    }
}

#[tokio::test]
async fn a6_fox_sleep() {
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 6000;
    let pos = Vec3::new(8.5, 80., 8.5);
    let id = level.spawn_mob(fox(), pos).unwrap();
    level.remove_mob_goal(id, MobGoal::RandomStroll);
    level.remove_mob_goal(id, MobGoal::LookAtPlayer);
    let roof = GameRegistries::global()
        .block_state_id("minecraft:glowstone")
        .unwrap();
    level.set_world_block(BlockPos::new(8, 82, 8), roof).await;
    for _ in 0..450 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::FoxSleep) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(id, MobGoal::FoxSleep));
    assert_eq!(
        level.entity_to_nbt(id).unwrap().get_byte("Sleeping"),
        Some(1)
    );
    let chicken = level
        .spawn_mob(MobKind::Chicken, Vec3::new(11., 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(chicken, true);
    for _ in 0..5 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(id, MobGoal::FoxSleep));
    assert_eq!(
        level.entity_to_nbt(id).unwrap().get_byte("Sleeping"),
        Some(0)
    );
    level.remove_entity(chicken);
    for _ in 0..450 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::FoxSleep) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(id, MobGoal::FoxSleep));
    assert!(level.remove_mob_goal(id, MobGoal::FoxSleep));
    assert_eq!(
        level.entity_to_nbt(id).unwrap().get_byte("Sleeping"),
        Some(0)
    );
    level.day_time = 18000;
    level.restore_mob_goals(id);
    for _ in 0..180 {
        level.tick().await;
        assert!(!level.mob_is_goal_running(id, MobGoal::FoxSleep));
    }
}

#[tokio::test]
async fn a6_fox_movement() {
    let (mut level, _rx) = a4_scene().await;
    let pos = Vec3::new(8.5, 80., 8.5);
    let id = level.spawn_mob(fox(), pos).unwrap();
    let cell = BlockPos::new(8, 80, 8);
    for (block, goal) in [
        ("minecraft:water", MobGoal::Float),
        ("minecraft:powder_snow", MobGoal::ClimbPowderSnow),
    ] {
        level
            .set_world_block(
                cell,
                GameRegistries::global().block_state_id(block).unwrap(),
            )
            .await;
        level.set_entity_transform(id, pos, None, None, true);
        tick_until_goal(&mut level, id, goal).await;
    }
    level.set_world_block(cell, 0).await;
    level.set_entity_transform(id, pos, None, None, true);
    assert!(level.hurt(id, Some(1), DamageKind::Melee, 1.));
    tick_until_goal(&mut level, id, MobGoal::Panic).await;
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 18000;
    level.set_entity_transform(1, Vec3::new(26.5, 80., 8.5), None, None, true);
    let id = level.spawn_mob(fox(), pos).unwrap();
    for goal in [MobGoal::LookAtPlayer, MobGoal::RandomStroll] {
        for _ in 0..1200 {
            level.tick().await;
            if level.mob_is_goal_running(id, goal) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(id, goal), "{goal:?}");
    }
}

fn a6_kind(name: &str) -> MobKind {
    MobKind::by_name(name).unwrap()
}

#[tokio::test]
async fn a6_equines_matches_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a6_equines.json"), &["--equines"]);
    let (mut level, _rx) = a4_scene().await;
    let mut ids = std::collections::HashMap::new();
    for (kind, x, z, temper, love) in [
        ("horse", 4.5, 4.5, 65, true),
        ("donkey", 6.5, 4.5, 0, true),
        ("llama", 28.5, 4.5, 0, true),
        ("llama", 30.5, 4.5, 0, true),
        ("trader_llama", 22.5, 20.5, 18, false),
        ("zombie_horse", 38.5, 4.5, 25, false),
        ("skeleton_horse", 40.5, 4.5, 0, false),
        ("rabbit", 3.5, 23.5, 0, true),
        ("rabbit", 5.5, 23.5, 0, true),
        ("polar_bear", 36.5, 23.5, 0, false),
        ("fox", 37.5, 23.5, 0, false),
    ] {
        let id = level
            .spawn_mob(a6_kind(kind), Vec3::new(x, 80., z))
            .unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        if kind == "skeleton_horse" {
            tag.insert("SkeletonTrap", NbtTag::Byte(1));
            tag.insert("SkeletonTrapTime", NbtTag::Int(123));
        } else if !matches!(kind, "fox" | "rabbit" | "polar_bear") {
            tag.insert("Tame", NbtTag::Byte(1));
            tag.insert("Temper", NbtTag::Int(temper));
        }
        if love {
            tag.insert("InLove", NbtTag::Int(600));
        }
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        if kind == "fox" {
            level.set_mob_no_ai(id, true);
        }
        ids.insert(kind, id);
    }
    for _ in 0..100 {
        level.tick().await;
    }
    let mut actual = serde_json::json!({});
    for k in ["horse", "trader_llama", "zombie_horse", "skeleton_horse"] {
        actual[k] = level
            .entity_to_nbt(ids[k])
            .unwrap()
            .get_int(if k == "skeleton_horse" {
                "SkeletonTrapTime"
            } else {
                "Temper"
            })
            .unwrap()
            .into();
    }
    for k in ["mule", "rabbit", "llama"] {
        actual[k] = level
            .find_mobs_by_kind(a6_kind(k))
            .iter()
            .any(|&id| level.mob_is_baby(id) == Some(true))
            .into();
    }
    actual["donkey"] = (level
        .entity_to_nbt(ids["donkey"])
        .unwrap()
        .get_int("Age")
        .unwrap()
        > 0)
    .into();
    actual["polar_bear"] = level
        .entity_health(ids["fox"])
        .is_none_or(|h| h <= 0.)
        .into();
    assert_eq!(actual, frames[0]);
}

#[tokio::test]
async fn a6_equine_taming_riding_and_trap() {
    use zcraft::nbt::NbtTag;
    let (mut level, h, _rx) = a4_scene_handle().await;
    let pos = Vec3::new(13., 80., 9.);
    let id = level.spawn_mob(a6_kind("horse"), pos).unwrap();
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert("Temper", NbtTag::Int(99));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    let interact = || {
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        })
    };
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:wheat", 1).unwrap())
        })
        .unwrap();
    interact();
    level.tick().await;
    assert_eq!(
        level.entity_to_nbt(id).unwrap().get_int("Temper"),
        Some(100)
    );
    level
        .with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()))
        .unwrap();
    interact();
    level.tick().await;
    tick_until_goal(&mut level, id, MobGoal::RunWild).await;
    for _ in 0..600 {
        level.tick().await;
        if level.entity_to_nbt(id).unwrap().get_byte("Tame") == Some(1) {
            break;
        }
    }
    let tag = level.entity_to_nbt(id).unwrap();
    assert_eq!(tag.get_byte("Tame"), Some(1));
    assert!(tag.get("Owner").is_some());
    level.dismount_entity(1);
    level.set_entity_transform(id, pos, None, None, true);
    level.set_entity_transform(1, Vec3::new(14., 80., 10.), Some(0.), None, true);
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:saddle", 1).unwrap())
        })
        .unwrap();
    interact();
    level.tick().await;
    let tag = level.entity_to_nbt(id).unwrap();
    assert!(
        tag.get_compound("equipment")
            .unwrap()
            .get_compound("saddle")
            .is_some()
    );
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    interact();
    level.tick().await;
    h.send(LevelAction::PlayerInput {
        entity_id: 1,
        flags: 1,
    });
    h.send(LevelAction::PlayerCommandState {
        entity_id: 1,
        action: 3,
        data: 90,
    });
    for _ in 0..5 {
        level.tick().await;
    }
    let after = level.entity_transform(id).unwrap().position;
    assert!(after.z > pos.z && after.y > pos.y, "{after:?}");
    h.send(LevelAction::PlayerInput {
        entity_id: 1,
        flags: 32,
    });
    level.tick().await;
    assert_eq!(level.with_player(1, |p| p.riding_vehicle_id), Some(None));
    let (mut level, _rx) = a4_scene().await;
    let kind = a6_kind("skeleton_horse");
    let id = level.spawn_mob(kind, pos).unwrap();
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert("SkeletonTrap", NbtTag::Byte(1));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    for _ in 0..10 {
        level.tick().await;
    }
    assert_eq!(level.find_mobs_by_kind(kind).len(), 1);
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    for _ in 0..10 {
        level.tick().await;
    }
    assert_eq!(level.find_mobs_by_kind(kind).len(), 4);
    assert_eq!(level.find_mobs_by_kind(MobKind::Skeleton).len(), 4);
}

#[tokio::test]
async fn a6_equine_goals() {
    use zcraft::entity::ai::goals_for_mob;
    for k in [
        "horse",
        "donkey",
        "mule",
        "skeleton_horse",
        "zombie_horse",
        "llama",
        "trader_llama",
    ] {
        let (mut level, _rx) = a4_scene().await;
        let kind = a6_kind(k);
        let pos = Vec3::new(8.5, 80., 8.5);
        let id = level.spawn_mob(kind, pos).unwrap();
        let defs = goals_for_mob(kind);
        let llama = k.ends_with("llama");
        assert_eq!(
            defs.iter().filter(|&&g| g == MobGoal::Float).count(),
            usize::from(k != "skeleton_horse")
        );
        assert_eq!(
            defs.iter().filter(|&&g| g == MobGoal::TemptFood).count(),
            usize::from(k != "skeleton_horse")
        );
        assert_eq!(
            defs.iter().filter(|&&g| g == MobGoal::Panic).count(),
            usize::from(!k.ends_with("_horse"))
        );
        if k != "skeleton_horse" {
            level
                .with_player_mut(1, |p| {
                    p.inventory.set(
                        36,
                        ItemStack::from_name(
                            if llama {
                                "minecraft:hay_block"
                            } else if k == "zombie_horse" {
                                "minecraft:red_mushroom"
                            } else {
                                "minecraft:golden_carrot"
                            },
                            1,
                        )
                        .unwrap(),
                    )
                })
                .unwrap();
            tick_until_goal(&mut level, id, MobGoal::TemptFood).await;
            level
                .with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()))
                .unwrap();
            level
                .set_world_block(
                    pos.block_pos(),
                    GameRegistries::global()
                        .block_state_id("minecraft:water")
                        .unwrap(),
                )
                .await;
            level.set_entity_transform(id, pos, None, None, true);
            tick_until_goal(&mut level, id, MobGoal::Float).await;
            level.set_world_block(pos.block_pos(), 0).await;
        }
        level.set_entity_transform(id, pos, None, None, true);
        level.set_mob_no_ai(id, true);
        let baby = level
            .spawn_baby_mob(zcraft::world::DIM_OVERWORLD, kind, Vec3::new(4., 80., 8.5))
            .unwrap();
        tick_until_goal(&mut level, baby, MobGoal::FollowParent).await;
        if !k.ends_with("_horse") {
            assert!(level.hurt(baby, Some(1), DamageKind::Melee, 1.));
            tick_until_goal(
                &mut level,
                baby,
                if k == "trader_llama" {
                    MobGoal::TraderPanic
                } else {
                    MobGoal::Panic
                },
            )
            .await;
        }
    }
}

#[tokio::test]
async fn a6_equine_caravan_and_spit() {
    let (mut level, h, _rx) = a4_scene_handle().await;
    let head = level
        .spawn_mob(a6_kind("llama"), Vec3::new(13., 80., 9.))
        .unwrap();
    let tail = level
        .spawn_mob(a6_kind("trader_llama"), Vec3::new(6., 80., 9.))
        .unwrap();
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:lead", 1).unwrap())
        })
        .unwrap();
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: head,
        hand: 0,
    });
    tick_until_goal(&mut level, tail, MobGoal::Caravan).await;
    for _ in 0..15 {
        level.tick().await;
    }
    assert!(level.entity_transform(tail).unwrap().position.x > 6.);
    level.remove_entity(head);
    for _ in 0..8 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(tail, MobGoal::Caravan));
    for (llama, target) in [
        ("llama", MobKind::Wolf),
        ("trader_llama", MobKind::Zombie),
        ("trader_llama", a6_kind("pillager")),
    ] {
        let (mut level, _rx) = a4_scene().await;
        level.day_time = 18000;
        let id = level
            .spawn_mob(a6_kind(llama), Vec3::new(8., 80., 8.))
            .unwrap();
        let prey = level.spawn_mob(target, Vec3::new(11., 80., 8.)).unwrap();
        level.set_mob_no_ai(prey, true);
        let hp = level.entity_health(prey).unwrap();
        tick_until_target(&mut level, id, prey).await;
        tick_until_goal(&mut level, id, MobGoal::LlamaSpit).await;
        for _ in 0..55 {
            level.tick().await;
        }
        assert_eq!(level.entity_health(prey), Some(hp - 1.), "{target:?}");
    }
}

#[tokio::test]
async fn a6_fox_hunting() {
    for (name, x) in [("chicken", 16.), ("rabbit", 10.), ("cod", 10.)] {
        let (mut level, _rx) = a4_scene().await;
        level.day_time = 18000;
        let id = level.spawn_mob(fox(), Vec3::new(8., 80., 8.)).unwrap();
        let prey = level
            .spawn_mob(a6_kind(name), Vec3::new(x, 80., 8.))
            .unwrap();
        level.set_mob_no_ai(prey, true);
        let hp = level.entity_health(prey).unwrap();
        tick_until_target(&mut level, id, prey).await;
        let mut stalk = false;
        let mut pounce = false;
        let mut melee = false;
        for _ in 0..180 {
            level.tick().await;
            stalk |= level.mob_is_goal_running(id, MobGoal::StalkPrey);
            pounce |= level.mob_is_goal_running(id, MobGoal::FoxPounce);
            melee |= level.mob_is_goal_running(id, MobGoal::MeleeChase);
            if level.entity_health(prey).is_none_or(|h| h < hp) {
                break;
            }
        }
        assert!(
            level.entity_health(prey).is_none_or(|h| h < hp),
            "{name} {stalk} {pounce} {melee} {:?}",
            level.entity_transform(id)
        );
        if name == "chicken" {
            assert!(stalk && pounce);
        } else {
            assert!(melee);
        }
    }
}
#[tokio::test]
async fn a6_fox_foraging() {
    use zcraft::core::BlockStateTable;
    for item in [true, false] {
        let (mut level, _rx) = a4_scene().await;
        level.day_time = 18000;
        level.level_data.mob_griefing = true;
        let pos = Vec3::new(8.5, 80., 8.5);
        let id = level.spawn_mob(fox(), pos).unwrap();
        assert!(level.remove_mob_goal(id, MobGoal::RandomStroll));
        assert!(level.remove_mob_goal(id, MobGoal::Perch));
        let p = BlockPos::new(9, 80, 8);
        if item {
            level.spawn_item_entity_in(
                zcraft::world::DIM_OVERWORLD,
                ItemStack::from_name("minecraft:apple", 1).unwrap(),
                pos,
                0,
            );
        } else {
            let state = GameRegistries::global()
                .block_state_id("minecraft:sweet_berry_bush")
                .unwrap();
            level
                .set_world_block(
                    p,
                    BlockStateTable::global().with_property(state, "age", "3"),
                )
                .await;
        }
        let mut ran = false;
        for _ in 0..160 {
            level.tick().await;
            ran |= level.mob_is_goal_running(
                id,
                if item {
                    MobGoal::FoxItems
                } else {
                    MobGoal::FoxBerries
                },
            );
            let tag = level.entity_to_nbt(id).unwrap();
            if let Some(zcraft::nbt::NbtTag::Compound(hand)) =
                tag.get_list("HandItems").and_then(|v| v.first())
                && matches!(
                    hand.get_string("id"),
                    Some("minecraft:apple" | "minecraft:sweet_berries")
                )
            {
                break;
            }
        }
        assert!(ran, "{item}");
        if !item {
            assert_eq!(
                BlockStateTable::global().get_property(level.get_world_block(p).await, "age"),
                Some("1")
            );
        }
        let tag = level.entity_to_nbt(id).unwrap();
        let zcraft::nbt::NbtTag::Compound(hand) = &tag.get_list("HandItems").unwrap()[0] else {
            panic!()
        };
        assert_eq!(
            hand.get_string("id"),
            Some(if item {
                "minecraft:apple"
            } else {
                "minecraft:sweet_berries"
            })
        );
    }
}

#[tokio::test]
async fn a6_bee_matches_dedicated_paper() {
    use zcraft::core::BlockStateTable;
    use zcraft::nbt::NbtTag;
    use zcraft::world::block_entity::BlockEntity;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a6_bee.json"), &["--bees"]);
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 6000;
    let hive = BlockPos::new(8, 80, 8);
    let table = BlockStateTable::global();
    let block = GameRegistries::global()
        .block_state_id("minecraft:beehive")
        .unwrap();
    level
        .set_world_block(hive, table.with_property(block, "facing", "south"))
        .await;
    let kind = a6_kind("bee");
    let glass = GameRegistries::global()
        .block_state_id("minecraft:glass")
        .unwrap();
    for x in 10..=12 {
        for y in 79..=81 {
            for z in 7..=9 {
                if (x, y, z) != (11, 80, 8) {
                    level.set_world_block(BlockPos::new(x, y, z), glass).await;
                }
            }
        }
    }
    level
        .set_world_block(
            BlockPos::new(10, 80, 8),
            table.with_property(block, "facing", "east"),
        )
        .await;
    let mut bees = Vec::new();
    for n in 0..4 {
        let pos = if n == 1 {
            Vec3::new(11.5, 80., 8.5)
        } else if n < 2 {
            Vec3::new(8.5, 80., 9.5)
        } else {
            Vec3::new(28.5 + f64::from(n), 80., 8.5)
        };
        let id = level.spawn_mob(kind, pos).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        if n < 2 {
            tag.insert("HasNectar", NbtTag::Byte(1));
            tag.insert("hive_pos", NbtTag::IntArray(vec![8 + 2 * n, 80, 8]));
            tag.insert("CannotEnterHiveTicks", NbtTag::Int(n * 200));
        } else {
            tag.insert("InLove", NbtTag::Int(600));
        }
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        bees.push(id);
    }
    for _ in 0..100 {
        level.tick().await;
    }
    let saved = level.entity_to_nbt(bees[1]).unwrap();
    assert_eq!(level.entity_to_nbt(bees[0]).is_none(), frames[0]["entered"]);
    assert_eq!(saved.get_byte("HasNectar") == Some(1), frames[0]["nectar"]);
    let remaining = saved.get_int("CannotEnterHiveTicks").unwrap();
    assert_eq!(remaining, 100);
    assert_eq!(remaining, frames[0]["waiting"]);
    assert_eq!(
        level
            .find_mobs_by_kind(kind)
            .iter()
            .any(|&id| level.mob_is_baby(id) == Some(true)),
        frames[0]["child"]
    );
    let chunk = level
        .chunks
        .get_or_load_chunk(hive.chunk_pos())
        .await
        .unwrap();
    {
        let mut c = chunk.write().unwrap();
        let saved = c.block_entity(hive).unwrap().to_nbt(hive);
        let (_, mut restored) = BlockEntity::from_nbt(&saved).unwrap();
        let BlockEntity::Beehive { bees } = &mut restored else {
            panic!()
        };
        assert_eq!(bees.len(), 1);
        assert_eq!(bees[0].get_int("min_ticks_in_hive"), Some(2400));
        bees[0].insert("min_ticks_in_hive", NbtTag::Int(4));
        bees[0].insert("ticks_in_hive", NbtTag::Int(4));
        c.set_block_entity(hive, restored);
    }
    let exit = hive.offset(0, 0, 1);
    level
        .set_world_block(
            exit,
            GameRegistries::global()
                .block_state_id("minecraft:stone")
                .unwrap(),
        )
        .await;
    // First attempt on the second tick fails and resets only the exit timer to 2.
    for _ in 0..2 {
        level.tick().await;
    }
    assert_eq!(level.find_mobs_by_kind(kind).len(), 4);
    level.set_world_block(exit, 0).await;
    for _ in 0..3 {
        level.tick().await;
        assert_eq!(level.find_mobs_by_kind(kind).len(), 4);
    }
    {
        let c = chunk.read().unwrap();
        let saved = c.block_entity(hive).unwrap().to_nbt(hive);
        let (_, BlockEntity::Beehive { bees }) = BlockEntity::from_nbt(&saved).unwrap() else {
            panic!()
        };
        assert_eq!(bees[0].get_int("ticks_in_hive"), Some(9));
        assert_eq!(bees[0].get_int("zcraft:exit_counter"), None);
    }
    level.tick().await;
    assert_eq!(level.find_mobs_by_kind(kind).len(), 5);
    assert_eq!(
        table.get_property(level.get_world_block(hive).await, "honey_level"),
        Some("1")
    );
}

#[tokio::test]
async fn a6_bee_pollination_and_hive() {
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 6000;
    let flower = BlockPos::new(8, 80, 8);
    let hive = BlockPos::new(11, 80, 8);
    let regs = GameRegistries::global();
    level
        .set_world_block(flower, regs.block_state_id("minecraft:dandelion").unwrap())
        .await;
    level
        .set_world_block(hive, regs.block_state_id("minecraft:bee_nest").unwrap())
        .await;
    let id = level
        .spawn_mob(a6_kind("bee"), Vec3::new(8.5, 80.6, 8.5))
        .unwrap();
    tick_until_goal(&mut level, id, MobGoal::Pollinate).await;
    let mut nectar = false;
    let mut home = false;
    for _ in 0..700 {
        level.tick().await;
        let Some(tag) = level.entity_to_nbt(id) else {
            break;
        };
        nectar |= tag.get_byte("HasNectar") == Some(1);
        home |= level.mob_is_goal_running(id, MobGoal::GoToHive);
    }
    assert!(
        nectar && home && level.entity_to_nbt(id).is_none(),
        "{nectar} {home} {:?}",
        level.entity_to_nbt(id)
    );
}

#[tokio::test]
async fn a6_bee_sting() {
    let (mut level, _rx) = a4_scene().await;
    level.level_data.difficulty = 2;
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();
    let id = level
        .spawn_mob(a6_kind("bee"), Vec3::new(13.5, 81.5, 10.))
        .unwrap();
    assert!(level.hurt(id, Some(1), DamageKind::Melee, 1.));
    for _ in 0..20 {
        level.tick().await;
        if level.has_effect(1, "minecraft:poison") {
            break;
        }
    }
    assert!(level.has_effect(1, "minecraft:poison"));
    assert_eq!(level.mob_target(id), Some(None));
    let tag = level.entity_to_nbt(id).unwrap();
    assert_eq!(tag.get_byte("HasStung"), Some(1));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    // Keep the bee active in the observed chunks for the full post-sting countdown.
    level.remove_mob_goal(id, MobGoal::BeeWander);
    for _ in 0..1230 {
        level.tick().await;
        if level.entity_health(id).is_none_or(|h| h <= 0.) {
            return;
        }
    }
    panic!("stung bee survived");
}

#[tokio::test]
async fn a6_fox_and_trader_defense() {
    use zcraft::nbt::NbtTag;
    for trader in [false, true] {
        let (mut level, _rx) = a4_scene().await;
        level.day_time = 18000;
        let kind = if trader {
            a6_kind("trader_llama")
        } else {
            fox()
        };
        let protected = level
            .spawn_mob(
                if trader {
                    a6_kind("wandering_trader")
                } else {
                    MobKind::Cow
                },
                Vec3::new(10., 80., 8.),
            )
            .unwrap();
        level.set_mob_no_ai(protected, true);
        let uuid = level
            .entity_to_nbt(protected)
            .unwrap()
            .get("UUID")
            .unwrap()
            .clone();
        let id = level.spawn_mob(kind, Vec3::new(8., 80., 8.)).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        if trader {
            tag.insert("leash", uuid);
        } else {
            tag.insert("Trusted", NbtTag::List(vec![uuid]));
        }
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        let attacker = level
            .spawn_mob(MobKind::Spider, Vec3::new(12., 80., 8.))
            .unwrap();
        level.set_mob_no_ai(attacker, true);
        assert!(level.hurt(protected, Some(attacker), DamageKind::Melee, 1.));
        tick_until_target(&mut level, id, attacker).await;
        tick_until_goal(
            &mut level,
            id,
            if trader {
                MobGoal::LlamaSpit
            } else {
                MobGoal::MeleeChase
            },
        )
        .await;
    }
}

#[tokio::test]
async fn a6_equine_lifecycle() {
    use zcraft::nbt::NbtTag;
    let (mut level, h, _rx) = a4_scene_handle().await;
    let pos = Vec3::new(13., 80., 9.);
    for (kind, key, delay) in [
        ("trader_llama", "DespawnDelay", 1),
        ("skeleton_horse", "SkeletonTrapTime", 18000),
    ] {
        let id = level.spawn_mob(a6_kind(kind), pos).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert(key, NbtTag::Int(delay));
        tag.insert("PersistenceRequired", NbtTag::Byte(0));
        tag.insert("SkeletonTrap", NbtTag::Byte(1));
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        level.tick().await;
        assert!(level.mob_kind(id).is_none(), "{kind}");
    }
    for kind in [
        "donkey",
        "mule",
        "llama",
        "trader_llama",
        "zombie_horse",
        "skeleton_horse",
    ] {
        let id = level.spawn_mob(a6_kind(kind), pos).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert("Tame", NbtTag::Byte(1));
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        if !kind.ends_with("_horse") {
            level
                .with_player_mut(1, |p| {
                    p.inventory
                        .set(36, ItemStack::from_name("minecraft:chest", 1).unwrap())
                })
                .unwrap();
            h.send(LevelAction::PlayerInteract {
                entity_id: 1,
                target_id: id,
                hand: 0,
            });
            level.tick().await;
            let tag = level.entity_to_nbt(id).unwrap();
            assert_eq!(tag.get_byte("ChestedHorse"), Some(1));
            level.remove_entity(id);
            assert!(level.spawn_entity_from_nbt(id, &tag));
        }
        level
            .with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()))
            .unwrap();
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
        level.tick().await;
        assert_eq!(
            level.with_player(1, |p| p.riding_vehicle_id),
            Some(Some(id))
        );
        assert!(level.dismount_entity(1));
        level.remove_entity(id);
        level.set_entity_transform(1, Vec3::new(14., 80., 10.), None, None, true);
    }
}
#[tokio::test]
async fn a6_fox_rest_and_village() {
    for village in [false, true] {
        let (mut level, _rx) = a4_scene().await;
        level.day_time = 18000;
        let id = level.spawn_mob(fox(), Vec3::new(7., 80., 8.)).unwrap();
        level.remove_mob_goal(id, MobGoal::RandomStroll);
        level.remove_mob_goal(id, MobGoal::LookAtPlayer);
        if village {
            level.remove_mob_goal(id, MobGoal::Perch);
            let bed = BlockPos::new(14, 80, 8);
            level
                .set_world_block(
                    bed,
                    GameRegistries::global()
                        .block_state_id("minecraft:red_bed")
                        .unwrap(),
                )
                .await;
            let villager = level
                .spawn_mob(MobKind::Villager, Vec3::new(34., 80., 8.))
                .unwrap();
            level.set_mob_no_ai(villager, true);
            assert!(level.set_mob_brain_memory(
                villager,
                MemoryModuleType::Home,
                MemoryValue::GlobalPos(GlobalPos::new("minecraft:overworld", bed))
            ));
        }
        let goal = if village {
            MobGoal::FoxVillage
        } else {
            MobGoal::Perch
        };
        for _ in 0..1600 {
            level.tick().await;
            if level.mob_is_goal_running(id, goal) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(id, goal), "{goal:?}");
    }
}
#[tokio::test]
async fn a6_polar_bear_warning_and_alert() {
    use zcraft::protocol::entity_data::{EntityDataValue, decode_set_entity_data};
    let (mut level, mut rx) = a4_scene().await;
    level.day_time = 18000;
    let pos = Vec3::new(8., 80., 8.);
    let adult = level.spawn_mob(polar_bear(), pos).unwrap();
    let baby = level
        .spawn_baby_mob(
            zcraft::world::DIM_OVERWORLD,
            polar_bear(),
            Vec3::new(9., 80., 9.),
        )
        .unwrap();
    let attacker = level
        .spawn_mob(MobKind::Spider, Vec3::new(11.5, 80., 8.))
        .unwrap();
    level.set_mob_no_ai(attacker, true);
    assert!(level.hurt(baby, Some(attacker), DamageKind::Melee, 1.));
    tick_until_target(&mut level, adult, attacker).await;
    assert_eq!(level.mob_target(baby), Some(None));
    for _ in 0..40 {
        level.set_entity_transform(adult, pos, None, None, true);
        level.tick().await;
        if drain(&mut rx)
            .into_iter()
            .filter(|p| p.id == ids::PLAY_CB_SET_ENTITY_DATA)
            .filter_map(|p| decode_set_entity_data(&p.body).ok())
            .any(|(id, entries)| {
                id == adult && entries.contains(&(18, EntityDataValue::Boolean(true)))
            })
        {
            return;
        }
    }
    panic!("adult did not warn");
}

#[tokio::test]
async fn a6_bee_goals() {
    use zcraft::nbt::NbtTag;
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 6000;
    let pos = Vec3::new(8.5, 80.5, 8.5);
    let kind = a6_kind("bee");
    let id = level.spawn_mob(kind, pos).unwrap();
    let mut tag = level.entity_to_nbt(id).unwrap();
    for key in ["flower_pos", "hive_pos"] {
        tag.insert(key, NbtTag::IntArray(vec![10, 80, 8]));
    }
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    for _ in 0..8 {
        level.tick().await;
    }
    let mut tag = level.entity_to_nbt(id).unwrap();
    for key in ["flower_pos", "hive_pos"] {
        assert!(!tag.contains_key(key));
    }
    let regs = GameRegistries::global();
    let p = BlockPos::new(16, 80, 8);
    level
        .set_world_block(p, regs.block_state_id("minecraft:poppy").unwrap())
        .await;
    tag.insert("flower_pos", NbtTag::IntArray(vec![16, 80, 8]));
    tag.insert("TicksSincePollination", NbtTag::Int(601));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    tick_until_goal(&mut level, id, MobGoal::GoToFlower).await;
    level
        .with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:dandelion", 1).unwrap())
        })
        .unwrap();
    tick_until_goal(&mut level, id, MobGoal::TemptFood).await;
    level
        .with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()))
        .unwrap();
    level.set_world_block(p, 0).await;
    level.set_entity_transform(id, pos, None, None, true);
    level.set_mob_no_ai(id, true);
    let baby = level
        .spawn_baby_mob(zcraft::world::DIM_OVERWORLD, kind, Vec3::new(4., 80., 8.))
        .unwrap();
    tick_until_goal(&mut level, baby, MobGoal::FollowParent).await;
    level.remove_entity(id);
    for _ in 0..200 {
        level.tick().await;
        if level.mob_is_goal_running(baby, MobGoal::BeeWander) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(baby, MobGoal::BeeWander));
    let cell = pos.block_pos();
    level
        .set_world_block(cell, regs.block_state_id("minecraft:water").unwrap())
        .await;
    level.set_entity_transform(baby, Vec3::new(8.5, 80., 8.5), None, None, true);
    tick_until_goal(&mut level, baby, MobGoal::Float).await;
    level.remove_entity(baby);
    level
        .set_world_block(cell, regs.block_state_id("minecraft:wheat").unwrap())
        .await;
    level
        .set_world_block(p, regs.block_state_id("minecraft:beehive").unwrap())
        .await;
    level.level_data.mob_griefing = true;
    let id = level.spawn_mob(kind, Vec3::new(8.5, 81.2, 8.5)).unwrap();
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert("hive_pos", NbtTag::IntArray(vec![16, 80, 8]));
    tag.insert("HasNectar", NbtTag::Byte(1));
    tag.insert("CannotEnterHiveTicks", NbtTag::Int(500));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    level.remove_mob_goal(id, MobGoal::BeeWander);
    for _ in 0..300 {
        level.set_entity_transform(id, Vec3::new(8.5, 81.2, 8.5), None, None, true);
        level.tick().await;
        if level
            .entity_to_nbt(id)
            .unwrap()
            .get_int("CropsGrownSincePollination")
            == Some(1)
        {
            return;
        }
    }
    panic!("no crop growth");
}
#[tokio::test]
async fn a6_equine_idle() {
    let (mut level, _rx) = a4_scene().await;
    let mut watchers = Vec::new();
    for (i, k) in [
        "horse",
        "donkey",
        "mule",
        "skeleton_horse",
        "zombie_horse",
        "llama",
        "trader_llama",
    ]
    .iter()
    .enumerate()
    {
        let pos = Vec3::new(10. + (i % 4) as f64 * 2., 80., 7. + (i / 4) as f64 * 5.);
        let id = level.spawn_mob(a6_kind(k), pos).unwrap();
        watchers.push((id, pos));
    }
    let mut seen = [false; 4];
    for _ in 0..4500 {
        for &(id, pos) in &watchers {
            level.set_entity_transform(id, pos, None, None, true);
        }
        level.tick().await;
        for (flag, g) in seen.iter_mut().zip([
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
            MobGoal::RandomStroll,
            MobGoal::RandomStand,
        ]) {
            *flag |= watchers
                .iter()
                .any(|&(id, _)| level.mob_is_goal_running(id, g));
        }
        if seen.iter().all(|&v| v) {
            return;
        }
    }
    panic!("missing idle goal {seen:?}");
}
#[tokio::test]
async fn a6_fox_turtle_and_leap() {
    use zcraft::nbt::NbtTag;
    for snow in [false, true] {
        let (mut level, _rx) = a4_scene().await;
        let id = level.spawn_mob(fox(), Vec3::new(8.5, 80., 8.5)).unwrap();
        if snow {
            let mut tag = level.entity_to_nbt(id).unwrap();
            tag.insert("Type", NbtTag::String("snow".to_owned()));
            level.remove_entity(id);
            assert!(level.spawn_entity_from_nbt(id, &tag));
        }
        level.remove_mob_goal(id, MobGoal::MeleeChase);
        level.remove_mob_goal(id, MobGoal::RandomStroll);
        let prey = level
            .spawn_baby_mob(
                zcraft::world::DIM_OVERWORLD,
                a6_kind("turtle"),
                Vec3::new(11.5, 80., 8.5),
            )
            .unwrap();
        level.set_mob_no_ai(prey, true);
        tick_until_target(&mut level, id, prey).await;
        for _ in 0..120 {
            level.tick().await;
            if level.mob_is_goal_running(id, MobGoal::LeapAtTarget) {
                break;
            }
        }
        assert!(level.mob_is_goal_running(id, MobGoal::LeapAtTarget));
    }
}

#[tokio::test]
async fn a6_fox_faceplant_and_shelter() {
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 18000;
    let id = level.spawn_mob(fox(), Vec3::new(7., 80., 8.)).unwrap();
    let prey = level
        .spawn_mob(MobKind::Chicken, Vec3::new(15., 80., 8.))
        .unwrap();
    level.set_mob_no_ai(prey, true);
    for _ in 0..140 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::FoxPounce) {
            break;
        }
    }
    assert!(level.mob_is_goal_running(id, MobGoal::FoxPounce));
    level.set_entity_transform(prey, Vec3::new(6., 80., 8.), None, None, true);
    let p = BlockPos::new(12, 80, 8);
    level
        .set_world_block(
            p,
            GameRegistries::global()
                .block_state_id("minecraft:snow")
                .unwrap(),
        )
        .await;
    level.set_entity_transform(id, Vec3::new(12.5, 80., 8.5), None, Some(45.), true);
    tick_until_goal(&mut level, id, MobGoal::Faceplant).await;
    level.remove_entity(prey);
    for _ in 0..46 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(id, MobGoal::Faceplant));
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 6000;
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for x in 4..12 {
        for z in 4..12 {
            level.set_world_block(BlockPos::new(x, 82, z), stone).await;
        }
    }
    let id = level.spawn_mob(fox(), Vec3::new(12.5, 80., 8.5)).unwrap();
    level.remove_mob_goal(id, MobGoal::RandomStroll);
    level.remove_mob_goal(id, MobGoal::Perch);
    for _ in 0..120 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::FleeSun) {
            return;
        }
    }
    panic!("never sought shelter");
}

#[tokio::test]
async fn a6_equine_retaliation_and_sterility() {
    use zcraft::nbt::NbtTag;
    for k in ["llama", "trader_llama"] {
        let (mut level, _rx) = a4_scene().await;
        let id = level.spawn_mob(a6_kind(k), Vec3::new(8., 80., 8.)).unwrap();
        let spider = level
            .spawn_mob(MobKind::Spider, Vec3::new(11., 80., 8.))
            .unwrap();
        level.set_mob_no_ai(spider, true);
        assert!(level.hurt(id, Some(spider), DamageKind::Melee, 1.));
        tick_until_target(&mut level, id, spider).await;
    }
    for k in ["mule", "skeleton_horse", "zombie_horse"] {
        let (mut level, _rx) = a4_scene().await;
        let kind = a6_kind(k);
        for x in [8., 9.] {
            let id = level.spawn_mob(kind, Vec3::new(x, 80., 8.)).unwrap();
            let mut tag = level.entity_to_nbt(id).unwrap();
            tag.insert("Tame", NbtTag::Byte(1));
            tag.insert("InLove", NbtTag::Int(600));
            level.remove_entity(id);
            assert!(level.spawn_entity_from_nbt(id, &tag));
        }
        for _ in 0..100 {
            level.tick().await;
            for id in level.find_mobs_by_kind(kind) {
                assert!(!level.mob_is_goal_running(id, MobGoal::Breed));
            }
        }
        assert_eq!(level.find_mobs_by_kind(kind).len(), 2);
    }
}

#[tokio::test]
async fn a6_bee_full_and_broken_hive() {
    use zcraft::nbt::NbtTag;
    let (mut level, _rx) = a4_scene().await;
    level.day_time = 18000;
    let kind = a6_kind("bee");
    let p = BlockPos::new(8, 80, 8);
    level
        .set_world_block(
            p,
            GameRegistries::global()
                .block_state_id("minecraft:bee_nest")
                .unwrap(),
        )
        .await;
    for _ in 0..4 {
        let id = level.spawn_mob(kind, Vec3::new(8.5, 80., 9.5)).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert("hive_pos", NbtTag::IntArray(vec![8, 80, 8]));
        tag.insert("HasNectar", NbtTag::Byte(1));
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
    }
    for _ in 0..12 {
        level.tick().await;
    }
    assert_eq!(level.find_mobs_by_kind(kind).len(), 1);
    level.set_world_block(p, 0).await;
    let bees = level.find_mobs_by_kind(kind);
    assert_eq!(bees.len(), 4);
    assert_eq!(
        bees.iter()
            .filter(|&&id| level
                .entity_to_nbt(id)
                .unwrap()
                .get_int("CannotEnterHiveTicks")
                == Some(400))
            .count(),
        3
    );
}

#[tokio::test]
async fn a6_equine_mixed_llama_breeding() {
    use zcraft::nbt::NbtTag;
    let (mut level, _rx) = a4_scene().await;
    let kinds = [a6_kind("trader_llama"), a6_kind("llama")];
    for (kind, x) in kinds.into_iter().zip([8.5, 10.5]) {
        let id = level.spawn_mob(kind, Vec3::new(x, 80., 8.5)).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert("Tame", NbtTag::Byte(1));
        tag.insert("InLove", NbtTag::Int(600));
        tag.insert("Strength", NbtTag::Int(2));
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
    }
    for _ in 0..100 {
        level.tick().await;
    }
    let young: Vec<_> = kinds
        .into_iter()
        .flat_map(|k| level.find_mobs_by_kind(k))
        .filter(|&id| level.mob_is_baby(id) == Some(true))
        .collect();
    assert_eq!(young.len(), 1);
    let saved = level.entity_to_nbt(young[0]).unwrap();
    assert!(matches!(saved.get_int("Strength"), Some(1..=3)));
    assert!(level.find_mobs_by_kind(a6_kind("mule")).is_empty());
}

#[tokio::test]
async fn a7_pufferfish_matches_dedicated_paper() {
    let frames = paper_ai_frames(
        include_str!("fixtures/ai/a7_pufferfish.json"),
        &["--puffers"],
    );
    let (mut level, _rx) = a4_scene().await;
    let center = BlockPos::new(8, 80, 8);
    let regs = GameRegistries::global();
    for x in -1..=1 {
        for y in -1..=1 {
            for z in -1..=1 {
                let block = if (x, y, z) == (0, 0, 0) {
                    "minecraft:water"
                } else {
                    "minecraft:stone"
                };
                level
                    .set_world_block(center.offset(x, y, z), regs.block_state_id(block).unwrap())
                    .await;
            }
        }
    }
    let fish = level
        .spawn_mob(
            MobKind::by_name("pufferfish").unwrap(),
            Vec3::new(8.5, 80., 8.5),
        )
        .unwrap();
    let pig = level
        .spawn_mob(MobKind::Pig, Vec3::new(10.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(pig, true);
    let mut last = 0;
    for frame in frames {
        let tick = frame["tick"].as_u64().unwrap();
        for _ in last..tick {
            level.tick().await;
        }
        last = tick;
        assert_eq!(
            level
                .entity_to_nbt(fish)
                .unwrap()
                .get_int("PuffState")
                .unwrap(),
            frame["puff"],
            "tick {tick}"
        );
        assert_eq!(
            level.mob_is_goal_running(fish, MobGoal::PufferfishPuff),
            tick <= 44
        );
        if tick == 44 {
            level.set_entity_position(pig, Vec3::new(20.5, 80., 8.5));
        }
    }
}

#[tokio::test]
async fn a7_pufferfish_movement() {
    check_fish_movement("pufferfish").await;
}

async fn check_fish_movement(name: &str) {
    use zcraft::entity::ai::AvoidSpecies;
    let (mut level, _rx) = a4_scene().await;
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    for cx in 0..=2 {
        for cz in -1..=1 {
            let chunk = level.chunks.get_loaded_sync(ChunkPos::new(cx, cz)).unwrap();
            let mut c = chunk.write().unwrap();
            for x in 0..16 {
                for z in 0..16 {
                    for y in 80..=96 {
                        c.set_block(x, y, z, water);
                    }
                }
            }
        }
    }
    let fish = level
        .spawn_mob(MobKind::by_name(name).unwrap(), Vec3::new(24.5, 89., 8.5))
        .unwrap();
    for _ in 0..400 {
        level.tick().await;
        if level.mob_is_goal_running(fish, MobGoal::FishSwim)
            && !level.mob_path(fish).unwrap().is_empty()
        {
            break;
        }
    }
    assert!(level.mob_is_goal_running(fish, MobGoal::FishSwim));
    let path = level.mob_path(fish).unwrap();
    assert!(!path.is_empty());
    for p in path {
        assert_eq!(level.get_world_block(p).await, water);
    }
    let pos = level.entity_position(fish).unwrap();
    level.set_entity_position(1, Vec3::new(pos.x + 1.8, pos.y, pos.z));
    level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
    let avoid = MobGoal::AvoidEntity(AvoidSpecies::Player);
    tick_until_goal(&mut level, fish, avoid).await;
    assert_eq!(
        level.mob_is_goal_running(fish, MobGoal::PufferfishPuff),
        name == "pufferfish"
    );
    assert!(!level.mob_is_goal_running(fish, MobGoal::FishSwim));
    assert!(level.hurt(fish, Some(1), DamageKind::Melee, 1.));
    tick_until_goal(&mut level, fish, MobGoal::Panic).await;
    assert!(!level.mob_is_goal_running(fish, avoid));
}

#[tokio::test]
async fn a7_pufferfish_threats_and_sting() {
    use zcraft::nbt::NbtTag;
    let (mut level, _rx) = a4_scene().await;
    let pos = Vec3::new(8.5, 80., 8.5);
    let fish = level
        .spawn_mob(MobKind::by_name("pufferfish").unwrap(), pos)
        .unwrap();
    let cod = level
        .spawn_mob(MobKind::by_name("cod").unwrap(), pos)
        .unwrap();
    level.set_mob_no_ai(cod, true);
    let pig = level
        .spawn_mob(MobKind::Pig, Vec3::new(11.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(pig, true);
    for _ in 0..3 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(fish, MobGoal::PufferfishPuff));
    assert!(level.remove_mob_goal(fish, MobGoal::PufferfishPuff));
    level.set_entity_position(pig, pos);
    for _ in 0..3 {
        level.tick().await;
    }
    let mut tag = level.entity_to_nbt(fish).unwrap();
    assert_eq!(tag.get_int("PuffState"), Some(0));
    level.remove_entity(fish);
    tag.insert("PuffState", NbtTag::Int(2));
    tag.insert("NoAI", NbtTag::Byte(1));
    assert!(level.spawn_entity_from_nbt(fish, &tag));
    for id in [fish, cod, pig] {
        level.set_entity_position(id, pos);
    }
    let hp = level.entity_health(pig).unwrap();
    level.tick().await;
    assert_eq!(level.entity_health(pig), Some(hp - 3.));
    assert!(level.has_effect(pig, "minecraft:poison"));
    assert!(!level.has_effect(cod, "minecraft:poison"));
    assert_eq!(
        level.entity_to_nbt(fish).unwrap().get_int("PuffState"),
        Some(2)
    );
}

const SCHOOL_FISH: [&str; 3] = ["cod", "salmon", "tropical_fish"];

#[tokio::test]
async fn a7_schools_movement() {
    for name in SCHOOL_FISH {
        check_fish_movement(name).await;
    }
}

async fn school_channel(level: &mut ServerLevel, x: i32, end: i32) {
    let regs = GameRegistries::global();
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    let water = regs.block_state_id("minecraft:water").unwrap();
    for dx in -1..=1 {
        for y in 79..=81 {
            for z in 7..=end + 1 {
                let wet = dx == 0 && y == 80 && (8..=end).contains(&z);
                level
                    .set_world_block(BlockPos::new(x + dx, y, z), if wet { water } else { stone })
                    .await;
            }
        }
    }
}

#[tokio::test]
async fn a7_schools_matches_dedicated_paper() {
    let frames = paper_ai_frames(include_str!("fixtures/ai/a7_schools.json"), &["--schools"]);
    let (mut level, _rx) = a4_scene().await;
    for (index, name) in SCHOOL_FISH.into_iter().enumerate() {
        let x = 6 + index as i32 * 4;
        school_channel(&mut level, x, 12).await;
        let kind = MobKind::by_name(name).unwrap();
        for z in [8.5, 10.5, 12.5] {
            level
                .spawn_mob(kind, Vec3::new(x as f64 + 0.5, 80., z))
                .unwrap();
        }
    }
    let mut last = 0;
    for frame in frames {
        let tick = frame["tick"].as_u64().unwrap();
        for _ in last..tick {
            level.tick().await;
        }
        last = tick;
        for name in SCHOOL_FISH {
            let kind = MobKind::by_name(name).unwrap();
            let mut rows = Vec::new();
            let mut heads = Vec::new();
            for id in level.find_mobs_by_kind(kind) {
                let (head, size) = level.fish_school(id).unwrap();
                rows.push([
                    kind.max_school_size().unwrap(),
                    size,
                    usize::from(head.is_some()),
                ]);
                if size > 1 {
                    heads.push(id);
                }
                assert_eq!(
                    head.is_some(),
                    level.mob_is_goal_running(id, MobGoal::FollowFlockLeader)
                );
                if let Some(head) = head {
                    assert_eq!(level.mob_kind(head), Some(kind));
                }
            }
            rows.sort();
            assert_eq!(
                serde_json::json!(rows),
                frame["schools"][name],
                "{name}, tick {tick}"
            );
            if tick == 240 {
                assert_eq!(heads.len(), 1);
                level.remove_entity(heads[0]);
            }
        }
    }
}

#[tokio::test]
async fn a7_salmon_channel_and_leader_range() {
    use zcraft::nbt::NbtTag;
    let (mut level, _rx) = a4_scene().await;
    school_channel(&mut level, 8, 24).await;
    let kind = MobKind::by_name("salmon").unwrap();
    let mut ids = Vec::new();
    for z in [9.5, 14.5] {
        let id = level.spawn_mob(kind, Vec3::new(8.5, 80., z)).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert("type", NbtTag::String("small".into()));
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        assert!(level.remove_mob_goal(id, MobGoal::FishSwim));
        ids.push(id);
    }
    for _ in 0..230 {
        level.tick().await;
    }
    let follower = ids
        .into_iter()
        .find(|&id| level.fish_school(id).unwrap().0.is_some())
        .unwrap();
    let head = level.fish_school(follower).unwrap().0.unwrap();
    assert_eq!(
        level.entity_to_nbt(follower).unwrap().get_string("type"),
        Some("small")
    );
    level.set_entity_position(head, Vec3::new(8.5, 80., 18.5));
    level.set_entity_position(follower, Vec3::new(8.5, 80., 9.5));
    level.set_entity_velocity(follower, Vec3::ZERO);
    for _ in 0..100 {
        level.tick().await;
    }
    let after = level.entity_position(follower).unwrap();
    assert!(after.z > 11.5 && (after.x - 8.5).abs() < 0.5, "{after:?}");
    level.set_entity_position(head, Vec3::new(8.5, 80., 24.5));
    level.set_entity_position(follower, Vec3::new(8.5, 80., 8.5));
    for _ in 0..3 {
        level.tick().await;
    }
    assert_eq!(level.fish_school(follower), Some((None, 1)));
    assert_eq!(level.fish_school(head), Some((None, 1)));
    assert!(!level.mob_is_goal_running(follower, MobGoal::FollowFlockLeader));
}

#[tokio::test]
async fn a7_schools_capacity_and_goal_removal() {
    let (mut level, _rx) = a4_scene().await;
    for (index, name) in SCHOOL_FISH.into_iter().enumerate() {
        let x = 6 + index as i32 * 4;
        school_channel(&mut level, x, 14).await;
        let kind = MobKind::by_name(name).unwrap();
        for n in 0..=kind.max_school_size().unwrap() {
            let id = level
                .spawn_mob(kind, Vec3::new(x as f64 + 0.5, 80., 8.5 + n as f64 * 0.7))
                .unwrap();
            level.remove_mob_goal(id, MobGoal::FishSwim);
        }
    }
    for _ in 0..240 {
        level.tick().await;
    }
    for name in SCHOOL_FISH {
        let kind = MobKind::by_name(name).unwrap();
        let capacity = kind.max_school_size().unwrap();
        let ids = level.find_mobs_by_kind(kind);
        let head = ids
            .iter()
            .copied()
            .find(|&id| level.fish_school(id) == Some((None, capacity)))
            .unwrap();
        assert_eq!(
            ids.iter()
                .filter(|&&id| level.fish_school(id) == Some((Some(head), 1)))
                .count(),
            capacity - 1
        );
        let follower = ids
            .iter()
            .copied()
            .find(|&id| level.fish_school(id).unwrap().0 == Some(head))
            .unwrap();
        assert!(level.remove_mob_goal(follower, MobGoal::FollowFlockLeader));
        assert_eq!(level.fish_school(follower), Some((None, 1)));
        assert_eq!(level.fish_school(head), Some((None, capacity - 1)));
        assert!(!level.mob_is_goal_running(follower, MobGoal::FollowFlockLeader));
    }
}

#[tokio::test]
async fn a7_salmon_size_controls_passage_through_gap() {
    use zcraft::nbt::NbtTag;
    let kind = MobKind::by_name("salmon").unwrap();
    let regs = GameRegistries::global();
    let water = regs.block_state_id("minecraft:water").unwrap();
    let stone = regs.block_state_id("minecraft:stone").unwrap();
    for size in ["small", "medium", "large"] {
        let (mut level, _rx) = a4_scene().await;
        // Two 3x3 pools connected by a single-block channel. A large salmon
        // is 1.05 blocks wide and must stay on its own side.
        for x in 6..=10 {
            for z in 6..=16 {
                for y in 79..=81 {
                    let pool =
                        (7..=9).contains(&x) && ((7..=9).contains(&z) || (13..=15).contains(&z));
                    let wet = y == 80 && (pool || (x == 8 && (10..=12).contains(&z)));
                    level
                        .set_world_block(BlockPos::new(x, y, z), if wet { water } else { stone })
                        .await;
                }
            }
        }
        let mut ids = Vec::new();
        for z in [8.5, 14.5] {
            let id = level.spawn_mob(kind, Vec3::new(8.5, 80., z)).unwrap();
            let mut tag = level.entity_to_nbt(id).unwrap();
            tag.insert("type", NbtTag::String(size.into()));
            level.remove_entity(id);
            assert!(level.spawn_entity_from_nbt(id, &tag));
            assert!(level.remove_mob_goal(id, MobGoal::FishSwim));
            ids.push(id);
        }
        for _ in 0..370 {
            level.tick().await;
        }
        let follower = ids
            .into_iter()
            .find(|&id| level.fish_school(id).unwrap().0.is_some())
            .unwrap();
        let head = level.fish_school(follower).unwrap().0.unwrap();
        let gap = (level.entity_position(follower).unwrap().z
            - level.entity_position(head).unwrap().z)
            .abs();
        if size == "large" {
            assert!(gap > 4., "{size}: {gap}");
        } else {
            assert!(gap < 2., "{size}: {gap}");
        }
    }
}

fn marine_pool(level: &ServerLevel, top: i32) {
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    for x in 0..=2 {
        for z in -1..=1 {
            let chunk = level.chunks.get_loaded_sync(ChunkPos::new(x, z)).unwrap();
            let mut c = chunk.write().unwrap();
            for a in 0..16 {
                for b in 0..16 {
                    for y in 80..=top {
                        c.set_block(a, y, b, water);
                    }
                }
            }
        }
    }
}
fn dolphin(level: &mut ServerLevel, pos: Vec3) -> i32 {
    level
        .spawn_mob(MobKind::by_name("dolphin").unwrap(), pos)
        .unwrap()
}

#[tokio::test]
async fn a7_marine_matches_dedicated_paper() {
    let frames = paper_ai_frames(include_str!("fixtures/ai/a7_marine.json"), &["--marine"]);
    let (mut level, _rx) = a4_scene().await;
    let regs = GameRegistries::global();
    let mut ids = Vec::new();
    for (x, name) in [
        (6, "squid"),
        (12, "glow_squid"),
        (18, "dolphin"),
        (25, "dolphin"),
    ] {
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let block = if (dx, dy, dz) != (0, 0, 0) {
                        "minecraft:glass"
                    } else if x == 25 {
                        "minecraft:air"
                    } else {
                        "minecraft:water"
                    };
                    level
                        .set_world_block(
                            BlockPos::new(x + dx, 80 + dy, 8 + dz),
                            regs.block_state_id(block).unwrap(),
                        )
                        .await;
                }
            }
        }
        ids.push(
            level
                .spawn_mob(
                    MobKind::by_name(name).unwrap(),
                    Vec3::new(x as f64 + 0.5, 80., 8.5),
                )
                .unwrap(),
        );
    }
    let source = level
        .spawn_mob(MobKind::Pig, Vec3::new(14.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(source, true);
    for &id in &ids[..2] {
        assert!(level.hurt(id, Some(source), DamageKind::Melee, 1.));
    }
    let mut last = 0;
    for f in frames {
        let tick = f["tick"].as_u64().unwrap();
        for _ in last..tick {
            level.tick().await;
        }
        last = tick;
        assert_eq!(level.entity_health(ids[0]).unwrap() as i32, f["squid"]);
        assert_eq!(
            level
                .entity_to_nbt(ids[1])
                .unwrap()
                .get_int("DarkTicksRemaining")
                .unwrap(),
            f["dark"]
        );
        assert_eq!(level.entity_living(ids[2]).unwrap().air_supply, f["air"]);
        for (index, key) in [(2, "wet"), (3, "dry")] {
            assert_eq!(
                level
                    .entity_to_nbt(ids[index])
                    .unwrap()
                    .get_int("Moistness")
                    .unwrap(),
                f[key]
            );
        }
    }
}

#[tokio::test]
async fn a7_squid_motion_and_ink() {
    for name in ["squid", "glow_squid"] {
        let (mut level, mut rx) = a4_scene().await;
        marine_pool(&level, 94);
        let id = level
            .spawn_mob(MobKind::by_name(name).unwrap(), Vec3::new(14.5, 86., 8.5))
            .unwrap();
        level.tick().await;
        assert!(level.mob_is_goal_running(id, MobGoal::SquidRandom));
        assert!(!level.mob_is_goal_running(id, MobGoal::SquidFlee));
        let attacker = level
            .spawn_mob(MobKind::Pig, Vec3::new(12.5, 86., 8.5))
            .unwrap();
        level.set_mob_no_ai(attacker, true);
        drain(&mut rx);
        assert!(level.hurt(id, Some(attacker), DamageKind::Melee, 1.));
        assert!(!level.hurt(id, Some(attacker), DamageKind::Melee, 1.));
        assert_eq!(
            drain(&mut rx)
                .iter()
                .filter(|p| p.id == ids::PLAY_CB_LEVEL_PARTICLES)
                .count(),
            30
        );
        tick_until_goal(&mut level, id, MobGoal::SquidFlee).await;
        assert!(level.mob_is_goal_running(id, MobGoal::SquidRandom));
        for _ in 0..33 {
            level.tick().await;
        }
        assert!(level.entity_position(id).unwrap().x > 15.5);
        level.set_entity_position(id, Vec3::new(14.5, 86., 8.5));
        level.set_entity_velocity(id, Vec3::ZERO);
        level.set_entity_position(attacker, Vec3::new(1., 86., 8.5));
        for _ in 0..3 {
            level.tick().await;
        }
        assert!(!level.mob_is_goal_running(id, MobGoal::SquidFlee));
        let tag = level.entity_to_nbt(id).unwrap();
        if name == "glow_squid" {
            let remaining = tag.get_int("DarkTicksRemaining").unwrap();
            assert!((1..100).contains(&remaining));
            level.remove_entity(id);
            assert!(level.spawn_entity_from_nbt(id, &tag));
            level.tick().await;
            assert_eq!(
                level
                    .entity_to_nbt(id)
                    .unwrap()
                    .get_int("DarkTicksRemaining"),
                Some(remaining - 1)
            );
        } else {
            assert!(tag.get_int("DarkTicksRemaining").is_none());
        }
    }
}

#[tokio::test]
async fn a7_dolphin_air() {
    use zcraft::nbt::NbtTag;
    let (mut level, _rx) = a4_scene().await;
    marine_pool(&level, 83);
    let id = dolphin(&mut level, Vec3::new(8.5, 81., 8.5));
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert("Air", NbtTag::Short(130));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    tick_until_goal(&mut level, id, MobGoal::BreathAir).await;
    for _ in 0..70 {
        level.tick().await;
        if level.entity_living(id).unwrap().air_supply == 4800 {
            break;
        }
    }
    assert_eq!(level.entity_living(id).unwrap().air_supply, 4800);
    level.remove_entity(id);
    tag.insert("Moistness", NbtTag::Int(1));
    assert!(level.spawn_entity_from_nbt(id, &tag));
    level
        .set_world_block(
            BlockPos::new(12, 85, 8),
            GameRegistries::global()
                .block_state_id("minecraft:stone")
                .unwrap(),
        )
        .await;
    level.set_entity_transform(id, Vec3::new(12.5, 86., 8.5), None, None, true);
    level.tick().await;
    assert!(level.mob_is_goal_running(id, MobGoal::FindWater));
    assert_eq!(level.entity_health(id), Some(9.));
    assert!(level.entity_velocity(id).unwrap().y > 0.);
    level.set_entity_position(id, Vec3::new(8.5, 80., 8.5));
    level.tick().await;
    assert_eq!(
        level.entity_to_nbt(id).unwrap().get_int("Moistness"),
        Some(2400)
    );
}

#[tokio::test]
async fn a7_dolphin_treasure() {
    let (mut level, h, _rx) = a4_scene_handle().await;
    marine_pool(&level, 86);
    let chunk = level.chunks.get_loaded_sync(ChunkPos::new(1, 0)).unwrap();
    chunk.write().unwrap().set_structure_start(
        "minecraft:shipwreck".into(),
        zcraft::world::BoundingBox::new(20, 77, 8, 22, 80, 10),
    );
    let id = dolphin(&mut level, Vec3::new(12.5, 82., 9.5));
    level.set_entity_position(1, Vec3::new(11.5, 82., 9.5));
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory
            .set(36, ItemStack::from_name("minecraft:cod", 2).unwrap());
    });
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    });
    tick_until_goal(&mut level, id, MobGoal::DolphinTreasure).await;
    assert_eq!(level.with_player(1, |p| p.inventory.get(36).count), Some(1));
    assert_eq!(
        level.entity_to_nbt(id).unwrap().get_byte("GotFish"),
        Some(1)
    );
    assert!(!level.mob_path(id).unwrap().is_empty());
    for _ in 0..160 {
        level.tick().await;
        if !level.mob_is_goal_running(id, MobGoal::DolphinTreasure) {
            break;
        }
    }
    assert!(
        level.entity_position(id).unwrap().x > 16.,
        "{:?}",
        level.entity_position(id)
    );
    for _ in 0..3 {
        level.tick().await;
    }
    assert_eq!(
        level.entity_to_nbt(id).unwrap().get_byte("GotFish"),
        Some(0)
    );
}

#[tokio::test]
async fn a7_dolphin_swimmer() {
    let (mut level, _rx) = a4_scene().await;
    marine_pool(&level, 86);
    level.set_entity_position(1, Vec3::new(12.5, 81., 8.5));
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.sprinting = true;
        p.swimming = true;
    });
    let id = dolphin(&mut level, Vec3::new(8.5, 81., 8.5));
    tick_until_goal(&mut level, id, MobGoal::SwimWithPlayer).await;
    assert!(level.has_effect(1, "minecraft:dolphins_grace"));
    level.with_player_mut(1, |p| {
        p.sprinting = false;
        p.swimming = false;
    });
    for _ in 0..3 {
        level.tick().await;
    }
    assert!(!level.mob_is_goal_running(id, MobGoal::SwimWithPlayer));
}

#[tokio::test]
async fn a7_dolphin_items() {
    let (mut level, _rx) = a4_scene().await;
    marine_pool(&level, 86);
    level.level_data.mob_griefing = true;
    let pos = Vec3::new(8.5, 82., 8.5);
    let id = dolphin(&mut level, pos);
    for goal in [MobGoal::FishSwim, MobGoal::RandomLookAround] {
        level.remove_mob_goal(id, goal);
    }
    let stack = ItemStack::from_name("minecraft:apple", 3).unwrap();
    let item = level.spawn_item_entity(stack.clone(), pos, 0).unwrap();
    tick_until_goal(&mut level, id, MobGoal::DolphinItem).await;
    assert!(!level.has_entity(item));
    tick_until_goal(&mut level, id, MobGoal::DolphinPlay).await;
    assert_eq!(
        level.count_item_entities(|i| i.stack == stack && i.pickup_delay_ticks >= 38),
        1
    );
    for _ in 0..10 {
        level.tick().await;
    }
    assert_eq!(level.count_item_entities(|i| i.stack == stack), 1);
}

#[tokio::test]
async fn a7_dolphin_idle() {
    let (mut level, _rx) = a4_scene().await;
    marine_pool(&level, 95);
    let pos = Vec3::new(12.5, 84., 9.5);
    level.set_entity_position(1, Vec3::new(14.5, 84., 9.5));
    let id = dolphin(&mut level, pos);
    let mut seen = [false; 3];
    for _ in 0..600 {
        level.tick().await;
        for (i, g) in [
            MobGoal::FishSwim,
            MobGoal::RandomLookAround,
            MobGoal::LookAtPlayer,
        ]
        .into_iter()
        .enumerate()
        {
            seen[i] |= level.mob_is_goal_running(id, g);
        }
        if seen[0] {
            level.remove_mob_goal(id, MobGoal::FishSwim);
        }
        if seen.iter().all(|v| *v) {
            return;
        }
    }
    panic!("missing dolphin idle goals {seen:?}");
}

#[tokio::test]
async fn a7_dolphin_jump() {
    let (mut level, _rx) = a4_scene().await;
    marine_pool(&level, 81);
    let id = dolphin(&mut level, Vec3::new(12.5, 81., 9.5));
    for goal in [MobGoal::FishSwim, MobGoal::RandomLookAround] {
        level.remove_mob_goal(id, goal);
    }
    for _ in 0..100 {
        level.tick().await;
        if level.mob_is_goal_running(id, MobGoal::DolphinJump) {
            assert!(level.entity_velocity(id).unwrap().y > 0.45);
            return;
        }
    }
    panic!("dolphin did not breach");
}

#[tokio::test]
async fn a7_dolphin_combat() {
    let (mut level, _rx) = a4_scene().await;
    marine_pool(&level, 94);
    let id = dolphin(&mut level, Vec3::new(18.5, 86., 8.5));
    for goal in [MobGoal::FishSwim, MobGoal::RandomLookAround] {
        level.remove_mob_goal(id, goal);
    }
    let guardian = level
        .spawn_mob(MobKind::Guardian, Vec3::new(21.5, 86., 8.5))
        .unwrap();
    level.set_mob_no_ai(guardian, true);
    assert!(level.hurt(id, Some(guardian), DamageKind::Melee, 1.));
    tick_until_goal(&mut level, id, MobGoal::AvoidGuardian).await;
    assert_eq!(level.mob_target(id), Some(None));
    level.remove_entity(guardian);
    level.set_entity_position(id, Vec3::new(18.5, 86., 8.5));
    level.set_entity_velocity(id, Vec3::ZERO);
    level.with_living_mut(id, |l| l.invulnerable_ticks = 0);
    let pig = level
        .spawn_mob(MobKind::Pig, Vec3::new(19., 86., 8.5))
        .unwrap();
    level.set_mob_no_ai(pig, true);
    assert!(level.hurt(id, Some(pig), DamageKind::Melee, 1.));
    tick_until_goal(&mut level, id, MobGoal::MeleeChase).await;
    assert_eq!(level.mob_target(id), Some(Some(pig)));
    assert_eq!(MobKind::by_name("dolphin").unwrap().attack_damage(), 3.);
    for _ in 0..120 {
        if level.entity_health(pig) != Some(10.) {
            break;
        }
        level.tick().await;
    }
    assert_eq!(
        level.entity_health(pig),
        Some(7.),
        "{:?} {:?}",
        level.entity_position(id),
        level.entity_position(pig)
    );
}

#[tokio::test]
async fn a7_dolphin_rides() {
    use zcraft::entity::VehicleKind;
    for boat in [true, false] {
        let (mut level, h, _rx) = a4_scene_handle().await;
        marine_pool(&level, 85);
        let pos = Vec3::new(12.5, 83., 9.5);
        let mount = if boat {
            level.spawn_vehicle("minecraft:overworld", VehicleKind::Boat, pos)
        } else {
            level
                .spawn_mob(MobKind::by_name("nautilus").unwrap(), pos)
                .unwrap()
        };
        level.set_entity_position(1, pos);
        assert!(level.mount_entity(1, mount));
        h.send(LevelAction::PlayerInput {
            entity_id: 1,
            flags: 1,
        });
        level.set_entity_velocity(mount, Vec3::new(0.1, 0., 0.));
        let id = dolphin(&mut level, Vec3::new(9.5, 83., 9.5));
        let (goal, other) = if boat {
            (MobGoal::FollowBoat, MobGoal::FollowNautilus)
        } else {
            (MobGoal::FollowNautilus, MobGoal::FollowBoat)
        };
        tick_until_goal(&mut level, id, goal).await;
        assert!(!level.mob_is_goal_running(id, other));
        level.dismount_entity(1);
        for _ in 0..3 {
            level.tick().await;
        }
        assert!(!level.mob_is_goal_running(id, goal));
    }
}

#[tokio::test]
async fn a7_guardian_beam() {
    for (name, prey, duration) in [
        ("guardian", "squid", 80),
        ("elder_guardian", "glow_squid", 60),
        ("guardian", "axolotl", 80),
    ] {
        let (mut level, mut rx) = a4_scene().await;
        marine_pool(&level, 90);
        let g = level
            .spawn_mob(MobKind::by_name(name).unwrap(), Vec3::new(8.5, 83., 8.5))
            .unwrap();
        level.remove_mob_goal(g, MobGoal::RandomStroll);
        let victim = level
            .spawn_mob(MobKind::by_name(prey).unwrap(), Vec3::new(14.5, 83., 8.5))
            .unwrap();
        level.set_mob_no_ai(victim, true);
        let hp = level.entity_health(victim).unwrap();
        level.set_entity_position(1, Vec3::new(20., 83., 8.5));
        level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
        tick_until_target(&mut level, g, victim).await;
        tick_until_goal(&mut level, g, MobGoal::GuardianBeam).await;
        drain(&mut rx);
        for _ in 0..8 {
            level.tick().await;
        }
        assert_eq!(level.mob_guardian_beam_ticks(g), Some(0));
        assert!(
            !drain(&mut rx)
                .iter()
                .any(|p| p.id == ids::PLAY_CB_ENTITY_EVENT && p.body.last() == Some(&21))
        );
        level.tick().await;
        assert!(
            drain(&mut rx)
                .iter()
                .any(|p| p.id == ids::PLAY_CB_ENTITY_EVENT && p.body.last() == Some(&21))
        );
        for _ in 1..duration {
            level.tick().await;
        }
        assert_eq!(level.mob_guardian_beam_ticks(g), Some(duration - 1));
        assert_eq!(level.entity_health(victim), Some(hp));
        level.tick().await;
        assert_eq!(
            level.entity_health(victim),
            Some(hp - if duration == 60 { 8. } else { 6. })
        );
        assert_eq!(level.mob_target(g), Some(None));
    }
}

#[tokio::test]
async fn a7_guardian_interrupt() {
    for name in ["guardian", "elder_guardian"] {
        let (mut level, _rx) = a4_scene().await;
        marine_pool(&level, 91);
        let g = level
            .spawn_mob(MobKind::by_name(name).unwrap(), Vec3::new(8.5, 83., 8.5))
            .unwrap();
        level.remove_mob_goal(g, MobGoal::RandomStroll);
        let v = level
            .spawn_mob(MobKind::GlowSquid, Vec3::new(10.5, 83., 8.5))
            .unwrap();
        level.set_mob_no_ai(v, true);
        for _ in 0..20 {
            level.tick().await;
        }
        assert_eq!(level.mob_target(g), Some(None));
        level.set_entity_position(v, Vec3::new(15.5, 83., 8.5));
        tick_until_goal(&mut level, g, MobGoal::GuardianBeam).await;
        for _ in 0..14 {
            level.tick().await;
        }
        assert!(level.mob_guardian_beam_ticks(g).unwrap() > 0);
        let p = level.entity_position(g).unwrap();
        level.set_entity_position(v, Vec3::new(p.x + 2.5, p.y, p.z));
        level.tick().await;
        if name == "elder_guardian" {
            assert!(level.mob_guardian_beam_ticks(g).unwrap() > 0);
            level
                .set_world_block(
                    BlockPos::new(10, (p.y + 0.6).floor() as i32, 8),
                    GameRegistries::global()
                        .block_state_id("minecraft:stone")
                        .unwrap(),
                )
                .await;
            level.tick().await;
        }
        assert_eq!(level.mob_guardian_beam_ticks(g), Some(0));
        assert_eq!(level.mob_target(g), Some(None));
    }
}

#[tokio::test]
async fn a7_guardian_idle() {
    let (mut level, _rx) = a4_scene().await;
    marine_pool(&level, 94);
    let pos = Vec3::new(10.5, 84., 8.5);
    let g = level
        .spawn_mob(MobKind::by_name("elder_guardian").unwrap(), pos)
        .unwrap();
    let other = level
        .spawn_mob(MobKind::Guardian, Vec3::new(14.5, 84., 8.5))
        .unwrap();
    level.set_mob_no_ai(other, true);
    level.set_entity_position(1, Vec3::new(11.5, 84., 12.5));
    level.tick().await;
    level.set_entity_position(g, Vec3::new(29.5, 84., 8.5));
    tick_until_goal(&mut level, g, MobGoal::GuardianHome).await;
    assert!(!level.mob_path(g).unwrap().is_empty());
    level.remove_mob_goal(g, MobGoal::GuardianHome);
    level.set_entity_position(g, pos);
    level.set_entity_velocity(g, Vec3::ZERO);
    assert!(level.hurt(g, Some(other), DamageKind::Melee, 1.));
    tick_until_goal(&mut level, g, MobGoal::RandomStroll).await;
    level.remove_mob_goal(g, MobGoal::RandomStroll);
    let mut seen = [false; 3];
    for _ in 0..2000 {
        level.set_entity_position(g, pos);
        level.set_entity_velocity(g, Vec3::ZERO);
        level.set_entity_position(other, Vec3::new(14.5, 84., 8.5));
        level.tick().await;
        for (i, goal) in [
            MobGoal::LookAtGuardian,
            MobGoal::LookAtPlayer,
            MobGoal::RandomLookAround,
        ]
        .into_iter()
        .enumerate()
        {
            if !seen[i] && level.mob_is_goal_running(g, goal) {
                seen[i] = true;
                level.remove_mob_goal(g, goal);
            }
        }
        if seen.iter().all(|s| *s) {
            break;
        }
    }
    assert_eq!(seen, [true; 3]);
}

#[tokio::test]
async fn a7_guardians_match_dedicated_paper() {
    let frames = paper_ai_frames(
        include_str!("fixtures/ai/a7_guardians.json"),
        &["--guardians"],
    );
    let (mut level, _rx) = a4_scene().await;
    marine_pool(&level, 86);
    let mut victims = vec![];
    for (x, kind) in [(7.5, "guardian"), (32.5, "elder_guardian")] {
        let v = level
            .spawn_mob(MobKind::by_name("squid").unwrap(), Vec3::new(x, 80., 16.5))
            .unwrap();
        level.set_mob_no_ai(v, true);
        victims.push(v);
        level
            .spawn_mob(MobKind::by_name(kind).unwrap(), Vec3::new(x, 80., 8.5))
            .unwrap();
    }
    let mut last = 0;
    for f in frames {
        let tick = f["tick"].as_u64().unwrap();
        for _ in last..tick {
            level.tick().await;
        }
        for (i, key) in ["normal", "elder"].into_iter().enumerate() {
            assert_eq!(
                level.entity_health(victims[i]),
                Some(f[key].as_f64().unwrap() as f32),
                "{key} tick {tick}"
            );
        }
        last = tick;
    }
}

#[tokio::test]
async fn a7_guardian_thorns_and_fatigue() {
    for (mode, old, expected) in [
        (GameMode::Survival, 0, true),
        (GameMode::Creative, 0, false),
        (GameMode::Survival, 1500, false),
        (GameMode::Adventure, 100, true),
    ] {
        let (mut level, mut rx) = a4_scene().await;
        let elder = level
            .spawn_mob(
                MobKind::by_name("elder_guardian").unwrap(),
                Vec3::new(9.5, 80., 9.5),
            )
            .unwrap();
        let tag = level.entity_to_nbt(elder).unwrap();
        level.remove_entity(elder);
        let g = 1199;
        assert!(level.spawn_entity_from_nbt(g, &tag));
        level.with_player_mut(1, |p| p.game_mode = mode);
        if old > 0 {
            level.apply_effect(1, "minecraft:mining_fatigue", old, 2);
        }
        drain(&mut rx);
        level.tick().await;
        assert_eq!(
            drain(&mut rx)
                .iter()
                .any(|p| p.id == ids::PLAY_CB_GAME_EVENT && p.body.first() == Some(&10)),
            expected
        );
        if expected {
            assert_eq!(
                level.with_player(1, |p| p
                    .effects
                    .iter()
                    .any(|e| e.amplifier == 2 && e.duration >= 5999)),
                Some(true)
            );
        }
        if mode == GameMode::Survival {
            assert!(level.hurt(g, Some(1), DamageKind::Melee, 1.));
            assert_eq!(level.entity_health(1), Some(18.));
        }
    }
}

fn turtle(level: &mut ServerLevel, x: f64, age: i32, egg: bool) -> i32 {
    use zcraft::nbt::NbtTag;
    let id = level
        .spawn_mob(MobKind::by_name("turtle").unwrap(), Vec3::new(x, 80., 8.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(id).unwrap();
    assert!(matches!(tag.get("home_pos"),Some(NbtTag::IntArray(p)) if p==&[x as i32,80,8]));
    tag.insert("Age", NbtTag::Int(age));
    tag.insert("has_egg", NbtTag::Byte(i8::from(egg)));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    id
}

#[tokio::test]
async fn a7_turtle_nest() {
    let frames = paper_ai_frames(include_str!("fixtures/ai/a7_turtles.json"), &["--turtles"]);
    let (mut level, _rx) = a4_scene().await;
    let p = BlockPos::new(8, 80, 8);
    let regs = GameRegistries::global();
    level
        .set_world_block(
            p.offset(0, -2, 0),
            regs.block_state_id("minecraft:stone").unwrap(),
        )
        .await;
    level
        .set_world_block(
            p.offset(0, -1, 0),
            regs.block_state_id("minecraft:sand").unwrap(),
        )
        .await;
    let nest = turtle(&mut level, 8.5, 6000, true);
    let young = turtle(&mut level, 20.5, -2, false);
    let mut last = 0;
    for f in frames {
        let tick = f["tick"].as_u64().unwrap();
        for _ in last..tick {
            level.tick().await;
        }
        let tag = level.entity_to_nbt(nest).unwrap();
        assert_eq!(
            tag.get_byte("has_egg"),
            Some(f["carrying"].as_i64().unwrap() as i8),
            "tick {tick}"
        );
        let age = level
            .entity_to_nbt(young)
            .unwrap()
            .get_int("Age")
            .unwrap_or(0);
        assert_eq!(age, f["age"].as_i64().unwrap() as i32);
        let state = level.get_world_block(p).await;
        assert_eq!(
            regs.block_name_static_from_state(state) == Some("minecraft:turtle_egg"),
            f["nest"].as_bool().unwrap()
        );
        if tick == 200 {
            assert!(level.mob_is_goal_running(nest, MobGoal::TurtleLayEgg));
        }
        if tick >= 201 {
            assert!(matches!(
                BlockStateTable::global().get_property(state, "eggs"),
                Some("1" | "2" | "3" | "4")
            ));
        }
        last = tick;
    }
    let scute = ItemStack::from_name("minecraft:turtle_scute", 1).unwrap();
    assert_eq!(level.count_item_entities(|e| e.stack == scute), 1);
}

#[tokio::test]
async fn a7_turtle_breed() {
    let (mut level, h, _rx) = a4_scene_handle().await;
    let a = turtle(&mut level, 10.5, 0, false);
    let b = turtle(&mut level, 12., 0, false);
    level.set_entity_position(1, Vec3::new(11.5, 80., 10.5));
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory
            .set(36, ItemStack::from_name("minecraft:seagrass", 2).unwrap());
    });
    tick_until_goal(&mut level, a, MobGoal::TemptFood).await;
    for target_id in [a, b] {
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id,
            hand: 0,
        });
    }
    tick_until_goal(&mut level, a, MobGoal::Breed).await;
    for _ in 0..70 {
        level.tick().await;
    }
    let tags = [a, b].map(|id| level.entity_to_nbt(id).unwrap());
    assert_eq!(
        tags.iter()
            .filter(|t| t.get_byte("has_egg") == Some(1))
            .count(),
        1
    );
    assert!(tags.iter().all(|t| t.get_int("Age").unwrap_or(0) > 5900));
    assert_eq!(
        level.with_player(1, |p| p.inventory.get(36).is_empty()),
        Some(true)
    );
}

#[tokio::test]
async fn a7_turtle_movement() {
    let (mut level, mut rx) = a4_scene().await;
    let id = turtle(&mut level, 10.5, 0, false);
    level.set_entity_position(1, Vec3::new(11.5, 80., 12.5));
    let mut seen = [false; 2];
    for _ in 0..1200 {
        drain(&mut rx);
        level.tick().await;
        for (i, goal) in [MobGoal::RandomStroll, MobGoal::LookAtPlayer]
            .into_iter()
            .enumerate()
        {
            if !seen[i] && level.mob_is_goal_running(id, goal) {
                seen[i] = true;
                level.remove_mob_goal(id, goal);
            }
        }
        if seen == [true; 2] {
            break;
        }
    }
    assert_eq!(seen, [true; 2]);
    level.remove_entity(id);
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    for x in 15..=30 {
        for z in 6..=12 {
            for y in 78..=80 {
                level
                    .chunks
                    .get_loaded_sync(ChunkPos::new(x / 16, 0))
                    .unwrap()
                    .write()
                    .unwrap()
                    .set_block((x % 16) as usize, y, z, water);
            }
        }
    }
    let baby = turtle(&mut level, 10.5, -1000, false);
    tick_until_goal(&mut level, baby, MobGoal::TurtleWater).await;
    for _ in 0..120 {
        drain(&mut rx);
        level.tick().await;
        if level.mob_is_goal_running(baby, MobGoal::TurtleTravel) {
            break;
        }
    }
    assert!(
        level.mob_is_goal_running(baby, MobGoal::TurtleTravel),
        "{:?}",
        level.entity_position(baby)
    );
    let id = turtle(&mut level, 9.5, 0, false);
    assert!(level.hurt(id, Some(1), DamageKind::Melee, 1.));
    tick_until_goal(&mut level, id, MobGoal::Panic).await;
    let home = turtle(&mut level, 6.5, 6000, true);
    level.set_entity_position(home, Vec3::new(19.5, 80., 8.5));
    tick_until_goal(&mut level, home, MobGoal::TurtleHome).await;
    for _ in 0..120 {
        drain(&mut rx);
        level.tick().await;
        if level.entity_position(home).unwrap().x < 13.5 {
            break;
        }
    }
    assert!(
        level.entity_position(home).unwrap().x < 13.5,
        "{:?}",
        level.entity_position(home)
    );
}

#[tokio::test]
async fn a7_tadpole_brain() {
    check_fish_movement("tadpole").await;
    let (mut level, mut rx) = a4_scene().await;
    marine_pool(&level, 92);
    let id = level
        .spawn_mob(
            MobKind::by_name("tadpole").unwrap(),
            Vec3::new(10.5, 84., 8.5),
        )
        .unwrap();
    level.set_entity_position(1, Vec3::new(17.5, 84., 8.5));
    level.with_player_mut(1, |p| {
        p.inventory
            .set(36, ItemStack::from_name("minecraft:slime_ball", 1).unwrap())
    });
    assert_eq!(level.mob_brain_activity(id), Some(Activity::Idle));
    for _ in 0..40 {
        level.tick().await;
        drain(&mut rx);
        if level.mob_brain_has_memory(id, MemoryModuleType::TemptingPlayer) {
            break;
        }
    }
    assert_eq!(
        level.mob_brain_memory(id, MemoryModuleType::TemptingPlayer),
        Some(MemoryValue::Entity(1))
    );
    assert!(level.hurt(id, Some(1), DamageKind::Melee, 1.));
    for _ in 0..30 {
        level.tick().await;
        if level.mob_brain_has_memory(id, MemoryModuleType::IsPanicking) {
            break;
        }
    }
    assert!(level.mob_brain_has_memory(id, MemoryModuleType::IsPanicking));
}

#[tokio::test]
async fn a7_frogs_match_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a7_frogs.json"), &["--frogs"]);
    let (mut level, h, mut rx) = a4_scene_handle().await;
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    level.set_world_block(BlockPos::new(8, 80, 8), water).await;
    let tadpole = MobKind::by_name("tadpole").unwrap();
    let frog = MobKind::by_name("frog").unwrap();
    let t = level.spawn_mob(tadpole, Vec3::new(8.5, 80., 8.5)).unwrap();
    let mut tag = level.entity_to_nbt(t).unwrap();
    tag.insert("Age", NbtTag::Int(23998));
    level.remove_entity(t);
    assert!(level.spawn_entity_from_nbt(t, &tag));
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for x in 21..=25 {
        for z in 6..=10 {
            if x == 21 || x == 25 || z == 6 || z == 10 {
                for y in 80..=82 {
                    level.set_world_block(BlockPos::new(x, y, z), stone).await;
                }
            }
        }
    }
    let parents = [22.5, 23.5].map(|x| level.spawn_mob(frog, Vec3::new(x, 80., 8.5)).unwrap());
    level.set_entity_position(1, Vec3::new(23., 80., 9.5));
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory
            .set(36, ItemStack::from_name("minecraft:slime_ball", 2).unwrap());
    });
    for target_id in parents {
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id,
            hand: 0,
        });
    }
    let mut last = 0;
    for f in frames {
        let tick = f["tick"].as_u64().unwrap();
        for _ in last..tick {
            level.tick().await;
            drain(&mut rx);
        }
        assert_eq!(level.has_entity(t), f["tadpole"].as_bool().unwrap());
        let converted: Vec<_> = level
            .find_mobs_by_kind(frog)
            .into_iter()
            .filter(|id| !parents.contains(id))
            .collect();
        assert_eq!(
            converted.len(),
            usize::from(f["converted"].as_bool().unwrap())
        );
        if let Some(&id) = converted.first() {
            assert_eq!(
                level
                    .entity_to_nbt(id)
                    .unwrap()
                    .get_byte("PersistenceRequired"),
                Some(1)
            );
            assert!(level.mob_brain_activity(id).is_some());
            if tick == 2 {
                assert!(matches!(
                    level.mob_brain_memory(id, MemoryModuleType::LongJumpCooldownTicks),
                    Some(MemoryValue::Int(100..=140))
                ));
            }
        }
        for &id in &parents {
            let nbt = level.entity_to_nbt(id).unwrap();
            assert_eq!(
                nbt.get_int("Age").unwrap_or_default() > 0,
                f["paired"].as_bool().unwrap(),
                "{tick} {nbt:?}"
            );
        }
        last = tick;
    }
    assert_eq!(
        parents
            .iter()
            .filter(|&&id| level.mob_brain_has_memory(id, MemoryModuleType::IsPregnant))
            .count(),
        1
    );
}

#[tokio::test]
async fn a7_frogspawn_hatches_once() {
    let (mut level, _rx) = a4_scene().await;
    let p = BlockPos::new(9, 80, 8);
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    let egg = GameRegistries::global()
        .block_state_id("minecraft:frogspawn")
        .unwrap();
    level.set_world_block(p.offset(0, -1, 0), water).await;
    let frog = level
        .spawn_mob(MobKind::by_name("frog").unwrap(), Vec3::new(8.5, 80., 8.5))
        .unwrap();
    assert!(level.set_mob_brain_memory(frog, MemoryModuleType::IsPregnant, MemoryValue::Unit));
    for _ in 0..8 {
        level.tick().await;
        if level.get_world_block(p).await == egg {
            break;
        }
    }
    assert_eq!(level.get_world_block(p).await, egg);
    assert!(!level.mob_brain_has_memory(frog, MemoryModuleType::IsPregnant));
    level.remove_entity(frog);
    let other = p.offset(3, 0, 0);
    level.set_world_block(other.offset(0, -1, 0), water).await;
    level.set_world_block(other, egg).await;
    level.set_world_block(other.offset(0, -1, 0), 0).await;
    assert_eq!(level.get_world_block(other).await, 0);
    level.current_tick += 3598;
    level.tick().await;
    assert_eq!(level.get_world_block(p).await, egg);
    level.current_tick += 8401;
    level.tick().await;
    assert_eq!(level.get_world_block(p).await, 0);
    let tadpole = MobKind::by_name("tadpole").unwrap();
    let ids = level.find_mobs_by_kind(tadpole);
    assert!((2..=5).contains(&ids.len()));
    for &id in &ids {
        assert_eq!(
            level
                .entity_to_nbt(id)
                .unwrap()
                .get_byte("PersistenceRequired"),
            Some(1)
        );
    }
    level.tick().await;
    assert_eq!(level.find_mobs_by_kind(tadpole).len(), ids.len());
}

#[tokio::test]
async fn a7_hunters_match_dedicated_paper() {
    let frames = paper_ai_frames(include_str!("fixtures/ai/a7_hunters.json"), &["--hunters"]);
    let (mut level, mut rx) = a4_scene().await;
    level
        .dimensions
        .get_mut("minecraft:overworld")
        .unwrap()
        .entity_activation
        .water = 0;
    let mut pairs = Vec::new();
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    let glass = GameRegistries::global()
        .block_state_id("minecraft:glass")
        .unwrap();
    for (x, name) in [(8, "axolotl"), (22, "nautilus"), (36, "zombie_nautilus")] {
        for dx in -1..=1 {
            for y in 79..=81 {
                for z in 7..=9 {
                    let chunk = level
                        .chunks
                        .get_loaded_sync(ChunkPos::new(x >> 4, 0))
                        .unwrap();
                    chunk.write().unwrap().set_block(
                        ((x + dx) & 15) as usize,
                        y,
                        z as usize,
                        if (dx, y, z) == (0, 80, 8) {
                            water
                        } else {
                            glass
                        },
                    );
                }
            }
        }
        let pos = Vec3::new(f64::from(x) + 0.5, 80., 8.5);
        let id = level
            .spawn_mob(MobKind::by_name(name).unwrap(), pos)
            .unwrap();
        let squid = level
            .spawn_mob(MobKind::by_name("squid").unwrap(), pos)
            .unwrap();
        level.set_mob_no_ai(squid, true);
        pairs.push((name, id, squid));
    }
    let mut last = 0;
    for frame in frames {
        let tick = frame["tick"].as_u64().unwrap();
        if tick == 65 {
            for &(_, id, squid) in &pairs[1..] {
                assert!(level.hurt(id, Some(squid), DamageKind::Melee, 1.));
                assert_eq!(
                    level.mob_brain_memory_ttl(id, MemoryModuleType::AngryAt),
                    Some(400)
                );
            }
        }
        for _ in last..tick {
            level.tick().await;
            drain(&mut rx);
        }
        last = tick;
        for &(name, id, squid) in &pairs {
            let hp = level.entity_health(squid).unwrap();
            if name == "axolotl" {
                assert_eq!(
                    hp < 10.,
                    frame["hunting"].as_bool().unwrap(),
                    "tick {tick}, hp {hp}"
                );
            } else {
                assert_eq!(
                    f64::from(hp),
                    frame[name].as_f64().unwrap(),
                    "{name} tick {tick}"
                );
                assert_eq!(
                    level.mob_brain_has_memory(id, MemoryModuleType::ChargeCooldownTicks),
                    tick == 65
                );
                assert_eq!(level.mob_brain_activity(id), Some(Activity::Idle));
            }
        }
    }
}

#[tokio::test]
async fn a7_nautilus_ride() {
    for name in ["nautilus", "zombie_nautilus"] {
        let (mut level, h, mut rx) = a4_scene_handle().await;
        marine_pool(&level, 96);
        let pos = Vec3::new(10.5, 85., 8.5);
        let id = level
            .spawn_mob(MobKind::by_name(name).unwrap(), pos)
            .unwrap();
        level.set_entity_position(1, Vec3::new(11.5, 85., 8.5));
        level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
        level.set_ai_random_seed(0);
        for _ in 0..35 {
            level.with_player_mut(1, |p| {
                p.inventory.set(
                    36,
                    ItemStack::from_name("minecraft:pufferfish_bucket", 1).unwrap(),
                )
            });
            h.send(LevelAction::PlayerInteract {
                entity_id: 1,
                target_id: id,
                hand: 0,
            });
            level.tick().await;
            drain(&mut rx);
            assert_eq!(
                level.with_player(1, |p| p.inventory.get(36).clone()),
                ItemStack::from_name("minecraft:water_bucket", 1)
            );
            if level.mob_owner_uuid(id).flatten().is_some() {
                break;
            }
        }
        assert_eq!(level.mob_owner_uuid(id), Some(level.entity_uuid(1)));
        level.with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:saddle", 1).unwrap())
        });
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
        level.tick().await;
        let tag = level.entity_to_nbt(id).unwrap();
        assert!(
            tag.get_compound("equipment")
                .unwrap()
                .get_compound("saddle")
                .is_some()
        );
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        assert_eq!(level.mob_owner_uuid(id), Some(level.entity_uuid(1)));
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
        level.tick().await;
        assert_eq!(
            level.with_player(1, |p| p.riding_vehicle_id),
            Some(Some(id))
        );
        level.set_entity_transform(1, pos, Some(0.), Some(-60.), false);
        level.with_living_mut(1, |l| l.air_supply = 100);
        h.send(LevelAction::PlayerInput {
            entity_id: 1,
            flags: 1,
        });
        h.send(LevelAction::PlayerCommandState {
            entity_id: 1,
            action: 3,
            data: 90,
        });
        level.tick().await;
        assert!(level.has_effect(1, "minecraft:breath_of_the_nautilus"));
        assert_eq!(level.entity_living(1).unwrap().air_supply, 100);
        assert!(
            level.entity_velocity(id).unwrap().y > 0.7,
            "{name} {:?}",
            level.entity_velocity(id)
        );
        level.set_entity_velocity(id, Vec3::ZERO);
        h.send(LevelAction::PlayerCommandState {
            entity_id: 1,
            action: 3,
            data: 90,
        });
        level.tick().await;
        let y = level.entity_velocity(id).unwrap().y;
        assert!(y > 0. && y < 0.1, "{name} {y}");
        h.send(LevelAction::PlayerInput {
            entity_id: 1,
            flags: 32,
        });
        level.tick().await;
        assert_eq!(level.with_player(1, |p| p.riding_vehicle_id), Some(None));
        for _ in 0..65 {
            level.tick().await;
            drain(&mut rx);
        }
        assert!(!level.has_effect(1, "minecraft:breath_of_the_nautilus"));
    }
}

#[tokio::test]
async fn a7_nautilus_interrupts_charge() {
    for name in ["nautilus", "zombie_nautilus"] {
        let (mut level, mut rx) = a4_scene().await;
        marine_pool(&level, 93);
        let pos = Vec3::new(8.5, 84., 8.5);
        let id = level
            .spawn_mob(MobKind::by_name(name).unwrap(), pos)
            .unwrap();
        level.set_entity_position(1, Vec3::new(16.5, 84., 8.5));
        level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
        assert!(matches!(
            level.mob_brain_memory(id, MemoryModuleType::AttackTargetCooldown),
            Some(MemoryValue::Int(2400..=3600))
        ));
        level.tick().await;
        assert_eq!(level.mob_target(id), Some(None));
        assert!(level.hurt(id, Some(1), DamageKind::Melee, 1.));
        level.tick().await;
        assert_eq!(level.mob_target(id), Some(Some(1)));
        assert_eq!(level.mob_brain_activity(id), Some(Activity::Fight));
        assert!(level.entity_velocity(id).unwrap().x > 0.4);
        level.with_player_mut(1, |p| {
            p.inventory
                .set(36, ItemStack::from_name("minecraft:cod", 1).unwrap())
        });
        level.set_mob_brain_memory(id, MemoryModuleType::TemptingPlayer, MemoryValue::Entity(1));
        level.tick().await;
        assert_eq!(level.mob_target(id), Some(None));
        assert_eq!(
            level.mob_brain_memory(id, MemoryModuleType::ChargeCooldownTicks),
            Some(MemoryValue::Int(80))
        );
        assert_eq!(level.mob_brain_activity(id), Some(Activity::Idle));
        level.set_mob_owner_uuid(id, level.entity_uuid(1));
        level.with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()));
        for _ in 0..85 {
            level.tick().await;
            drain(&mut rx);
        }
        assert!(!level.mob_brain_has_memory(id, MemoryModuleType::ChargeCooldownTicks));
        assert!(!level.mob_brain_has_memory(id, MemoryModuleType::TemptingPlayer));
        assert_eq!(level.mob_target(id), Some(None));
    }
}

#[tokio::test]
async fn a7_axolotl_follows_adult() {
    let (mut level, mut rx) = a4_scene().await;
    marine_pool(&level, 93);
    let kind = MobKind::by_name("axolotl").unwrap();
    let adult = level.spawn_mob(kind, Vec3::new(16.5, 84., 8.5)).unwrap();
    level.set_mob_no_ai(adult, true);
    let baby = level
        .spawn_baby_mob("minecraft:overworld", kind, Vec3::new(8.5, 84., 8.5))
        .unwrap();
    for _ in 0..45 {
        level.tick().await;
        drain(&mut rx);
        if level.mob_brain_has_memory(baby, MemoryModuleType::NearestVisibleAdult) {
            break;
        }
    }
    assert_eq!(
        level.mob_brain_memory(baby, MemoryModuleType::NearestVisibleAdult),
        Some(MemoryValue::Entity(adult))
    );
    assert!(
        matches!(level.mob_brain_memory(baby,MemoryModuleType::WalkTarget),Some(MemoryValue::WalkTarget(w)) if matches!(w.target,zcraft::entity::BrainPositionTarget::Entity{id,..} if id==adult))
    );
    level.remove_entity(adult);
    level.tick().await;
    assert!(!level.mob_brain_has_memory(baby, MemoryModuleType::NearestVisibleAdult));
}

#[tokio::test]
async fn a7_nautilus_breeding_inherits_owner() {
    let (mut level, h, mut rx) = a4_scene_handle().await;
    marine_pool(&level, 90);
    let kind = MobKind::by_name("nautilus").unwrap();
    let parents = [10., 11.].map(|x| level.spawn_mob(kind, Vec3::new(x, 84., 8.5)).unwrap());
    let owner = level.entity_uuid(1);
    level.set_entity_position(1, Vec3::new(10.5, 84., 10.));
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory
            .set(36, ItemStack::from_name("minecraft:cod", 2).unwrap());
    });
    for id in parents {
        level.set_mob_owner_uuid(id, owner);
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
    }
    for tick in 1..=150 {
        for (id, x) in parents.into_iter().zip([10., 11.]) {
            level.set_entity_position(id, Vec3::new(x, 84., 8.5));
        }
        level.tick().await;
        drain(&mut rx);
        let family = level.find_mobs_by_kind(kind);
        if tick < 60 {
            assert_eq!(family.len(), 2);
        }
        if family.len() == 3 {
            let baby = family.into_iter().find(|id| !parents.contains(id)).unwrap();
            assert_eq!(level.mob_is_baby(baby), Some(true));
            assert_eq!(level.mob_owner_uuid(baby), Some(owner));
            return;
        }
    }
    panic!("no nautilus offspring");
}

#[tokio::test]
async fn a8_fireball_cadence() {
    let mut launches = Vec::new();
    for (kind, goal) in [
        (MobKind::Blaze, MobGoal::BlazeAttack),
        (MobKind::Ghast, MobGoal::GhastShoot),
    ] {
        let (mut level, mut rx) = a4_scene().await;
        let p = Vec3::new(8.5, 83., 8.5);
        level.with_player_mut(1, |v| v.game_mode = GameMode::Survival);
        level.set_entity_position(1, Vec3::new(8.5, 83., 24.5));
        let id = level.spawn_mob(kind, p).unwrap();
        let mut events = Vec::new();
        let mut elapsed = 0;
        for _ in 0..410 {
            level.set_entity_position(id, p);
            level.set_entity_velocity(id, Vec3::ZERO);
            level.tick().await;
            if level.mob_is_goal_running(id, goal) {
                elapsed += 1;
            }
            for packet in drain(&mut rx) {
                if packet.id == ids::PLAY_CB_LEVEL_EVENT {
                    let code = i32::from_be_bytes(packet.body[..4].try_into().unwrap());
                    if matches!(code, 1015 | 1016 | 1018) {
                        events.push((elapsed, code));
                        if code != 1015 {
                            launches.push(serde_json::json!({"tick":elapsed,"mob":kind.entity_type_name().trim_start_matches("minecraft:")}));
                        }
                    }
                }
            }
            if elapsed == 85 {
                break;
            }
        }
        if kind == MobKind::Blaze {
            assert_eq!(events, [(61, 1018), (67, 1018), (73, 1018)]);
        } else {
            assert!(level.mob_is_goal_running(id, MobGoal::GhastLook));
            assert_eq!(events, [(10, 1015), (20, 1016), (70, 1015), (80, 1016)]);
        }
        assert!(level.remove_mob_goal(id, goal));
        assert!(!level.mob_is_goal_running(id, goal));
    }
    launches.sort_by_key(|v| v["tick"].as_i64());
    assert_eq!(
        launches,
        paper_ai_frames(include_str!("fixtures/ai/a8_fire.json"), &["--fire"])
    );
}

#[tokio::test]
async fn a8_blaze_restriction_and_retaliation() {
    use zcraft::nbt::NbtTag;
    let (mut level, mut rx) = a4_scene().await;
    let id = level
        .spawn_mob(MobKind::Blaze, Vec3::new(8.5, 80., 8.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert("home_pos", NbtTag::IntArray(vec![16, 80, 8]));
    tag.insert("home_radius", NbtTag::Int(4));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    tick_until_goal(&mut level, id, MobGoal::GuardianHome).await;
    assert_eq!(
        level.entity_to_nbt(id).unwrap().get_int("home_radius"),
        Some(4)
    );
    let other = level
        .spawn_mob(MobKind::Blaze, Vec3::new(9.5, 80., 8.5))
        .unwrap();
    let source = level
        .spawn_mob(MobKind::Cow, Vec3::new(18.5, 80., 8.5))
        .unwrap();
    level.set_mob_no_ai(source, true);
    assert!(level.hurt(id, Some(source), DamageKind::Melee, 1.));
    for _ in 0..8 {
        level.tick().await;
        drain(&mut rx);
    }
    assert_eq!(level.mob_target(id), Some(Some(source)));
    assert_eq!(level.mob_target(other), Some(Some(source)));
    assert!(level.mob_is_goal_running(id, MobGoal::BlazeAttack));
    assert!(!level.mob_is_goal_running(id, MobGoal::GuardianHome));
}

#[tokio::test]
async fn a8_zombified_piglin_goals() {
    let (mut level, mut rx) = a4_scene().await;
    let pos = Vec3::new(8.5, 80., 8.5);
    let kind = MobKind::ZombifiedPiglin;
    let id = level.spawn_mob(kind, pos).unwrap();
    level.with_player_mut(1, |p| p.game_mode = GameMode::Survival);
    level.ai_budget.max_path_searches = 0;
    level.set_entity_position(1, Vec3::new(14.5, 80., 8.5));
    assert!(level.set_mob_main_hand(id, ItemStack::from_name("minecraft:iron_spear", 1).unwrap()));
    for _ in 0..12 {
        level.tick().await;
    }
    assert_eq!(level.mob_target(id), Some(None));
    assert!(level.hurt(id, Some(1), DamageKind::Melee, 1.));
    tick_until_goal(&mut level, id, MobGoal::SpearUse).await;
    assert!(!level.mob_is_goal_running(id, MobGoal::MeleeChase));
    assert!(level.set_mob_main_hand(id, ItemStack::empty()));
    tick_until_goal(&mut level, id, MobGoal::MeleeChase).await;
    let peer = level.spawn_mob(kind, Vec3::new(8.5, 80., 13.5)).unwrap();
    for _ in 0..130 {
        level.set_entity_position(id, pos);
        level.tick().await;
        drain(&mut rx);
        if level.mob_target(peer) == Some(Some(1)) {
            break;
        }
    }
    assert_eq!(level.mob_target(peer), Some(Some(1)));
    for goal in [
        MobGoal::BreakDoor,
        MobGoal::AttackTurtleEgg,
        MobGoal::RandomStroll,
        MobGoal::LookAtPlayer,
        MobGoal::RandomLookAround,
    ] {
        assert!(level.remove_mob_goal(id, goal));
    }
    assert!(!level.remove_mob_goal(id, MobGoal::MoveThroughVillage));
}

#[tokio::test]
async fn a8_armadillo_danger() {
    let (mut level, h, _rx) = a4_scene_handle().await;
    let id = level
        .spawn_mob(
            MobKind::by_name("minecraft:armadillo").unwrap(),
            Vec3::new(12., 80., 10.),
        )
        .unwrap();
    let state = |l: &ServerLevel| {
        l.entity_to_nbt(id)
            .unwrap()
            .get_string("state")
            .unwrap()
            .to_owned()
    };
    level.tick().await;
    assert_eq!(state(&level), "idle");
    level.with_player_mut(1, |p| {
        p.sprinting = true;
        p.game_mode = GameMode::Survival;
        p.inventory
            .set(36, ItemStack::from_name("minecraft:brush", 1).unwrap());
    });
    for _ in 0..40 {
        level.tick().await;
        if state(&level) == "rolling" {
            break;
        }
    }
    assert_eq!(state(&level), "rolling");
    for _ in 0..12 {
        level.tick().await;
    }
    assert_eq!(state(&level), "scared");
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    });
    level.tick().await;
    let scute = ItemStack::from_name("minecraft:armadillo_scute", 1).unwrap();
    assert_eq!(level.count_item_entities(|i| i.stack == scute), 1);
    assert_eq!(
        level.with_player(1, |p| p.inventory.get(36).components().damage),
        Some(Some(16))
    );
    level.with_player_mut(1, |p| p.sprinting = false);
    for _ in 0..55 {
        level.tick().await;
    }
    assert_eq!(state(&level), "unrolling");
    level.with_player_mut(1, |p| p.sprinting = true);
    for _ in 0..6 {
        level.tick().await;
    }
    assert_eq!(state(&level), "scared");
    let hp = level.entity_health(id).unwrap();
    assert!(level.hurt(id, Some(1), DamageKind::Melee, 5.));
    assert_eq!(level.entity_health(id), Some(hp - 2.));
    level.set_entity_position(1, Vec3::new(40., 80., 10.));
    for _ in 0..85 {
        level.tick().await;
    }
    assert_eq!(state(&level), "idle");
}

#[tokio::test]
async fn a8_armadillo_matches_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(
        include_str!("fixtures/ai/a8_armadillo.json"),
        &["--armadillo"],
    );
    let (mut level, _rx) = a4_scene().await;
    let id = level
        .spawn_mob(
            MobKind::by_name("minecraft:armadillo").unwrap(),
            Vec3::new(8.5, 80., 8.5),
        )
        .unwrap();
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert("scute_time", NbtTag::Int(2));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    let husk = level
        .spawn_mob(
            MobKind::by_name("minecraft:husk").unwrap(),
            Vec3::new(9.5, 80., 8.5),
        )
        .unwrap();
    level.set_mob_no_ai(husk, true);
    let mut tick = 0;
    for frame in frames {
        while tick < frame["tick"].as_u64().unwrap() {
            level.tick().await;
            tick += 1;
        }
        let tag = level.entity_to_nbt(id).unwrap();
        assert_eq!(
            tag.get_string("state"),
            frame["state"].as_str(),
            "tick {tick}"
        );
        if tick == 45 {
            assert!((5957..=11956).contains(&tag.get_int("scute_time").unwrap()));
            let scute = ItemStack::from_name("minecraft:armadillo_scute", 1).unwrap();
            assert_eq!(level.count_item_entities(|i| i.stack == scute), 1);
            level.set_entity_position(husk, Vec3::new(32., 80., 8.));
        }
    }
}

#[tokio::test]
async fn a8_goat_ram() {
    use zcraft::entity::{MemoryModuleType as Mem, MemoryValue};
    let frames = paper_ai_frames(include_str!("fixtures/ai/a8_goat.json"), &["--goat"]);
    for case in ["impact", "lost", "horn", "moved"] {
        let (mut level, mut rx) = a4_scene().await;
        let goat = level
            .spawn_mob(
                MobKind::by_name("minecraft:goat").unwrap(),
                Vec3::new(8.5, 80., 8.5),
            )
            .unwrap();
        let cow = level
            .spawn_mob(MobKind::Cow, Vec3::new(15.5, 80., 8.5))
            .unwrap();
        level.set_mob_no_ai(cow, true);
        let hp = level.entity_health(cow).unwrap();
        assert!(matches!(
            level.mob_brain_memory(goat, Mem::RamCooldownTicks),
            Some(MemoryValue::Int(600..=6000))
        ));
        level.erase_mob_brain_memory(goat, Mem::RamCooldownTicks);
        let mut prepared = false;
        for tick in 1..=160 {
            level.tick().await;
            drain(&mut rx);
            if case == "impact"
                && let Some(frame) = frames.iter().find(|f| f["tick"] == tick)
            {
                assert_eq!(
                    level.entity_health(cow),
                    frame["health"].as_f64().map(|v| v as f32)
                );
            }
            if case == "moved" && tick == 15 {
                level.set_entity_position(cow, Vec3::new(8.5, 80., 15.5));
            }
            if case == "lost" && tick == 15 {
                level.remove_entity(cow);
            }
            if !prepared && level.mob_brain_has_memory(goat, Mem::RamTarget) {
                assert!(tick >= 21);
                if case == "moved" {
                    assert!(tick >= 35);
                    assert_eq!(
                        level.mob_brain_memory(goat, Mem::RamTarget),
                        Some(MemoryValue::Vec3(Vec3::new(8.5, 80., 16.)))
                    );
                }
                prepared = true;
                if case == "horn" {
                    level
                        .set_world_block(
                            BlockPos::new(10, 80, 8),
                            GameRegistries::global()
                                .block_state_id("minecraft:stone")
                                .unwrap(),
                        )
                        .await;
                }
            }
            if (case != "impact" || tick >= 100)
                && level.mob_brain_has_memory(goat, Mem::RamCooldownTicks)
            {
                break;
            }
        }
        assert_eq!(prepared, case != "lost", "{case}");
        assert!(
            level.mob_brain_has_memory(goat, Mem::RamCooldownTicks),
            "{case} {:?}",
            level.entity_position(goat)
        );
        assert!(!level.mob_brain_has_memory(goat, Mem::RamTarget));
        if matches!(case, "impact" | "moved") {
            assert_eq!(level.entity_health(cow), Some(hp - 2.));
        }
        if case == "horn" {
            let tag = level.entity_to_nbt(goat).unwrap();
            assert_ne!(tag.get_byte("HasLeftHorn"), tag.get_byte("HasRightHorn"));
            let horn = ItemStack::from_name("minecraft:goat_horn", 1).unwrap();
            assert_eq!(
                level.count_item_entities(|e| e.stack.item_id == horn.item_id),
                1
            );
        }
    }
}

#[tokio::test]
async fn a8_goat_long_jump() {
    use zcraft::entity::{MemoryModuleType as Mem, MemoryValue};
    for case in ["gap", "flat", "roof"] {
        let (mut level, _rx) = a4_scene().await;
        if case != "flat" {
            let chunk = level
                .chunks
                .get_or_load_chunk(ChunkPos::new(0, 0))
                .await
                .unwrap();
            let mut terrain = chunk.write().unwrap();
            let stone = GameRegistries::global()
                .block_state_id("minecraft:stone")
                .unwrap();
            for x in 6..=10 {
                for z in 6..=10 {
                    if (x, z) != (8, 8) {
                        terrain.set_block(x, 79, z, 0);
                    }
                    if case == "roof" {
                        terrain.set_block(x, 82, z, stone);
                    }
                }
            }
        }
        let id = level
            .spawn_mob(
                MobKind::by_name("minecraft:goat").unwrap(),
                Vec3::new(8.5, 80., 8.5),
            )
            .unwrap();
        assert!(matches!(
            level.mob_brain_memory(id, Mem::LongJumpCooldownTicks),
            Some(MemoryValue::Int(600..=1200))
        ));
        level.erase_mob_brain_memory(id, Mem::LongJumpCooldownTicks);
        let mut jumped = false;
        for tick in 1..=100 {
            level.tick().await;
            if tick <= 40 {
                assert!(!level.mob_brain_has_memory(id, Mem::LongJumpMidJump));
            }
            jumped |= level.mob_brain_has_memory(id, Mem::LongJumpMidJump)
                && level.entity_position(id).unwrap().y > 80.;
            if jumped && !level.mob_brain_has_memory(id, Mem::LongJumpMidJump) {
                break;
            }
        }
        if case != "gap" {
            assert!(!jumped, "{case}");
            assert!(matches!(
                level.mob_brain_memory(id, Mem::LongJumpCooldownTicks),
                Some(MemoryValue::Int(1..=600))
            ));
            continue;
        }
        assert!(
            jumped,
            "{:?} {:?}",
            level.entity_position(id),
            level.mob_brain_memory(id, Mem::LongJumpCooldownTicks)
        );
        let end = level.entity_position(id).unwrap();
        assert!(
            end.y >= 80. && (end.x - 8.5).abs().max((end.z - 8.5).abs()) > 2.,
            "{end:?}"
        );
        assert!(matches!(
            level.mob_brain_memory(id, Mem::LongJumpCooldownTicks),
            Some(MemoryValue::Int(599..=1200))
        ));
    }
}

#[tokio::test]
async fn a8_land_brain_growth_and_cooldown() {
    use zcraft::nbt::NbtTag;
    for name in ["minecraft:goat", "minecraft:armadillo"] {
        let (mut level, _rx) = a4_scene().await;
        let id = level
            .spawn_mob(MobKind::by_name(name).unwrap(), Vec3::new(8.5, 80., 8.5))
            .unwrap();
        for age in [-2, 2] {
            let mut tag = level.entity_to_nbt(id).unwrap();
            tag.insert("Age", NbtTag::Int(age));
            level.remove_entity(id);
            assert!(level.spawn_entity_from_nbt(id, &tag));
            level.tick().await;
            let tag = level.entity_to_nbt(id).unwrap();
            assert_eq!(tag.get_int("Age"), Some(age.signum()));
            if name == "minecraft:goat" {
                assert_eq!(tag.get_byte("HasLeftHorn"), Some(i8::from(age > 0)));
            }
            level.tick().await;
            assert_eq!(level.mob_is_baby(id), Some(false));
            let tag = level.entity_to_nbt(id).unwrap();
            assert_eq!(tag.get_int("Age").unwrap_or(0), 0);
            if name == "minecraft:goat" {
                assert_eq!(tag.get_byte("HasLeftHorn"), Some(1));
            }
        }
    }
}

#[tokio::test]
async fn a8_sniffer_dig() {
    use zcraft::entity::{MemoryModuleType as Mem, MemoryValue};
    for interrupt in [false, true] {
        let (mut level, mut rx) = a4_scene().await;
        let id = level
            .spawn_mob(
                MobKind::by_name("minecraft:sniffer").unwrap(),
                Vec3::new(16.5, 80., 8.5),
            )
            .unwrap();
        let mut searching = false;
        for _ in 0..1200 {
            level.tick().await;
            drain(&mut rx);
            searching |= level.mob_brain_has_memory(id, Mem::SnifferSniffingTarget);
            if level.mob_brain_has_memory(id, Mem::SnifferDigging) {
                break;
            }
        }
        assert!(searching);
        assert!(level.mob_brain_has_memory(id, Mem::SnifferDigging));
        let drops = |level: &ServerLevel| {
            level.count_item_entities(|e| {
                ["minecraft:pitcher_pod", "minecraft:torchflower_seeds"]
                    .iter()
                    .any(|n| Some(e.stack.item_id) == GameRegistries::global().item_id(n))
            })
        };
        for _ in 0..119 {
            level.tick().await;
            drain(&mut rx);
        }
        assert_eq!(drops(&level), 0);
        if interrupt {
            assert!(level.hurt(id, Some(1), DamageKind::Melee, 1.));
        }
        level.tick().await;
        assert_eq!(drops(&level), usize::from(!interrupt));
        for _ in 0..110 {
            level.tick().await;
            drain(&mut rx);
        }
        assert_eq!(
            level.mob_brain_has_memory(id, Mem::SniffCooldown),
            !interrupt
        );
        if !interrupt {
            let tag = level.entity_to_nbt(id).unwrap();
            level.remove_entity(id);
            assert!(level.spawn_entity_from_nbt(id, &tag));
            assert!(
                matches!(level.mob_brain_memory(id,Mem::SnifferExploredPositions),Some(MemoryValue::GlobalPosList(l)) if l.len()==1)
            );
            assert!(level.mob_brain_has_memory(id, Mem::SniffCooldown));
        }
    }
}

fn a8_click(pos: BlockPos) -> LevelAction {
    LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos,
        direction: zcraft::core::Direction::Up,
        click_x: 0.5,
        click_y: 1.,
        click_z: 0.5,
        inside: false,
        sequence: 1,
    }
}

#[tokio::test]
async fn a8_allay_delivery() {
    use MemoryModuleType as Mem;
    let (mut level, h, mut rx) = a4_scene_handle().await;
    level.level_data.mob_griefing = true;
    let pos = Vec3::new(11.5, 80.5, 10.5);
    let id = level
        .spawn_mob(MobKind::by_name("minecraft:allay").unwrap(), pos)
        .unwrap();
    let apple = ItemStack::from_name("minecraft:apple", 1).unwrap();
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory.set(36, apple.clone());
    });
    let interact = || LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    };
    h.send(interact());
    level.tick().await;
    assert_eq!(
        level.mob_brain_memory(id, Mem::LikedPlayer),
        level.entity_uuid(1).map(MemoryValue::Uuid)
    );
    assert!(!level.hurt(id, Some(1), DamageKind::Melee, 1.));
    let note = BlockPos::new(12, 80, 11);
    level
        .set_world_block(
            note,
            GameRegistries::global()
                .block_state_id("minecraft:note_block")
                .unwrap(),
        )
        .await;
    h.send(a8_click(note));
    level.tick().await;
    drain(&mut rx);
    assert_eq!(
        level.mob_brain_memory(id, Mem::LikedNoteblockPosition),
        Some(MemoryValue::GlobalPos(GlobalPos::new(
            "minecraft:overworld",
            note
        )))
    );
    let other = level
        .spawn_item_entity(ItemStack::from_name("minecraft:stone", 1).unwrap(), pos, 0)
        .unwrap();
    let source = level
        .spawn_item_entity(ItemStack::from_name("minecraft:apple", 3).unwrap(), pos, 0)
        .unwrap();
    // Keep both drops in place so the player cannot collect the control item.
    for item in [other, source] {
        assert!(level.set_entity_velocity(item, Vec3::ZERO));
    }
    for _ in 0..60 {
        level.tick().await;
        drain(&mut rx);
        if level.mob_brain_has_memory(id, Mem::ItemPickupCooldownTicks) {
            break;
        }
    }
    assert!(level.entity_position(other).is_some());
    assert!(level.entity_position(source).is_none());
    assert!(level.mob_brain_has_memory(id, Mem::ItemPickupCooldownTicks));
    assert_eq!(level.count_item_entities(|e| e.stack == apple), 1);
    for remaining in [1, 0] {
        level.tick().await;
        let tag = level.entity_to_nbt(id).unwrap();
        let inventory = tag.get_list("Inventory").unwrap();
        if remaining == 0 {
            assert!(inventory.is_empty());
        } else {
            let zcraft::nbt::NbtTag::Compound(stack) = &inventory[0] else {
                panic!()
            };
            assert_eq!(ItemStack::from_nbt(stack).unwrap().count, remaining);
        }
    }
    level.set_world_block(note, 0).await;
    level.tick().await;
    assert!(!level.mob_brain_has_memory(id, Mem::LikedNoteblockPosition));
    h.send(interact());
    level.tick().await;
    assert!(!level.mob_brain_has_memory(id, Mem::LikedPlayer));
}

#[tokio::test]
async fn a8_allay_dance() {
    let (mut level, h, _rx) = a4_scene_handle().await;
    let kind = MobKind::by_name("minecraft:allay").unwrap();
    let id = level.spawn_mob(kind, Vec3::new(12., 80.5, 10.5)).unwrap();
    let jukebox = BlockPos::new(13, 80, 11);
    level
        .set_world_block(
            jukebox,
            GameRegistries::global()
                .block_state_id("minecraft:jukebox")
                .unwrap(),
        )
        .await;
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory.set(
            36,
            ItemStack::from_name("minecraft:music_disc_13", 1).unwrap(),
        );
    });
    h.send(a8_click(jukebox));
    level.tick().await;
    level.with_player_mut(1, |p| {
        p.inventory.set(
            36,
            ItemStack::from_name("minecraft:amethyst_shard", 2).unwrap(),
        )
    });
    for _ in 0..2 {
        h.send(LevelAction::PlayerInteract {
            entity_id: 1,
            target_id: id,
            hand: 0,
        });
        level.tick().await;
    }
    let allays = level.find_mobs_by_kind(kind);
    assert_eq!(allays.len(), 2);
    for a in allays {
        assert!(matches!(
            level
                .entity_to_nbt(a)
                .unwrap()
                .get_long("DuplicationCooldown"),
            Some(5997..=6000)
        ));
    }
    h.send(a8_click(jukebox));
    level.tick().await;
    assert_eq!(
        level.count_item_entities(
            |e| e.stack == ItemStack::from_name("minecraft:music_disc_13", 1).unwrap()
        ),
        1
    );
}

async fn a8_chest(level: &mut ServerLevel, pos: BlockPos, name: &str, stack: ItemStack) {
    level
        .set_world_block(pos, GameRegistries::global().block_state_id(name).unwrap())
        .await;
    let chunk = level.chunks.get_loaded_sync(pos.chunk_pos()).unwrap();
    let mut chunk = chunk.write().unwrap();
    let Some(zcraft::world::BlockEntity::Chest { items }) = chunk.block_entity_mut(pos) else {
        panic!("no inventory at {pos:?}")
    };
    items.clear();
    if !stack.is_empty() {
        items.insert(0, stack);
    }
}

fn a8_count(level: &ServerLevel, pos: BlockPos, name: &str) -> u32 {
    let chunk = level.chunks.get_loaded_sync(pos.chunk_pos()).unwrap();
    let chunk = chunk.read().unwrap();
    let Some(zcraft::world::BlockEntity::Chest { items }) = chunk.block_entity(pos) else {
        panic!("missing chest")
    };
    items
        .values()
        .filter(|s| Some(s.item_id) == GameRegistries::global().item_id(name))
        .map(|s| u32::from(s.count))
        .sum()
}

fn a8_hand(level: &ServerLevel, id: i32) -> ItemStack {
    use zcraft::nbt::NbtTag;
    let tag = level.entity_to_nbt(id).unwrap();
    let NbtTag::Compound(item) = &tag.get_list("HandItems").unwrap()[0] else {
        panic!("missing hand")
    };
    ItemStack::from_nbt(item).unwrap_or_default()
}

#[tokio::test]
async fn a8_copper_sorting() {
    let (mut level, mut rx) = a4_scene().await;
    let apple = "minecraft:apple";
    let src = BlockPos::new(8, 80, 8);
    let wrong = BlockPos::new(10, 80, 8);
    let dest = BlockPos::new(9, 80, 10);
    a8_chest(
        &mut level,
        src,
        "minecraft:waxed_copper_chest",
        ItemStack::from_name(apple, 20).unwrap(),
    )
    .await;
    a8_chest(
        &mut level,
        wrong,
        "minecraft:chest",
        ItemStack::from_name("minecraft:stick", 1).unwrap(),
    )
    .await;
    a8_chest(
        &mut level,
        dest,
        "minecraft:trapped_chest",
        ItemStack::from_name(apple, 60).unwrap(),
    )
    .await;
    let id = level
        .spawn_mob(
            MobKind::by_name("minecraft:copper_golem").unwrap(),
            Vec3::new(9.5, 80., 8.5),
        )
        .unwrap();
    level.erase_mob_brain_memory(id, MemoryModuleType::TransportItemsCooldownTicks);
    for tick in 1..=400 {
        level.tick().await;
        drain(&mut rx);
        if tick == 59 {
            assert_eq!(a8_count(&level, src, apple), 20);
        }
        if tick == 60 {
            assert_eq!(a8_hand(&level, id).count, 16);
        }
        if a8_count(&level, dest, apple) == 76 {
            break;
        }
    }
    assert_eq!(a8_count(&level, wrong, apple), 0);
    assert_eq!(a8_count(&level, src, apple), 4);
    assert_eq!(a8_count(&level, dest, apple), 76);
    assert!(a8_hand(&level, id).is_empty());
}

#[tokio::test]
async fn a8_copper_target_removed() {
    let (mut level, h, _rx) = a4_scene_handle().await;
    let pos = BlockPos::new(11, 80, 10);
    let apple = ItemStack::from_name("minecraft:apple", 12).unwrap();
    a8_chest(&mut level, pos, "minecraft:chest", ItemStack::empty()).await;
    let id = level
        .spawn_mob(
            MobKind::by_name("minecraft:copper_golem").unwrap(),
            Vec3::new(12.5, 80., 10.5),
        )
        .unwrap();
    level.set_mob_main_hand(id, apple.clone());
    level.erase_mob_brain_memory(id, MemoryModuleType::TransportItemsCooldownTicks);
    for _ in 0..45 {
        level.tick().await;
    }
    level.set_world_block(pos, 0).await;
    for _ in 0..30 {
        level.tick().await;
    }
    assert_eq!(a8_hand(&level, id), apple);
    assert!(level.mob_brain_has_memory(id, MemoryModuleType::TransportItemsCooldownTicks));
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory
            .set(36, ItemStack::from_name("minecraft:honeycomb", 1).unwrap());
    });
    let click = || LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    };
    h.send(click());
    level.tick().await;
    let tag = level.entity_to_nbt(id).unwrap();
    assert_eq!(tag.get_long("next_weather_age"), Some(-2));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    assert_eq!(a8_hand(&level, id), apple);
    level.with_player_mut(1, |p| {
        p.inventory
            .set(36, ItemStack::from_name("minecraft:iron_axe", 1).unwrap())
    });
    h.send(click());
    level.tick().await;
    assert!(
        level
            .entity_to_nbt(id)
            .unwrap()
            .get_long("next_weather_age")
            .unwrap()
            > 500000
    );
    level.with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()));
    h.send(click());
    level.tick().await;
    assert!(a8_hand(&level, id).is_empty());
    assert_eq!(level.count_item_entities(|e| e.stack == apple), 1);
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert(
        "weather_state",
        zcraft::nbt::NbtTag::String("oxidized".into()),
    );
    tag.insert("next_weather_age", zcraft::nbt::NbtTag::Long(0));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    for _ in 0..2000 {
        level.tick().await;
        if level.entity_position(id).is_none() {
            break;
        }
    }
    assert!(level.entity_position(id).is_none());
}

#[tokio::test]
async fn a8_helpers_match_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a8_helpers.json"), &["--helpers"]);
    let (mut level, mut rx) = a4_scene().await;
    level.level_data.mob_griefing = true;
    level
        .dimensions
        .get_mut("minecraft:overworld")
        .unwrap()
        .entity_activation
        .animals = 0;
    for x in [6.5, 9.5] {
        let id = level
            .spawn_mob(
                MobKind::by_name("minecraft:sniffer").unwrap(),
                Vec3::new(x, 80., 8.5),
            )
            .unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert("InLove", NbtTag::Int(600));
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
    }
    let apple = "minecraft:apple";
    let note = BlockPos::new(21, 80, 8);
    level
        .set_world_block(
            note,
            GameRegistries::global()
                .block_state_id("minecraft:note_block")
                .unwrap(),
        )
        .await;
    let allay = level
        .spawn_mob(
            MobKind::by_name("minecraft:allay").unwrap(),
            Vec3::new(22.5, 80., 8.5),
        )
        .unwrap();
    let mut tag = level.entity_to_nbt(allay).unwrap();
    tag.insert("DuplicationCooldown", NbtTag::Long(40));
    tag.insert(
        "Inventory",
        NbtTag::List(vec![NbtTag::Compound(
            ItemStack::from_name(apple, 1).unwrap().to_nbt(),
        )]),
    );
    level.remove_entity(allay);
    assert!(level.spawn_entity_from_nbt(allay, &tag));
    level.set_mob_brain_memory(
        allay,
        MemoryModuleType::LikedNoteblockPosition,
        MemoryValue::GlobalPos(GlobalPos::new("minecraft:overworld", note)),
    );
    level.set_mob_brain_memory(
        allay,
        MemoryModuleType::LikedNoteblockCooldownTicks,
        MemoryValue::Int(600),
    );
    let src = BlockPos::new(35, 80, 8);
    let dest = BlockPos::new(37, 80, 8);
    // Match the Paper enclosure. Random strolling during the initial cooldown
    // must not add travel time to the transfer timing assertion.
    let glass = GameRegistries::global()
        .block_state_id("minecraft:glass")
        .unwrap();
    for wall in [
        src.offset(0, 1, 0),
        dest.offset(0, 1, 0),
        BlockPos::new(36, 80, 7),
        BlockPos::new(36, 81, 7),
        BlockPos::new(36, 80, 9),
        BlockPos::new(36, 81, 9),
    ] {
        level.set_world_block(wall, glass).await;
    }
    a8_chest(
        &mut level,
        src,
        "minecraft:copper_chest",
        ItemStack::from_name(apple, 20).unwrap(),
    )
    .await;
    a8_chest(&mut level, dest, "minecraft:chest", ItemStack::empty()).await;
    let golem = level
        .spawn_mob(
            MobKind::by_name("minecraft:copper_golem").unwrap(),
            Vec3::new(36.5, 80., 8.5),
        )
        .unwrap();
    let mut tag = level.entity_to_nbt(golem).unwrap();
    tag.insert("next_weather_age", NbtTag::Long(1));
    level.remove_entity(golem);
    assert!(level.spawn_entity_from_nbt(golem, &tag));
    let mut tick = 0;
    for frame in frames {
        while tick < frame["tick"].as_u64().unwrap() {
            level.tick().await;
            drain(&mut rx);
            tick += 1;
        }
        let dropped = |name: &str| {
            level.any_item_entity(|s| {
                Some(s.stack.item_id) == GameRegistries::global().item_id(name)
            })
        };
        let actual = serde_json::json!({"tick":tick,"source":a8_count(&level,src,apple),"destination":a8_count(&level,dest,apple),
        "exposed":level.entity_to_nbt(golem).unwrap().get_string("weather_state")==Some("exposed"),
        "egg":dropped("minecraft:sniffer_egg"),"thrown":dropped(apple),
        "duplicate":level.entity_to_nbt(allay).unwrap().get_long("DuplicationCooldown")==Some(0)});
        assert_eq!(actual, frame, "golem at {:?}", level.entity_position(golem));
    }
}

#[tokio::test]
async fn a8_camel_sit_dash_and_passengers() {
    let (mut level, h, mut rx) = a4_scene_handle().await;
    let _rx2 = join(&mut level, &h, 2, "Passenger").await;
    let _rx3 = join(&mut level, &h, 3, "Extra").await;
    for pid in [1, 2, 3] {
        level.with_player_mut(pid, |p| p.game_mode = GameMode::Survival);
        level.set_entity_transform(pid, Vec3::new(14., 80., 10.), Some(0.), Some(0.), true);
    }
    let kind = MobKind::by_name("minecraft:camel").unwrap();
    assert!(zcraft::entity::ai::goals_for_mob(kind).is_empty());
    let id = level.spawn_mob(kind, Vec3::new(14.5, 80., 10.5)).unwrap();
    level.with_player_mut(1, |p| {
        p.inventory
            .set(36, ItemStack::from_name("minecraft:saddle", 1).unwrap());
    });
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    });
    level.tick().await;
    drain(&mut rx);
    // Mount 2 passengers; 3rd must be rejected.
    for pid in [1, 2] {
        h.send(LevelAction::PlayerInteract {
            entity_id: pid,
            target_id: id,
            hand: 0,
        });
        level.tick().await;
    }
    assert_eq!(
        level.with_player(1, |p| p.riding_vehicle_id),
        Some(Some(id))
    );
    assert_eq!(
        level.with_player(2, |p| p.riding_vehicle_id),
        Some(Some(id))
    );
    assert!(!level.mount_entity(3, id));

    // Sit camel via NBT reload (simulating sitting state) and verify seat 2 cannot stand or dash.
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert("LastPoseTick", zcraft::nbt::NbtTag::Long(-1));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    assert!(level.mount_entity(1, id));
    assert!(level.mount_entity(2, id));
    level.set_entity_transform(3, Vec3::new(22., 80., 22.), Some(0.), Some(0.), true);
    for _ in 0..45 {
        level.tick().await;
    }
    let before = level.entity_position(id).unwrap();
    h.send(LevelAction::PlayerInput {
        entity_id: 2,
        flags: 0x01,
    });
    h.send(LevelAction::PlayerCommandState {
        entity_id: 2,
        action: 3,
        data: 90,
    });
    for _ in 0..5 {
        level.tick().await;
    }
    assert!(
        level
            .entity_to_nbt(id)
            .unwrap()
            .get_long("LastPoseTick")
            .unwrap()
            < 0
    );
    assert!((level.entity_position(id).unwrap().z - before.z).abs() < 0.01);

    // Seat 1 presses forward -> stands up (52 tick transition), then moves and dashes.
    h.send(LevelAction::PlayerInput {
        entity_id: 1,
        flags: 0x01,
    });
    level.tick().await;
    assert!(
        level
            .entity_to_nbt(id)
            .unwrap()
            .get_long("LastPoseTick")
            .unwrap()
            > 0
    );
    // During transition, dash is refused.
    h.send(LevelAction::PlayerCommandState {
        entity_id: 1,
        action: 3,
        data: 90,
    });
    for _ in 0..10 {
        level.tick().await;
    }
    assert!((level.entity_position(id).unwrap().z - before.z).abs() < 0.05);
    // Finish 52-tick stand-up transition; now forward motion moves the camel.
    for _ in 0..55 {
        level.tick().await;
    }
    let stood_z = level.entity_position(id).unwrap().z;
    assert!(stood_z > before.z + 0.5);

    // Charge full dash -> strong forward+up boost and 55-tick cooldown.
    h.send(LevelAction::PlayerInput {
        entity_id: 1,
        flags: 0,
    });
    level.tick().await;
    let pre_dash = level.entity_position(id).unwrap();
    h.send(LevelAction::PlayerCommandState {
        entity_id: 1,
        action: 3,
        data: 90,
    });
    level.tick().await;
    let dash_vel = level.entity_velocity(id).unwrap();
    assert!(
        dash_vel.z > 1.0 && dash_vel.y > 0.3,
        "dash vel={dash_vel:?}"
    );
    for _ in 0..25 {
        level.tick().await;
    }
    assert!(level.entity_position(id).unwrap().z > pre_dash.z + 4.0);
    // Second dash during remaining cooldown is refused.
    h.send(LevelAction::PlayerCommandState {
        entity_id: 1,
        action: 3,
        data: 90,
    });
    level.tick().await;
    assert!(level.entity_velocity(id).unwrap().y <= 0.05);

    // Dismount seat 1 -> seat 2 promotes to seat 0 and takes control after cooldown expires.
    assert!(level.dismount_entity(1));
    for _ in 0..35 {
        level.tick().await;
    }
    let p2_before = level.entity_position(id).unwrap();
    h.send(LevelAction::PlayerInput {
        entity_id: 2,
        flags: 0x01,
    });
    for _ in 0..10 {
        level.tick().await;
    }
    assert!(level.entity_position(id).unwrap().z > p2_before.z + 0.3);
}

#[tokio::test]
async fn a8_camel_husk_riders_and_unload() {
    let (mut level, h, _rx) = a4_scene_handle().await;
    let kind = MobKind::by_name("minecraft:camel_husk").unwrap();
    assert!(zcraft::entity::ai::goals_for_mob(kind).is_empty());
    let id = level.spawn_mob(kind, Vec3::new(14.5, 80., 10.5)).unwrap();
    let husk = level
        .spawn_mob(
            MobKind::by_name("minecraft:husk").unwrap(),
            Vec3::new(14.5, 80., 10.5),
        )
        .unwrap();
    let parched = level
        .spawn_mob(
            MobKind::by_name("minecraft:parched").unwrap(),
            Vec3::new(14.5, 80., 10.5),
        )
        .unwrap();
    assert!(level.mount_entity(husk, id));
    assert!(level.mount_entity(parched, id));

    // Mob-controlled CamelHusk does not panic when hurt and cannot be leashed.
    assert!(level.hurt(id, Some(1), DamageKind::Melee, 2.));
    for _ in 0..5 {
        level.tick().await;
    }
    assert!(!level.mob_brain_has_memory(id, MemoryModuleType::IsPanicking));
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory
            .set(36, ItemStack::from_name("minecraft:lead", 1).unwrap());
    });
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    });
    level.tick().await;
    assert!(level.entity_to_nbt(id).unwrap().get("leash").is_none());
    // Player interaction sets PersistenceRequired.
    assert_eq!(
        level
            .entity_to_nbt(id)
            .unwrap()
            .get_byte("PersistenceRequired"),
        Some(1)
    );

    // Removing front rider promotes Parched to seat 0; still mob-controlled.
    assert!(level.remove_entity(husk));
    level.tick().await;
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    });
    level.tick().await;
    assert!(level.entity_to_nbt(id).unwrap().get("leash").is_none());

    // Removing second rider frees CamelHusk -> can be leashed, healed by rabbit_foot, cannot breed.
    assert!(level.remove_entity(parched));
    level.tick().await;
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    });
    level.tick().await;
    assert!(level.entity_to_nbt(id).unwrap().get("leash").is_some());

    let hp_before = level.entity_health(id).unwrap();
    level.set_entity_position(id, Vec3::new(14.5, 80., 10.5));
    level.with_player_mut(1, |p| {
        p.inventory.set(
            36,
            ItemStack::from_name("minecraft:rabbit_foot", 1).unwrap(),
        );
    });
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    });
    level.tick().await;
    assert!(
        level.entity_health(id).unwrap() > hp_before,
        "hp={} before={hp_before} pos={:?}",
        level.entity_health(id).unwrap(),
        level.entity_position(id)
    );
    assert_eq!(
        level
            .entity_to_nbt(id)
            .unwrap()
            .get_int("InLove")
            .unwrap_or(0),
        0
    );

    // Unloading/removing CamelHusk cleanly detaches mounted passengers.
    let rider2 = level
        .spawn_mob(
            MobKind::by_name("minecraft:husk").unwrap(),
            Vec3::new(14.5, 80., 10.5),
        )
        .unwrap();
    assert!(level.mount_entity(rider2, id));
    assert!(level.remove_entity(id));
    assert!(level.entity_position(rider2).is_some());
    let id2 = level.spawn_mob(kind, Vec3::new(14.5, 80., 10.5)).unwrap();
    assert!(level.mount_entity(rider2, id2));
}

#[tokio::test]
async fn a8_camels_match_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a8_camels.json"), &["--camels"]);
    let (mut level, mut rx) = a4_scene().await;
    level
        .dimensions
        .get_mut("minecraft:overworld")
        .unwrap()
        .entity_activation
        .animals = 0;
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    level.set_world_block(BlockPos::new(20, 80, 8), water).await;
    let camel = MobKind::by_name("minecraft:camel").unwrap();
    let camel_husk = MobKind::by_name("minecraft:camel_husk").unwrap();
    let spawn_with = |level: &mut ServerLevel, kind, pos, k: &str, v: NbtTag| {
        let id = level.spawn_mob(kind, pos).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert(k, v);
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        id
    };
    let sit = spawn_with(
        &mut level,
        camel,
        Vec3::new(6.5, 80., 8.5),
        "LastPoseTick",
        NbtTag::Long(-1),
    );
    let wet = spawn_with(
        &mut level,
        camel,
        Vec3::new(20.5, 80., 8.5),
        "LastPoseTick",
        NbtTag::Long(-1),
    );
    let _b1 = spawn_with(
        &mut level,
        camel,
        Vec3::new(12.5, 80., 8.5),
        "InLove",
        NbtTag::Int(600),
    );
    let _b2 = spawn_with(
        &mut level,
        camel,
        Vec3::new(14.5, 80., 8.5),
        "InLove",
        NbtTag::Int(600),
    );
    let husk_sit = spawn_with(
        &mut level,
        camel_husk,
        Vec3::new(30.5, 80., 8.5),
        "LastPoseTick",
        NbtTag::Long(-1),
    );

    let mut tick = 0;
    for frame in frames {
        let target = frame["tick"].as_u64().unwrap();
        while tick < target {
            level.tick().await;
            drain(&mut rx);
            tick += 1;
        }
        if tick == 10 {
            assert!(level.hurt(sit, None, DamageKind::Generic, 1.));
            assert!(level.hurt(husk_sit, None, DamageKind::Generic, 1.));
        }
        let sitting = |level: &ServerLevel, id| {
            level
                .entity_to_nbt(id)
                .unwrap()
                .get_long("LastPoseTick")
                .unwrap()
                < 0
        };
        let actual = serde_json::json!({
            "tick": tick,
            "sit_sitting": sitting(&level, sit),
            "wet_sitting": sitting(&level, wet),
            "husk_sitting": sitting(&level, husk_sit),
            "camels": level.find_mobs_by_kind(camel).len(),
        });
        assert_eq!(actual, frame);
    }
}
#[tokio::test]
async fn a8_happy_ghast_growth_and_adult_goals() {
    use zcraft::nbt::NbtTag;
    let (mut level, h, mut rx) = a4_scene_handle().await;
    let kind = MobKind::by_name("minecraft:happy_ghast").unwrap();
    let id = level.spawn_mob(kind, Vec3::new(14.5, 86., 10.5)).unwrap();
    // Spawn as baby -> Brain runs (FoodTemptations -> TemptingPlayer), adult goals removed.
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert("Age", NbtTag::Int(-200));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory
            .set(36, ItemStack::from_name("minecraft:snowball", 2).unwrap());
    });
    level.set_entity_transform(1, Vec3::new(14.5, 86., 15.5), None, None, true);
    for _ in 0..25 {
        level.tick().await;
        drain(&mut rx);
    }
    assert!(level.mob_brain_has_memory(id, MemoryModuleType::TemptingPlayer));
    assert!(!level.mob_is_goal_running(id, MobGoal::TemptFood));
    assert!(!level.mob_is_goal_running(id, MobGoal::GhastFloat));

    // Feed snowball near baby -> ages up to adult, Brain memories cleared, adult goals restored!
    level.set_entity_transform(1, Vec3::new(14.5, 86., 11.5), None, None, true);
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    });
    level.tick().await;
    assert_eq!(level.mob_is_baby(id), Some(false));
    assert!(!level.mob_brain_has_memory(id, MemoryModuleType::TemptingPlayer));

    // Adult without harness is tempted by a harness item via TemptFood goal!
    level.with_player_mut(1, |p| {
        p.inventory.set(
            36,
            ItemStack::from_name("minecraft:blue_harness", 1).unwrap(),
        );
    });
    level.set_entity_transform(1, Vec3::new(14.5, 86., 22.5), None, None, true);
    let mut tempted = false;
    for _ in 0..20 {
        level.tick().await;
        drain(&mut rx);
        tempted |= level.mob_is_goal_running(id, MobGoal::TemptFood);
    }
    assert!(tempted);

    // Clear player item -> adult runs GhastFloat goal.
    level.with_player_mut(1, |p| p.inventory.set(36, ItemStack::empty()));
    let mut floated = false;
    for _ in 0..20 {
        level.tick().await;
        drain(&mut rx);
        floated |= level.mob_is_goal_running(id, MobGoal::GhastFloat);
    }
    assert!(floated);

    // Adult in water runs Float goal (unless stays still).
    let water = GameRegistries::global()
        .block_state_id("minecraft:water")
        .unwrap();
    for dx in -2..=2 {
        for dz in -2..=2 {
            for dy in 0..=2 {
                level
                    .set_world_block(BlockPos::new(14 + dx, 80 + dy, 10 + dz), water)
                    .await;
            }
        }
    }
    level.set_entity_position(id, Vec3::new(14.5, 80., 10.5));
    let mut floated_water = false;
    for _ in 0..10 {
        level.tick().await;
        drain(&mut rx);
        floated_water |= level.mob_is_goal_running(id, MobGoal::Float);
    }
    assert!(floated_water);
}

#[tokio::test]
async fn a8_happy_ghast_passengers_and_stay_still() {
    let (mut level, h, mut rx) = a4_scene_handle().await;
    let _rx2 = join(&mut level, &h, 2, "Rider2").await;
    let _rx3 = join(&mut level, &h, 3, "Rider3").await;
    let _rx4 = join(&mut level, &h, 4, "Rider4").await;
    let _rx5 = join(&mut level, &h, 5, "Rider5").await;
    for pid in 1..=5 {
        level.with_player_mut(pid, |p| p.game_mode = GameMode::Survival);
        level.set_entity_transform(pid, Vec3::new(14.5, 86., 10.5), Some(0.), Some(0.), true);
    }
    let kind = MobKind::by_name("minecraft:happy_ghast").unwrap();
    let id = level.spawn_mob(kind, Vec3::new(14.5, 86., 10.5)).unwrap();

    // Equip harness -> allows up to 4 passengers, rejects 5th.
    level.with_player_mut(1, |p| {
        p.inventory.set(
            36,
            ItemStack::from_name("minecraft:red_harness", 1).unwrap(),
        );
    });
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    });
    level.tick().await;
    drain(&mut rx);
    for pid in 1..=4 {
        assert!(level.mount_entity(pid, id));
    }
    assert!(!level.mount_entity(5, id));
    // Move player 5 far away so they don't stand on top of the ghast.
    level.set_entity_transform(5, Vec3::new(30., 80., 30.), None, None, true);

    // Seat 1 steers the harnessed ghast forward in 3D flight!
    let before = level.entity_position(id).unwrap();
    h.send(LevelAction::PlayerInput {
        entity_id: 1,
        flags: 0x01 | 0x10,
    });
    for _ in 0..10 {
        level.tick().await;
        drain(&mut rx);
    }
    let moved = level.entity_position(id).unwrap();
    assert!(moved.z > before.z + 0.5 && moved.y > before.y + 0.2);

    // Player 5 stands on top of ghast -> triggers still_timeout = 10, blocks movement & snaps yaw.
    level.set_entity_transform(
        5,
        Vec3::new(moved.x, moved.y + 4.1, moved.z),
        None,
        None,
        true,
    );
    level.tick().await;
    assert_eq!(
        level.entity_to_nbt(id).unwrap().get_int("still_timeout"),
        Some(10)
    );
    let frozen = level.entity_position(id).unwrap();
    for _ in 0..5 {
        level.tick().await;
    }
    assert!((level.entity_position(id).unwrap().z - frozen.z).abs() < 0.01);

    // Dismount all passengers -> triggers still_timeout = 10 and places on top; shears removes harness.
    level.set_entity_transform(5, Vec3::new(30., 80., 30.), None, None, true);
    for pid in 1..=4 {
        assert!(level.dismount_entity(pid));
    }
    assert_eq!(
        level.entity_to_nbt(id).unwrap().get_int("still_timeout"),
        Some(10)
    );
    level.set_entity_transform(1, Vec3::new(frozen.x, frozen.y, frozen.z), None, None, true);
    level.with_player_mut(1, |p| {
        p.inventory
            .set(36, ItemStack::from_name("minecraft:shears", 1).unwrap());
    });
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    });
    level.tick().await;
    assert_eq!(
        level
            .count_item_entities(|e| Some(e.stack.item_id)
                == GameRegistries::global().item_id("minecraft:red_harness")),
        1
    );
}

#[tokio::test]
async fn a8_happy_ghast_matches_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(
        include_str!("fixtures/ai/a8_happy_ghast.json"),
        &["--happy-ghast"],
    );
    let (mut level, mut rx) = a4_scene().await;
    level
        .dimensions
        .get_mut("minecraft:overworld")
        .unwrap()
        .entity_activation
        .animals = 0;
    let kind = MobKind::by_name("minecraft:happy_ghast").unwrap();
    let spawn_with = |level: &mut ServerLevel, pos, k: &str, v: NbtTag| {
        let id = level.spawn_mob(kind, pos).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        tag.insert(k, v);
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        id
    };
    let grow = spawn_with(&mut level, Vec3::new(8.5, 85., 8.5), "Age", NbtTag::Int(-2));
    let still = spawn_with(
        &mut level,
        Vec3::new(20.5, 85., 8.5),
        "still_timeout",
        NbtTag::Int(10),
    );
    let heal = level.spawn_mob(kind, Vec3::new(32.5, 192., 8.5)).unwrap();
    {
        let mut tag = level.entity_to_nbt(heal).unwrap();
        tag.insert("Health", NbtTag::Float(18.0));
        tag.insert("still_timeout", NbtTag::Int(100));
        level.remove_entity(heal);
        assert!(level.spawn_entity_from_nbt(heal, &tag));
    }
    let mut tick = 0;
    for frame in frames {
        let target = frame["tick"].as_u64().unwrap();
        while tick < target {
            level.tick().await;
            drain(&mut rx);
            tick += 1;
        }
        let actual = serde_json::json!({
            "tick": tick,
            "grow_baby": level.mob_is_baby(grow) == Some(true),
            "still_timeout": level.entity_to_nbt(still).unwrap().get_int("still_timeout").unwrap_or(0),
            "heal_hp": level.entity_health(heal).unwrap().round() as i64,
        });
        assert_eq!(actual, frame);
    }
}

#[tokio::test]
async fn a8_piglin_gold_chest_barter_and_conversion() {
    use zcraft::nbt::NbtTag;
    let (mut level, h, mut rx) = a4_scene_handle().await;
    level.level_data.mob_griefing = true;
    let gold_boots = ItemStack::from_name("minecraft:golden_boots", 1).unwrap();
    let gold_ingot = ItemStack::from_name("minecraft:gold_ingot", 2).unwrap();
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory.set(8, gold_boots.clone());
        p.inventory.set(36, gold_ingot.clone());
    });
    level.set_entity_transform(1, Vec3::new(14.5, 80., 10.5), None, None, true);

    // Spawn immune piglin in Overworld so it doesn't zombify during gameplay checks.
    let id = level
        .spawn_mob(MobKind::Piglin, Vec3::new(17.5, 80., 10.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(id).unwrap();
    tag.insert("IsImmuneToZombification", NbtTag::Byte(1));
    level.remove_entity(id);
    assert!(level.spawn_entity_from_nbt(id, &tag));

    // Wearing gold boots -> Piglin stays neutral.
    for _ in 0..25 {
        level.tick().await;
        drain(&mut rx);
    }
    assert_eq!(level.mob_target(id), Some(None));

    // Opening a chest in line of sight angers Piglin even when wearing gold armor!
    let chest_pos = BlockPos::new(14, 80, 12);
    level
        .set_world_block(
            chest_pos,
            GameRegistries::global()
                .block_state_id("minecraft:chest")
                .unwrap(),
        )
        .await;
    // First verify piglins_guard_chests = false suppresses chest anger.
    level
        .dimensions
        .get_mut("minecraft:overworld")
        .unwrap()
        .runtime
        .piglins_guard_chests = Some(false);
    h.send(a8_click(chest_pos));
    level.tick().await;
    assert!(!level.mob_brain_has_memory(id, MemoryModuleType::AngryAt));
    // Re-enable default piglins_guard_chests = true -> opening chest angers Piglin!
    level
        .dimensions
        .get_mut("minecraft:overworld")
        .unwrap()
        .runtime
        .piglins_guard_chests = Some(true);
    h.send(a8_click(chest_pos));
    for _ in 0..5 {
        level.tick().await;
        drain(&mut rx);
    }
    assert!(level.mob_brain_has_memory(id, MemoryModuleType::AngryAt));
    assert_eq!(level.mob_target(id), Some(Some(1)));

    // Clear anger, verify removing gold armor makes Piglin hostile, and putting it back calms it.
    level.erase_mob_brain_memory(id, MemoryModuleType::AngryAt);
    level.erase_mob_brain_memory(id, MemoryModuleType::AttackTarget);
    level.with_player_mut(1, |p| p.inventory.set(8, ItemStack::empty()));
    for _ in 0..25 {
        level.tick().await;
        drain(&mut rx);
    }
    assert_eq!(level.mob_target(id), Some(Some(1)));
    level.with_player_mut(1, |p| p.inventory.set(8, gold_boots));
    for _ in 0..25 {
        level.tick().await;
        drain(&mut rx);
    }
    assert_eq!(level.mob_target(id), Some(None));

    // Hurting a Piglin while admiring cancels bartering and sets AdmiringDisabled.
    level.set_entity_position(id, Vec3::new(15.5, 80., 10.5));
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: id,
        hand: 0,
    });
    level.tick().await;
    assert!(level.mob_brain_has_memory(id, MemoryModuleType::AdmiringItem));
    assert!(level.hurt(id, Some(1), DamageKind::Melee, 1.));
    level.tick().await;
    assert!(!level.mob_brain_has_memory(id, MemoryModuleType::AdmiringItem));
    assert!(level.mob_brain_has_memory(id, MemoryModuleType::AdmiringDisabled));
    assert!(!level.any_item_entity(|_| true));

    // Non-immune Piglin in Overworld converts to ZombifiedPiglin after 300 ticks with Nausea.
    let conv = level
        .spawn_mob(MobKind::Piglin, Vec3::new(22.5, 80., 10.5))
        .unwrap();
    let mut ctag = level.entity_to_nbt(conv).unwrap();
    ctag.insert("TimeInOverworld", NbtTag::Int(298));
    level.remove_entity(conv);
    assert!(level.spawn_entity_from_nbt(conv, &ctag));
    for _ in 0..5 {
        level.tick().await;
        drain(&mut rx);
    }
    assert!(level.entity_position(conv).is_none());
    let zps = level.find_mobs_by_kind(MobKind::ZombifiedPiglin);
    assert_eq!(zps.len(), 1);
    assert!(level.has_effect(zps[0], "minecraft:nausea"));
}

#[tokio::test]
async fn a8_piglin_brute_home_hostility_and_conversion() {
    use zcraft::nbt::NbtTag;
    let (mut level, _h, mut rx) = a4_scene_handle().await;
    let brute_kind = MobKind::by_name("minecraft:piglin_brute").unwrap();
    // Spawn brute at home (14.5, 80, 10.5) and make it immune so we test home & gold exception.
    let brute = level
        .spawn_mob(brute_kind, Vec3::new(14.5, 80., 10.5))
        .unwrap();
    let mut tag = level.entity_to_nbt(brute).unwrap();
    tag.insert("IsImmuneToZombification", NbtTag::Byte(1));
    level.remove_entity(brute);
    assert!(level.spawn_entity_from_nbt(brute, &tag));
    assert!(level.mob_brain_has_memory(brute, MemoryModuleType::Home));
    assert_eq!(
        a8_hand(&level, brute).item_id,
        GameRegistries::global()
            .item_id("minecraft:golden_axe")
            .unwrap()
    );

    // Displace brute away from home -> idle AI walks back toward Home.
    level.set_entity_position(brute, Vec3::new(22.5, 80., 10.5));
    for _ in 0..25 {
        level.tick().await;
        drain(&mut rx);
    }
    assert!(level.entity_position(brute).unwrap().x < 21.5);

    // Player wearing FULL gold armor is STILL attacked by PiglinBrute!
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory.set(
            5,
            ItemStack::from_name("minecraft:golden_helmet", 1).unwrap(),
        );
        p.inventory.set(
            6,
            ItemStack::from_name("minecraft:golden_chestplate", 1).unwrap(),
        );
        p.inventory.set(
            7,
            ItemStack::from_name("minecraft:golden_leggings", 1).unwrap(),
        );
        p.inventory.set(
            8,
            ItemStack::from_name("minecraft:golden_boots", 1).unwrap(),
        );
    });
    level.set_entity_transform(1, Vec3::new(16.5, 80., 10.5), None, None, true);
    level.set_entity_position(brute, Vec3::new(18.5, 80., 10.5));
    for _ in 0..25 {
        level.tick().await;
        drain(&mut rx);
    }
    assert_eq!(level.mob_target(brute), Some(Some(1)));

    // Hurting PiglinBrute broadcasts group hostility to nearby Piglin!
    let ally = level
        .spawn_mob(MobKind::Piglin, Vec3::new(20.5, 80., 10.5))
        .unwrap();
    let mut atag = level.entity_to_nbt(ally).unwrap();
    atag.insert("IsImmuneToZombification", NbtTag::Byte(1));
    level.remove_entity(ally);
    assert!(level.spawn_entity_from_nbt(ally, &atag));
    assert!(level.hurt(brute, Some(1), DamageKind::Melee, 1.));
    for _ in 0..5 {
        level.tick().await;
        drain(&mut rx);
    }
    assert!(level.mob_brain_has_memory(ally, MemoryModuleType::AngryAt));
    assert_eq!(level.mob_target(ally), Some(Some(1)));

    // Non-immune PiglinBrute converts to ZombifiedPiglin in Overworld preserving golden_axe + Nausea.
    let conv = level
        .spawn_mob(brute_kind, Vec3::new(26.5, 80., 10.5))
        .unwrap();
    let mut ctag = level.entity_to_nbt(conv).unwrap();
    ctag.insert("TimeInOverworld", NbtTag::Int(298));
    level.remove_entity(conv);
    assert!(level.spawn_entity_from_nbt(conv, &ctag));
    for _ in 0..5 {
        level.tick().await;
        drain(&mut rx);
    }
    assert!(level.entity_position(conv).is_none());
    let zps = level.find_mobs_by_kind(MobKind::ZombifiedPiglin);
    assert_eq!(zps.len(), 1);
    assert!(level.has_effect(zps[0], "minecraft:nausea"));
}

#[tokio::test]
async fn a8_piglins_match_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a8_piglins.json"), &["--piglins"]);
    let (mut level, mut rx) = a4_scene().await;
    level.level_data.mob_griefing = true;
    level
        .dimensions
        .get_mut("minecraft:overworld")
        .unwrap()
        .entity_activation
        .monsters = 0;
    let brute_kind = MobKind::by_name("minecraft:piglin_brute").unwrap();
    let spawn_nbt = |level: &mut ServerLevel, kind, pos, extra: &[(&str, NbtTag)]| {
        let id = level.spawn_mob(kind, pos).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        for (k, v) in extra {
            tag.insert(*k, v.clone());
        }
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        id
    };
    let _cp = spawn_nbt(
        &mut level,
        MobKind::Piglin,
        Vec3::new(6.5, 80., 8.5),
        &[("TimeInOverworld", NbtTag::Int(295))],
    );
    let _cb = spawn_nbt(
        &mut level,
        brute_kind,
        Vec3::new(12.5, 80., 8.5),
        &[("TimeInOverworld", NbtTag::Int(295))],
    );
    let _bp = spawn_nbt(
        &mut level,
        MobKind::Piglin,
        Vec3::new(22.5, 80., 8.5),
        &[("IsImmuneToZombification", NbtTag::Byte(1))],
    );
    let gold = GameRegistries::global()
        .item_id("minecraft:gold_ingot")
        .unwrap();
    level
        .spawn_item_entity(ItemStack::new(gold, 1), Vec3::new(22.5, 80., 8.5), 0)
        .unwrap();
    let _bf = spawn_nbt(
        &mut level,
        brute_kind,
        Vec3::new(32.5, 80., 8.5),
        &[("IsImmuneToZombification", NbtTag::Byte(1))],
    );
    let nem = level
        .spawn_mob(MobKind::WitherSkeleton, Vec3::new(40.5, 80., 8.5))
        .unwrap();
    assert!(level.set_mob_no_ai(nem, true));

    let mut tick = 0;
    for frame in frames {
        let target = frame["tick"].as_u64().unwrap();
        while tick < target {
            level.tick().await;
            drain(&mut rx);
            tick += 1;
        }
        let actual = serde_json::json!({
            "tick": tick,
            "zpiglins": level.find_mobs_by_kind(MobKind::ZombifiedPiglin).len(),
            "barter_items": level.count_item_entities_near(Vec3::new(22.5, 80., 8.5), 8.0, |i| i.stack.item_id != gold),
            "nem_hurt": level.entity_health(nem).is_none_or(|hp| hp < 20.0),
        });
        assert_eq!(actual, frame);
    }
}

#[tokio::test]
async fn a8_hoglin_repellent_group_fight_flee_and_conversion() {
    use zcraft::nbt::NbtTag;
    let (mut level, h, mut rx) = a4_scene_handle().await;
    let hoglin_kind = MobKind::by_name("minecraft:hoglin").unwrap();
    let zoglin_kind = MobKind::by_name("minecraft:zoglin").unwrap();
    let spawn_nbt = |level: &mut ServerLevel, kind, pos, fields: &[(&str, NbtTag)]| {
        let id = level.spawn_mob(kind, pos).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        for (k, v) in fields {
            tag.insert(*k, v.clone());
        }
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        id
    };
    // 1. Immune Hoglin attacks nearby Survival player, then warped_fungus pacifies & repels it
    //    and blocks crimson_fungus breeding while pacified!
    let hog = spawn_nbt(
        &mut level,
        hoglin_kind,
        Vec3::new(14.5, 80., 10.5),
        &[("IsImmuneToZombification", NbtTag::Byte(1))],
    );
    level.with_player_mut(1, |p| {
        p.game_mode = GameMode::Survival;
        p.inventory.set(
            36,
            ItemStack::from_name("minecraft:crimson_fungus", 4).unwrap(),
        );
    });
    level.set_entity_transform(1, Vec3::new(18.5, 80., 10.5), None, None, true);
    for _ in 0..30 {
        level.tick().await;
        drain(&mut rx);
        if level.mob_target(hog) == Some(Some(1)) {
            break;
        }
    }
    assert_eq!(level.mob_target(hog), Some(Some(1)));

    // Place warped_fungus beside Hoglin -> Pacified + drops AttackTarget + cannot be fed into love!
    let pos_now = level.entity_position(hog).unwrap();
    let fungus_bp = pos_now.block_pos();
    let fungus = GameRegistries::global()
        .block_state_id("minecraft:warped_fungus")
        .unwrap();
    level.set_world_block(fungus_bp, fungus).await;
    for _ in 0..30 {
        level.tick().await;
        drain(&mut rx);
        if level.mob_brain_has_memory(hog, MemoryModuleType::Pacified) {
            break;
        }
    }
    assert!(level.mob_brain_has_memory(hog, MemoryModuleType::Pacified));
    assert_eq!(level.mob_target(hog), Some(None));
    // Feeding crimson_fungus while Pacified must NOT put it in love.
    let hog_pos = level.entity_position(hog).unwrap();
    level.set_entity_transform(
        1,
        Vec3::new(hog_pos.x + 1.5, hog_pos.y, hog_pos.z),
        None,
        None,
        true,
    );
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: hog,
        hand: 0,
    });
    level.tick().await;
    assert_eq!(
        level.entity_to_nbt(hog).unwrap().get_int("InLove"),
        None,
        "pacified hoglin must not fall in love"
    );
    level.set_world_block(fungus_bp, 0).await;

    // 2. Non-pacified adult Hoglin accepts crimson_fungus -> sets InLove and PersistenceRequired.
    let breeder = spawn_nbt(
        &mut level,
        hoglin_kind,
        Vec3::new(30.5, 80., 22.5),
        &[("IsImmuneToZombification", NbtTag::Byte(1))],
    );
    level.set_entity_transform(1, Vec3::new(32.0, 80., 22.5), None, None, true);
    h.send(LevelAction::PlayerInteract {
        entity_id: 1,
        target_id: breeder,
        hand: 0,
    });
    level.tick().await;
    let btag = level.entity_to_nbt(breeder).unwrap();
    assert!(btag.get_int("InLove").unwrap_or(0) > 0);
    assert_eq!(btag.get_byte("PersistenceRequired"), Some(1));

    // 3. Hurting an adult Hoglin broadcasts AttackTarget to nearby adult Hoglin; hurting a baby
    //    Hoglin makes the baby retreat (AvoidTarget)!
    let ally1 = spawn_nbt(
        &mut level,
        hoglin_kind,
        Vec3::new(6.5, 80., 24.5),
        &[("IsImmuneToZombification", NbtTag::Byte(1))],
    );
    let ally2 = spawn_nbt(
        &mut level,
        hoglin_kind,
        Vec3::new(9.5, 80., 24.5),
        &[("IsImmuneToZombification", NbtTag::Byte(1))],
    );
    let baby = spawn_nbt(
        &mut level,
        hoglin_kind,
        Vec3::new(12.5, 80., 24.5),
        &[
            ("IsImmuneToZombification", NbtTag::Byte(1)),
            ("Age", NbtTag::Int(-12000)),
        ],
    );
    let attacker = level
        .spawn_mob(MobKind::Cow, Vec3::new(8.0, 80., 26.5))
        .unwrap();
    assert!(level.hurt(ally1, Some(attacker), DamageKind::Melee, 1.0));
    assert!(level.hurt(baby, Some(attacker), DamageKind::Melee, 1.0));
    level.tick().await;
    assert_eq!(level.mob_target(ally1), Some(Some(attacker)));
    assert_eq!(level.mob_target(ally2), Some(Some(attacker)));
    assert!(level.mob_brain_has_memory(baby, MemoryModuleType::AvoidTarget));

    // 4. Outnumbered adult Hoglin hitting a Piglin retreats (AvoidTarget) instead of chasing.
    level.with_player_mut(1, |p| p.game_mode = GameMode::Creative);
    level.set_entity_transform(1, Vec3::new(22.5, 80., -4.5), None, None, true);
    let lone = spawn_nbt(
        &mut level,
        hoglin_kind,
        Vec3::new(22.5, 80., -10.5),
        &[("IsImmuneToZombification", NbtTag::Byte(1))],
    );
    let p1 = spawn_nbt(
        &mut level,
        MobKind::Piglin,
        Vec3::new(23.8, 80., -10.5),
        &[
            ("IsImmuneToZombification", NbtTag::Byte(1)),
            ("CannotHunt", NbtTag::Byte(1)),
        ],
    );
    let p2 = spawn_nbt(
        &mut level,
        MobKind::Piglin,
        Vec3::new(24.5, 80., -10.5),
        &[
            ("IsImmuneToZombification", NbtTag::Byte(1)),
            ("CannotHunt", NbtTag::Byte(1)),
        ],
    );
    assert!(level.set_mob_no_ai(p1, true));
    assert!(level.set_mob_no_ai(p2, true));
    for _ in 0..45 {
        level.tick().await;
        drain(&mut rx);
        if matches!(
            level.mob_brain_memory(lone, MemoryModuleType::VisibleAdultPiglinCount),
            Some(MemoryValue::Int(n)) if n >= 2
        ) {
            break;
        }
    }
    level.set_entity_position(lone, Vec3::new(22.5, 80., -10.5));
    assert!(level.hurt(lone, Some(p1), DamageKind::Melee, 1.0));
    for _ in 0..10 {
        level.tick().await;
        drain(&mut rx);
        if level.mob_brain_has_memory(lone, MemoryModuleType::AvoidTarget) {
            break;
        }
    }
    assert!(level.mob_brain_has_memory(lone, MemoryModuleType::AvoidTarget));

    // 5. Non-immune Hoglin in Overworld converts to Zoglin after 300 ticks with Nausea,
    //    preserving baby state (`IsBaby: 1b`) and CannotBeHunted NBT round-trip!
    let conv = spawn_nbt(
        &mut level,
        hoglin_kind,
        Vec3::new(38.5, 80., -10.5),
        &[
            ("TimeInOverworld", NbtTag::Int(298)),
            ("Age", NbtTag::Int(-6000)),
            ("CannotBeHunted", NbtTag::Byte(1)),
        ],
    );
    assert_eq!(
        level
            .entity_to_nbt(conv)
            .unwrap()
            .get_byte("CannotBeHunted"),
        Some(1)
    );
    for _ in 0..5 {
        level.tick().await;
        drain(&mut rx);
    }
    assert!(level.entity_position(conv).is_none());
    let zogs = level.find_mobs_by_kind(zoglin_kind);
    assert_eq!(zogs.len(), 1);
    assert!(level.has_effect(zogs[0], "minecraft:nausea"));
    assert_eq!(level.mob_is_baby(zogs[0]), Some(true));
    assert_eq!(
        level.entity_to_nbt(zogs[0]).unwrap().get_byte("IsBaby"),
        Some(1)
    );
}

#[tokio::test]
async fn a8_zoglin_targeting_exclusions_and_knockback() {
    let (mut level, _h, mut rx) = a4_scene_handle().await;
    let zoglin_kind = MobKind::by_name("minecraft:zoglin").unwrap();
    // Place Zoglin beside another Zoglin and a Creeper (both ignored!), plus a Cow to attack.
    let zog = level
        .spawn_mob(zoglin_kind, Vec3::new(14.5, 80., 10.5))
        .unwrap();
    let other_zog = level
        .spawn_mob(zoglin_kind, Vec3::new(13.0, 80., 10.5))
        .unwrap();
    let creeper = level
        .spawn_mob(MobKind::Creeper, Vec3::new(16.0, 80., 10.5))
        .unwrap();
    assert!(level.set_mob_no_ai(other_zog, true));
    assert!(level.set_mob_no_ai(creeper, true));
    for _ in 0..30 {
        level.tick().await;
        drain(&mut rx);
    }
    assert_eq!(
        level.mob_target(zog),
        Some(None),
        "zoglin must ignore creepers and other zoglins"
    );

    // Spawn a Cow within melee range -> Zoglin attacks and launches it upward (`HoglinBase.throwTarget`).
    let zpos = level.entity_position(zog).unwrap();
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(zpos.x + 1.5, zpos.y, zpos.z))
        .unwrap();
    assert!(level.set_mob_no_ai(cow, true));
    let mut launched = false;
    for _ in 0..40 {
        level.tick().await;
        drain(&mut rx);
        if level.entity_health(cow).is_none_or(|hp| hp < 10.0) {
            if level.entity_velocity(cow).is_some_and(|v| v.y > 0.0)
                || level.entity_position(cow).is_some_and(|p| p.y > 80.05)
            {
                launched = true;
            }
            break;
        }
    }
    assert!(
        level.entity_health(cow).is_none_or(|hp| hp < 10.0),
        "zoglin must attack cow"
    );
    assert!(launched, "adult zoglin hit must throw target upward");
    assert_eq!(level.entity_health(creeper), Some(20.0));
    assert_eq!(level.entity_health(other_zog), Some(40.0));
}

#[tokio::test]
async fn a8_hoglins_match_dedicated_paper() {
    use zcraft::nbt::NbtTag;
    let frames = paper_ai_frames(include_str!("fixtures/ai/a8_hoglins.json"), &["--hoglins"]);
    let (mut level, _h, mut rx) = a4_scene_handle().await;
    let hoglin_kind = MobKind::by_name("minecraft:hoglin").unwrap();
    let zoglin_kind = MobKind::by_name("minecraft:zoglin").unwrap();
    let warped_nylium = GameRegistries::global()
        .block_state_id("minecraft:warped_nylium")
        .unwrap();
    let warped_fungus = GameRegistries::global()
        .block_state_id("minecraft:warped_fungus")
        .unwrap();
    level
        .set_world_block(BlockPos::new(20, 79, -10), warped_nylium)
        .await;
    level
        .set_world_block(BlockPos::new(20, 80, -10), warped_fungus)
        .await;
    let spawn_nbt = |level: &mut ServerLevel, kind, pos, fields: &[(&str, NbtTag)]| {
        let id = level.spawn_mob(kind, pos).unwrap();
        let mut tag = level.entity_to_nbt(id).unwrap();
        for (k, v) in fields {
            tag.insert(*k, v.clone());
        }
        level.remove_entity(id);
        assert!(level.spawn_entity_from_nbt(id, &tag));
        id
    };
    let _conv_h = spawn_nbt(
        &mut level,
        hoglin_kind,
        Vec3::new(6.5, 80., 8.5),
        &[("TimeInOverworld", NbtTag::Int(295))],
    );
    let rep_h = spawn_nbt(
        &mut level,
        hoglin_kind,
        Vec3::new(20.5, 80., -10.5),
        &[("IsImmuneToZombification", NbtTag::Byte(1))],
    );
    let _zog = level
        .spawn_mob(zoglin_kind, Vec3::new(34.5, 80., 12.5))
        .unwrap();
    let other_zog = level
        .spawn_mob(zoglin_kind, Vec3::new(32.5, 80., 12.5))
        .unwrap();
    let creeper = level
        .spawn_mob(MobKind::Creeper, Vec3::new(36.5, 80., 12.5))
        .unwrap();
    let cow = level
        .spawn_mob(MobKind::Cow, Vec3::new(42.5, 80., 12.5))
        .unwrap();
    assert!(level.set_mob_no_ai(other_zog, true));
    assert!(level.set_mob_no_ai(creeper, true));
    assert!(level.set_mob_no_ai(cow, true));

    let mut tick = 0;
    for frame in frames {
        let target = frame["tick"].as_u64().unwrap();
        while tick < target {
            level.tick().await;
            drain(&mut rx);
            tick += 1;
        }
        let rpos = level.entity_position(rep_h).unwrap();
        let rep_far = ((rpos.x - 20.5).hypot(rpos.z + 10.5)) >= 4.5;
        let actual = serde_json::json!({
            "tick": tick,
            "zoglins": level.find_mobs_by_kind(zoglin_kind).len(),
            "rep_far": rep_far,
            "cow_hurt": level.entity_health(cow).is_none_or(|hp| hp < 10.0),
            "creeper_hurt": level.entity_health(creeper).is_none_or(|hp| hp < 20.0),
            "other_zog_hurt": level.entity_health(other_zog).is_none_or(|hp| hp < 40.0),
        });
        assert_eq!(actual, frame);
    }
}

#[tokio::test]
async fn a8_baby_piglin_waits_for_pickup_delay_and_keeps_gold() {
    let (mut level, mut rx) = a4_scene().await;
    level.level_data.mob_griefing = true;
    let pos = Vec3::new(22.5, 80., 8.5);
    let pig = level.spawn_mob(MobKind::Piglin, pos).unwrap();
    assert!(level.set_mob_baby(pig, true));
    let gold = ItemStack::from_name("minecraft:gold_ingot", 1).unwrap();
    let item = level.spawn_item_entity(gold.clone(), pos, 60).unwrap();
    assert!(level.set_entity_velocity(item, Vec3::ZERO));
    for tick in 1..=210 {
        level.set_entity_position(pig, pos);
        level.tick().await;
        drain(&mut rx);
        if tick == 50 {
            assert!(level.entity_position(item).is_some());
        }
        if tick == 90 {
            assert!(level.entity_position(item).is_none());
        }
    }
    assert_eq!(a8_hand(&level, pig), gold);
    assert_eq!(level.count_item_entities(|e| e.stack == gold), 0);
}

#[tokio::test]
async fn a8_copper_blocked_lid_cancels_transfer() {
    for block_at in [0, 59] {
        let (mut level, mut rx) = a4_scene().await;
        let src = BlockPos::new(8, 80, 8);
        let apple = "minecraft:apple";
        a8_chest(
            &mut level,
            src,
            "minecraft:copper_chest",
            ItemStack::from_name(apple, 20).unwrap(),
        )
        .await;
        let id = level
            .spawn_mob(
                MobKind::by_name("minecraft:copper_golem").unwrap(),
                Vec3::new(9.5, 80., 8.5),
            )
            .unwrap();
        level.erase_mob_brain_memory(id, MemoryModuleType::TransportItemsCooldownTicks);
        for tick in 0..70 {
            if tick == block_at {
                level
                    .set_world_block(
                        src.offset(0, 1, 0),
                        GameRegistries::global()
                            .block_state_id("minecraft:stone")
                            .unwrap(),
                    )
                    .await;
            }
            level.tick().await;
            drain(&mut rx);
        }
        assert_eq!(a8_count(&level, src, apple), 20);
        assert!(a8_hand(&level, id).is_empty());
    }
}
