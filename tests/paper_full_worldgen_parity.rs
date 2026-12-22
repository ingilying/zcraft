//! Full-pipeline world generation parity tests comparing standalone Paper 26.3
//! `NoiseBasedChunkGenerator` (`STRUCTURE_STARTS` + `STRUCTURE_REFERENCES` + `BIOMES`
//! + `TERRAIN [NOISE + AQUIFER + SURFACE + CARVERS]` + `FEATURES [ores, rock blobs,
//! trees, vegetation, structures]`) against ZCraft's chunk generators across
//!   Overworld, The Nether, and The End (3 non-trivial chunks per dimension, same seed).
//!
//! Calls Paper's worldgen classes directly via `tools/PaperFullWorldgenDump.java`
//! (no `DedicatedServer`, no network, no `eula.txt` / `server.properties`).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

use zcraft::core::{ChunkPos, GameRegistries};
use zcraft::world::{
    ChunkGenerator, DimensionNoiseSettings, DimensionTypeRegistry, EndChunkGenerator,
    NetherChunkGenerator, NoiseChunkGenerator, OverworldDataPack, StructureRegistry,
};

const SEED: i64 = 42;

/// 3 diverse, non-monotonous Overworld chunks (coast/river + dark forest/lush cave + hilly/underground).
const OVERWORLD_CHUNKS: [ChunkPos; 3] = [
    ChunkPos::new(0, 0),
    ChunkPos::new(4, -3),
    ChunkPos::new(-5, 4),
];

/// 3 diverse Nether chunks (mixed biomes, lava sea, caves, ores, bedrock floor & ceiling).
const NETHER_CHUNKS: [ChunkPos; 3] = [
    ChunkPos::new(0, 0),
    ChunkPos::new(3, -2),
    ChunkPos::new(-4, 5),
];

/// 3 non-monotonous End chunks (main island + 2 outer End island chunks with chorus plants).
const END_CHUNKS: [ChunkPos; 3] = [
    ChunkPos::new(0, 0),
    ChunkPos::new(66, 0),
    ChunkPos::new(67, 0),
];

fn find_java_bin(tool: &str) -> PathBuf {
    if let Ok(home) = std::env::var("JAVA_HOME") {
        let p = PathBuf::from(home).join("bin").join(tool);
        if p.exists() {
            return p;
        }
    }
    let ms_jdk =
        PathBuf::from("/Library/Java/JavaVirtualMachines/microsoft-25.jdk/Contents/Home/bin")
            .join(tool);
    if ms_jdk.exists() {
        return ms_jdk;
    }
    PathBuf::from(tool)
}

const PAPER_JAR: &str = "Paper/paper-server/build/tmp/macheRemapJar/unsigned-server.jar";

/// The Paper reference server is a local, gitignored build artifact (not available in CI).
/// Returns `false` (and logs) when it or its Gradle runtime deps are missing so tests skip.
fn paper_available() -> bool {
    let gradle_ok = std::env::var("HOME")
        .map(|h| PathBuf::from(h).join(".gradle/caches/modules-2").exists())
        .unwrap_or(false);
    let ok = Path::new(PAPER_JAR).exists() && gradle_ok;
    if !ok {
        eprintln!("skipping: {PAPER_JAR} or ~/.gradle/caches/modules-2 not found");
    }
    ok
}

fn build_paper_classpath() -> &'static str {
    static CP: OnceLock<String> = OnceLock::new();
    CP.get_or_init(|| {
        let jar = Path::new(PAPER_JAR);
        assert!(
            jar.exists(),
            "Paper/paper-server/build/tmp/macheRemapJar/unsigned-server.jar must exist"
        );
        let home = std::env::var("HOME").expect("HOME env var");
        let gradle_cache = PathBuf::from(home).join(".gradle/caches/modules-2");
        assert!(
            gradle_cache.exists(),
            "~/.gradle/caches/modules-2 must exist for Paper runtime dependencies"
        );

        let mut jars = vec![jar.to_string_lossy().into_owned()];
        fn collect_jars(dir: &Path, out: &mut Vec<String>) {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        collect_jars(&p, out);
                    } else if p.extension().and_then(|e| e.to_str()) == Some("jar") {
                        out.push(p.to_string_lossy().into_owned());
                    }
                }
            }
        }
        collect_jars(&gradle_cache, &mut jars);
        jars.join(":")
    })
}

