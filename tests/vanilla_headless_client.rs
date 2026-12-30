//! End-to-end integration test driving a real headless Minecraft 26.3 client built directly
//! on top of Mojang's `.class` files (`net.minecraft.network.Connection`, `GameProtocols`,
//! `RegistryDataLoader`, and `LevelChunkSection`).
//!
//! When the local `Paper/` paperweight cache is absent (e.g. in clean CI checkouts), the test
//! prints a skip notice and exits cleanly.

#[path = "support/teleport.rs"]
mod teleport;

use std::path::{Path, PathBuf};
use std::process::Command;

use tokio::sync::{Semaphore, watch};
use zcraft::server::{ServerConfig, ZCraftServer};

// Each session compiles and boots a JVM alongside a server. Bound contention
// so parallel startup doesn't consume the client's packet deadlines.
static CLIENT_SLOTS: Semaphore = Semaphore::const_new(2);

fn collect_jars(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jars(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("jar") {
            out.push(path);
        }
    }
}

/// Probes for a working JDK (`javac` + `java`):
/// 1. `JAVA_HOME/bin`
/// 2. `PATH` (verified via `javac -version` so macOS stub binaries don't pass)
/// 3. Common Homebrew and macOS JVM install directories.
fn resolve_jdk_bins() -> Option<(PathBuf, PathBuf)> {
    let is_valid = |javac: &Path, java: &Path| -> bool {
        javac.is_file()
            && java.is_file()
            && Command::new(javac)
                .arg("-version")
                .output()
                .is_ok_and(|o| o.status.success())
    };

    if let Ok(java_home) = std::env::var("JAVA_HOME") {
        let bin = PathBuf::from(java_home).join("bin");
        let javac = bin.join("javac");
        let java = bin.join("java");
        if is_valid(&javac, &java) {
            return Some((javac, java));
        }
    }

    if Command::new("javac")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
        && Command::new("java")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    {
        return Some((PathBuf::from("javac"), PathBuf::from("java")));
    }

    let mut candidate_bins = Vec::new();
    for root in [
        "/opt/homebrew/opt",
        "/usr/local/opt",
        "/Library/Java/JavaVirtualMachines",
    ] {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            candidate_bins.push(p.join("bin"));
            candidate_bins.push(p.join("libexec/openjdk.jdk/Contents/Home/bin"));
            candidate_bins.push(p.join("Contents/Home/bin"));
        }
    }
    for bin in candidate_bins {
        let javac = bin.join("javac");
        let java = bin.join("java");
        if is_valid(&javac, &java) {
            return Some((javac, java));
        }
    }
    None
}

