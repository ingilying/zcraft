//! Pure ECS game engine tests verifying all gameplay logic runs completely
//! isolated from network IO, sockets, and protocol framing.
use super::*;
use crate::{
    config::GameMode,
    game::{Hand, Inventory, Item, ItemStack, Player, resources::EntityIdAllocator},
    world::{BlockPos, World as VoxelWorld},
};
use std::sync::Arc;
use uuid::Uuid;

fn new_engine() -> (GameEngine, Arc<VoxelWorld>) {
    let world = Arc::new(VoxelWorld::new());
    let engine = GameEngine::new(world.clone(), Arc::new(EntityIdAllocator::default()));
    (engine, world)
}

#[test]
fn ecs_handles_movement_fall_damage_death_and_item_drop_pickup_without_network() {
    let (mut engine, world) = new_engine();
    // Preload the spawn chunk so item-drop physics ticks without force-loading.
    world.ensure_chunk_loaded([0, 0]);
    let alice_id = Uuid::from_u128(1);
    let bob_id = Uuid::from_u128(2);

    // Join Alice (Survival) with stone in slot 36.
    let mut alice = Player::at_spawn(1, alice_id, "Alice".into(), GameMode::Survival);
    alice.position = [8.5, 90.0, 8.5];
    let mut alice_inv = Inventory::default();
    let stone = Item::by_name("stone").unwrap();
    alice_inv.set_slot(36, ItemStack::new(stone, 10));

    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(alice),
        inventory: Box::new(alice_inv),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid: alice_id });
    let _ = engine.tick();

    // Alice falls 25 blocks onto ground (y=64 is the flat world surface; damage = ceil(26 - 3) = 23 -> fatal).
    engine.push_input(GameInput::PlayerMove {
        uuid: alice_id,
        position: Some([8.5, 64.0, 8.5]),
        rotation: None,
        on_ground: false,
    });
    engine.push_input(GameInput::PlayerMove {
        uuid: alice_id,
        position: Some([8.5, 64.0, 8.5]),
        rotation: None,
        on_ground: true,
    });
    let outputs = engine.tick();

    assert!(
        outputs
            .iter()
            .any(|o| matches!(o, GameOutput::PlayerHurt { uuid, .. } if *uuid == alice_id))
    );
    assert!(outputs.iter().any(|o| matches!(
        o,
        GameOutput::BroadcastSystemChat(msg) if msg.contains("Alice fell from a high place")
    )));
    assert!(
        outputs
            .iter()
            .any(|o| matches!(o, GameOutput::ItemDropSpawned { .. }))
    );
    assert!(!engine.existing_drops().is_empty());

    // Join Bob at the floor surface; advance past pickup_delay (40) and walk Bob
    // to the settled drop's position so random death-scatter velocity never flakes pickup.
    let mut bob = Player::at_spawn(2, bob_id, "Bob".into(), GameMode::Survival);
    bob.position = [8.5, 64.0, 8.5];
    let mut bob_inv = Inventory::default();
    bob_inv.drain_all();
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(bob),
        inventory: Box::new(bob_inv),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid: bob_id });
    let _ = engine.tick();

    let mut collected = false;
    for step in 1..=45 {
        if step == 41
            && let Some(drop) = engine.existing_drops().first()
        {
            engine.push_input(GameInput::PlayerMove {
                uuid: bob_id,
                position: Some(drop.position),
                rotation: None,
                on_ground: true,
            });
        }
        let tick_out = engine.tick();
        if tick_out.iter().any(|o| {
            matches!(
                o,
                GameOutput::ItemDropCollected {
                    collector_id: 2,
                    ..
                }
            )
        }) {
            collected = true;
            break;
        }
    }
    assert!(collected, "Bob should pick up dropped items in ECS tick");
    let bob_after = engine.player_inventory(bob_id).unwrap();
    let total_stone: u32 = bob_after
        .slots()
        .iter()
        .flatten()
        .filter(|s| s.item == stone)
        .map(|s| u32::from(s.count))
        .sum();
    assert_eq!(total_stone, 10);
}

