use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::sync::watch;
use uuid::Uuid;

use zcraft::core::{BlockPos, Direction, GameRegistries, Vec3};
use zcraft::entity::{GameMode, ItemStack, MobKind, PLAYER_INVENTORY_SLOTS};
use zcraft::server::level::{
    LevelAction, OutboundPacket, OutboundReceiver, ServerLevel, outbound_channel,
};
use zcraft::server::tick::TickMetrics;
use zcraft::world::{BlockEntity, ChunkManager, SuperflatGenerator};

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
    level.set_gameplay_data(Arc::new(zcraft::world::GameplayDataPack::embedded()));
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

async fn tick(level: &mut ServerLevel) {
    level.tick().await;
}

#[tokio::test]
async fn crafting_2x2_and_workbench_window() {
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Crafter").await;
    drain(&mut rx);

    // Give 4 oak logs in main inventory slot 9.
    let logs = ItemStack::from_name("minecraft:oak_log", 4).unwrap();
    level
        .with_player_mut(1, |p| p.inventory.set(9, logs))
        .unwrap();

    // Move logs into the 2x2 grid one by one (container slots 1..=4).
    for slot in 1..=4 {
        handle.send(LevelAction::PlayerContainerClick {
            entity_id: 1,
            container_id: 0,
            state_id: 0,
            slot: 9,
            button: 0,
            mode: 0,
        });
        handle.send(LevelAction::PlayerContainerClick {
            entity_id: 1,
            container_id: 0,
            state_id: 0,
            slot,
            button: 0,
            mode: 0,
        });
    }
    tick(&mut level).await;
    level
        .with_player(1, |player| {
            assert_eq!(player.inventory.get(0).count, 4);
            assert!(
                zcraft::core::GameRegistries::global()
                    .items
                    .get_key_by_id(player.inventory.get(0).item_id)
                    .is_some_and(|k| k.to_string() == "minecraft:oak_planks")
            );
        })
        .unwrap();
    // Take crafted planks.
    handle.send(LevelAction::PlayerContainerClick {
        entity_id: 1,
        container_id: 0,
        state_id: 0,
        slot: 0,
        button: 0,
        mode: 0,
    });
    tick(&mut level).await;
    level
        .with_player(1, |player| {
            assert!(
                zcraft::core::GameRegistries::global()
                    .items
                    .get_key_by_id(player.inventory.carried.item_id)
                    .is_some_and(|k| k.to_string() == "minecraft:oak_planks")
            );
            assert_eq!(player.inventory.carried.count, 4);
        })
        .unwrap();

    // Place and open a crafting table.
    let table_pos = BlockPos::new(2, -48, 2);
    let table = GameRegistries::global()
        .block_state_id("minecraft:crafting_table")
        .unwrap();
    level.set_world_block(table_pos, table).await;
    drain(&mut rx);
    handle.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: table_pos,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 1,
    });
    tick(&mut level).await;
    let pkts = drain(&mut rx);
    assert!(
        pkts.iter()
            .any(|p| p.id == zcraft::protocol::packets::ids::PLAY_CB_OPEN_SCREEN),
        "crafting table must open OpenScreen"
    );
    let cid = level
        .with_player(1, |p| p.open_menu.as_ref().unwrap().container_id)
        .unwrap();
    level
        .with_player_mut(1, |player| {
            player.inventory.carried = ItemStack::from_name("minecraft:oak_log", 4).unwrap();
        })
        .unwrap();
    handle.send(LevelAction::PlayerContainerClick {
        entity_id: 1,
        container_id: cid,
        state_id: 0,
        slot: 1,
        button: 0,
        mode: 0,
    });
    tick(&mut level).await;
    level
        .with_player(1, |p| match &p.open_menu.as_ref().unwrap().kind {
            zcraft::entity::OpenMenuKind::CraftingTable { grid, result, .. } => {
                assert_eq!(grid[0].count, 4);
                assert_eq!(result.count, 4);
            }
            _ => panic!("workbench menu expected"),
        })
        .unwrap();
    // Close the menu: grid items return to the player's inventory.
    handle.send(LevelAction::PlayerContainerClose {
        entity_id: 1,
        container_id: cid,
    });
    tick(&mut level).await;
    level
        .with_player(1, |p| {
            assert!(p.inventory.slots().iter().any(|s| {
                !s.is_empty()
                    && GameRegistries::global()
                        .items
                        .get_key_by_id(s.item_id)
                        .is_some_and(|k| k.to_string() == "minecraft:oak_log")
            }));
        })
        .unwrap();
}