#[tokio::test]
async fn vanilla_minecraft_classes_fill_end_portal_in_survival() {
    use std::sync::Arc;

    use zcraft::core::{BlockPos, GameRegistries};
    use zcraft::entity::{GameMode, ItemStack};
    use zcraft::nbt::{NbtCompound, NbtTag, write_gzip_named_root};
    use zcraft::protocol::offline_player_uuid;
    use zcraft::world::end_portal::{frame_ring, frame_state};
    use zcraft::world::{ChunkManager, LevelData, SuperflatGenerator};

    let dir = std::env::temp_dir().join(format!("zcraft_vanilla_end_{}", uuid::Uuid::new_v4()));
    let player_dir = dir.join("playerdata");
    std::fs::create_dir_all(&player_dir).unwrap();
    let player_path = player_dir.join(format!("{}.dat", offline_player_uuid("VanillaBot")));
    let ingredients = [("minecraft:blaze_rod", 6), ("minecraft:ender_pearl", 12)]
        .into_iter()
        .enumerate()
        .map(|(slot, (name, count))| {
            let mut stack = ItemStack::from_name(name, count).unwrap().to_nbt();
            stack.insert("Slot", NbtTag::Byte(36 + slot as i8));
            NbtTag::Compound(stack)
        })
        .collect();
    let mut player = NbtCompound::new();
    player.insert("playerGameType", NbtTag::Int(0));
    // Start above the portal interior so the client can drop onto the frame ring without
    // crossing its collision shapes (the server rejects movement through solid blocks).
    player.insert(
        "Dimension",
        NbtTag::String(zcraft::world::DIM_OVERWORLD.to_owned()),
    );
    player.insert(
        "Pos",
        NbtTag::List([3.5, -46.0, 3.5].into_iter().map(NbtTag::Double).collect()),
    );
    player.insert("Inventory", NbtTag::List(ingredients));
    std::fs::write(
        player_path,
        write_gzip_named_root("", &NbtTag::Compound(player)).unwrap(),
    )
    .unwrap();

    let region = dir.join("region");
    let chunks =
        ChunkManager::with_region_dir(region.clone(), Arc::new(SuperflatGenerator::default()))
            .unwrap();
    let interior = BlockPos::new(2, -48, 2);
    for (pos, facing) in frame_ring(interior) {
        let handle = chunks.get_or_load_chunk(pos.chunk_pos()).await.unwrap();
        let (x, _, z) = pos.section_local();
        handle.write().unwrap().set_block(
            usize::from(x),
            pos.y,
            usize::from(z),
            frame_state(facing, false).unwrap(),
        );
    }
    chunks.save_dirty_chunks().await.unwrap();
    drop(chunks);

    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        online_mode: false,
        seed: Some(42),
        default_game_mode: GameMode::Survival,
        world_dir: Some(dir.clone()),
        ..Default::default()
    };
    // If fixture dependencies are present, also independently reopen the world after shutdown.
    let ran = run_vanilla_client_against(cfg.clone(), "minecraft:stone", "end_progression").await;
    if ran {
        {
            let chunks =
                ChunkManager::with_region_dir(region, Arc::new(SuperflatGenerator::default()))
                    .unwrap();
            let handle = chunks
                .get_or_load_chunk(interior.chunk_pos())
                .await
                .unwrap();
            let chunk = handle.read().unwrap();
            let portal = GameRegistries::global()
                .block_state_id("minecraft:end_portal")
                .unwrap();
            for z in 2..=4 {
                for x in 2..=4 {
                    assert_eq!(chunk.get_block(x, -48, z), portal);
                }
            }
            for (pos, facing) in frame_ring(interior) {
                let (x, _, z) = pos.section_local();
                assert_eq!(
                    chunk.get_block(usize::from(x), pos.y, usize::from(z)),
                    frame_state(facing, true).unwrap()
                );
            }
        }
        assert_eq!(LevelData::load(dir.join("level.dat")).unwrap().seed, 42);
        let saved = zcraft::server::level::peek_saved_player_join_state(
            &player_dir,
            offline_player_uuid("VanillaBot"),
        )
        .unwrap();
        assert_eq!(saved.dimension, zcraft::world::DIM_THE_END);
        assert_eq!(saved.game_mode, GameMode::Survival);
        assert_eq!(saved.position, zcraft::core::Vec3::new(100.5, 49.0, 0.5));
        assert!(
            run_vanilla_client_against(cfg, "minecraft:obsidian", "end_progression_rejoin").await
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn dedicated_paper_end_portal_survival_comparison() {
    use std::sync::Arc;

    use zcraft::core::{BlockPos, Vec3, WORLD_VERSION};
    use zcraft::entity::{GameMode, ItemStack};
    use zcraft::nbt::{NbtCompound, NbtTag, write_gzip_named_root};
    use zcraft::protocol::offline_player_uuid;
    use zcraft::world::end_portal::{frame_ring, frame_state};
    use zcraft::world::{ChunkManager, DIM_OVERWORLD, SuperflatGenerator};

    let paper_jar = std::env::var_os("ZCRAFT_PAPER_SERVER_JAR").map(PathBuf::from);
    if std::env::var_os("ZCRAFT_REQUIRE_PAPER_SERVER").is_some() {
        assert!(
            paper_jar.as_ref().is_some_and(|jar| jar.is_file()),
            "Selected Paper comparison requires ZCRAFT_PAPER_SERVER_JAR"
        );
    }
    if let Some(jar) = &paper_jar {
        assert!(
            jar.is_file(),
            "Paper server jar is missing: {}",
            jar.display()
        );
    }

    let root = std::env::temp_dir().join(format!("zcraft_portal_parity_{}", uuid::Uuid::new_v4()));
    let world = root.join("zcraft");
    let paper_world = root.join("paper");
    let region = world.join("region");
    let uuid = offline_player_uuid("VanillaBot");
    let save_fixture_player = |world: &Path, slot: i8| {
        let mut stack = ItemStack::from_name("minecraft:ender_eye", 13)
            .unwrap()
            .to_nbt();
        stack.insert("Slot", NbtTag::Byte(slot));
        let mut player = NbtCompound::new();
        player.insert("DataVersion", NbtTag::Int(WORLD_VERSION));
        player.insert("Dimension", NbtTag::String(DIM_OVERWORLD.to_owned()));
        player.insert(
            "Pos",
            NbtTag::List([3.5, -46.0, 3.5].into_iter().map(NbtTag::Double).collect()),
        );
        player.insert("playerGameType", NbtTag::Int(0));
        player.insert("SelectedItemSlot", NbtTag::Int(0));
        player.insert("Inventory", NbtTag::List(vec![NbtTag::Compound(stack)]));
        let dir = world.join("playerdata");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{uuid}.dat")),
            write_gzip_named_root("", &NbtTag::Compound(player)).unwrap(),
        )
        .unwrap();
    };
    save_fixture_player(&world, 36);
    let chunks =
        ChunkManager::with_region_dir(region.clone(), Arc::new(SuperflatGenerator::default()))
            .unwrap();
    let stone = zcraft::core::GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    let ring = frame_ring(BlockPos::new(2, -48, 2))
        .map(|(pos, facing)| (pos, frame_state(facing, false).unwrap()));
    for (pos, state) in ring.chain([
        (BlockPos::new(3, -48, 3), stone),
        (BlockPos::new(3, -47, 3), stone),
    ]) {
        let handle = chunks.get_or_load_chunk(pos.chunk_pos()).await.unwrap();
        let (x, _, z) = pos.section_local();
        handle
            .write()
            .unwrap()
            .set_block(usize::from(x), pos.y, usize::from(z), state);
    }
    chunks.save_dirty_chunks().await.unwrap();
    drop(chunks);
    if paper_jar.is_some() {
        save_fixture_player(&paper_world, 0);
        let target = paper_world.join("region");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::copy(region.join("r.0.0.mca"), target.join("r.0.0.mca")).unwrap();
    }

    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        online_mode: false,
        seed: Some(42),
        default_game_mode: GameMode::Survival,
        world_dir: Some(world.clone()),
        ..Default::default()
    };
    let paper = paper_jar.as_deref().map(|jar| (jar, paper_world.as_path()));
    if run_vanilla_client_session(cfg, "minecraft:stone", "end_portal_parity", paper).await {
        let landing = Vec3::new(100.5, 49.0, 0.5);
        let expected = (String::from("minecraft:the_end"), landing, 1);
        assert_eq!(
            saved_portal_player(&world, uuid),
            expected,
            "ZCraft saved player"
        );
        if paper.is_some() {
            assert_eq!(
                saved_portal_player(&paper_world, uuid),
                expected,
                "Paper saved player"
            );
        }
    } else {
        assert!(
            paper.is_none(),
            "Selected Paper comparison requires the 26.3 client classes"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

fn saved_portal_player(world: &Path, uuid: uuid::Uuid) -> (String, zcraft::core::Vec3, u16) {
    use zcraft::entity::ItemStack;
    use zcraft::nbt::{NbtAccounter, NbtTag, read_auto_named_root};
    use zcraft::server::level::peek_saved_player_join_state;

    let path = world.join("playerdata");
    let join = peek_saved_player_join_state(&path, uuid).expect("saved End position");
    let bytes = std::fs::read(path.join(format!("{uuid}.dat"))).unwrap();
    let (_, NbtTag::Compound(nbt)) =
        read_auto_named_root(&bytes, &mut NbtAccounter::unlimited()).unwrap()
    else {
        panic!("invalid saved player");
    };
    let eye_id = zcraft::core::GameRegistries::global()
        .item_id("minecraft:ender_eye")
        .unwrap();
    let eyes = nbt
        .get_list("Inventory")
        .unwrap()
        .iter()
        .filter_map(|tag| match tag {
            NbtTag::Compound(item) => ItemStack::from_nbt(item),
            _ => None,
        })
        .filter(|stack| stack.item_id == eye_id)
        .map(|stack| u16::from(stack.count))
        .sum();
    (join.dimension, join.position, eyes)
}

#[tokio::test]
async fn vanilla_minecraft_classes_headless_client_full_session() {
    run_vanilla_client_against(
        ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            view_distance: 1,
            online_mode: false,
            ..Default::default()
        },
        "minecraft:stone",
        "default",
    )
    .await;
}

#[tokio::test]
async fn vanilla_minecraft_classes_decode_noise_overworld_chunks() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let vanilla_data = manifest_dir.join("assets/vanilla/26.3/data");
    run_vanilla_client_against(
        ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            view_distance: 1,
            online_mode: false,
            datapack_dir: vanilla_data.is_dir().then_some(vanilla_data),
            generator: zcraft::server::GeneratorKind::Noise,
            seed: Some(1337),
            ..Default::default()
        },
        "minecraft:bedrock",
        "default",
    )
    .await;
}