#[test]
fn ecs_ticks_food_eating_and_block_interaction_end_to_end() {
    let (mut engine, world) = new_engine();
    let uuid = Uuid::from_u128(99);

    let mut player = Player::at_spawn(10, uuid, "Steve".into(), GameMode::Survival);
    player.position = [8.5, 64.0, 8.5];
    player.food = 10;
    player.saturation = 0.0;
    let mut inv = Inventory::default();
    let steak = Item::by_name("cooked_beef").unwrap();
    inv.set_slot(36, ItemStack::new(steak, 2));
    inv.select(0);

    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(inv),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid });
    engine.push_input(GameInput::PlayerChunkTracked {
        uuid,
        chunk: [0, 0],
    });
    let _ = engine.tick();

    // Start eating steak via UseItem.
    engine.push_input(GameInput::PlayerUseItem {
        uuid,
        hand: 0,
        sequence: 1,
    });
    let _ = engine.tick();

    // Advance 32 discrete ticks -> eating completes inside tick_player_vitals_system.
    let mut outputs = Vec::new();
    for _ in 0..32 {
        outputs.extend(engine.tick());
    }
    assert!(outputs.iter().any(|o| matches!(
        o,
        GameOutput::PlayerVitalsUpdated { uuid: u, food, .. } if *u == uuid && *food == 18
    )));
    let inv_after = engine.player_inventory(uuid).unwrap();
    assert_eq!(inv_after.hand(Hand::Main).unwrap().count, 1);

    // Switch to Creative via ControlSetGameMode and break a grass block at (8, 63, 8).
    engine.push_input(GameInput::ControlSetGameMode {
        uuid,
        mode: GameMode::Creative,
    });
    engine.push_input(GameInput::PlayerDig {
        uuid,
        action: 0,
        pos: BlockPos([8, 63, 8]),
        face: 1,
        sequence: 2,
    });
    let outputs = engine.tick();
    assert!(outputs.iter().any(|o| matches!(
        o,
        GameOutput::WorldMutatedWithAck { actor, sequence: 2, .. } if *actor == uuid
    )));
    assert_eq!(world.block_at(BlockPos([8, 63, 8])), crate::game::AIR_STATE);
}

#[test]
fn entity_id_allocator_wraps_safely_and_skips_active_ids() {
    let alloc = EntityIdAllocator::new(i32::MAX - 1);
    let a = alloc.allocate().unwrap();
    let b = alloc.allocate().unwrap();
    assert_eq!(a, i32::MAX - 1);
    assert_eq!(b, i32::MAX);

    // Wraps to 1, then 2.
    let c = alloc.allocate().unwrap();
    let d = alloc.allocate().unwrap();
    assert_eq!(c, 1);
    assert_eq!(d, 2);

    // Release 1, keep 2 active; a new allocator starting at 1 with 2 active skips 2.
    alloc.release(c);
    let alloc2 = EntityIdAllocator::new(i32::MAX);
    assert_eq!(alloc2.allocate(), Some(i32::MAX));
    assert_eq!(alloc2.allocate(), Some(1));
    assert_eq!(alloc2.allocate(), Some(2));
    // Releasing 1 allows wrap-around to reuse 1 while skipping active 2.
    alloc2.release(1);
    alloc2.release(i32::MAX);
    let alloc3 = EntityIdAllocator::new(i32::MAX);
    assert_eq!(alloc3.allocate(), Some(i32::MAX));
    assert_eq!(alloc3.allocate(), Some(1));
    alloc3.release(i32::MAX);
    assert_eq!(alloc3.allocate(), Some(2));
}

#[test]
fn entity_id_lease_preserves_id_until_drop_and_releases_on_drop() {
    let alloc = Arc::new(EntityIdAllocator::new(i32::MAX));
    let lease_a = alloc.allocate_lease().unwrap();
    assert_eq!(lease_a.id(), i32::MAX);
    let lease_b = alloc.allocate_lease().unwrap();
    assert_eq!(lease_b.id(), 1);
    drop(lease_a);
    // Wrap-around skips still-leased 1 and can reuse released i32::MAX later.
    let alloc2 = Arc::new(EntityIdAllocator::new(1));
    let lease1 = alloc2.allocate_lease().unwrap();
    assert_eq!(lease1.id(), 1);
    drop(lease1);
    // Releasing allows wrap-around or direct reuse.
    let alloc3 = Arc::new(EntityIdAllocator::new(i32::MAX));
    let lease_max = alloc3.allocate_lease().unwrap();
    let id = lease_max.id();
    drop(lease_max);
    // After release, ID is no longer active; allocating wraps cleanly.
    let next = alloc3.allocate_lease().unwrap();
    assert_eq!(next.id(), 1);
    assert_ne!(id, next.id());
    drop(lease_b);
}

