//! Pure ECS game engine tests verifying all gameplay logic runs completely
//! isolated from network IO, sockets, and protocol framing.
use super::*;
use crate::{
    config::GameMode,
    game::{Hand, Inventory, Item, ItemStack, Player, resources::EntityIdAllocator},
    protocol::{
        Clientbound,
        packets::{
            play::{BlockDestruction, LevelEvent, SetExperience, SoundEffect, UpdateHealth},
            play_entities::{
                CollectItem, DamageEvent, EntityAnimation, EntityEquipment, EntityMetadata,
            },
        },
    },
    world::{BlockPos, World as VoxelWorld},
};
use std::sync::Arc;
use uuid::Uuid;

fn new_engine() -> (GameEngine, Arc<VoxelWorld>) {
    let world = Arc::new(VoxelWorld::new());
    let engine = GameEngine::new(world.clone(), Arc::new(EntityIdAllocator::default()));
    (engine, world)
}

fn has_sound(outputs: &[GameOutput], id: &str) -> bool {
    outputs.iter().any(|o| {
        matches!(
            o,
            GameOutput::BroadcastToChunk { packet, .. }
                if matches!(packet.as_ref(), Clientbound::SoundEffect(SoundEffect { sound_id, .. }) if *sound_id == id)
        )
    })
}

fn sent_health(outputs: &[GameOutput], target: Uuid) -> Option<UpdateHealth> {
    outputs.iter().find_map(|o| match o {
        GameOutput::SendPacket { uuid, packet } if *uuid == target => match packet.as_ref() {
            Clientbound::UpdateHealth(h) => Some(*h),
            _ => None,
        },
        _ => None,
    })
}