#[tokio::test]
async fn vanilla_minecraft_classes_anti_xray_reveals_buried_ore() {
    let mut cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        online_mode: false,
        ..Default::default()
    };
    cfg.world_defaults.anti_xray.enabled = true;
    cfg.world_defaults.anti_xray.mode = zcraft::server::AntiXrayMode::Hide;
    run_vanilla_client_against(cfg, "minecraft:stone", "antixray").await;
}

#[tokio::test]
async fn vanilla_minecraft_classes_phase5_components_containers_signs_and_block_entities() {
    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        online_mode: false,
        ..Default::default()
    };
    run_vanilla_client_against(cfg, "minecraft:stone", "phase5").await;
}

#[tokio::test]
async fn vanilla_minecraft_classes_a4_shearing_and_ignition() {
    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        online_mode: false,
        ..Default::default()
    };
    run_vanilla_client_against(cfg, "minecraft:stone", "a4").await;
}

#[tokio::test]
async fn vanilla_minecraft_classes_phase6_protocol_and_end_dragon() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let vanilla_data = manifest_dir.join("assets/vanilla/26.3/data");
    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        online_mode: false,
        datapack_dir: vanilla_data.is_dir().then_some(vanilla_data),
        generator: zcraft::server::GeneratorKind::Noise,
        seed: Some(1337),
        ..Default::default()
    };
    run_vanilla_client_against(cfg, "minecraft:bedrock", "phase6").await;
}