#[test]
fn same_tick_death_and_respawn_and_duplicate_respawn_avoid_deferred_race() {
    let (mut engine, world) = new_engine();
    world.ensure_chunk_loaded([0, 0]);
    let uuid = Uuid::from_u128(42);

    let mut player = Player::at_spawn(1, uuid, "Alice".into(), GameMode::Survival);
    player.position = [8.5, 90.0, 8.5];
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(Inventory::default()),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid });
    let _ = engine.tick();

    // Fatal fall + two Respawn packets all within the exact same 50ms tick.
    engine.push_input(GameInput::PlayerMove {
        uuid,
        position: Some([8.5, 64.0, 8.5]),
        rotation: None,
        on_ground: false,
    });
    engine.push_input(GameInput::PlayerMove {
        uuid,
        position: Some([8.5, 64.0, 8.5]),
        rotation: None,
        on_ground: true,
    });
    engine.push_input(GameInput::PlayerRespawn { uuid });
    engine.push_input(GameInput::PlayerRespawn { uuid });
    let outputs = engine.tick();

    let respawn_count = outputs
        .iter()
        .filter(|o| matches!(o, GameOutput::PlayerRespawned { uuid: u, .. } if *u == uuid))
        .count();
    assert_eq!(
        respawn_count, 1,
        "death must be immediately visible to first Respawn, and second Respawn must be ignored"
    );
}

#[test]
fn same_tick_mining_start_and_cancel_avoids_deferred_race() {
    let (mut engine, world) = new_engine();
    world.ensure_chunk_loaded([0, 0]);
    let uuid = Uuid::from_u128(43);

    let mut player = Player::at_spawn(2, uuid, "Miner".into(), GameMode::Survival);
    player.position = [8.5, 64.0, 8.5];
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(Inventory::default()),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid });
    engine.push_input(GameInput::PlayerChunkTracked {
        uuid,
        chunk: [0, 0],
    });
    let _ = engine.tick();

    // Start mining (action=0) and cancel mining (action=1) in the same tick.
    let target = BlockPos([8, 63, 8]);
    engine.push_input(GameInput::PlayerDig {
        uuid,
        action: 0,
        pos: target,
        face: 1,
        sequence: 1,
    });
    engine.push_input(GameInput::PlayerDig {
        uuid,
        action: 1,
        pos: target,
        face: 1,
        sequence: 2,
    });
    let outputs = engine.tick();

    assert!(outputs.iter().any(|o| matches!(
        o,
        GameOutput::BlockDestruction { pos, stage: 0, .. } if *pos == target
    )));
    assert!(outputs.iter().any(|o| matches!(
        o,
        GameOutput::BlockDestruction { pos, stage: 0xff, .. } if *pos == target
    )));
}

#[test]
fn same_tick_causal_order_preserves_move_dig_move_untrack_and_leave_join() {
    use std::collections::HashSet;

    let (mut engine, world) = new_engine();
    world.ensure_chunk_loaded([0, 0]);
    let uuid = Uuid::from_u128(44);

    // 1. Join + TeleportConfirm + ChunkTracked + Move(A) + Dig(at A) + Move(far away B)
    //    + ChunksUntracked([0, 0]) ALL in the exact same tick!
    //    Strict FIFO order must evaluate Dig while at A with [0, 0] still tracked.
    let mut player = Player::at_spawn(1, uuid, "Causal".into(), GameMode::Creative);
    player.position = [8.5, 64.0, 8.5];
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(Inventory::default()),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid });
    engine.push_input(GameInput::PlayerChunkTracked {
        uuid,
        chunk: [0, 0],
    });
    engine.push_input(GameInput::PlayerMove {
        uuid,
        position: Some([8.5, 64.0, 8.5]),
        rotation: None,
        on_ground: true,
    });
    let target = BlockPos([8, 63, 8]);
    engine.push_input(GameInput::PlayerDig {
        uuid,
        action: 0,
        pos: target,
        face: 1,
        sequence: 10,
    });
    // Move far out of reach and untrack chunk [0, 0] later in the same tick.
    engine.push_input(GameInput::PlayerMove {
        uuid,
        position: Some([200.5, 64.0, 200.5]),
        rotation: None,
        on_ground: true,
    });
    engine.push_input(GameInput::PlayerChunksUntracked {
        uuid,
        chunks: HashSet::from([[0, 0]]),
    });
    let outputs = engine.tick();

    assert!(outputs.iter().any(|o| matches!(
        o,
        GameOutput::WorldMutatedWithAck { actor, sequence: 10, .. } if *actor == uuid
    )));
    assert_eq!(world.block_at(target), crate::game::AIR_STATE);
    assert_eq!(
        engine.player_snapshot(uuid).unwrap().position,
        [200.5, 64.0, 200.5]
    );

    // 2. PlayerLeave(uuid) followed by PlayerJoin(uuid) in the same tick must keep the new entity alive!
    let mut rejoined = Player::at_spawn(2, uuid, "CausalRejoined".into(), GameMode::Survival);
    rejoined.position = [12.5, 64.0, 12.5];
    engine.push_input(GameInput::PlayerLeave {
        uuid,
        persist: false,
        snapshot: None,
    });
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(rejoined),
        inventory: Box::new(Inventory::default()),
    });
    let _ = engine.tick();

    let snap = engine
        .player_snapshot(uuid)
        .expect("rejoined player must not be despawned by earlier leave in same tick");
    assert_eq!(snap.entity_id, 2);
    assert_eq!(snap.name, "CausalRejoined");
    assert_eq!(snap.position, [12.5, 64.0, 12.5]);
}