fn hurt_event(outputs: &[GameOutput], target: Uuid) -> Option<DamageEvent> {
    outputs.iter().find_map(|o| match o {
        GameOutput::BroadcastToViewers { uuid, packet, .. } if *uuid == target => {
            match packet.as_ref() {
                Clientbound::DamageEvent(d) => Some(*d),
                _ => None,
            }
        }
        _ => None,
    })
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

    assert!(hurt_event(&outputs, alice_id).is_some());
    assert!(outputs.iter().any(|o| matches!(
        o,
        GameOutput::BroadcastSystemChat(msg) if msg.contains("Alice fell from a high place")
    )));
    assert!(outputs.iter().any(|o| matches!(
        o,
        GameOutput::WorldEntity(WorldEntitySync::SpawnItemDrop { .. })
    )));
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
                GameOutput::WorldEntity(WorldEntitySync::Event { packet, .. })
                    if matches!(packet.as_ref(), Clientbound::CollectItem(CollectItem { collector_id: 2, .. }))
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
    assert_eq!(sent_health(&outputs, uuid).map(|h| h.food()), Some(18));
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
        GameOutput::WorldMutated { ack: Some((actor, _, 2)), .. } if *actor == uuid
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
        GameOutput::BroadcastToChunk { packet, .. }
            if matches!(packet.as_ref(), Clientbound::BlockDestruction(BlockDestruction { pos, stage: 0, .. }) if *pos == target)
    )));
    assert!(outputs.iter().any(|o| matches!(
        o,
        GameOutput::BroadcastToChunk { packet, .. }
            if matches!(packet.as_ref(), Clientbound::BlockDestruction(BlockDestruction { pos, stage: 0xff, .. }) if *pos == target)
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
        GameOutput::WorldMutated { ack: Some((actor, _, 10)), .. } if *actor == uuid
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

    let inv_sync_count = outputs
        .iter()
        .filter(|o| {
            matches!(
                o,
                GameOutput::SendPacket { uuid: u, packet }
                    if *u == uuid && matches!(packet.as_ref(), Clientbound::InventoryContent(_))
            )
        })
        .count();
    assert_eq!(
        inv_sync_count, 1,
        "multiple inventory changes in one tick must coalesce into a single InventoryContent"
    );
    let final_inv = engine.player_inventory(uuid).unwrap();
    let count_of = |item: Item| -> u32 {
        final_inv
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

#[test]
fn pvp_combat_cooldown_crit_knockback_armor_mitigation_and_kill_drops() {
    let (mut engine, world) = new_engine();
    world.ensure_chunk_loaded([0, 0]);
    let attacker_id = Uuid::from_u128(1001);
    let victim_id = Uuid::from_u128(1002);

    let mut attacker = Player::at_spawn(11, attacker_id, "Attacker".into(), GameMode::Survival);
    attacker.position = [4.5, 64.0, 4.5];
    let mut attacker_inv = Inventory::default();
    let sword = Item::by_name("diamond_sword").unwrap();
    attacker_inv.set_slot(36, ItemStack::new(sword, 1));
    attacker_inv.select(0);

    let mut victim = Player::at_spawn(12, victim_id, "Victim".into(), GameMode::Survival);
    victim.position = [6.0, 64.0, 4.5];
    let mut victim_inv = Inventory::default();
    let chest = Item::by_name("iron_chestplate").unwrap(); // armor 6
    let legs = Item::by_name("iron_leggings").unwrap(); // armor 5 (total 11)
    let apple = Item::by_name("apple").unwrap();
    victim_inv.set_slot(6, ItemStack::new(chest, 1));
    victim_inv.set_slot(7, ItemStack::new(legs, 1));
    victim_inv.set_slot(36, ItemStack::new(apple, 3));

    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(attacker),
        inventory: Box::new(attacker_inv),
    });
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(victim),
        inventory: Box::new(victim_inv),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid: attacker_id });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid: victim_id });
    // Advance > 13 ticks so diamond sword cooldown (12.5 ticks) is fully charged.
    for _ in 0..15 {
        let _ = engine.tick();
    }

    // 1. Critical hit: move attacker up then fall airborne (fall_distance > 0, !on_ground).
    engine.push_input(GameInput::PlayerMove {
        uuid: attacker_id,
        position: Some([4.5, 65.5, 4.5]),
        rotation: None,
        on_ground: false,
    });
    engine.push_input(GameInput::PlayerMove {
        uuid: attacker_id,
        position: Some([4.5, 64.8, 4.5]),
        rotation: None,
        on_ground: false,
    });
    engine.push_input(GameInput::PlayerAttack {
        uuid: attacker_id,
        target_entity_id: 12,
    });
    let out = engine.tick();

    // Diamond sword (7.0) * crit (1.5) = 10.5 raw; iron chest+legs (armor=11, toughness=0):
    // effective_defense = max(11/5, 11 - 10.5/2) = max(2.2, 5.75) = 5.75 -> 10.5 * (1 - 5.75/25) = 8.085
    let hp_after_crit = sent_health(&out, victim_id)
        .expect("victim vitals auto-synced")
        .health();
    assert!(
        (hp_after_crit - (20.0 - 8.085)).abs() < 1e-2,
        "expected armor-mitigated crit HP ~11.915, got {hp_after_crit}"
    );
    assert_eq!(
        hurt_event(&out, victim_id).map(|d| d.source_cause_id),
        Some(11)
    );
    assert!(out.iter().any(|e| matches!(
        e,
        GameOutput::BroadcastToViewers { uuid, packet, .. }
            if *uuid == victim_id
                && matches!(packet.as_ref(), Clientbound::EntityVelocity(v) if v.velocity()[0] > 0.1)
    )));
    assert!(out.iter().any(|e| matches!(
        e,
        GameOutput::BroadcastToViewers { uuid, packet, .. }
            if *uuid == victim_id
                && matches!(packet.as_ref(), Clientbound::EntityAnimation(EntityAnimation { animation: 1, .. }))
    )));
    assert!(has_sound(&out, "minecraft:entity.player.attack.crit"));
    // Attacker weapon took 1 durability damage; victim armor took floor(10.5/4)=2 durability damage.
    assert_eq!(
        engine.player_inventory(attacker_id).unwrap().slots()[36]
            .unwrap()
            .damage,
        1
    );
    assert_eq!(
        engine.player_inventory(victim_id).unwrap().slots()[6]
            .unwrap()
            .damage,
        2
    );

    // 2. Immediate follow-up strike during 10-tick hurt invulnerability with lower damage is rejected.
    engine.push_input(GameInput::PlayerAttack {
        uuid: attacker_id,
        target_entity_id: 12,
    });
    let invuln_out = engine.tick();
    assert!(hurt_event(&invuln_out, victim_id).is_none());
    assert!(has_sound(&invuln_out, "minecraft:entity.player.attack.nodamage"));

    // 3. Wait past invulnerability + cooldown, land lethal hits and confirm death chat + drops.
    let mut killed_chat = None;
    for _ in 0..4 {
        for _ in 0..14 {
            let _ = engine.tick();
        }
        engine.push_input(GameInput::PlayerAttack {
            uuid: attacker_id,
            target_entity_id: 12,
        });
        let hit_out = engine.tick();
        if let Some(msg) = hit_out.iter().find_map(|e| match e {
            GameOutput::BroadcastSystemChat(m) => Some(m.clone()),
            _ => None,
        }) {
            killed_chat = Some(msg);
            assert!(has_sound(&hit_out, "minecraft:entity.player.death"));
            break;
        }
    }
    assert_eq!(
        killed_chat.as_deref(),
        Some("Victim was slain by Attacker")
    );
    assert!(!engine.existing_drops().is_empty());
}