fn ensure_dumper_compiled() -> &'static Path {
    static CLASS_DIR: OnceLock<PathBuf> = OnceLock::new();
    CLASS_DIR.get_or_init(|| {
        let class_dir = std::env::temp_dir().join("zcraft_paper_fullworldgendump_classes");
        std::fs::create_dir_all(&class_dir).expect("create temp class dir");
        let cp = build_paper_classpath();
        let javac = find_java_bin("javac");
        let compile = Command::new(&javac)
            .args(["-nowarn", "-cp", cp, "-d"])
            .arg(&class_dir)
            .arg("tools/PaperFullWorldgenDump.java")
            .output()
            .expect("failed to execute javac");
        assert!(
            compile.status.success(),
            "javac failed:\n{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        class_dir
    })
}

fn generate_paper_full_chunks_bin(dim: &str, seed: i64, chunks: &[ChunkPos]) -> PathBuf {
    let out_bin = std::env::temp_dir().join(format!(
        "zcraft_paper_full_worldgen_{dim}_{seed}_{}.bin",
        std::process::id()
    ));
    let class_dir = ensure_dumper_compiled();
    let cp = build_paper_classpath();
    let java = find_java_bin("java");

    let run_cp = format!("{}:{cp}", class_dir.display());
    let mut cmd = Command::new(&java);
    cmd.args(["-Xmx2G", "-cp", &run_cp, "PaperFullWorldgenDump", dim])
        .arg(seed.to_string())
        .arg(&out_bin);
    for pos in chunks {
        cmd.arg(format!("{},{}", pos.x, pos.z));
    }
    let run = cmd
        .output()
        .expect("failed to execute java PaperFullWorldgenDump");
    assert!(
        run.status.success(),
        "PaperFullWorldgenDump ({dim}) failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    eprintln!("{}", String::from_utf8_lossy(&run.stdout));
    out_bin
}

fn classify_block(name: &str) -> &'static str {
    if name.contains("_ore")
        || name == "minecraft:ancient_debris"
        || name == "minecraft:raw_iron_block"
        || name == "minecraft:raw_copper_block"
        || name == "minecraft:glowstone"
    {
        "ore"
    } else if name.contains("_log")
        || name.contains("_leaves")
        || name.contains("_stem")
        || name.contains("_wart")
        || name.contains("fungus")
        || name.contains("roots")
        || name.contains("nylium")
        || name.contains("chorus")
        || name.contains("grass")
        || name.contains("fern")
        || name.contains("flower")
        || name.contains("dandelion")
        || name.contains("poppy")
        || name.contains("kelp")
        || name.contains("seagrass")
        || name.contains("vine")
        || name.contains("moss")
        || name.contains("mushroom")
        || name.contains("sugar_cane")
        || name.contains("azalea")
        || name.contains("dripleaf")
    {
        "vegetation_or_tree"
    } else if matches!(
        name,
        "minecraft:granite"
            | "minecraft:diorite"
            | "minecraft:andesite"
            | "minecraft:tuff"
            | "minecraft:gravel"
            | "minecraft:dirt"
            | "minecraft:clay"
            | "minecraft:sand"
            | "minecraft:sandstone"
            | "minecraft:calcite"
            | "minecraft:dripstone_block"
            | "minecraft:pointed_dripstone"
            | "minecraft:soul_sand"
            | "minecraft:soul_soil"
            | "minecraft:blackstone"
            | "minecraft:basalt"
            | "minecraft:magma_block"
    ) {
        "underground_blob_or_surface"
    } else if matches!(
        name,
        "minecraft:stone"
            | "minecraft:deepslate"
            | "minecraft:netherrack"
            | "minecraft:end_stone"
            | "minecraft:bedrock"
            | "minecraft:water"
            | "minecraft:lava"
            | "minecraft:air"
            | "minecraft:cave_air"
    ) {
        "base_terrain_or_cave"
    } else {
        "structure_or_other"
    }
}

