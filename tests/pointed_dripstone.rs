//! Pointed dripstone 26.3 behavior: placement state resolution, neighbor thickness updates,
//! random-tick growth, and unsupported stalactite/stalagmite fall behavior.

use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::watch;
use uuid::Uuid;

use zcraft::core::{BlockPos, BlockStateTable, Direction, GameRegistries};
use zcraft::entity::{GameMode, ItemStack};
use zcraft::server::level::{
    LevelAction, LevelHandle, OutboundReceiver, ServerLevel, outbound_channel,
};
use zcraft::server::tick::TickMetrics;
use zcraft::world::placement;
use zcraft::world::{ChunkManager, DIM_OVERWORLD, SuperflatGenerator};

fn create_test_level() -> (ServerLevel, LevelHandle, OutboundReceiver) {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let metrics = Arc::new(TickMetrics::default());
    let next_id = Arc::new(AtomicI32::new(10));
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let (level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);
    let (tx, rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::from_u128(1),
        name: "Builder".to_owned(),
        properties: Vec::new(),
        view_distance: 4,
        tx,
    });
    (level, handle, rx)
}

fn drain(rx: &mut OutboundReceiver) {
    while rx.try_recv().is_ok() {}
}

fn block(name: &str) -> u32 {
    GameRegistries::global()
        .block_state_id(name)
        .unwrap_or_else(|| panic!("missing block {name}"))
}

fn block_name(state: u32) -> Option<String> {
    GameRegistries::global().block_name_from_state(state)
}

fn prop(state: u32, key: &str) -> Option<String> {
    BlockStateTable::global()
        .properties(state)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

fn pointed(direction: Direction, thickness: &str, waterlogged: bool) -> u32 {
    placement::pointed_dripstone_state(direction, thickness, waterlogged)
        .expect("pointed dripstone state")
}

#[tokio::test]
async fn places_stalagmite_and_stalactite_by_face_and_updates_thickness() {
    let (mut level, tx, mut rx) = create_test_level();
    level.tick().await;
    drain(&mut rx);

    let stone = block("minecraft:stone");
    let support = BlockPos::new(4, -49, 4);
    level.set_world_block(support, stone).await;
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            let slot = p.inventory.selected_slot_index();
            p.inventory.set(
                slot,
                ItemStack::from_name("minecraft:pointed_dripstone", 10).unwrap(),
            );
        })
        .unwrap();

    // Click the top face of support -> upward stalagmite tip at (4,-48,4).
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: support,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 1,
    });
    level.tick().await;
    drain(&mut rx);

    let bottom = support.offset(0, 1, 0);
    let middle = bottom.offset(0, 1, 0);
    let top = middle.offset(0, 1, 0);
    let st = level.get_world_block(bottom).await;
    assert_eq!(
        block_name(st).as_deref(),
        Some("minecraft:pointed_dripstone")
    );
    assert_eq!(prop(st, "vertical_direction").as_deref(), Some("up"));
    assert_eq!(prop(st, "thickness").as_deref(), Some("tip"));

    // Stack two more stalagmites from the tip; lower blocks transition tip->frustum->base.
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: bottom,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 2,
    });
    level.tick().await;
    drain(&mut rx);
    let st = level.get_world_block(bottom).await;
    assert_eq!(prop(st, "thickness").as_deref(), Some("frustum"));
    let st = level.get_world_block(middle).await;
    assert_eq!(prop(st, "thickness").as_deref(), Some("tip"));

    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: middle,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 3,
    });
    level.tick().await;
    drain(&mut rx);
    assert_eq!(
        prop(level.get_world_block(bottom).await, "thickness").as_deref(),
        Some("base")
    );
    assert_eq!(
        prop(level.get_world_block(middle).await, "thickness").as_deref(),
        Some("frustum")
    );
    assert_eq!(
        prop(level.get_world_block(top).await, "thickness").as_deref(),
        Some("tip")
    );

    // Removing the top neighbour recalculates the remaining chain's thickness.
    level.set_world_block(top, 0).await;
    assert_eq!(
        prop(level.get_world_block(bottom).await, "thickness").as_deref(),
        Some("frustum")
    );
    assert_eq!(
        prop(level.get_world_block(middle).await, "thickness").as_deref(),
        Some("tip")
    );

    // Click the bottom face of a stone block -> downward stalactite tip hanging below it.
    let ceiling = BlockPos::new(8, -47, 8);
    level.set_world_block(ceiling, stone).await;
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: ceiling,
        direction: Direction::Down,
        click_x: 0.5,
        click_y: 0.0,
        click_z: 0.5,
        inside: false,
        sequence: 4,
    });
    level.tick().await;
    drain(&mut rx);
    let hanging = ceiling.offset(0, -1, 0);
    let st = level.get_world_block(hanging).await;
    assert_eq!(
        block_name(st).as_deref(),
        Some("minecraft:pointed_dripstone")
    );
    assert_eq!(prop(st, "vertical_direction").as_deref(), Some("down"));
    assert_eq!(prop(st, "thickness").as_deref(), Some("tip"));
}

