//! End-to-end integration test driving a real headless Minecraft 26.3 client built directly
//! on top of Mojang's `.class` files (`net.minecraft.network.Connection`, `GameProtocols`,
//! `RegistryDataLoader`, and `LevelChunkSection`).
//!
//! When the local `Paper/` paperweight cache is absent (e.g. in clean CI checkouts), the test
//! prints a skip notice and exits cleanly.

use std::path::{Path, PathBuf};
use std::process::Command;

use tokio::sync::watch;
use zcraft::server::{ServerConfig, ZCraftServer};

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

    // Background Rust bot that connects after VanillaBot joins and exercises:
    // Bundle(AddEntity), MoveEntityPos(54), MoveEntityPosRot(55), EntityPositionSync(35), RemoveEntities(78).
    let bot_task = tokio::spawn(async move {
        use tokio::net::TcpStream;
        use zcraft::core::{MC_VERSION, PROTOCOL_VERSION, Vec3};
        use zcraft::protocol::packets::{
            ClientIntent, ClientIntentionPacket, KnownPack, ServerboundHelloPacket,
            ServerboundMovePlayerPos, ServerboundMovePlayerPosRot, encode_select_known_packs, ids,
        };
        use zcraft::protocol::{PacketFramer, PacketReader};

        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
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
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            // 3. Large jump (>8 blocks, still inside 64-block view) -> EntityPositionSync (35)
            let p3 = ServerboundMovePlayerPos {
                position: Vec3::new(25.5, -48.0, 3.0),
                flags: 1,
            };
            let _ = framer
                .write_packet(&mut stream, ids::PLAY_SB_MOVE_PLAYER_POS, &p3.encode())
                .await;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            // 4. Move beyond 64 blocks -> RemoveEntities (78)
            let p4 = ServerboundMovePlayerPos {
                position: Vec3::new(110.5, -48.0, 3.0),
                flags: 1,
            };
            let _ = framer
                .write_packet(&mut stream, ids::PLAY_SB_MOVE_PLAYER_POS, &p4.encode())
                .await;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            // 5. Return inside 64 blocks -> BundleDelimiter + AddEntity
            let p5 = ServerboundMovePlayerPos {
                position: Vec3::new(1.5, -48.0, 1.5),
                flags: 1,
            };
            let _ = framer
                .write_packet(&mut stream, ids::PLAY_SB_MOVE_PLAYER_POS, &p5.encode())
                .await;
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
) {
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
        return;
    }
    let Some((javac_bin, java_bin)) = resolve_jdk_bins() else {
        eprintln!(
            "Skipping vanilla headless client test (no working JDK found; install e.g. `brew install openjdk@21` or set JAVA_HOME)"
        );
        return;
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
    let output = tokio::task::spawn_blocking(move || {
        Command::new(&java_bin)
            .arg("-cp")
            .arg(&run_cp)
            .arg("VanillaHeadlessClient")
            .arg("127.0.0.1")
            .arg(addr.port().to_string())
            .arg("VanillaBot")
            .arg(&vanilla_data_dir)
            .arg(expected_floor)
            .arg(scenario)
            .output()
            .expect("failed to invoke java")
    })
    .await
    .unwrap();

    let _ = shutdown_tx.send(true);
    server_task.await.unwrap();
    let _ = std::fs::remove_dir_all(&build_dir);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("VANILLA_HEADLESS_OK"),
        "VanillaHeadlessClient failed (status={:?}):\n--- STDOUT ---\n{stdout}\n--- STDERR ---\n{stderr}",
        output.status
    );
}