#[tokio::test]
async fn chest_shared_and_furnace_smelts() {
    let (mut level, handle) = make_level();
    let mut rx1 = join(&mut level, &handle, 1, "Alice").await;
    let mut rx2 = join(&mut level, &handle, 2, "Bob").await;
    drain(&mut rx1);
    drain(&mut rx2);

    let chest_pos = BlockPos::new(3, -48, 3);
    level
        .set_world_block(
            chest_pos,
            GameRegistries::global()
                .block_state_id("minecraft:chest")
                .unwrap(),
        )
        .await;
    for id in [1, 2] {
        handle.send(LevelAction::PlayerPlaceBlock {
            entity_id: id,
            hand: 0,
            pos: chest_pos,
            direction: Direction::Up,
            click_x: 0.5,
            click_y: 1.0,
            click_z: 0.5,
            inside: false,
            sequence: 1,
        });
    }
    tick(&mut level).await;
    let pkts1 = drain(&mut rx1);
    let pkts2 = drain(&mut rx2);
    assert!(pkts1.iter().any(|p| p.id == 60));
    assert!(pkts2.iter().any(|p| p.id == 60));
    let cid1 = level
        .with_player(1, |p| p.open_menu.as_ref().unwrap().container_id)
        .unwrap();
    let cid2 = level
        .with_player(2, |p| p.open_menu.as_ref().unwrap().container_id)
        .unwrap();

    // Put 4 diamonds into chest slot 0 via Alice (creative carried item path: use pickup swap).
    let diamonds = ItemStack::from_name("minecraft:diamond", 4).unwrap();
    level
        .with_player_mut(1, |p| p.inventory.carried = diamonds.clone())
        .unwrap();
    handle.send(LevelAction::PlayerContainerClick {
        entity_id: 1,
        container_id: cid1,
        state_id: 0,
        slot: 0,
        button: 0,
        mode: 0,
    });
    tick(&mut level).await;
    let _ = cid2;
    let pkts2 = drain(&mut rx2);
    assert!(
        pkts2
            .iter()
            .any(|p| p.id == zcraft::protocol::packets::ids::PLAY_CB_CONTAINER_SET_SLOT),
        "second viewer must receive ContainerSetSlot"
    );
    let chunk = level
        .chunks
        .get_or_load_chunk(chest_pos.chunk_pos())
        .await
        .unwrap();
    let be = chunk
        .read()
        .unwrap()
        .block_entity(chest_pos)
        .cloned()
        .unwrap();
    match be {
        BlockEntity::Chest { items } => assert_eq!(items.get(&0), Some(&diamonds)),
        _ => panic!("chest block entity expected"),
    }

    // Furnace: place, open, add raw iron + coal, tick 200.
    let furnace_pos = BlockPos::new(5, -48, 5);
    level
        .set_world_block(
            furnace_pos,
            GameRegistries::global()
                .block_state_id("minecraft:furnace")
                .unwrap(),
        )
        .await;
    handle.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: furnace_pos,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 2,
    });
    tick(&mut level).await;
    drain(&mut rx1);
    let cid = level
        .with_player(1, |p| p.open_menu.as_ref().unwrap().container_id)
        .unwrap();
    let raw_iron = ItemStack::from_name("minecraft:raw_iron", 2).unwrap();
    let coal = ItemStack::from_name("minecraft:coal", 2).unwrap();
    level
        .with_player_mut(1, |player| {
            player.inventory.carried = raw_iron.clone();
            // place via container click slot 0
        })
        .unwrap();
    handle.send(LevelAction::PlayerContainerClick {
        entity_id: 1,
        container_id: cid,
        state_id: 0,
        slot: 0,
        button: 0,
        mode: 0,
    });
    tick(&mut level).await;
    level
        .with_player_mut(1, |player| {
            player.inventory.carried = coal.clone();
        })
        .unwrap();
    handle.send(LevelAction::PlayerContainerClick {
        entity_id: 1,
        container_id: cid,
        state_id: 0,
        slot: 1,
        button: 0,
        mode: 0,
    });
    tick(&mut level).await;
    for _ in 0..200 {
        tick(&mut level).await;
    }
    let chunk = level
        .chunks
        .get_or_load_chunk(furnace_pos.chunk_pos())
        .await
        .unwrap();
    let be = chunk
        .read()
        .unwrap()
        .block_entity(furnace_pos)
        .cloned()
        .unwrap();
    match be {
        BlockEntity::Furnace { items, .. } => {
            assert_eq!(items[2].count, 1);
            assert_eq!(
                GameRegistries::global()
                    .items
                    .get_key_by_id(items[2].item_id)
                    .unwrap()
                    .to_string(),
                "minecraft:iron_ingot"
            );
        }
        _ => panic!("furnace expected"),
    }
}

