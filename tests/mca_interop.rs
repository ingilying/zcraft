//! Bidirectional Anvil `.mca` interoperability checks against vanilla MC 26.3 classes
//! (`RegionFile`, `NbtIo`, and the vanilla palette codecs).
//!
//! When the local `Paper/` paperweight cache is absent (e.g. in clean CI checkouts), the tests
//! print a skip notice and exit cleanly.

use std::path::{Path, PathBuf};
use std::process::Command;

use zcraft::core::{ChunkPos, GameRegistries};
use zcraft::world::{ChunkGenerator, RegionStorage, SuperflatGenerator};

/// Blocks placed / asserted by both directions: `(x, y, z, block id)` in world coordinates.
const SPECS: [(i32, i32, i32, &str); 5] = [
    (3, -48, 5, "minecraft:diamond_ore"),
    (7, -30, 9, "minecraft:glowstone"),
    (0, -64, 0, "minecraft:stone"),
    (15, -49, 15, "minecraft:stone"),
    (8, 100, 8, "minecraft:oak_planks"),
];

struct JavaInterop {
    build_dir: PathBuf,
    run_cp: String,
}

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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "zcraft_mca_interop_{tag}_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Compiles `tools/mca-interop/RegionInterop.java` against the local vanilla jars.
fn java_interop() -> Option<JavaInterop> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let paperweight = manifest_dir.join("Paper/paper-server/.gradle/caches/paperweight");
    let mc_jar = paperweight.join("taskCache/codebook-minecraft.jar");
    let libs_dir = paperweight.join("jars/minecraft");
    let java_src = manifest_dir.join("tools/mca-interop/RegionInterop.java");

    if !mc_jar.exists() || !libs_dir.exists() {
        eprintln!(
            "Skipping .mca interop test (local Paper cache not found at {})",
            mc_jar.display()
        );
        return None;
    }

    let mut cp_entries = vec![mc_jar, paperweight.join("mache/base/resources")];
    collect_jars(&libs_dir, &mut cp_entries);
    let sep = if cfg!(windows) { ";" } else { ":" };
    let compile_cp = cp_entries
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(sep);

    let build_dir = temp_dir("build");
    let javac = Command::new("javac")
        .arg("-nowarn")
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

    Some(JavaInterop {
        run_cp: format!("{}{sep}{compile_cp}", build_dir.display()),
        build_dir,
    })
}

fn run_java(java: &JavaInterop, args: &[String]) -> String {
    let output = Command::new("java")
        .arg("-cp")
        .arg(&java.run_cp)
        .arg("RegionInterop")
        .args(args)
        .output()
        .expect("failed to invoke java");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "RegionInterop failed (status={:?}):\n--- STDOUT ---\n{stdout}\n--- STDERR ---\n{stderr}",
        output.status
    );
    stdout
}

fn spec_args() -> Vec<String> {
    SPECS
        .iter()
        .map(|(x, y, z, id)| format!("{x},{y},{z},{id}"))
        .collect()
}

fn state(name: &str) -> u32 {
    GameRegistries::global()
        .block_state_id(name)
        .unwrap_or_else(|| panic!("missing block {name}"))
}

#[test]
fn vanilla_classes_read_zcraft_written_region() {
    let Some(java) = java_interop() else {
        return;
    };
    let dir = temp_dir("zcraft_written");

    {
        let mut storage = RegionStorage::open(&dir).unwrap();
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        for (x, y, z, id) in SPECS {
            chunk.set_block(x as usize, y, z as usize, state(id));
        }
        storage.save_chunk(&chunk).unwrap();
    }

    let mut args = vec![
        "verify".to_owned(),
        dir.join("r.0.0.mca").display().to_string(),
        "0".to_owned(),
        "0".to_owned(),
    ];
    args.extend(spec_args());
    let stdout = run_java(&java, &args);
    assert!(
        stdout.contains("MCA_VERIFY_OK"),
        "unexpected output: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&java.build_dir);
}

#[test]
fn zcraft_reads_vanilla_written_region() {
    let Some(java) = java_interop() else {
        return;
    };
    let dir = temp_dir("vanilla_written");

    let mut args = vec![
        "write".to_owned(),
        dir.join("r.0.0.mca").display().to_string(),
        "0".to_owned(),
        "0".to_owned(),
    ];
    args.extend(spec_args());
    let stdout = run_java(&java, &args);
    assert!(
        stdout.contains("MCA_WRITE_OK"),
        "unexpected output: {stdout}"
    );

    let mut storage = RegionStorage::open(&dir).unwrap();
    let chunk = storage
        .load_chunk(ChunkPos::ZERO)
        .unwrap()
        .expect("vanilla-written chunk must load");
    for (x, y, z, id) in SPECS {
        assert_eq!(
            chunk.get_block(x as usize, y, z as usize),
            state(id),
            "block mismatch at ({x}, {y}, {z})"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&java.build_dir);
}