#[test]
fn armor_slots_validation_shift_click_and_right_click_equip_with_sound() {
    let (mut engine, world) = new_engine();
    world.ensure_chunk_loaded([0, 0]);
    let uuid = Uuid::from_u128(2001);
    let player = Player::at_spawn(21, uuid, "Knight".into(), GameMode::Survival);
    let mut inv = Inventory::default();
    let stone = Item::by_name("stone").unwrap();
    let copper_chest = Item::by_name("copper_chestplate").unwrap();
    let iron_helm = Item::by_name("iron_helmet").unwrap();
    inv.set_slot(36, ItemStack::new(copper_chest, 1));
    inv.set_slot(37, ItemStack::new(iron_helm, 1));
    inv.set_slot(38, ItemStack::new(stone, 4));
    inv.select(0);

    // Armor slot validation via authoritative click: stone cannot be placed into chestplate slot 6.
    let mut probe_inv = inv.clone();
    assert_eq!(
        probe_inv
            .click(InventoryClick {
                slot: 38,
                button: 0,
                mode: 0,
            })
            .result,
        ClickResult::Changed
    );
    assert_eq!(
        probe_inv
            .click(InventoryClick {
                slot: 6,
                button: 0,
                mode: 0,
            })
            .result,
        ClickResult::Rejected
    );
    assert!(probe_inv.slot(6).is_none());

    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(inv),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid });
    let _ = engine.tick();

    // Right-click with copper chestplate equips it into slot 6 and plays armor equip sound.
    engine.push_input(GameInput::PlayerUseItem {
        uuid,
        hand: 0,
        sequence: 1,
    });
    let out = engine.tick();
    assert_eq!(
        engine.player_inventory(uuid).unwrap().slots()[6].map(|s| s.item),
        Some(copper_chest)
    );
    assert!(has_sound(&out, "minecraft:item.armor.equip_copper"));
    assert!(out.iter().any(|e| matches!(
        e,
        GameOutput::BroadcastToViewers { packet, .. }
            if matches!(packet.as_ref(), Clientbound::EntityEquipment(EntityEquipment { armor: Some(armor), .. }) if armor[2].map(|s| s.item) == Some(copper_chest))
    )));

    // Shift-click iron helmet from hotbar slot 37 equips it into helmet slot 5.
    let state_id = engine.player_inventory(uuid).unwrap().state_id();
    engine.push_input(GameInput::PlayerInventoryClick {
        uuid,
        window: 0,
        state_id,
        click: InventoryClick {
            slot: 37,
            button: 0,
            mode: 1,
        },
    });
    let _ = engine.tick();
    assert_eq!(
        engine.player_inventory(uuid).unwrap().slots()[5].map(|s| s.item),
        Some(iron_helm)
    );

    // Shift-click helmet slot 5 un-equips it back to inventory.
    let state_id = engine.player_inventory(uuid).unwrap().state_id();
    engine.push_input(GameInput::PlayerInventoryClick {
        uuid,
        window: 0,
        state_id,
        click: InventoryClick {
            slot: 5,
            button: 0,
            mode: 1,
        },
    });
    let _ = engine.tick();
    assert!(engine.player_inventory(uuid).unwrap().slots()[5].is_none());
}

#[test]
fn environmental_hazards_lava_water_extinguish_drowning_and_suffocation() {
    let (mut engine, world) = new_engine();
    world.ensure_chunk_loaded([0, 0]);
    let lava = crate::game::block_by_name("lava").unwrap().default_state;
    let water = crate::game::block_by_name("water").unwrap().default_state;
    let stone = crate::game::block_by_name("stone").unwrap().default_state;
    // Place lava and a 2-deep water well recessed into the flat terrain (y=62..=63)
    // so fluids stay contained without flooding the open flat world.
    world.set_block(BlockPos([2, 63, 2]), lava);
    world.set_block(BlockPos([6, 62, 2]), water);
    world.set_block(BlockPos([6, 63, 2]), water);
    world.set_block(BlockPos([10, 65, 2]), stone);

    let uuid = Uuid::from_u128(3001);
    let mut player = Player::at_spawn(31, uuid, "Explorer".into(), GameMode::Survival);
    player.position = [2.5, 63.0, 2.5];
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(Inventory::default()),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid });

    // 1. Standing in lava ignites player and deals 4.0 lava damage.
    let lava_out = engine.tick();
    assert!(lava_out.iter().any(|e| matches!(
        e,
        GameOutput::BroadcastToViewers { uuid: u, packet, .. }
            if *u == uuid
                && matches!(packet.as_ref(), Clientbound::EntityMetadata(EntityMetadata::Player { on_fire: true, .. }))
    )));
    assert!(
        (sent_health(&lava_out, uuid).unwrap().health() - 16.0).abs() < 1e-3
    );

    // 2. Moving into the 2-deep water well extinguishes fire and plays extinguish sound.
    engine.push_input(GameInput::PlayerMove {
        uuid,
        position: Some([6.5, 62.0, 2.5]),
        rotation: None,
        on_ground: false,
    });
    let water_out = engine.tick();
    assert!(has_sound(
        &water_out,
        "minecraft:entity.generic.extinguish_fire"
    ));
    assert!(water_out.iter().any(|e| matches!(
        e,
        GameOutput::BroadcastToViewers { uuid: u, packet, .. }
            if *u == uuid
                && matches!(packet.as_ref(), Clientbound::EntityMetadata(EntityMetadata::Player { on_fire: false, air_supply: Some(air), .. }) if *air < 300)
    )));

    // 3. Stay submerged for 320 ticks -> air depletes and drowning triggers!
    let mut drowned = false;
    for _ in 0..325 {
        let out = engine.tick();
        if has_sound(&out, "minecraft:entity.player.hurt_drown") {
            drowned = true;
            break;
        }
    }
    assert!(drowned, "player submerged underwater should eventually take drown damage");

    // 4. Move head into solid stone block -> suffocation damage after invuln expires.
    for _ in 0..12 {
        let _ = engine.tick();
    }
    engine.push_input(GameInput::PlayerMove {
        uuid,
        position: Some([10.5, 64.0, 2.5]),
        rotation: None,
        on_ground: true,
    });
    let suffocate_out = engine.tick();
    assert!(hurt_event(&suffocate_out, uuid).is_some());
}