#[tokio::test]
async fn mining_requires_progress_and_tool_tier() {
    let (mut level, handle) = make_level();
    let mut _rx = join(&mut level, &handle, 1, "Miner").await;
    level
        .with_player_mut(1, |player| {
            player.game_mode = GameMode::Survival;
            for slot in 0..PLAYER_INVENTORY_SLOTS {
                player.inventory.set(slot, ItemStack::empty());
            }
            player.inventory.set(
                36,
                ItemStack::from_name("minecraft:wooden_pickaxe", 1).unwrap(),
            );
        })
        .unwrap();
    let pos = BlockPos::new(0, -48, 0);
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    level.set_world_block(pos, stone).await;
    handle.send(LevelAction::PlayerBreakBlock {
        entity_id: 1,
        action: 0,
        pos,
        sequence: 1,
    });
    tick(&mut level).await;
    assert_eq!(level.get_world_block(pos).await, stone);
    for _ in 0..80 {
        tick(&mut level).await;
    }
    handle.send(LevelAction::PlayerBreakBlock {
        entity_id: 1,
        action: zcraft::protocol::packets::ServerboundPlayerAction::STOP_DESTROY_BLOCK,
        pos,
        sequence: 2,
    });
    tick(&mut level).await;
    assert_eq!(level.get_world_block(pos).await, 0);
    assert_eq!(
        level.with_player(1, |p| p.inventory.get(36).components().damage),
        Some(Some(1))
    );

    // Tool tier: wooden pickaxe cannot harvest diamond ore; silk touch returns the block.
    let regs = GameRegistries::global();
    let wood = ItemStack::from_name("minecraft:wooden_pickaxe", 1).unwrap();
    let ore = regs.block_state_id("minecraft:diamond_ore").unwrap();
    assert!(!zcraft::entity::mining::can_harvest_block(
        ore,
        "minecraft:diamond_ore",
        &wood
    ));
    let tables = zcraft::core::GameplayTables::global();
    let iron = ItemStack::from_name("minecraft:iron_pickaxe", 1).unwrap();
    assert!(tables.correct_for_drops(iron.item_id, "minecraft:diamond_ore"));
    let mut silk = iron.clone();
    let silk_id = tables.enchantment_id("minecraft:silk_touch").unwrap() as u16;
    silk.components_mut().enchantments.push((silk_id, 1));
    let drops = level.gameplay_data.loot_tables.roll_block_drop_with_tool(
        "minecraft:diamond_ore",
        &silk,
        42,
    );
    assert_eq!(drops.len(), 1);
    assert_eq!(
        regs.items
            .get_key_by_id(drops[0].item_id)
            .unwrap()
            .to_string(),
        "minecraft:diamond_ore"
    );
    let mut fortune = iron.clone();
    let fortune_id = tables.enchantment_id("minecraft:fortune").unwrap() as u16;
    fortune.components_mut().enchantments.push((fortune_id, 3));
    let drops = level.gameplay_data.loot_tables.roll_block_drop_with_tool(
        "minecraft:diamond_ore",
        &fortune,
        42,
    );
    assert!(drops[0].count > 1, "fortune III should increase ore drops");
}

