//! Integration tests verifying Paper/Vanilla block placement checks (`BlockPlaceContext.canPlace`,
//! `BlockItem.canPlace`, `Level.checkEntityCollision`, `BlockStateBase.canSurvive`, build height,
//! and GameMode permissions).

use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use zcraft::core::{BlockPos, Direction, GameRegistries, Vec3};
use zcraft::entity::{Entity, GameMode, ItemStack};
use zcraft::protocol::packets::ids;
use zcraft::server::level::{LevelAction, LevelHandle, OutboundPacket, ServerLevel};
use zcraft::server::tick::TickMetrics;
use zcraft::world::{ChunkManager, SuperflatGenerator};

fn create_test_level() -> (
    ServerLevel,
    LevelHandle,
    mpsc::UnboundedReceiver<OutboundPacket>,
) {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let metrics = Arc::new(TickMetrics::default());
    let next_id = Arc::new(AtomicI32::new(10));
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let (level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);
    let (tx, rx) = mpsc::unbounded_channel();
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

fn drain(rx: &mut mpsc::UnboundedReceiver<OutboundPacket>) -> Vec<OutboundPacket> {
    let mut out = Vec::new();
    while let Ok(p) = rx.try_recv() {
        out.push(p);
    }
    out
}

fn give_held(level: &mut ServerLevel, entity_id: i32, item_name: &str, count: u8, gm: GameMode) {
    let p = level
        .entities
        .get_mut(&entity_id)
        .unwrap()
        .player
        .as_mut()
        .unwrap();
    p.game_mode = gm;
    let slot = p.inventory.selected_slot_index();
    p.inventory
        .set(slot, ItemStack::from_name(item_name, count).unwrap());
}

fn held_count(level: &ServerLevel, entity_id: i32) -> u8 {
    let p = level
        .entities
        .get(&entity_id)
        .unwrap()
        .player
        .as_ref()
        .unwrap();
    let slot = p.inventory.selected_slot_index();
    p.inventory.get(slot).count
}

#[tokio::test]
async fn cannot_overwrite_existing_solid_block_and_preserves_item() {
    let (mut level, tx, mut rx) = create_test_level();
    level.tick().await;
    drain(&mut rx);

    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    let clicked = BlockPos::new(4, -49, 4);
    let occupied = BlockPos::new(4, -48, 4);
    level.set_world_block(clicked, stone).await;
    level.set_world_block(occupied, stone).await;

    give_held(
        &mut level,
        1,
        "minecraft:oak_planks",
        10,
        GameMode::Survival,
    );
    drain(&mut rx);

    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: clicked,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 10,
    });
    level.tick().await;

    // Occupied block must remain stone, item count unchanged, and rollback packets sent.
    assert_eq!(level.get_world_block(occupied).await, stone);
    assert_eq!(held_count(&level, 1), 10);
    let pkts = drain(&mut rx);
    assert!(pkts.iter().any(|p| p.id == ids::PLAY_CB_BLOCK_UPDATE));
    assert!(pkts.iter().any(|p| p.id == ids::PLAY_CB_CONTAINER_SET_SLOT));
    assert!(pkts.iter().any(|p| p.id == ids::PLAY_CB_BLOCK_CHANGED_ACK));
}

#[tokio::test]
async fn entity_collision_blocks_solid_placement_but_allows_non_colliding_and_items() {
    let (mut level, tx, mut rx) = create_test_level();
    level.tick().await;
    drain(&mut rx);

    // Move player to (2.5, -48.0, 2.5) so their bounding box covers (2, -48, 2) and (2, -47, 2).
    level
        .entities
        .get_mut(&1)
        .unwrap()
        .set_transform(Vec3::new(2.5, -48.0, 2.5), None, None, true);
    let floor = BlockPos::new(2, -49, 2);
    let feet = BlockPos::new(2, -48, 2);
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    level.set_world_block(floor, stone).await;

    // 1. Placing solid stone at player's feet must FAIL.
    give_held(&mut level, 1, "minecraft:stone", 5, GameMode::Survival);
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: floor,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 20,
    });
    level.tick().await;
    assert_eq!(level.get_world_block(feet).await, 0);
    assert_eq!(held_count(&level, 1), 5);

    // 2. Placing non-colliding torch at player's feet must SUCCEED.
    give_held(&mut level, 1, "minecraft:torch", 5, GameMode::Survival);
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: floor,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 21,
    });
    level.tick().await;
    assert_eq!(
        GameRegistries::global()
            .block_name_from_state(level.get_world_block(feet).await)
            .as_deref(),
        Some("minecraft:torch")
    );
    assert_eq!(held_count(&level, 1), 4);

    // 3. Dropped ItemEntity in target block does NOT block solid placement.
    let item_pos = BlockPos::new(5, -48, 5);
    level.set_world_block(BlockPos::new(5, -49, 5), stone).await;
    let item_entity = Entity::new_item(
        99,
        ItemStack::from_name("minecraft:dirt", 1).unwrap(),
        Vec3::new(5.5, -48.0, 5.5),
        40,
    );
    level.entities.insert(99, item_entity);

    give_held(&mut level, 1, "minecraft:stone", 5, GameMode::Survival);
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: BlockPos::new(5, -49, 5),
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 22,
    });
    level.tick().await;
    assert_eq!(level.get_world_block(item_pos).await, stone);
    assert_eq!(held_count(&level, 1), 4);
}