#[tokio::test]
async fn vanilla_minecraft_classes_protocol_parity() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let vanilla_data = manifest_dir.join("assets/vanilla/26.3/data");
    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        online_mode: false,
        datapack_dir: vanilla_data.is_dir().then_some(vanilla_data),
        generator: zcraft::server::GeneratorKind::Noise,
        seed: Some(1337),
        ..Default::default()
    };
    run_vanilla_client_against(cfg, "minecraft:bedrock", "protocol_parity").await;
}

#[tokio::test]
async fn movement_parity() {
    use zcraft::core::{BlockPos, GameRegistries};
    use zcraft::nbt::{NbtCompound, NbtTag, write_gzip_named_root};
    use zcraft::world::{ChunkManager, SuperflatGenerator};
    let dir = std::env::temp_dir().join(format!("zcraft_movement_{}", uuid::Uuid::new_v4()));
    let player_dir = dir.join("playerdata");
    std::fs::create_dir_all(&player_dir).unwrap();
    let uuid = zcraft::protocol::offline_player_uuid("VanillaBot");
    let mut chest = zcraft::entity::ItemStack::from_name("minecraft:elytra", 1)
        .unwrap()
        .to_nbt();
    chest.insert("Slot", NbtTag::Byte(6));
    let mut player = NbtCompound::new();
    player.insert("playerGameType", NbtTag::Int(0));
    player.insert("Inventory", NbtTag::List(vec![NbtTag::Compound(chest)]));
    std::fs::write(
        player_dir.join(format!("{uuid}.dat")),
        write_gzip_named_root("", &NbtTag::Compound(player)).unwrap(),
    )
    .unwrap();
    let chunks = ChunkManager::with_region_dir(
        dir.join("region"),
        std::sync::Arc::new(SuperflatGenerator::default()),
    )
    .unwrap();
    for (x, y, z, name) in [
        (10, -48, 1, "minecraft:stone_slab"),
        (10, -48, 3, "minecraft:stone"),
        (14, -47, 2, "minecraft:stone"),
        (27, -42, 4, "minecraft:stone"),
        (27, -41, 4, "minecraft:stone"),
    ] {
        let pos = BlockPos::new(x, y, z);
        let chunk = chunks.get_or_load_chunk(pos.chunk_pos()).await.unwrap();
        chunk.write().unwrap().set_block(
            x as usize & 15,
            y,
            z as usize & 15,
            GameRegistries::global().block_state_id(name).unwrap(),
        );
    }
    // Pre-seed the stable levels because loading a chunk does not schedule new sources.
    {
        let chunk = chunks
            .get_or_load_chunk(BlockPos::new(10, -46, 6).chunk_pos())
            .await
            .unwrap();
        let mut chunk = chunk.write().unwrap();
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        for x in 9..=15 {
            for z in 5..=7 {
                chunk.set_block(x, -47, z, stone);
                let state = if z == 6 && (10..=14).contains(&x) {
                    zcraft::core::BlockStateTable::global()
                        .state_id_from_str_pairs(
                            "minecraft:water",
                            &[("level", &(x - 10).to_string())],
                        )
                        .unwrap()
                } else {
                    stone
                };
                chunk.set_block(x, -46, z, state);
            }
        }
    }
    chunks.save_dirty_chunks().await.unwrap();
    drop(chunks);
    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        online_mode: false,
        default_game_mode: zcraft::entity::GameMode::Survival,
        world_dir: Some(dir.clone()),
        ..Default::default()
    };
    run_vanilla_client_against(cfg, "minecraft:stone", "movement_parity").await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn vanilla_minecraft_classes_phase8_gameplay() {
    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        online_mode: false,
        ..Default::default()
    };
    run_vanilla_client_against(cfg, "minecraft:stone", "phase8_gameplay").await;
}