#[test]
fn experience_progression_and_audiovisual_feedback_cues() {
    let (mut engine, world) = new_engine();
    world.ensure_chunk_loaded([0, 0]);
    let door_state = crate::game::block_by_name("oak_door")
        .unwrap()
        .default_state;
    let stone_state = crate::game::block_by_name("stone").unwrap().default_state;
    world.set_block(BlockPos([5, 64, 5]), door_state);
    world.set_block(BlockPos([6, 64, 5]), stone_state);

    let uuid = Uuid::from_u128(4001);
    let mut player = Player::at_spawn(41, uuid, "Artisan".into(), GameMode::Creative);
    player.position = [4.5, 64.0, 5.5];
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(Inventory::default()),
    });
    engine.push_input(GameInput::PlayerChunkTracked {
        uuid,
        chunk: [0, 0],
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid });
    let _ = engine.tick();

    // 1. Add XP enough to level up (7 pts for lvl 0->1, 9 pts for lvl 1->2 => 16 pts = lvl 2).
    engine.push_input(GameInput::ControlAddXp { uuid, points: 20 });
    let xp_out = engine.tick();
    assert!(xp_out.iter().any(|e| matches!(
        e,
        GameOutput::SendPacket { uuid: u, packet }
            if *u == uuid
                && matches!(packet.as_ref(), Clientbound::SetExperience(SetExperience { level: 2, total: 20, .. }))
    )));
    assert!(has_sound(&xp_out, "minecraft:entity.player.levelup"));

    // 2. Toggle oak_door open and closed -> plays wooden_door open/close sounds.
    engine.push_input(GameInput::PlayerPlace {
        uuid,
        pos: BlockPos([5, 64, 5]),
        face: 1,
        hand: 0,
        hit: [0.5, 0.5, 0.5],
        sequence: 1,
    });
    let door_open = engine.tick();
    assert!(has_sound(&door_open, "minecraft:block.wooden_door.open"));
    engine.push_input(GameInput::PlayerPlace {
        uuid,
        pos: BlockPos([5, 64, 5]),
        face: 1,
        hand: 0,
        hit: [0.5, 0.5, 0.5],
        sequence: 2,
    });
    let door_close = engine.tick();
    assert!(has_sound(&door_close, "minecraft:block.wooden_door.close"));

    // 3. Break stone block in Creative -> emits LevelEvent(2001, stone_state).
    engine.push_input(GameInput::PlayerDig {
        uuid,
        action: 0,
        pos: BlockPos([6, 64, 5]),
        face: 1,
        sequence: 3,
    });
    let break_out = engine.tick();
    assert!(break_out.iter().any(|e| matches!(
        e,
        GameOutput::BroadcastToChunk { packet, .. }
            if matches!(
                packet.as_ref(),
                Clientbound::LevelEvent(LevelEvent { pos, event_id: 2001, data, .. })
                    if *pos == BlockPos([6, 64, 5]) && *data == stone_state
            )
    )));

    // 4. Vanilla sneaking rule: empty-handed sneak still opens door, while sneaking with an item
    //    suppresses door interaction and places the held block instead.
    engine.push_input(GameInput::PlayerEntityAction { uuid, action: 0 }); // start sneaking
    engine.push_input(GameInput::PlayerPlace {
        uuid,
        pos: BlockPos([5, 64, 5]),
        face: 1,
        hand: 0,
        hit: [0.5, 0.5, 0.5],
        sequence: 4,
    });
    let sneak_empty = engine.tick();
    assert!(has_sound(&sneak_empty, "minecraft:block.wooden_door.open"));

    let dirt = Item::by_name("dirt").unwrap();
    engine.push_input(GameInput::ControlGive {
        uuid,
        item: dirt,
        count: 1,
    });
    engine.push_input(GameInput::PlayerPlace {
        uuid,
        pos: BlockPos([5, 64, 5]),
        face: 1,
        hand: 0,
        hit: [0.5, 0.5, 0.5],
        sequence: 5,
    });
    let sneak_with_item = engine.tick();
    assert!(!has_sound(
        &sneak_with_item,
        "minecraft:block.wooden_door.close"
    ));
    assert_eq!(
        world.block_at(BlockPos([5, 65, 5])),
        crate::game::DIRT_STATE
    );
}