#[tokio::test]
async fn random_tick_grows_stalactite_when_water_and_dripstone_above() {
    let (mut level, _tx, _rx) = create_test_level();
    let dripstone_block = block("minecraft:dripstone_block");
    let water = block("minecraft:water");
    let start = BlockPos::new(8, -40, 8);
    level
        .set_world_block(start.offset(0, 1, 0), dripstone_block)
        .await;
    level.set_world_block(start.offset(0, 2, 0), water).await;
    level
        .set_world_block(start, pointed(Direction::Down, "tip", false))
        .await;
    assert_eq!(
        prop(level.get_world_block(start).await, "thickness").as_deref(),
        Some("tip")
    );

    let below = start.offset(0, -1, 0);
    let floor_tip = start.offset(0, -2, 0);
    let mut grew = false;
    let mut merged = false;
    for tick in 1..=20000u64 {
        level.current_tick = tick;
        level.random_tick_block(DIM_OVERWORLD, start).await;
        let below_st = level.get_world_block(below).await;
        let floor_st = level.get_world_block(floor_tip).await;
        let start_st = level.get_world_block(start).await;
        if block_name(below_st).as_deref() == Some("minecraft:pointed_dripstone")
            || block_name(floor_st).as_deref() == Some("minecraft:pointed_dripstone")
            || prop(start_st, "thickness").as_deref() != Some("tip")
        {
            grew = true;
        }
        if prop(start_st, "thickness").as_deref() == Some("tip_merge")
            || prop(below_st, "thickness").as_deref() == Some("tip_merge")
            || prop(floor_st, "thickness").as_deref() == Some("tip_merge")
        {
            merged = true;
            break;
        }
        for y in -49..=-41 {
            let st = level.get_world_block(BlockPos::new(8, y, 8)).await;
            if prop(st, "thickness").as_deref() == Some("tip_merge") {
                merged = true;
                break;
            }
        }
        if merged {
            break;
        }
    }
    assert!(grew, "random ticks must grow the stalactite/stalagmite");
    assert!(
        merged,
        "opposing stalactite/stalagmite tips must merge with tip_merge"
    );
}

#[tokio::test]
async fn unsupported_stalactite_falls_as_falling_blocks() {
    let (mut level, _tx, _rx) = create_test_level();
    let stone = block("minecraft:stone");
    let support = BlockPos::new(8, -40, 8);
    let top = support.offset(0, -1, 0);
    let tip = top.offset(0, -1, 0);
    level.set_world_block(support, stone).await;
    level
        .set_world_block(top, pointed(Direction::Down, "tip", false))
        .await;
    level
        .set_world_block(tip, pointed(Direction::Down, "tip", false))
        .await;
    assert_eq!(
        block_name(level.get_world_block(top).await).as_deref(),
        Some("minecraft:pointed_dripstone")
    );
    assert_eq!(
        block_name(level.get_world_block(tip).await).as_deref(),
        Some("minecraft:pointed_dripstone")
    );

    // Remove the ceiling support; scheduled tick 2 turns the whole stalactite into falling blocks.
    level.set_world_block(support, 0).await;
    for _ in 0..40 {
        level.tick().await;
    }
    assert_eq!(level.get_world_block(top).await, 0);
    assert_eq!(level.get_world_block(tip).await, 0);
    let mut landed = false;
    for y in -48..=-41 {
        if block_name(level.get_world_block(BlockPos::new(8, y, 8)).await).as_deref()
            == Some("minecraft:pointed_dripstone")
        {
            landed = true;
        }
    }
    assert!(
        landed,
        "falling stalactite must land as pointed dripstone below"
    );
}