#[tokio::test]
async fn build_height_and_gamemode_enforce_placement_limits() {
    let (mut level, tx, mut rx) = create_test_level();
    level.tick().await;
    drain(&mut rx);

    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    level.set_world_block(BlockPos::new(4, -49, 4), stone).await;

    // 1. Adventure and Spectator cannot place blocks.
    for gm in [GameMode::Adventure, GameMode::Spectator] {
        give_held(&mut level, 1, "minecraft:stone", 3, gm);
        tx.send(LevelAction::PlayerPlaceBlock {
            entity_id: 1,
            hand: 0,
            pos: BlockPos::new(4, -49, 4),
            direction: Direction::Up,
            click_x: 0.5,
            click_y: 1.0,
            click_z: 0.5,
            inside: false,
            sequence: 30,
        });
        level.tick().await;
        assert_eq!(level.get_world_block(BlockPos::new(4, -48, 4)).await, 0);
        assert_eq!(held_count(&level, 1), 3);
    }

    // 2. Placing above overworld max_y (319 + Up -> 320) must FAIL and not consume item.
    give_held(&mut level, 1, "minecraft:stone", 3, GameMode::Survival);
    level.set_world_block(BlockPos::new(4, 319, 4), stone).await;
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: BlockPos::new(4, 319, 4),
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 31,
    });
    level.tick().await;
    assert_eq!(held_count(&level, 1), 3);
}

#[tokio::test]
async fn can_survive_rejects_floating_torch_and_door_and_supports_wall_torch() {
    let (mut level, tx, mut rx) = create_test_level();
    level.tick().await;
    drain(&mut rx);

    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    // Place a floating stone block at (6, -40, 6); (6, -41, 6) and (7, -41, 6) are air.
    let anchor = BlockPos::new(6, -40, 6);
    level.set_world_block(anchor, stone).await;

    // 1. Clicking the underside of anchor with a torch -> target (6, -41, 6) has air below -> FAIL.
    give_held(&mut level, 1, "minecraft:torch", 4, GameMode::Survival);
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: anchor,
        direction: Direction::Down,
        click_x: 0.5,
        click_y: 0.0,
        click_z: 0.5,
        inside: false,
        sequence: 40,
    });
    level.tick().await;
    assert_eq!(level.get_world_block(BlockPos::new(6, -41, 6)).await, 0);
    assert_eq!(held_count(&level, 1), 4);

    // 2. Clicking the East side of anchor with a torch -> wall_torch attached to anchor -> SUCCEED.
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: anchor,
        direction: Direction::East,
        click_x: 1.0,
        click_y: 0.5,
        click_z: 0.5,
        inside: false,
        sequence: 41,
    });
    level.tick().await;
    assert_eq!(
        GameRegistries::global()
            .block_name_from_state(level.get_world_block(BlockPos::new(7, -40, 6)).await)
            .as_deref(),
        Some("minecraft:wall_torch")
    );
    assert_eq!(held_count(&level, 1), 3);

    // 3. Door cannot be placed in mid-air (below is air).
    give_held(&mut level, 1, "minecraft:oak_door", 2, GameMode::Survival);
    tx.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: anchor,
        direction: Direction::West,
        click_x: 0.0,
        click_y: 0.5,
        click_z: 0.5,
        inside: false,
        sequence: 42,
    });
    level.tick().await;
    assert_eq!(level.get_world_block(BlockPos::new(5, -40, 6)).await, 0);
    assert_eq!(held_count(&level, 1), 2);
}