#[test]
fn combat_los_weapon_break_combat_kill_lava_fall_and_rain_extinguish() {
    use crate::protocol::{
        Clientbound,
        packets::play::{PlayerCombatKill, SoundEffect},
    };

    let world = Arc::new(crate::world::World::new());
    let mut engine = GameEngine::new(world.clone(), Arc::new(EntityIdAllocator::default()));

    let a_uuid = Uuid::from_u128(0xC0B1);
    let b_uuid = Uuid::from_u128(0xC0B2);
    let mut alice = Player::at_spawn(11, a_uuid, "Alice".into(), GameMode::Survival);
    alice.position = [4.5, 64.0, 8.5];
    alice.on_ground = true;
    let mut bob = Player::at_spawn(12, b_uuid, "Bob".into(), GameMode::Survival);
    bob.position = [8.5, 64.0, 8.5];
    bob.on_ground = true;
    bob.health = 3.0;
    bob.food = 10;
    bob.saturation = 0.0;

    let wood_sword = Item::by_name("wooden_sword").unwrap();
    let max_dmg = wood_sword.definition().max_damage;
    let mut alice_inv = Inventory::default();
    // 1 durability remaining so a single hit breaks the sword.
    alice_inv.set_slot(36, ItemStack::with_damage(wood_sword, 1, max_dmg - 1));

    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(alice),
        inventory: Box::new(alice_inv),
    });
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(bob),
        inventory: Box::new(Inventory::default()),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid: a_uuid });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid: b_uuid });
    for _ in 0..20 {
        engine.tick();
    }

    // 1. Solid wall between Alice (x=4.5) and Bob (x=8.5) blocks melee attack via LOS check.
    for y in 64..=66 {
        world.set_block(BlockPos([6, y, 8]), crate::game::STONE_STATE);
    }
    engine.push_input(GameInput::PlayerAttack {
        uuid: a_uuid,
        target_entity_id: 12,
    });
    let wall_out = engine.tick();
    assert!(!wall_out.iter().any(|e| matches!(
        e,
        GameOutput::BroadcastToViewers { packet, .. }
            if matches!(packet.as_ref(), Clientbound::DamageEvent(_))
    )));

    // 2. Remove wall: fatal hit breaks Alice's sword (item.break sound) and sends PlayerCombatKill (0x45) to Bob.
    for y in 64..=66 {
        world.set_block(BlockPos([6, y, 8]), crate::game::AIR_STATE);
    }
    engine.push_input(GameInput::PlayerAttack {
        uuid: a_uuid,
        target_entity_id: 12,
    });
    let kill_out = engine.tick();
    assert!(kill_out.iter().any(|e| matches!(
        e,
        GameOutput::BroadcastToChunk { packet, .. }
            if matches!(packet.as_ref(), Clientbound::SoundEffect(SoundEffect { sound_id: "minecraft:entity.item.break", .. }))
    )));
    assert!(kill_out.iter().any(|e| matches!(
        e,
        GameOutput::SendPacket { uuid, packet }
            if *uuid == b_uuid
                && matches!(
                    packet.as_ref(),
                    Clientbound::PlayerCombatKill(PlayerCombatKill { player_id: 12, message })
                        if message.contains("Bob was slain by Alice")
                )
    )));
    assert!(engine.player_inventory(a_uuid).unwrap().hand(Hand::Main).is_none());

    // 3. Falling 16 blocks into a 1-block lava pool halves fall_distance (8.0 -> 5 dmg) instead of clearing it.
    let lava_state = crate::game::block_by_name("lava").unwrap().default_state;
    world.set_block(BlockPos([4, 64, 4]), lava_state);
    engine.push_input(GameInput::PlayerMove {
        uuid: a_uuid,
        position: Some([4.5, 80.0, 4.5]),
        rotation: None,
        on_ground: false,
    });
    engine.tick();
    engine.push_input(GameInput::PlayerMove {
        uuid: a_uuid,
        position: Some([4.5, 64.0, 4.5]),
        rotation: None,
        on_ground: false,
    });
    engine.push_input(GameInput::PlayerMove {
        uuid: a_uuid,
        position: Some([4.5, 64.0, 4.5]),
        rotation: None,
        on_ground: true,
    });
    let lava_fall_out = engine.tick();
    assert!(lava_fall_out.iter().any(|e| matches!(
        e,
        GameOutput::BroadcastToViewers { packet, .. }
            if matches!(packet.as_ref(), Clientbound::DamageEvent(_))
    )));

    // 4. Move Alice out of lava while burning, start rain: sky-exposed rain extinguishes fire.
    engine.push_input(GameInput::PlayerMove {
        uuid: a_uuid,
        position: Some([10.5, 64.0, 10.5]),
        rotation: None,
        on_ground: true,
    });
    engine.push_input(GameInput::ControlSetWeather {
        raining: true,
        thundering: false,
        duration: 600,
        reply: None,
    });
    let rain_out = engine.tick();
    assert!(rain_out.iter().any(|e| matches!(
        e,
        GameOutput::BroadcastToChunk { packet, .. }
            if matches!(packet.as_ref(), Clientbound::SoundEffect(SoundEffect { sound_id: "minecraft:entity.generic.extinguish_fire", .. }))
    )));
}