#[tokio::test]
async fn unsupported_stalagmite_breaks_after_scheduled_tick() {
    let (mut level, _tx, _rx) = create_test_level();
    let stone = block("minecraft:stone");
    let support = BlockPos::new(6, -47, 6);
    let stalagmite = support.offset(0, 1, 0);
    level.set_world_block(support, stone).await;
    level
        .set_world_block(stalagmite, pointed(Direction::Up, "tip", false))
        .await;
    assert_eq!(
        block_name(level.get_world_block(stalagmite).await).as_deref(),
        Some("minecraft:pointed_dripstone")
    );

    level.set_world_block(support, 0).await;
    for _ in 0..5 {
        level.tick().await;
    }
    assert_eq!(level.get_world_block(stalagmite).await, 0);
}

#[tokio::test]
async fn cauldron_drips_wait_for_fall_and_recheck_the_path() {
    use zcraft::world::noise::coord_hash;
    for (fluid, expected, obstruct) in [
        ("minecraft:water", "minecraft:water_cauldron", false),
        ("minecraft:lava", "minecraft:lava_cauldron", false),
        ("minecraft:water", "minecraft:cauldron", true),
    ] {
        let (mut level, _handle, _rx) = create_test_level();
        level.tick().await;
        let tip = BlockPos::new(8, 70, 8);
        let pot = tip.offset(0, -3, 0);
        let empty = block("minecraft:cauldron");
        level.set_world_block(pot, empty).await;
        level
            .set_world_block(tip.offset(0, 1, 0), block("minecraft:stone"))
            .await;
        level
            .set_world_block(tip.offset(0, 2, 0), block(fluid))
            .await;
        level
            .set_world_block(tip, pointed(Direction::Down, "tip", false))
            .await;
        let start = (2..1000)
            .find(|&tick| coord_hash(tick, tip.x, tip.y, tip.z) & 0xffffff < 983040)
            .unwrap();
        level.current_tick = start as u64;
        level.random_tick_block(DIM_OVERWORLD, tip).await;
        level.current_tick += 51;
        level.tick().await;
        assert_eq!(level.get_world_block(pot).await, empty);
        if obstruct {
            level
                .set_world_block(tip.offset(0, -1, 0), block("minecraft:stone"))
                .await;
        }
        level.tick().await;
        assert_eq!(
            block_name(level.get_world_block(pot).await).as_deref(),
            Some(expected)
        );
    }
}

#[tokio::test]
async fn precipitation_fills_exposed_cauldron_by_biome_only() {
    use zcraft::world::noise::coord_hash;
    let (mut level, _handle, _rx) = create_test_level();
    level.tick().await;
    let empty = block("minecraft:cauldron");
    let pot = BlockPos::new(8, 70, 8);
    level.set_world_block(pot, empty).await;
    let mut samples = (2..5_000_000).filter(|&tick| {
        (4096..4099).any(|i| {
            let h = coord_hash(tick, 0, i, 0);
            h.is_multiple_of(48) && (h >> 8) & 255 == 0x88 && (h >> 16) & 0xffffff < 838860
        })
    });
    for (biome, covered, expected) in [
        ("minecraft:plains", true, "minecraft:cauldron"),
        ("minecraft:desert", false, "minecraft:cauldron"),
        ("minecraft:plains", false, "minecraft:water_cauldron"),
        (
            "minecraft:snowy_plains",
            false,
            "minecraft:powder_snow_cauldron",
        ),
    ] {
        level.set_world_block(pot, empty).await;
        level
            .set_world_block(
                pot.offset(0, 2, 0),
                if covered { block("minecraft:stone") } else { 0 },
            )
            .await;
        let chunk = level.chunks.get_loaded_sync(pot.chunk_pos()).unwrap();
        {
            let mut guard = chunk.write().unwrap();
            let idx = ((pot.y - guard.min_y()) >> 4) as usize;
            guard.sections_mut()[idx]
                .set_uniform_biome(GameRegistries::global().biome_id(biome).unwrap());
        }
        level.set_weather(true, false, 500);
        level.current_tick = samples.next().unwrap() as u64 - 1;
        level.tick().await;
        assert_eq!(
            block_name(level.get_world_block(pot).await).as_deref(),
            Some(expected),
            "{biome} covered={covered}"
        );
    }
}