#[tokio::test]
async fn enchanting_and_arrow_projectile() {
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Mage").await;
    drain(&mut rx);
    let table_pos = BlockPos::new(0, -48, 0);
    level
        .set_world_block(
            table_pos,
            GameRegistries::global()
                .block_state_id("minecraft:enchanting_table")
                .unwrap(),
        )
        .await;
    // 15 bookshelves in a ring
    let shelf = GameRegistries::global()
        .block_state_id("minecraft:bookshelf")
        .unwrap();
    for dx in -2i32..=2 {
        for dz in -2i32..=2 {
            if dx == 0 && dz == 0 {
                continue;
            }
            if dx.abs() == 2 || dz.abs() == 2 {
                level
                    .set_world_block(table_pos.offset(dx, 0, dz), shelf)
                    .await;
            }
        }
    }
    let (pick, lapis) = level
        .with_player_mut(1, |player| {
            player.game_mode = zcraft::entity::GameMode::Survival;
            player.xp_level = 30;
            (
                ItemStack::from_name("minecraft:diamond_pickaxe", 1).unwrap(),
                ItemStack::from_name("minecraft:lapis_lazuli", 3).unwrap(),
            )
        })
        .unwrap();
    handle.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: table_pos,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 1,
    });
    tick(&mut level).await;
    drain(&mut rx);
    let cid = level
        .with_player(1, |p| p.open_menu.as_ref().unwrap().container_id)
        .unwrap();
    level
        .with_player_mut(1, |player| {
            player.inventory.carried = pick;
        })
        .unwrap();
    handle.send(LevelAction::PlayerContainerClick {
        entity_id: 1,
        container_id: cid,
        state_id: 0,
        slot: 0,
        button: 0,
        mode: 0,
    });
    tick(&mut level).await;
    level
        .with_player_mut(1, |player| {
            player.inventory.carried = lapis;
        })
        .unwrap();
    handle.send(LevelAction::PlayerContainerClick {
        entity_id: 1,
        container_id: cid,
        state_id: 0,
        slot: 1,
        button: 0,
        mode: 0,
    });
    tick(&mut level).await;
    handle.send(LevelAction::PlayerContainerButtonClick {
        entity_id: 1,
        container_id: cid,
        button_id: 2,
    });
    tick(&mut level).await;
    level
        .with_player(1, |player| {
            assert_eq!(player.xp_level, 27);
            match &player.open_menu.as_ref().unwrap().kind {
                zcraft::entity::OpenMenuKind::Enchanting { lapis_and_item, .. } => {
                    assert!(!lapis_and_item[0].components().enchantments.is_empty());
                    assert!(lapis_and_item[1].is_empty());
                }
                _ => panic!(),
            }
        })
        .unwrap();

    // Arrow test: close menu, give bow, spawn zombie in front (+Z), draw 20 ticks, release.
    handle.send(LevelAction::PlayerContainerClose {
        entity_id: 1,
        container_id: cid,
    });
    tick(&mut level).await;
    let zombie = level.spawn_mob(MobKind::Zombie, Vec3::new(0.5, -48.0, 4.0));
    level
        .with_player_mut(1, |player| {
            player.game_mode = zcraft::entity::GameMode::Creative;
            player
                .inventory
                .set(36, ItemStack::from_name("minecraft:bow", 1).unwrap());
            player.inventory.selected_hotbar = 0;
        })
        .unwrap();
    // Ensure player is at spawn, looking +Z (yaw 0) horizontally.
    level.handle_player_move(1, Vec3::new(0.5, -48.0, 0.5), Some(0.0), Some(0.0), true);
    handle.send(LevelAction::PlayerUseItem {
        entity_id: 1,
        hand: 0,
        sequence: 1,
        y_rot: 0.0,
        x_rot: 0.0,
    });
    for _ in 0..20 {
        tick(&mut level).await;
    }
    handle.send(LevelAction::PlayerReleaseUse { entity_id: 1 });
    for _ in 0..5 {
        tick(&mut level).await;
    }
    if let Some(id) = zombie {
        let health = level.entity_health(id).unwrap_or(0.0);
        assert!(health < 20.0, "arrow should damage zombie, health={health}");
    }
}

