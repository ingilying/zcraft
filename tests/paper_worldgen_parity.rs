//! 1:1 terrain parity test comparing Paper 26.3's `NoiseBasedChunkGenerator`
//! (biomes + `doFill` + `buildSurface`) against ZCraft's `NoiseChunkGenerator`
//! for the exact same seed and chunk coordinates.

use std::path::{Path, PathBuf};
use std::process::Command;

use zcraft::core::{ChunkPos, GameRegistries};
use zcraft::world::NoiseChunkGenerator;

fn find_java_bin(tool: &str) -> Option<PathBuf> {
    if let Ok(home) = std::env::var("JAVA_HOME") {
        let p = PathBuf::from(home).join("bin").join(tool);
        if p.exists() {
            return Some(p);
        }
    }
    let ms_jdk =
        PathBuf::from("/Library/Java/JavaVirtualMachines/microsoft-25.jdk/Contents/Home/bin")
            .join(tool);
    if ms_jdk.exists() {
        return Some(ms_jdk);
    }
    Some(PathBuf::from(tool))
}

/// Collects Paper's resolved Minecraft runtime dependency jars from its paperweight cache.
fn collect_jars(dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jars(&path, out);
        } else if path.extension().is_some_and(|e| e == "jar") {
            out.push(path.to_string_lossy().into_owned());
        }
    }
}

fn build_paper_classpath() -> Option<String> {
    let jar = Path::new("Paper/paper-server/build/tmp/macheRemapJar/unsigned-server.jar");
    if !jar.exists() {
        return None;
    }
    let libraries = Path::new("Paper/paper-server/.gradle/caches/paperweight/jars/minecraft");
    if !libraries.exists() {
        return None;
    }

    let mut jars = vec![jar.to_string_lossy().into_owned()];
    collect_jars(libraries, &mut jars);
    Some(jars.join(":"))
}

fn generate_paper_chunk_bin(seed: i64, chunk_x: i32, chunk_z: i32) -> PathBuf {
    let out_bin = std::env::temp_dir().join(format!(
        "zcraft_paper_parity_{seed}_{chunk_x}_{chunk_z}.bin"
    ));
    let class_dir = std::env::temp_dir().join("zcraft_paper_chunkdump_classes");
    std::fs::create_dir_all(&class_dir).expect("create temp class dir");

    let cp = build_paper_classpath()
        .expect("Paper unsigned-server.jar and paperweight jars/minecraft must exist");
    let javac = find_java_bin("javac").expect("javac not found");
    let java = find_java_bin("java").expect("java not found");

    let compile = Command::new(&javac)
        .args(["-nowarn", "-cp", &cp, "-d"])
        .arg(&class_dir)
        .arg("tools/ChunkTerrainDump.java")
        .output()
        .expect("failed to execute javac");
    assert!(
        compile.status.success(),
        "javac failed:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let run_cp = format!("{}:{}", class_dir.display(), cp);
    let run = Command::new(&java)
        .args(["-cp", &run_cp, "ChunkTerrainDump"])
        .arg(seed.to_string())
        .arg(chunk_x.to_string())
        .arg(chunk_z.to_string())
        .arg(&out_bin)
        .output()
        .expect("failed to execute java ChunkTerrainDump");
    assert!(
        run.status.success(),
        "ChunkTerrainDump failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    eprintln!("{}", String::from_utf8_lossy(&run.stdout));
    out_bin
}

#[test]
fn paper_26_3_overworld_terrain_chunk_exact_parity() {
    // The Paper reference server is a local, gitignored build artifact (not available in CI).
    if build_paper_classpath().is_none() {
        eprintln!("skipping: Paper unsigned-server.jar or paperweight jars/minecraft not found");
        return;
    }
    let data_dir = Path::new("assets/vanilla/26.3/data");
    assert!(
        data_dir.exists(),
        "vanilla 26.3 datapack must exist at assets/vanilla/26.3/data"
    );

    let seed: i64 = 42;
    let chunk_x: i32 = 0;
    let chunk_z: i32 = 0;

    let bin_path = generate_paper_chunk_bin(seed, chunk_x, chunk_z);
    let bytes = std::fs::read(&bin_path).expect("read paper chunk bin");
    assert!(bytes.len() >= 24);

    let p_seed = i64::from_le_bytes(bytes[0..8].try_into().unwrap());
    let p_cx = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let p_cz = i32::from_le_bytes(bytes[12..16].try_into().unwrap());
    let p_min_y = i32::from_le_bytes(bytes[16..20].try_into().unwrap());
    let p_height = i32::from_le_bytes(bytes[20..24].try_into().unwrap());
    assert_eq!(
        (p_seed, p_cx, p_cz, p_min_y, p_height),
        (seed, chunk_x, chunk_z, -64, 384)
    );

    let total_blocks = (p_height as usize) * 16 * 16;
    assert_eq!(bytes.len(), 24 + total_blocks * 4);

    let zcraft_gen = NoiseChunkGenerator::new(seed).with_vanilla_density_pipeline(data_dir);
    let z_chunk = zcraft_gen.generate_terrain_chunk(ChunkPos::new(chunk_x, chunk_z));

    let regs = GameRegistries::global();
    let mut mismatches = 0usize;
    let mut solid_paper = 0usize;
    let mut solid_zcraft = 0usize;
    let mut water_paper = 0usize;
    let mut water_zcraft = 0usize;
    let water_id = regs.block_state_id("minecraft:water").unwrap();
    let mut first_diffs = Vec::new();

    for dy in 0..(p_height as usize) {
        let y = p_min_y + dy as i32;
        for lz in 0..16 {
            for lx in 0..16 {
                let idx = (dy * 16 + lz) * 16 + lx;
                let off = 24 + idx * 4;
                let paper_state = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
                let zcraft_state = z_chunk.get_block(lx, y, lz);

                if paper_state == water_id {
                    water_paper += 1;
                } else if paper_state != 0 {
                    solid_paper += 1;
                }
                if zcraft_state == water_id {
                    water_zcraft += 1;
                } else if zcraft_state != 0 {
                    solid_zcraft += 1;
                }

                if paper_state != zcraft_state {
                    mismatches += 1;
                    if first_diffs.len() < 15 {
                        let p_name = regs
                            .block_name_from_state(paper_state)
                            .unwrap_or_else(|| format!("#{paper_state}"));
                        let z_name = regs
                            .block_name_from_state(zcraft_state)
                            .unwrap_or_else(|| format!("#{zcraft_state}"));
                        first_diffs.push(format!(
                            "  ({lx:2},{y:4},{lz:2}): paper={p_name}({paper_state}) vs zcraft={z_name}({zcraft_state})"
                        ));
                    }
                }
            }
        }
    }

    let matched = total_blocks - mismatches;
    let pct = (matched as f64 / total_blocks as f64) * 100.0;
    assert_eq!(
        mismatches,
        0,
        "Paper 26.3 vs ZCraft chunk ({chunk_x},{chunk_z}) seed={seed} parity mismatch: \
         {matched}/{total_blocks} matched ({pct:.2}%), {mismatches} mismatches.\n\
         Paper:  solid={solid_paper} water={water_paper}\n\
         ZCraft: solid={solid_zcraft} water={water_zcraft}\n\
         First differences:\n{}",
        first_diffs.join("\n")
    );
}
