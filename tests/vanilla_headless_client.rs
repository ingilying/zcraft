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
            seed: 1337,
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
        seed: 1337,
        ..Default::default()
    };
    run_vanilla_client_against(cfg, "minecraft:bedrock", "phase6").await;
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
        seed: 1337,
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

    let javac = Command::new("javac")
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
        Command::new("java")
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