#[tokio::test]
async fn placement_states_redstone_repeater_and_hopper() {
    use zcraft::core::BlockStateTable;
    use zcraft::world::placement::{BlockPlacementContext, resolve_placement_state};
    let regs = GameRegistries::global();
    let table = BlockStateTable::global();
    let log = regs.block_state_id("minecraft:oak_log").unwrap();
    let props = |state: u32| table.properties(state);
    let has = |state: u32, k: &str, v: &str| props(state).iter().any(|(pk, pv)| pk == k && pv == v);
    let log_state = resolve_placement_state(&BlockPlacementContext {
        block_name: "minecraft:oak_log",
        default_state: log,
        clicked_face: Direction::East,
        click_y: 0.5,
        player_yaw: 0.0,
        in_water: false,
        merge_double: false,
        replace_clicked: false,
        target_state: 0,
        neighbor_states: &[],
    });
    assert!(has(log_state, "axis", "x"));
    let stairs = regs.block_state_id("minecraft:oak_stairs").unwrap();
    let stairs_state = resolve_placement_state(&BlockPlacementContext {
        block_name: "minecraft:oak_stairs",
        default_state: stairs,
        clicked_face: Direction::Up,
        click_y: 1.0,
        player_yaw: 0.0,
        in_water: false,
        merge_double: false,
        replace_clicked: false,
        target_state: 0,
        neighbor_states: &[],
    });
    assert!(has(stairs_state, "half", "bottom"));
    assert!(has(stairs_state, "facing", "south"));
    let slab = regs.block_state_id("minecraft:stone_slab").unwrap();
    let slab_bottom = resolve_placement_state(&BlockPlacementContext {
        block_name: "minecraft:stone_slab",
        default_state: slab,
        clicked_face: Direction::Up,
        click_y: 1.0,
        player_yaw: 0.0,
        in_water: false,
        merge_double: false,
        replace_clicked: false,
        target_state: 0,
        neighbor_states: &[],
    });
    assert!(has(slab_bottom, "type", "bottom"));
    let slab_double = resolve_placement_state(&BlockPlacementContext {
        block_name: "minecraft:stone_slab",
        default_state: slab,
        clicked_face: Direction::Up,
        click_y: 1.0,
        player_yaw: 0.0,
        in_water: false,
        merge_double: true,
        replace_clicked: false,
        target_state: 0,
        neighbor_states: &[],
    });
    assert!(has(slab_double, "type", "double"));

    // Lever -> repeater(delay=2) -> redstone lamp.
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Redstone").await;
    drain(&mut rx);
    let lever_pos = BlockPos::new(10, -48, 0);
    let repeater_pos = BlockPos::new(11, -48, 0);
    let lamp_pos = BlockPos::new(12, -48, 0);
    let lever = regs.block_state_id("minecraft:lever").unwrap();
    let repeater_base = regs.block_state_id("minecraft:repeater").unwrap();
    let repeater = table
        .state_id(
            "minecraft:repeater",
            &[
                ("facing".to_owned(), "east".to_owned()),
                ("delay".to_owned(), "2".to_owned()),
            ],
        )
        .unwrap_or(repeater_base);
    let lamp = regs.block_state_id("minecraft:redstone_lamp").unwrap();
    level.set_world_block(lever_pos, lever).await;
    level.set_world_block(repeater_pos, repeater).await;
    level.set_world_block(lamp_pos, lamp).await;
    handle.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: lever_pos,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 1,
    });
    for _ in 0..12 {
        tick(&mut level).await;
    }
    let lamp_state = level.get_world_block(lamp_pos).await;
    assert!(
        has(lamp_state, "lit", "true"),
        "lamp should be lit, state={lamp_state}"
    );

    // Hopper pulls from chest above and pushes into furnace below.
    let chest_pos = BlockPos::new(20, -46, 0);
    let hopper_pos = BlockPos::new(20, -47, 0);
    let furnace_pos = BlockPos::new(20, -48, 0);
    level
        .set_world_block(chest_pos, regs.block_state_id("minecraft:chest").unwrap())
        .await;
    level
        .set_world_block(hopper_pos, regs.block_state_id("minecraft:hopper").unwrap())
        .await;
    level
        .set_world_block(
            furnace_pos,
            regs.block_state_id("minecraft:furnace").unwrap(),
        )
        .await;
    {
        let chunk = level
            .chunks
            .get_or_load_chunk(chest_pos.chunk_pos())
            .await
            .unwrap();
        let mut guard = chunk.write().unwrap();
        if let Some(BlockEntity::Chest { items }) = guard.block_entity_mut(chest_pos) {
            items.insert(0, ItemStack::from_name("minecraft:raw_iron", 2).unwrap());
            items.insert(1, ItemStack::from_name("minecraft:coal", 1).unwrap());
        }
    }
    for _ in 0..40 {
        tick(&mut level).await;
    }
    let chunk = level
        .chunks
        .get_or_load_chunk(furnace_pos.chunk_pos())
        .await
        .unwrap();
    let be = chunk
        .read()
        .unwrap()
        .block_entity(furnace_pos)
        .cloned()
        .unwrap();
    match be {
        BlockEntity::Furnace {
            items, burn_time, ..
        } => {
            assert!(
                !items[0].is_empty(),
                "furnace input should receive raw iron"
            );
            assert!(
                !items[1].is_empty() || burn_time > 0,
                "furnace should have received coal (fuel or burning)"
            );
            assert!(
                burn_time > 0 || !items[2].is_empty(),
                "furnace should be active"
            );
        }
        _ => panic!("furnace expected"),
    }
}