#[tokio::test]
async fn vanilla_minecraft_classes_phase7_delta_movement_bundles_and_actors() {
    let _slot = CLIENT_SLOTS.acquire().await.unwrap();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let paperweight = manifest_dir.join("Paper/paper-server/.gradle/caches/paperweight");
    let mc_jar = paperweight.join("taskCache/codebook-minecraft.jar");
    let libs_dir = paperweight.join("jars/minecraft");
    let java_src = manifest_dir.join("tools/vanilla-client-test/VanillaHeadlessClient.java");
    if !mc_jar.exists() || !libs_dir.exists() {
        eprintln!("Skipping vanilla phase7 test (Paper cache not found)");
        return;
    }
    let Some((javac_bin, java_bin)) = resolve_jdk_bins() else {
        eprintln!(
            "Skipping vanilla phase7 test (no working JDK found; install e.g. `brew install openjdk@21` or set JAVA_HOME)"
        );
        return;
    };

    let mut cp_entries = vec![mc_jar, paperweight.join("mache/base/resources")];
    collect_jars(&libs_dir, &mut cp_entries);
    let sep = if cfg!(windows) { ";" } else { ":" };
    let compile_cp = cp_entries
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(sep);

    let build_dir = std::env::temp_dir().join(format!(
        "zcraft_vanilla_p7_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&build_dir).unwrap();
    let javac = Command::new(&javac_bin)
        .arg("-cp")
        .arg(&compile_cp)
        .arg("-d")
        .arg(&build_dir)
        .arg(&java_src)
        .output()
        .expect("failed to invoke javac");
    assert!(
        javac.status.success(),
        "javac failed:\n{}",
        String::from_utf8_lossy(&javac.stderr)
    );

    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        online_mode: false,
        ..Default::default()
    };
    let server = ZCraftServer::bind(cfg).await.unwrap();
    let addr = server.local_addr();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server_task = tokio::spawn(async move { server.run(shutdown_rx).await.unwrap() });

    // Background Rust bot that waits for VanillaBot to join before exercising:
    // Bundle(AddEntity), MoveEntityPos(54), MoveEntityPosRot(55), EntityPositionSync(35), RemoveEntities(78).
    let bot_task = tokio::spawn(async move {
        use tokio::net::TcpStream;
        use zcraft::core::{MC_VERSION, PROTOCOL_VERSION, Vec3};
        use zcraft::protocol::packets::{
            ClientIntent, ClientIntentionPacket, KnownPack, ServerboundHelloPacket,
            ServerboundMovePlayerPos, ServerboundMovePlayerPosRot, encode_select_known_packs, ids,
        };
        use zcraft::protocol::{PacketFramer, PacketReader};

        let Ok(mut stream) = TcpStream::connect(addr).await else {
            return;
        };
        let mut framer = PacketFramer::new();
        let hs = ClientIntentionPacket {
            protocol_version: PROTOCOL_VERSION,
            host_name: "localhost".into(),
            port: addr.port(),
            intent: ClientIntent::Login,
        };
        let _ = framer
            .write_packet(&mut stream, ids::HS_SB_INTENTION, &hs.encode())
            .await;
        let hello = ServerboundHelloPacket {
            name: "BotMover".into(),
            profile_id: uuid::Uuid::new_v4(),
        };
        let _ = framer
            .write_packet(&mut stream, ids::LOGIN_SB_HELLO, &hello.encode())
            .await;
        if let Ok((ids::LOGIN_CB_COMPRESSION, body)) = framer.read_packet(&mut stream).await {
            let threshold = PacketReader::new(&body).read_varint().unwrap_or(256) as usize;
            framer.set_compression(Some(threshold));
        }
        let _ = framer.read_packet(&mut stream).await; // LOGIN_CB_FINISHED
        let _ = framer
            .write_packet(&mut stream, ids::LOGIN_SB_ACKNOWLEDGED, &[])
            .await;
        let _ = framer.read_packet(&mut stream).await; // brand
        let _ = framer.read_packet(&mut stream).await; // features
        let _ = framer.read_packet(&mut stream).await; // known packs
        let packs = [KnownPack {
            namespace: "minecraft".into(),
            id: "core".into(),
            version: MC_VERSION.into(),
        }];
        let _ = framer
            .write_packet(
                &mut stream,
                ids::CONFIG_SB_SELECT_KNOWN_PACKS,
                &encode_select_known_packs(&packs),
            )
            .await;
        while let Ok((id, _)) = framer.read_packet(&mut stream).await {
            if id == ids::CONFIG_CB_FINISH {
                break;
            }
        }
        let _ = framer
            .write_packet(&mut stream, ids::CONFIG_SB_FINISH, &[])
            .await;

        // The JVM can take longer to start than the entire movement sequence.
        // Join broadcasts and the initial tab list both include the observing player.
        loop {
            let (id, body) = framer
                .read_packet(&mut stream)
                .await
                .expect("BotMover disconnected before VanillaBot joined");
            if id == ids::PLAY_CB_PLAYER_POSITION {
                framer
                    .write_packet(
                        &mut stream,
                        ids::PLAY_SB_ACCEPT_TELEPORTATION,
                        &teleport::acknowledge(&body),
                    )
                    .await
                    .unwrap();
            }
            if id != ids::PLAY_CB_PLAYER_INFO_UPDATE {
                continue;
            }
            let mut info = PacketReader::new(&body);
            if info.read_u8().unwrap() & 1 == 0 || info.read_varint().unwrap() < 1 {
                continue;
            }
            let _uuid = info.read_uuid().unwrap();
            if info.read_string(16).unwrap() == "VanillaBot" {
                break;
            }
        }

        // Repeat movement sequence a few times so VanillaBot sees every packet once it enters phase7 loop.
        for iter in 1..=8u32 {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            // 1. Small Pos step (<8 blocks) -> MoveEntityPos (54)
            let p1 = ServerboundMovePlayerPos {
                position: Vec3::new(2.5, -48.0, 2.5),
                flags: 1,
            };
            let _ = framer
                .write_packet(&mut stream, ids::PLAY_SB_MOVE_PLAYER_POS, &p1.encode())
                .await;
            framer
                .write_packet(&mut stream, ids::PLAY_SB_CLIENT_TICK_END, &[])
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            // 2. Small PosRot step with changing yaw/pitch -> MoveEntityPosRot (55)
            let p2 = ServerboundMovePlayerPosRot {
                position: Vec3::new(3.5, -48.0, 3.0),
                yaw: (iter as f32) * 35.0,
                pitch: (iter as f32) * 5.0,
                flags: 1,
            };
            let _ = framer
                .write_packet(&mut stream, ids::PLAY_SB_MOVE_PLAYER_POS_ROT, &p2.encode())
                .await;
            framer
                .write_packet(&mut stream, ids::PLAY_SB_CLIENT_TICK_END, &[])
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            // 2b. Rotation-only update at same position -> MoveEntityRot (57)
            let p2_rot = ServerboundMovePlayerPosRot {
                position: Vec3::new(3.5, -48.0, 3.0),
                yaw: (iter as f32) * 35.0 + 45.0,
                pitch: (iter as f32) * 5.0 - 10.0,
                flags: 1,
            };
            let _ = framer
                .write_packet(
                    &mut stream,
                    ids::PLAY_SB_MOVE_PLAYER_POS_ROT,
                    &p2_rot.encode(),
                )
                .await;
            framer
                .write_packet(&mut stream, ids::PLAY_SB_CLIENT_TICK_END, &[])
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            // Steps above 8 blocks force EntityPositionSync while respecting
            // the speed check. Cross the visibility boundary in both directions.
            for step in (1..=8).chain((0..8).rev()) {
                let pos = ServerboundMovePlayerPos {
                    position: Vec3::new(3.5 + f64::from(step) * 9., -48., 3.),
                    flags: 1,
                };
                if framer
                    .write_packet(&mut stream, ids::PLAY_SB_MOVE_PLAYER_POS, &pos.encode())
                    .await
                    .is_err()
                {
                    return;
                }
                if framer
                    .write_packet(&mut stream, ids::PLAY_SB_CLIENT_TICK_END, &[])
                    .await
                    .is_err()
                {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(65)).await;
            }
        }
    });

    let run_cp = format!("{}{sep}{compile_cp}", build_dir.display());
    let vanilla_data_dir = manifest_dir.join("assets/vanilla/26.3/data");
    let output = tokio::task::spawn_blocking(move || {
        Command::new(&java_bin)
            .arg("-cp")
            .arg(&run_cp)
            .arg("VanillaHeadlessClient")
            .arg("127.0.0.1")
            .arg(addr.port().to_string())
            .arg("VanillaBot")
            .arg(&vanilla_data_dir)
            .arg("minecraft:stone")
            .arg("phase7")
            .output()
            .expect("failed to invoke java")
    })
    .await
    .unwrap();

    bot_task.abort();
    let _ = shutdown_tx.send(true);
    server_task.await.unwrap();
    let _ = std::fs::remove_dir_all(&build_dir);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("VANILLA_HEADLESS_OK"),
        "VanillaHeadlessClient phase7 failed (status={:?}):\n--- STDOUT ---\n{stdout}\n--- STDERR ---\n{stderr}",
        output.status
    );
}