fn run_dimension_parity(
    dim: &str,
    expected_min_y: i32,
    expected_height: i32,
    min_distinct_states: usize,
    chunks: &[ChunkPos],
    zcraft_gen: &dyn ChunkGenerator,
) {
    if !paper_available() {
        return;
    }
    let bin_path = generate_paper_full_chunks_bin(dim, SEED, chunks);
    let bytes = std::fs::read(&bin_path).expect("read paper full worldgen bin");
    assert!(bytes.len() >= 20);

    let p_seed = i64::from_le_bytes(bytes[0..8].try_into().unwrap());
    let p_min_y = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let p_height = i32::from_le_bytes(bytes[12..16].try_into().unwrap());
    let p_chunk_count = i32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
    assert_eq!(
        (p_seed, p_min_y, p_height, p_chunk_count),
        (SEED, expected_min_y, expected_height, chunks.len())
    );

    let blocks_per_chunk = (p_height as usize) * 16 * 16;
    let chunk_record_bytes = 8 + blocks_per_chunk * 4;
    assert_eq!(bytes.len(), 20 + p_chunk_count * chunk_record_bytes);

    let regs = GameRegistries::global();
    let mut total_blocks = 0usize;
    let mut total_mismatches = 0usize;
    let mut report = String::new();

    for (chunk_idx, &expected_pos) in chunks.iter().enumerate() {
        let base = 20 + chunk_idx * chunk_record_bytes;
        let cx = i32::from_le_bytes(bytes[base..base + 4].try_into().unwrap());
        let cz = i32::from_le_bytes(bytes[base + 4..base + 8].try_into().unwrap());
        let pos = ChunkPos::new(cx, cz);
        assert_eq!(pos, expected_pos);

        let zcraft_chunk = zcraft_gen.generate_chunk(pos);
        let mut paper_distinct = HashSet::new();
        let mut chunk_mismatches = 0usize;
        let mut by_category: BTreeMap<&'static str, usize> = BTreeMap::new();
        let mut top_pairs: BTreeMap<(String, String), usize> = BTreeMap::new();
        let mut samples: Vec<String> = Vec::new();

        for dy in 0..(p_height as usize) {
            let y = p_min_y + dy as i32;
            for lz in 0..16 {
                for lx in 0..16 {
                    total_blocks += 1;
                    let idx = (dy * 16 + lz) * 16 + lx;
                    let off = base + 8 + idx * 4;
                    let ps = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
                    let zs = zcraft_chunk.get_block(lx, y, lz);
                    paper_distinct.insert(ps);

                    if ps != zs {
                        chunk_mismatches += 1;
                        total_mismatches += 1;
                        let p_name = regs
                            .block_name_from_state(ps)
                            .unwrap_or_else(|| format!("#{ps}"));
                        let z_name = regs
                            .block_name_from_state(zs)
                            .unwrap_or_else(|| format!("#{zs}"));
                        let cat = {
                            let cp = classify_block(&p_name);
                            if cp != "base_terrain_or_cave" {
                                cp
                            } else {
                                classify_block(&z_name)
                            }
                        };
                        *by_category.entry(cat).or_default() += 1;
                        *top_pairs
                            .entry((p_name.clone(), z_name.clone()))
                            .or_default() += 1;
                        if samples.len() < 8 {
                            let wx = pos.x * 16 + lx as i32;
                            let wz = pos.z * 16 + lz as i32;
                            samples.push(format!(
                                "    @({wx},{y},{wz}) paper={p_name}(#{ps}) vs zcraft={z_name}(#{zs})"
                            ));
                        }
                    }
                }
            }
        }

        // Guard against monotonous chunks (e.g. pure flat void/ocean)
        assert!(
            paper_distinct.len() >= min_distinct_states,
            "{dim} chunk ({},{}) is too monotonous (only {} distinct block states, need >= {min_distinct_states})",
            pos.x,
            pos.z,
            paper_distinct.len()
        );

        let matched = blocks_per_chunk - chunk_mismatches;
        let pct = (matched as f64 / blocks_per_chunk as f64) * 100.0;
        report.push_str(&format!(
            "\nChunk ({:2},{:2}): {matched}/{blocks_per_chunk} matched ({pct:.2}%), {chunk_mismatches} mismatches, paper_distinct_states={}\n  by_category: {:?}\n",
            pos.x,
            pos.z,
            paper_distinct.len(),
            by_category
        ));
        let mut pairs: Vec<_> = top_pairs.into_iter().collect();
        pairs.sort_by_key(|a| std::cmp::Reverse(a.1));
        for ((p, z), count) in pairs.into_iter().take(8) {
            report.push_str(&format!("    {count:5}x  paper={p}  vs  zcraft={z}\n"));
        }
        if !samples.is_empty() {
            report.push_str("  first_mismatches:\n");
            for s in &samples {
                report.push_str(s);
                report.push('\n');
            }
        }
    }

    let total_matched = total_blocks - total_mismatches;
    let total_pct = (total_matched as f64 / total_blocks as f64) * 100.0;
    assert_eq!(
        total_mismatches,
        0,
        "[{dim}] Full worldgen parity mismatch across {} chunks (seed={SEED}): \
         {total_matched}/{total_blocks} matched ({total_pct:.2}%), {total_mismatches} mismatches.{report}",
        chunks.len()
    );
}