#[tokio::test]
async fn combat_armor_shield_and_eating() {
    let (mut level, handle) = make_level();
    let mut rx = join(&mut level, &handle, 1, "Fighter").await;
    let _rx2 = join(&mut level, &handle, 2, "Target").await;
    drain(&mut rx);
    // Target survival, full diamond armor.
    level
        .with_player_mut(2, |player| {
            player.game_mode = GameMode::Survival;
            player.inventory.set(
                5,
                ItemStack::from_name("minecraft:diamond_helmet", 1).unwrap(),
            );
            player.inventory.set(
                6,
                ItemStack::from_name("minecraft:diamond_chestplate", 1).unwrap(),
            );
            player.inventory.set(
                7,
                ItemStack::from_name("minecraft:diamond_leggings", 1).unwrap(),
            );
            player.inventory.set(
                8,
                ItemStack::from_name("minecraft:diamond_boots", 1).unwrap(),
            );
        })
        .unwrap();
    // Direct combat helpers match vanilla formula.
    let raw = zcraft::entity::combat::compute_melee_damage(6.0, 100, 1.6, false, false);
    assert!((raw.0 - 6.0).abs() < 1e-6);
    let (un, _) = zcraft::entity::combat::compute_melee_damage(6.0, 0, 1.6, false, false);
    assert!(un < raw.0);
    let (crit, is_crit) = zcraft::entity::combat::compute_melee_damage(6.0, 100, 1.6, true, false);
    assert!(is_crit && (crit - 9.0).abs() < 1e-6);
    let armour = level
        .with_player(2, |p| {
            zcraft::entity::combat::armor_totals(p.inventory.slots())
        })
        .unwrap();
    assert_eq!(armour.0, 20.0);
    let reduced = zcraft::entity::combat::apply_armor(6.0, armour.0, armour.1);
    assert!(reduced < 3.0);

    // Shield block: give target a raised shield facing attacker and attack from front.
    level.handle_player_move(2, Vec3::new(0.5, -48.0, 0.5), Some(0.0), Some(0.0), true);
    level.handle_player_move(1, Vec3::new(0.5, -48.0, 3.0), Some(180.0), Some(0.0), true);
    level
        .with_player_mut(2, |player| {
            player
                .inventory
                .set(45, ItemStack::from_name("minecraft:shield", 1).unwrap());
        })
        .unwrap();
    handle.send(LevelAction::PlayerUseItem {
        entity_id: 2,
        hand: 1,
        sequence: 1,
        y_rot: 0.0,
        x_rot: 0.0,
    });
    let before = level.entity_health(2).unwrap();
    handle.send(LevelAction::PlayerAttack {
        attacker_id: 1,
        target_id: 2,
    });
    tick(&mut level).await;
    assert!(level.item_use(2).is_some());
    assert_eq!(level.entity_health(2), Some(before));
    assert_eq!(
        level.with_player(2, |p| p.inventory.get(45).components().damage),
        Some(Some(1))
    );

    // Eating steak: start use, tick 32, food restored and EntityEvent(9) emitted.
    level.with_living_mut(1, |l| l.food = 12).unwrap();
    level
        .with_player_mut(1, |player| {
            player.inventory.selected_hotbar = 0;
            player.inventory.set(
                36,
                ItemStack::from_name("minecraft:cooked_beef", 1).unwrap(),
            );
        })
        .unwrap();
    handle.send(LevelAction::PlayerUseItem {
        entity_id: 1,
        hand: 0,
        sequence: 1,
        y_rot: 0.0,
        x_rot: 0.0,
    });
    for _ in 0..32 {
        tick(&mut level).await;
    }
    assert_eq!(level.entity_living(1).unwrap().food, 20);
    let pkts = drain(&mut rx);
    assert!(
        pkts.iter()
            .any(|p| p.id == zcraft::protocol::packets::ids::PLAY_CB_ENTITY_EVENT)
    );
}