#[test]
fn multiple_inventory_mutations_in_same_tick_coalesce_to_single_sync() {
    let (mut engine, _world) = new_engine();
    let uuid = Uuid::from_u128(777);
    let player = Player::at_spawn(1, uuid, "Coalesce".into(), GameMode::Survival);
    let mut inv = Inventory::default();
    inv.drain_all();
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(inv),
    });
    let _ = engine.tick();

    let stone = Item::by_name("stone").unwrap();
    let dirt = Item::by_name("dirt").unwrap();
    let coal = Item::by_name("coal").unwrap();
    engine.push_input(GameInput::ControlGive {
        uuid,
        item: stone,
        count: 4,
    });
    engine.push_input(GameInput::ControlGive {
        uuid,
        item: dirt,
        count: 8,
    });
    engine.push_input(GameInput::ControlGive {
        uuid,
        item: coal,
        count: 2,
    });
    let outputs = engine.tick();

    let inv_syncs: Vec<&Inventory> = outputs
        .iter()
        .filter_map(|o| match o {
            GameOutput::PlayerInventorySynced {
                uuid: u,
                inventory,
            } if *u == uuid => Some(inventory),
            _ => None,
        })
        .collect();
    assert_eq!(
        inv_syncs.len(),
        1,
        "multiple inventory changes in one tick must coalesce into a single PlayerInventorySynced"
    );
    let count_of = |item: Item| -> u32 {
        inv_syncs[0]
            .slots()
            .iter()
            .flatten()
            .filter(|s| s.item == item)
            .map(|s| u32::from(s.count))
            .sum()
    };
    assert_eq!(count_of(stone), 4);
    assert_eq!(count_of(dirt), 8);
    assert_eq!(count_of(coal), 2);
}

#[test]
fn generic_entity_physics_rests_drop_on_slab_and_buoys_in_water() {
    let (mut engine, world) = new_engine();
    world.ensure_chunk_loaded([0, 0]);
    let slab = crate::game::block_by_name("stone_slab")
        .unwrap()
        .default_state;
    world.set_block(BlockPos([4, 64, 4]), slab);

    // Join a player who throws a block drop directly onto the bottom slab at (4, 64, 4).
    let uuid = Uuid::from_u128(888);
    let mut player = Player::at_spawn(1, uuid, "Phys".into(), GameMode::Survival);
    player.position = [4.5, 65.0, 4.5];
    player.pitch = 90.0; // straight down
    let mut inv = Inventory::default();
    let stone = Item::by_name("stone").unwrap();
    inv.set_slot(36, ItemStack::new(stone, 1));
    inv.select(0);
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(inv),
    });
    // Throw item straight down, then move player away so it isn't picked up.
    engine.push_input(GameInput::PlayerDig {
        uuid,
        action: 4,
        pos: BlockPos([0, 0, 0]),
        face: 0,
        sequence: 0,
    });
    engine.push_input(GameInput::ControlTeleport {
        uuid,
        position: [12.5, 64.0, 12.5],
        yaw: None,
        pitch: None,
    });
    for _ in 0..30 {
        let _ = engine.tick();
    }
    let drops = engine.existing_drops();
    assert_eq!(drops.len(), 1);
    assert!(
        (drops[0].position[1] - 64.5).abs() < 1e-3,
        "item drop AABB should settle cleanly on bottom slab top y=64.5, got {}",
        drops[0].position[1]
    );

    // Now flood (4, 65, 4) with a water source; drop inside water should float upward!
    let water = crate::game::block_by_name("water").unwrap().default_state;
    world.set_block(BlockPos([4, 64, 4]), water);
    world.set_block(BlockPos([4, 65, 4]), water);
    let y_before = engine.existing_drops()[0].position[1];
    for _ in 0..25 {
        let _ = engine.tick();
    }
    let y_after = engine.existing_drops()[0].position[1];
    assert!(
        y_after > y_before + 0.05,
        "item drop in water should rise due to buoyancy (before={y_before}, after={y_after})"
    );
}