#[test]
fn mob_summon_and_player_melee_kill_drops_and_despawns() {
    let world = Arc::new(VoxelWorld::new());
    world.ensure_chunk_loaded([0, 0]);
    let ids = Arc::new(EntityIdAllocator::default());
    let mut engine = GameEngine::new(world, Arc::clone(&ids));

    let p_uuid = Uuid::from_u128(0xABCD_0001);
    let p_id = ids.allocate().unwrap();
    let mut inv = Inventory::default();
    let sword = Item::by_name("diamond_sword").expect("diamond_sword exists");
    inv.set_slot(36, ItemStack::new(sword, 1));
    let mut player = Player::at_spawn(p_id, p_uuid, "Hunter".into(), GameMode::Survival);
    player.position = [8.5, 64.0, 8.5];
    player.yaw = 0.0;
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(inv),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid: p_uuid });
    engine.tick();

    // Summon a Pig 2 blocks in front of the player.
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    engine.push_input(GameInput::ControlSummonMob {
        kind: crate::game::MobKind::Pig,
        position: [8.5, 64.0, 10.5],
        yaw: 180.0,
        reply: Some(tx),
    });
    let spawn_out = engine.tick();
    let pig_id = rx.recv().unwrap().expect("pig spawned");
    assert!(spawn_out.iter().any(|o| matches!(
        o,
        GameOutput::WorldEntity(WorldEntitySync::SpawnMob {
            id,
            entity_type: 101,
            health,
            ..
        }) if *id == pig_id && (*health - 10.0).abs() < 1e-4
    )));

    // Wait for full weapon charge (13 ticks for sword), then strike the pig once (7 dmg -> 3 HP left).
    for _ in 0..13 {
        engine.tick();
    }
    engine.push_input(GameInput::PlayerAttack {
        uuid: p_uuid,
        target_entity_id: pig_id,
    });
    let hit1 = engine.tick();
    assert!(hit1.iter().any(|o| matches!(
        o,
        GameOutput::WorldEntity(WorldEntitySync::Event { entity_id, packet })
            if *entity_id == pig_id && matches!(packet.as_ref(), Clientbound::DamageEvent(_))
    )));
    assert!(hit1.iter().any(|o| matches!(
        o,
        GameOutput::WorldEntity(WorldEntitySync::Event { entity_id, packet })
            if *entity_id == pig_id && matches!(packet.as_ref(), Clientbound::HurtAnimation(_))
    )));
    assert!(hit1.iter().any(|o| matches!(
        o,
        GameOutput::WorldEntity(WorldEntitySync::PatchMobMeta { id, health, .. })
            if *id == pig_id && *health > 0.0 && *health < 10.0
    )));

    // Wait out hurt invulnerability + weapon charge, then deal the killing blow.
    for _ in 0..15 {
        engine.tick();
    }
    // Re-position player right next to the pig in case it panicked away.
    engine.push_input(GameInput::PlayerMove {
        uuid: p_uuid,
        position: Some([8.5, 64.0, 10.5]),
        rotation: None,
        on_ground: true,
    });
    engine.tick();
    // Kill via direct second strike (within reach) or loop until dead.
    let mut saw_drop = false;
    let mut saw_zero_hp = false;
    for _ in 0..4 {
        engine.push_input(GameInput::PlayerAttack {
            uuid: p_uuid,
            target_entity_id: pig_id,
        });
        let out = engine.tick();
        if out.iter().any(|o| matches!(
            o,
            GameOutput::WorldEntity(WorldEntitySync::SpawnItemDrop { stack, .. })
                if stack.item.definition().name == "minecraft:porkchop"
        )) {
            saw_drop = true;
        }
        if out.iter().any(|o| matches!(
            o,
            GameOutput::WorldEntity(WorldEntitySync::PatchMobMeta { id, health, .. })
                if *id == pig_id && *health == 0.0
        )) {
            saw_zero_hp = true;
            break;
        }
        for _ in 0..12 {
            engine.tick();
        }
    }
    assert!(saw_drop, "killing a pig must drop porkchop");
    assert!(saw_zero_hp, "killing a pig must sync 0.0 health metadata");

    // Advance 25 ticks so the 20-tick death animation finishes and removes the mob.
    let mut removed = false;
    for _ in 0..25 {
        let out = engine.tick();
        if out.iter().any(|o| matches!(
            o,
            GameOutput::WorldEntity(WorldEntitySync::Remove(ids)) if ids.contains(&pig_id)
        )) {
            removed = true;
            break;
        }
    }
    assert!(removed, "dead mob must be removed after 20-tick death animation");
}

#[test]
fn zombie_chases_attacks_survival_player_and_burns_in_daylight() {
    let world = Arc::new(VoxelWorld::new());
    world.ensure_chunk_loaded([0, 0]);
    world.set_day_time(18_000); // Midnight so zombie doesn't burn yet.
    let ids = Arc::new(EntityIdAllocator::default());
    let mut engine = GameEngine::new(Arc::clone(&world), Arc::clone(&ids));

    let p_uuid = Uuid::from_u128(0xABCD_0002);
    let p_id = ids.allocate().unwrap();
    let mut player = Player::at_spawn(p_id, p_uuid, "Victim".into(), GameMode::Survival);
    player.position = [8.5, 64.0, 8.5];
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(Inventory::default()),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid: p_uuid });
    engine.tick();

    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    engine.push_input(GameInput::ControlSummonMob {
        kind: crate::game::MobKind::Zombie,
        position: [8.5, 64.0, 12.0],
        yaw: 0.0,
        reply: Some(tx),
    });
    engine.tick();
    let zombie_id = rx.recv().unwrap().expect("zombie spawned");

    // Tick up to 60 ticks: zombie should chase the player and land a melee attack.
    let mut player_damaged = false;
    let mut zombie_swung = false;
    for _ in 0..60 {
        let out = engine.tick();
        if out.iter().any(|o| matches!(
            o,
            GameOutput::WorldEntity(WorldEntitySync::Event { entity_id, packet })
                if *entity_id == zombie_id && matches!(packet.as_ref(), Clientbound::SwingAnimation(_))
        )) {
            zombie_swung = true;
        }
        if out.iter().any(|o| matches!(
            o,
            GameOutput::BroadcastToViewers { uuid, packet, .. }
                if *uuid == p_uuid && matches!(packet.as_ref(), Clientbound::DamageEvent(_))
        )) {
            player_damaged = true;
            break;
        }
    }
    assert!(zombie_swung, "zombie must emit SwingAnimation on melee attack");
    assert!(player_damaged, "zombie must chase and damage nearby survival player");

    // Switch to daytime (1000) under open sky: zombie must ignite and sync on_fire metadata.
    world.set_day_time(1_000);
    let mut ignited = false;
    for _ in 0..25 {
        let out = engine.tick();
        if out.iter().any(|o| matches!(
            o,
            GameOutput::WorldEntity(WorldEntitySync::PatchMobMeta { id, on_fire: true, .. })
                if *id == zombie_id
        )) {
            ignited = true;
            break;
        }
    }
    assert!(ignited, "zombie under open daytime sky must catch fire");
}