#[tokio::test]
async fn phase5_audit_regressions_instant_break_double_chest_hopper_and_combat_enchants() {
    use zcraft::core::{BlockStateTable, GameplayTables};

    let (mut level, handle) = make_level();
    let mut rx1 = join(&mut level, &handle, 1, "Alice").await;
    let mut rx2 = join(&mut level, &handle, 2, "Bob").await;
    drain(&mut rx1);
    drain(&mut rx2);

    let regs = GameRegistries::global();
    let tables = GameplayTables::global();
    let state_table = BlockStateTable::global();

    // 1. Zero-hardness torch breaks in a single survival START_DESTROY_BLOCK without damaging pickaxe.
    let torch_pos = BlockPos::new(2, -48, 8);
    level
        .set_world_block(torch_pos, regs.block_state_id("minecraft:torch").unwrap())
        .await;
    level
        .with_player_mut(1, |player| {
            player.game_mode = GameMode::Survival;
            player.inventory.selected_hotbar = 0;
            player.inventory.set(
                36,
                ItemStack::from_name("minecraft:diamond_pickaxe", 1).unwrap(),
            );
        })
        .unwrap();
    handle.send(LevelAction::PlayerBreakBlock {
        entity_id: 1,
        action: 0,
        pos: torch_pos,
        sequence: 10,
    });
    tick(&mut level).await;
    assert_eq!(level.get_world_block(torch_pos).await, 0);
    assert_eq!(
        level
            .with_player(1, |p| p.inventory.get(36).components().damage)
            .unwrap(),
        None,
        "breaking a zero-hardness torch must not consume pickaxe durability"
    );

    // 2. Survival water_bucket placement returns an empty `minecraft:bucket`.
    level
        .with_player_mut(1, |player| {
            player.inventory.set(
                36,
                ItemStack::from_name("minecraft:water_bucket", 1).unwrap(),
            );
        })
        .unwrap();
    handle.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: BlockPos::new(4, -49, 8),
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 11,
    });
    tick(&mut level).await;
    let bucket_after = level
        .with_player(1, |p| p.inventory.get(36).clone())
        .unwrap();
    assert_eq!(
        bucket_after.item_id,
        regs.item_id("minecraft:bucket").unwrap()
    );

    // 3. Double chest canonical ordering: Alice opens `right` half, Bob opens `left` half,
    //    and both see the exact same 54-slot layout.
    let right_pos = BlockPos::new(10, -48, 10);
    let left_pos = BlockPos::new(9, -48, 10); // West of right_pos when facing=north
    let right_state = state_table
        .state_id(
            "minecraft:chest",
            &[
                ("facing".to_owned(), "north".to_owned()),
                ("type".to_owned(), "right".to_owned()),
            ],
        )
        .unwrap();
    let left_state = state_table
        .state_id(
            "minecraft:chest",
            &[
                ("facing".to_owned(), "north".to_owned()),
                ("type".to_owned(), "left".to_owned()),
            ],
        )
        .unwrap();
    level.set_world_block(right_pos, right_state).await;
    level.set_world_block(left_pos, left_state).await;
    // Move Alice and Bob within vanilla 8-block `stillValid` interaction range of the double chest.
    level.handle_player_move(1, Vec3::new(9.5, -48.0, 12.0), None, None, true);
    level.handle_player_move(2, Vec3::new(10.5, -48.0, 12.0), None, None, true);
    handle.send(LevelAction::PlayerPlaceBlock {
        entity_id: 1,
        hand: 0,
        pos: right_pos,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 12,
    });
    handle.send(LevelAction::PlayerPlaceBlock {
        entity_id: 2,
        hand: 0,
        pos: left_pos,
        direction: Direction::Up,
        click_x: 0.5,
        click_y: 1.0,
        click_z: 0.5,
        inside: false,
        sequence: 13,
    });
    tick(&mut level).await;
    let m1 = level
        .with_player(1, |p| p.open_menu.as_ref().unwrap().clone())
        .unwrap();
    let m2 = level
        .with_player(2, |p| p.open_menu.as_ref().unwrap().clone())
        .unwrap();
    match (&m1.kind, &m2.kind) {
        (
            zcraft::entity::OpenMenuKind::Chest {
                pos: p1,
                double_partner: d1,
            },
            zcraft::entity::OpenMenuKind::Chest {
                pos: p2,
                double_partner: d2,
            },
        ) => {
            assert_eq!(p1, &right_pos);
            assert_eq!(p1, p2);
            assert_eq!(d1, &Some(left_pos));
            assert_eq!(d1, d2);
        }
        _ => panic!("expected paired double chest menus"),
    }

    // 4. Full hopper does not delete items from chest above, and coal in slot 0 routes to fuel slot 1.
    let top_chest = BlockPos::new(30, -46, 0);
    let mid_hopper = BlockPos::new(30, -47, 0);
    let bot_furnace = BlockPos::new(30, -48, 0);
    level
        .set_world_block(top_chest, regs.block_state_id("minecraft:chest").unwrap())
        .await;
    level
        .set_world_block(mid_hopper, regs.block_state_id("minecraft:hopper").unwrap())
        .await;
    level
        .set_world_block(
            bot_furnace,
            regs.block_state_id("minecraft:furnace").unwrap(),
        )
        .await;
    {
        let chunk = level
            .chunks
            .get_or_load_chunk(top_chest.chunk_pos())
            .await
            .unwrap();
        let mut guard = chunk.write().unwrap();
        if let Some(BlockEntity::Chest { items }) = guard.block_entity_mut(top_chest) {
            // Put coal FIRST (slot 0) and raw_iron SECOND (slot 1) — coal must not clog furnace slot 0!
            items.insert(0, ItemStack::from_name("minecraft:coal", 1).unwrap());
            items.insert(1, ItemStack::from_name("minecraft:raw_iron", 1).unwrap());
        }
    }
    for _ in 0..32 {
        tick(&mut level).await;
    }
    {
        let chunk = level
            .chunks
            .get_or_load_chunk(bot_furnace.chunk_pos())
            .await
            .unwrap();
        let guard = chunk.read().unwrap();
        if let Some(BlockEntity::Furnace {
            burn_time, items, ..
        }) = guard.block_entity(bot_furnace)
        {
            assert!(
                *burn_time > 0,
                "coal placed in chest slot 0 must feed fuel slot 1 and ignite furnace"
            );
            assert_eq!(
                items[0].item_id,
                regs.item_id("minecraft:raw_iron").unwrap()
            );
        } else {
            panic!("furnace expected");
        }
    }

    // 5. Feather Falling IV reduces fall damage; axe shield-break emits Cooldown (id = 22).
    level
        .with_living_mut(2, |l| {
            l.health = 20.0;
            l.invulnerable_ticks = 0;
        })
        .unwrap();
    level
        .with_player_mut(2, |player| {
            player.game_mode = GameMode::Survival;
            let mut boots = ItemStack::from_name("minecraft:diamond_boots", 1).unwrap();
            let ff_id = tables.enchantment_id("minecraft:feather_falling").unwrap() as u16;
            boots.components_mut().enchantments.push((ff_id, 4));
            player.inventory.set(8, boots);
        })
        .unwrap();
    level.hurt(2, None, zcraft::api::DamageKind::Fall, 10.0);
    let hp_after_fall = level.entity_health(2).unwrap();
    // FF IV = 12 EPF = 48% reduction -> 5.2 damage -> health ~ 14.8 (> 10.0 unmitigated)
    assert!(
        hp_after_fall > 14.0,
        "Feather Falling IV must reduce fall damage, health={hp_after_fall}"
    );

    // Axe shield break -> PLAY_CB_COOLDOWN (22) and shield_cooldown_ticks = 100.
    drain(&mut rx2);
    level.handle_player_move(2, Vec3::new(0.5, -48.0, 0.5), Some(0.0), Some(0.0), true);
    level.handle_player_move(1, Vec3::new(0.5, -48.0, 2.5), Some(180.0), Some(0.0), true);
    level
        .with_player_mut(1, |alice| {
            alice.inventory.selected_hotbar = 0;
            alice.inventory.set(
                36,
                ItemStack::from_name("minecraft:diamond_axe", 1).unwrap(),
            );
        })
        .unwrap();
    level
        .with_living_mut(2, |l| l.invulnerable_ticks = 0)
        .unwrap();
    level
        .with_player_mut(2, |bob| {
            let shield = ItemStack::from_name("minecraft:shield", 1).unwrap();
            bob.inventory.set(45, shield);
        })
        .unwrap();
    handle.send(LevelAction::PlayerUseItem {
        entity_id: 2,
        hand: 1,
        sequence: 1,
        y_rot: 0.0,
        x_rot: 0.0,
    });
    tick(&mut level).await;
    assert!(level.item_use(2).is_some());
    level.hurt(2, Some(1), zcraft::api::DamageKind::Melee, 8.0);
    assert!(level.item_use(2).is_none());
    let bob_pkts = drain(&mut rx2);
    assert!(
        bob_pkts
            .iter()
            .any(|p| p.id == zcraft::protocol::packets::ids::PLAY_CB_COOLDOWN),
        "axe shield disable must send ClientboundCooldownPacket"
    );
    assert_eq!(level.with_player(2, |p| p.shield_cooldown_ticks), Some(100));
}