#[tokio::test]
async fn vanilla_minecraft_classes_decode_anti_xray_obfuscated_chunks() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let vanilla_data = manifest_dir.join("assets/vanilla/26.3/data");
    let mut cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        online_mode: false,
        datapack_dir: vanilla_data.is_dir().then_some(vanilla_data),
        generator: zcraft::server::GeneratorKind::Noise,
        seed: Some(1337),
        ..Default::default()
    };
    cfg.world_defaults.anti_xray.enabled = true;
    cfg.world_defaults.anti_xray.mode = zcraft::server::AntiXrayMode::Obfuscate;
    run_vanilla_client_against(cfg, "minecraft:bedrock", "default").await;
}

async fn run_vanilla_client_against(
    cfg: ServerConfig,
    expected_floor: &'static str,
    scenario: &'static str,
) -> bool {
    run_vanilla_client_session(cfg, expected_floor, scenario, None).await
}

async fn run_vanilla_client_session(
    cfg: ServerConfig,
    expected_floor: &'static str,
    scenario: &'static str,
    paper: Option<(&Path, &Path)>,
) -> bool {
    let _slot = CLIENT_SLOTS.acquire().await.unwrap();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let paperweight = manifest_dir.join("Paper/paper-server/.gradle/caches/paperweight");
    let mc_jar = paperweight.join("taskCache/codebook-minecraft.jar");
    let libs_dir = paperweight.join("jars/minecraft");
    let java_src = manifest_dir.join("tools/vanilla-client-test/VanillaHeadlessClient.java");

    if !mc_jar.exists() || !libs_dir.exists() {
        eprintln!(
            "Skipping vanilla headless client test (local Paper cache not found at {})",
            mc_jar.display()
        );
        assert!(
            std::env::var_os("ZCRAFT_REQUIRE_PAPER").is_none(),
            "Minecraft 26.3 client fixtures are required"
        );
        return false;
    }
    let Some((javac_bin, java_bin)) = resolve_jdk_bins() else {
        eprintln!(
            "Skipping vanilla headless client test (no working JDK found; install e.g. `brew install openjdk@21` or set JAVA_HOME)"
        );
        assert!(
            std::env::var_os("ZCRAFT_REQUIRE_PAPER").is_none(),
            "Minecraft 26.3 client fixtures are required"
        );
        return false;
    };

    // Build JVM classpath: Mojang MC 26.3 classes + 39 vanilla dependency jars + base resources
    let mut cp_entries = vec![mc_jar, paperweight.join("mache/base/resources")];
    collect_jars(&libs_dir, &mut cp_entries);
    let sep = if cfg!(windows) { ";" } else { ":" };
    let compile_cp = cp_entries
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(sep);

    let build_dir = std::env::temp_dir().join(format!(
        "zcraft_vanilla_client_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&build_dir).unwrap();

    let javac = Command::new(&javac_bin)
        .arg("-cp")
        .arg(&compile_cp)
        .arg("-d")
        .arg(&build_dir)
        .arg(&java_src)
        .output()
        .expect("failed to invoke javac");
    assert!(
        javac.status.success(),
        "javac failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&javac.stdout),
        String::from_utf8_lossy(&javac.stderr)
    );

    // Start live ZCraftServer
    let server = ZCraftServer::bind(cfg).await.unwrap();
    let addr = server.local_addr();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server_task = tokio::spawn(async move { server.run(shutdown_rx).await.unwrap() });

    // Execute Mojang-backed headless client in a blocking thread
    let run_cp = format!("{}{sep}{compile_cp}", build_dir.display());
    let vanilla_data_dir = manifest_dir.join("assets/vanilla/26.3/data");
    let client_java = java_bin.clone();
    let client_classpath = run_cp.clone();
    let client_data_dir = vanilla_data_dir.clone();
    let output = tokio::task::spawn_blocking(move || {
        Command::new(&client_java)
            .arg("-cp")
            .arg(&client_classpath)
            .arg("VanillaHeadlessClient")
            .arg("127.0.0.1")
            .arg(addr.port().to_string())
            .arg("VanillaBot")
            .arg(&client_data_dir)
            .arg(expected_floor)
            .arg(scenario)
            .output()
            .expect("failed to invoke java")
    })
    .await
    .unwrap();

    let _ = shutdown_tx.send(true);
    server_task.await.unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("VANILLA_HEADLESS_OK"),
        "VanillaHeadlessClient failed (status={:?}):\n--- STDOUT ---\n{stdout}\n--- STDERR ---\n{stderr}",
        output.status
    );
    if scenario == "movement_parity" {
        if let Some(jar) = std::env::var_os("ZCRAFT_PAPER_SERVER_JAR") {
            let reference = Command::new("python3")
                .arg(manifest_dir.join("tools/paper_server_behavior.py"))
                .arg("--movement")
                .arg(jar)
                .arg(&java_bin)
                .arg(&run_cp)
                .arg(&vanilla_data_dir)
                .output()
                .unwrap();
            assert!(
                reference.status.success(),
                "Paper movement replay failed: {}\n{}",
                String::from_utf8_lossy(&reference.stdout),
                String::from_utf8_lossy(&reference.stderr)
            );
            let trace = |log: &str| {
                log.lines()
                    .filter_map(|line| line.split_once("MOVEMENT dx=").map(|(_, v)| v.to_owned()))
                    .collect::<Vec<_>>()
            };
            let paper_log = String::from_utf8_lossy(&reference.stdout);
            let unload = paper_log
                .lines()
                .find(|line| line.starts_with("REMOTE unloaded after "))
                .expect("Paper unload sample");
            eprintln!("{unload}");
            let actual = trace(&stdout);
            assert_eq!(actual.len(), 10);
            assert_eq!(actual, trace(&paper_log));
        } else {
            assert!(
                std::env::var_os("ZCRAFT_REQUIRE_PAPER_SERVER").is_none(),
                "missing Paper server jar"
            );
        }
    }
    if let Some((jar, fixture)) = paper {
        let output = Command::new("python3")
            .arg(manifest_dir.join("tools/paper_server_behavior.py"))
            .arg("--end-portal")
            .arg(jar)
            .arg(fixture)
            .arg(java_bin)
            .arg(run_cp)
            .arg(vanilla_data_dir)
            .output()
            .expect("run dedicated Paper portal scenario");
        assert!(
            output.status.success(),
            "Dedicated Paper portal scenario failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let reference_stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            portal_snapshot(&stdout),
            portal_snapshot(&reference_stdout),
            "Survival End entry differs from dedicated Paper"
        );
    }
    let _ = std::fs::remove_dir_all(&build_dir);
    true
}

fn portal_snapshot(stdout: &str) -> serde_json::Value {
    let snapshot = stdout
        .lines()
        .find_map(|line| {
            line.split_once("ZCRAFT_PORTAL_SNAPSHOT ")
                .map(|(_, snapshot)| snapshot)
        })
        .unwrap_or_else(|| panic!("missing End portal snapshot:\n{stdout}"));
    serde_json::from_str(snapshot).expect("decode End portal snapshot")
}