#[test]
fn natural_mob_spawning_respects_day_night_safe_radius_and_instant_despawn() {
    let world = Arc::new(VoxelWorld::new());
    for cx in -6..=6 {
        for cz in -6..=6 {
            world.ensure_chunk_loaded([cx, cz]);
        }
    }
    world.set_day_time(18_000); // Midnight -> hostile spawning enabled.
    let ids = Arc::new(EntityIdAllocator::default());
    let mut engine = GameEngine::new(Arc::clone(&world), Arc::clone(&ids));

    let p_uuid = Uuid::from_u128(0xABCD_0003);
    let p_id = ids.allocate().unwrap();
    let mut player = Player::at_spawn(p_id, p_uuid, "Explorer".into(), GameMode::Survival);
    player.position = [8.5, 64.0, 8.5];
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(Inventory::default()),
    });
    engine.push_input(GameInput::PlayerTeleportConfirmed { uuid: p_uuid });
    engine.tick();

    // 1. Nighttime hostile spawning: run until tick 40 (two hostile attempts at tick 20 and 40).
    let mut spawned_zombie_positions = Vec::new();
    for _ in 0..40 {
        let out = engine.tick();
        for o in out {
            if let GameOutput::WorldEntity(WorldEntitySync::SpawnMob {
                entity_type: 154,
                position,
                ..
            }) = o
            {
                spawned_zombie_positions.push(position);
            }
        }
    }
    assert!(
        !spawned_zombie_positions.is_empty(),
        "zombies must naturally spawn at night on loaded terrain"
    );
    for pos in &spawned_zombie_positions {
        let dx = pos[0] - 8.5;
        let dz = pos[2] - 8.5;
        assert!(
            dx * dx + dz * dz >= 21.0 * 21.0,
            "natural hostile spawn must respect player safe radius, got {pos:?}"
        );
    }

    // 2. Instant despawn (>128 blocks) applies to hostile mobs only, not passive mobs.
    let (z_tx, z_rx) = std::sync::mpsc::sync_channel(1);
    let (p_tx, p_rx) = std::sync::mpsc::sync_channel(1);
    engine.push_input(GameInput::ControlSummonMob {
        kind: crate::game::MobKind::Zombie,
        position: [158.5, 64.0, 8.5],
        yaw: 0.0,
        reply: Some(z_tx),
    });
    engine.push_input(GameInput::ControlSummonMob {
        kind: crate::game::MobKind::Pig,
        position: [158.5, 64.0, 12.5],
        yaw: 0.0,
        reply: Some(p_tx),
    });
    let out = engine.tick();
    let far_zombie = z_rx.recv().unwrap().expect("far zombie spawned");
    let far_pig = p_rx.recv().unwrap().expect("far pig spawned");
    let despawned_zombie = out.iter().any(|o| matches!(
        o,
        GameOutput::WorldEntity(WorldEntitySync::Remove(ids)) if ids.contains(&far_zombie)
    ));
    let despawned_pig = out.iter().any(|o| matches!(
        o,
        GameOutput::WorldEntity(WorldEntitySync::Remove(ids)) if ids.contains(&far_pig)
    ));
    assert!(despawned_zombie, "hostile mob >128 blocks must instantly despawn");
    assert!(!despawned_pig, "passive mob >128 blocks must not despawn");

    // 3. Daytime passive spawning on grass: switch to day and advance to tick 400.
    world.set_day_time(1_000);
    let mut spawned_passive = false;
    while engine.tick_count() < 400 {
        let out = engine.tick();
        if out.iter().any(|o| matches!(
            o,
            GameOutput::WorldEntity(WorldEntitySync::SpawnMob {
                entity_type: 101 | 30 | 114,
                ..
            })
        )) {
            spawned_passive = true;
            break;
        }
    }
    assert!(
        spawned_passive,
        "passive mobs must naturally spawn on grass during daytime"
    );
}