#[tokio::test]
async fn survival_gravel_mining_with_fortune_three_spawns_flint() {
    let (mut level, handle) = make_level();
    let _rx = join(&mut level, &handle, 1, "Miner").await;
    let mut shovel = ItemStack::from_name("minecraft:diamond_shovel", 1).unwrap();
    let fortune = zcraft::core::GameplayTables::global()
        .enchantment_id("minecraft:fortune")
        .unwrap() as u16;
    shovel.components_mut().enchantments.push((fortune, 3));
    level
        .with_player_mut(1, |p| {
            p.game_mode = GameMode::Survival;
            p.inventory.set(36, shovel);
        })
        .unwrap();
    let pos = BlockPos::new(2, -48, 0);
    let regs = GameRegistries::global();
    level
        .set_world_block(pos, regs.block_state_id("minecraft:gravel").unwrap())
        .await;
    for action in [
        0,
        zcraft::protocol::packets::ServerboundPlayerAction::STOP_DESTROY_BLOCK,
    ] {
        handle.send(LevelAction::PlayerBreakBlock {
            entity_id: 1,
            action,
            pos,
            sequence: action + 1,
        });
        for _ in 0..6 {
            level.tick().await;
        }
    }
    assert_eq!(level.get_world_block(pos).await, 0);
    let flint = regs.item_id("minecraft:flint").unwrap();
    assert!(
        level.any_item_entity(|item| item.stack.item_id == flint)
            || level
                .with_player(1, |p| p
                    .inventory
                    .slots()
                    .iter()
                    .any(|stack| stack.item_id == flint))
                .unwrap()
    );
}