#[test]
fn paper_26_3_overworld_full_worldgen_three_chunks_exact_parity() {
    let data_dir = Path::new("assets/vanilla/26.3/data");
    assert!(data_dir.exists(), "vanilla 26.3 datapack must exist");

    let overworld_pack = OverworldDataPack::load_from_datapack(data_dir);
    let structures = Arc::new(StructureRegistry::load_from_vanilla_datapack(data_dir));
    let zcraft_gen = NoiseChunkGenerator::from_datapack(SEED, overworld_pack, structures)
        .with_vanilla_density_pipeline(data_dir);

    run_dimension_parity("overworld", -64, 384, 12, &OVERWORLD_CHUNKS, &zcraft_gen);
}

#[test]
fn paper_26_3_nether_full_worldgen_three_chunks_exact_parity() {
    let data_dir = Path::new("assets/vanilla/26.3/data");
    assert!(data_dir.exists(), "vanilla 26.3 datapack must exist");

    let dim_types = DimensionTypeRegistry::load_from_datapack(data_dir);
    let nether_settings = DimensionNoiseSettings::load_from_datapack(data_dir, "nether")
        .unwrap_or_else(DimensionNoiseSettings::nether_default);
    let zcraft_gen = NetherChunkGenerator::new(SEED, &dim_types.nether(), &nether_settings)
        .with_vanilla_density_pipeline(data_dir);

    run_dimension_parity("the_nether", 0, 256, 6, &NETHER_CHUNKS, &zcraft_gen);
}

#[test]
fn paper_26_3_end_full_worldgen_three_chunks_exact_parity() {
    let data_dir = Path::new("assets/vanilla/26.3/data");
    assert!(data_dir.exists(), "vanilla 26.3 datapack must exist");

    let dim_types = DimensionTypeRegistry::load_from_datapack(data_dir);
    let end_settings = DimensionNoiseSettings::load_from_datapack(data_dir, "end")
        .unwrap_or_else(DimensionNoiseSettings::end_default);
    let zcraft_gen = EndChunkGenerator::new(SEED, &dim_types.the_end(), &end_settings)
        .with_vanilla_density_pipeline(data_dir);

    run_dimension_parity("the_end", 0, 256, 2, &END_CHUNKS, &zcraft_gen);
}