#[test]
fn mob_persistence_follows_chunk_load_and_unload_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let p_uuid = Uuid::from_u128(0xABCD_0099);

    // Session 1: summon a Pig in chunk [0, 0] and a Zombie in chunk [-1, 0], then unload both chunks.
    let (pig_uuid, zombie_uuid) = {
        let world = Arc::new(VoxelWorld::open(dir.path(), None).unwrap());
        let ids = Arc::new(EntityIdAllocator::default());
        let mut engine = GameEngine::new(Arc::clone(&world), Arc::clone(&ids));

        let p_id = ids.allocate().unwrap();
        let player = Player::at_spawn(p_id, p_uuid, "Saver".into(), GameMode::Creative);
        engine.push_input(GameInput::PlayerJoin {
            player: Box::new(player),
            inventory: Box::new(Inventory::default()),
        });
        engine.push_input(GameInput::PlayerChunkTracked {
            uuid: p_uuid,
            chunk: [0, 0],
        });
        engine.push_input(GameInput::PlayerChunkTracked {
            uuid: p_uuid,
            chunk: [-1, 0],
        });
        engine.push_input(GameInput::ControlSummonMob {
            kind: crate::game::MobKind::Pig,
            position: [8.5, 64.0, 10.5],
            yaw: 45.0,
            reply: None,
        });
        engine.push_input(GameInput::ControlSummonMob {
            kind: crate::game::MobKind::Zombie,
            position: [-12.5, 64.0, 6.5],
            yaw: 180.0,
            reply: None,
        });
        engine.tick();

        let snaps = engine.mob_snapshots();
        assert_eq!(snaps.len(), 2);
        let pig_uuid = snaps
            .iter()
            .find(|m| m.kind == crate::game::MobKind::Pig)
            .unwrap()
            .uuid;
        let zombie_uuid = snaps
            .iter()
            .find(|m| m.kind == crate::game::MobKind::Zombie)
            .unwrap()
            .uuid;

        // Player leaves: both chunks transition 1 -> 0, unloading both mobs and emitting PersistChunkEntities.
        engine.push_input(GameInput::PlayerLeave {
            uuid: p_uuid,
            persist: false,
            snapshot: None,
        });
        let leave_out = engine.tick();
        assert!(engine.mob_snapshots().is_empty(), "mobs must unload when last watcher leaves");

        let mut persisted = Vec::new();
        for o in leave_out {
            if let GameOutput::PersistChunkEntities { chunk, mobs } = o {
                persisted.push((chunk, mobs));
            }
        }
        assert_eq!(persisted.len(), 2);
        world.save_chunk_entities(&persisted).unwrap();
        (pig_uuid, zombie_uuid)
    };

    // Session 2: reopen world. No mobs should be loaded eagerly on startup!
    let world = Arc::new(VoxelWorld::open(dir.path(), None).unwrap());
    let ids = Arc::new(EntityIdAllocator::default());
    let mut engine = GameEngine::new(Arc::clone(&world), Arc::clone(&ids));
    assert!(
        engine.mob_snapshots().is_empty(),
        "mobs must NOT be eagerly loaded before their chunk is tracked"
    );

    let p_id = ids.allocate().unwrap();
    let player = Player::at_spawn(p_id, p_uuid, "Loader".into(), GameMode::Creative);
    engine.push_input(GameInput::PlayerJoin {
        player: Box::new(player),
        inventory: Box::new(Inventory::default()),
    });
    // Track ONLY chunk [0, 0] -> should request LoadChunkEntities([0, 0]) and restore ONLY the Pig.
    engine.push_input(GameInput::PlayerChunkTracked {
        uuid: p_uuid,
        chunk: [0, 0],
    });
    let out = engine.tick();
    assert!(out.iter().any(|o| matches!(
        o,
        GameOutput::LoadChunkEntities { chunk: [0, 0] }
    )));

    let chunk0_mobs = world.load_chunk_entities([0, 0]).unwrap();
    engine.push_input(GameInput::ChunkEntitiesLoaded {
        chunk: [0, 0],
        mobs: chunk0_mobs,
    });
    let restored_out = engine.tick();
    let live = engine.mob_snapshots();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].uuid, pig_uuid);
    assert_eq!(live[0].kind, crate::game::MobKind::Pig);
    assert!(restored_out.iter().any(|o| matches!(
        o,
        GameOutput::WorldEntity(WorldEntitySync::SpawnMob { entity_type: 101, .. })
    )));

    // Stale load for untracked chunk [-1, 0] must be ignored!
    let chunk_neg_mobs = world.load_chunk_entities([-1, 0]).unwrap();
    assert_eq!(chunk_neg_mobs.len(), 1);
    assert_eq!(chunk_neg_mobs[0].uuid, zombie_uuid);
    engine.push_input(GameInput::ChunkEntitiesLoaded {
        chunk: [-1, 0],
        mobs: chunk_neg_mobs.clone(),
    });
    engine.tick();
    assert_eq!(
        engine.mob_snapshots().len(),
        1,
        "stale ChunkEntitiesLoaded for an inactive chunk must be discarded"
    );

    // Untrack [0, 0] -> Pig unloads cleanly from ECS and emits PersistChunkEntities.
    let mut untrack = std::collections::HashSet::new();
    untrack.insert([0, 0]);
    engine.push_input(GameInput::PlayerChunksUntracked {
        uuid: p_uuid,
        chunks: untrack,
    });
    let unload_out = engine.tick();
    assert!(engine.mob_snapshots().is_empty());
    assert!(unload_out.iter().any(|o| matches!(
        o,
        GameOutput::PersistChunkEntities { chunk: [0, 0], mobs } if mobs.len() == 1 && mobs[0].uuid == pig_uuid
    )));
}
