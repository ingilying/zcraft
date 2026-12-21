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

use zcraft::core::{BlockPos, ChunkPos, GameRegistries, Vec3};
use zcraft::entity::{DragonPhase, EntityKind, GameMode, ItemStack, MobKind};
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

    // After 2 ticks, the skeleton's arrow is in flight
    level.tick().await;
    level.tick().await;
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
